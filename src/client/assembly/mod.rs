//! Client-side transport fragmentation and protocol message assembly.
//!
//! The server has always been able to split an oversized envelope into
//! transport fragments and to rebuild protocol-defined multi-frame messages.
//! This module gives the client the same two layers, opt-in through
//! [`WireframeClientBuilder::enable_fragmentation`] and
//! [`WireframeClientBuilder::with_message_assembler`].
//!
//! Both layers operate on the server-compatible [`Envelope`] wire form. An
//! outbound logical message is serialized, decoded into an envelope, split by
//! the fragmenter, and re-encoded frame by frame. Inbound frames are decoded
//! into envelopes, reassembled, and passed through the protocol assembler
//! before the caller's message type is deserialized.
//!
//! Partial state is connection-local and owned by [`ClientAssembly`]. It is
//! bounded by the configured [`FragmentationConfig`] and swept on a deadline;
//! an assembly that expires is reported as
//! [`ClientError::AssemblyTimeout`], never silently discarded. Enabling
//! fragmentation reserves the `FRAG` marker, matching the server: a payload
//! that begins with a valid fragment header is treated as a fragment.
//!
//! [`WireframeClientBuilder::enable_fragmentation`]: crate::client::WireframeClientBuilder::enable_fragmentation
//! [`WireframeClientBuilder::with_message_assembler`]: crate::client::WireframeClientBuilder::with_message_assembler

use std::{
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::BytesMut;
use tokio::time::Sleep;

use super::ClientError;
use crate::{
    app::Envelope,
    fragment::{
        Fragmentable,
        FragmentationConfig,
        Fragmenter,
        Reassembler,
        shared::{SharedFragment, SharedPacket},
    },
    message_assembler::{MessageAssembler, MessageAssemblyState},
};

mod envelope_ops;
mod fragments;
mod protocol;
mod receive;

pub(crate) use envelope_ops::EnvelopeOps;
use fragments::FragmentStage;

/// Timeout used when no fragmentation configuration supplies one.
///
/// Mirrors the server's fallback so a client-only assembler expires on the
/// same schedule as an application that never enables fragmentation.
const DEFAULT_ASSEMBLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound on physical frames absorbed by one logical receive poll.
///
/// A stream poll returns `Pending` after this many frames and wakes itself, so
/// a peer that keeps sending never starves the rest of the task.
const MAX_FRAMES_PER_POLL: usize = 16;

/// Partial assemblies discarded by one expiry sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Purged {
    /// Transport fragment series that were evicted.
    pub(crate) fragments: usize,
    /// Protocol message assemblies that were evicted.
    pub(crate) messages: usize,
}

impl Purged {
    /// Return whether the sweep evicted nothing.
    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool { self.fragments == 0 && self.messages == 0 }
}

/// Outcome of feeding one physical frame into the assembly layers.
#[derive(Debug)]
pub(crate) enum Absorbed {
    /// The logical message still needs more frames.
    Pending,
    /// A complete logical message, ready to deserialize.
    Complete(BytesMut),
}

/// Connection-local owner of the client's fragment and message assembly state.
pub(crate) struct ClientAssembly<S> {
    /// Serializer-bound envelope operations, present when a layer is enabled.
    ops: Option<EnvelopeOps<S>>,
    /// Outbound fragmenter, present when fragmentation is enabled.
    fragmenter: Option<Fragmenter>,
    /// Inbound fragment reassembler, present when fragmentation is enabled.
    reassembler: Option<Reassembler>,
    /// Protocol assembler shared with every connection built from the builder.
    assembler: Option<Arc<dyn MessageAssembler>>,
    /// Connection-local protocol assembly state, owned alongside the assembler.
    assembly_state: Option<MessageAssemblyState>,
    /// Deadline for the partial assemblies retained by this connection.
    deadline: Option<Instant>,
    /// Timer that fires when the retained partials reach their deadline.
    ///
    /// Retained across polls so a wake registered while the reader is pending
    /// is not lost. It is recreated when the deadline changes.
    sleep: Option<Pin<Box<Sleep>>>,
    /// Deadline the retained timer was created for.
    sleep_deadline: Option<Instant>,
    /// Age after which a partial assembly is abandoned.
    timeout: Duration,
}

impl<S> ClientAssembly<S> {
    /// Build the connection-local assembly state from builder settings.
    ///
    /// `frame_budget` is the codec's maximum frame length. When only a message
    /// assembler is installed, the server's default fragmentation settings are
    /// derived from that budget so size and time bounds match an application
    /// that enables both layers.
    pub(crate) fn new(
        ops: Option<EnvelopeOps<S>>,
        fragmentation: Option<FragmentationConfig>,
        assembler: Option<Arc<dyn MessageAssembler>>,
        frame_budget: usize,
    ) -> Self {
        let is_requested = fragmentation.is_some() || assembler.is_some();
        let active_ops = ops.filter(|_| is_requested);
        let enabled = active_ops.is_some();
        let effective = fragmentation.or_else(|| crate::app::default_fragmentation(frame_budget));
        let timeout =
            effective.map_or(DEFAULT_ASSEMBLY_TIMEOUT, |config| config.reassembly_timeout);
        let fragmenter = fragmentation
            .filter(|_| enabled)
            .map(|config| Fragmenter::new(config.fragment_payload_cap));
        let reassembler = fragmentation.filter(|_| enabled).map(new_reassembler);
        let active_assembler = assembler.filter(|_| enabled);
        let assembly_state = active_assembler.as_ref().map(|_| {
            crate::app::new_message_assembly_state(
                fragmentation,
                frame_budget,
                None,
                crate::app::MessageAssemblyConfig::new(),
            )
        });
        Self {
            ops: active_ops,
            fragmenter,
            reassembler,
            assembler: active_assembler,
            assembly_state,
            deadline: None,
            sleep: None,
            sleep_deadline: None,
            timeout,
        }
    }

    /// Return whether either assembly layer is active.
    #[must_use]
    pub(crate) const fn is_enabled(&self) -> bool { self.ops.is_some() }

    /// Return whether outbound fragmentation is active.
    #[must_use]
    pub(crate) const fn has_fragmentation(&self) -> bool { self.fragmenter.is_some() }

    /// Return the current partial-assembly deadline, if one is armed.
    #[must_use]
    pub(crate) const fn deadline(&self) -> Option<Instant> { self.deadline }

    /// Serialize an envelope for an outbound frame.
    pub(crate) fn encode_envelope(
        &self,
        serializer: &S,
        envelope: &Envelope,
    ) -> Result<Vec<u8>, ClientError> {
        self.encode_raw(serializer, envelope)
            .map_err(ClientError::FragmentPrepare)
    }

    /// Serialize a completed inbound envelope before deserialization.
    ///
    /// Re-encoding failure is a receive-side fault: the peer may still send
    /// frames for the retained assembly state, so the connection must be
    /// recycled rather than returned to a pool.
    fn encode_inbound(&self, serializer: &S, envelope: &Envelope) -> Result<Vec<u8>, ClientError> {
        self.encode_raw(serializer, envelope)
            .map_err(ClientError::AssemblyEncode)
    }

    /// Serialize an envelope with the captured operations.
    fn encode_raw(
        &self,
        serializer: &S,
        envelope: &Envelope,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(ClientError::assembly_disabled)?;
        ops.encode(serializer, envelope)
    }

    /// Decode a frame into a server-compatible envelope.
    fn decode_envelope(&self, serializer: &S, bytes: &[u8]) -> Result<Envelope, ClientError> {
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(ClientError::assembly_disabled)?;
        let (envelope, _consumed) = ops.decode(serializer, bytes).map_err(ClientError::decode)?;
        Ok(envelope)
    }

    /// Feed one physical frame through both layers.
    ///
    /// A frame that is neither fragmented nor multi-frame comes back exactly as
    /// it arrived, so enabling a layer never rewrites an untouched frame.
    pub(crate) fn absorb(&mut self, serializer: &S, bytes: &[u8]) -> Result<Absorbed, ClientError> {
        let now = clock_now();
        let purged = self.purge_expired_at(now);
        if !purged.is_empty() {
            return Err(ClientError::AssemblyTimeout {
                fragments: purged.fragments,
                messages: purged.messages,
            });
        }

        let envelope = self.decode_envelope(serializer, bytes)?;
        let Some(stage) = self.absorb_fragments(envelope, now)? else {
            return Ok(self.mark_pending(now));
        };
        if let FragmentStage::Passthrough(_) = stage
            && self.assembler.is_none()
        {
            return Ok(self.mark_complete(bytes, now));
        }

        let logical = self.absorb_protocol(stage.into_envelope(), now)?;
        match logical {
            None => Ok(self.mark_pending(now)),
            Some(message) => {
                let encoded = self.encode_inbound(serializer, &message)?;
                Ok(self.mark_complete(&encoded, now))
            }
        }
    }

    /// Arm the deadline for pending partial state.
    fn mark_pending(&mut self, now: Instant) -> Absorbed {
        // A complete message ends the wait; the next incomplete frame arms a
        // fresh deadline. Only the first pending frame after completion anchors
        // it, so a busy interleaved stream cannot extend the timeout forever.
        let deadline = now.checked_add(self.timeout).unwrap_or(now);
        self.deadline.get_or_insert(deadline);
        Absorbed::Pending
    }

    /// Finish one logical message, keeping a deadline for any partials left
    /// behind.
    ///
    /// Clearing the deadline unconditionally would let an interleaved partial
    /// outlive its bound when the message it was interleaved with completes:
    /// no timer would remain to report the abandonment. A fresh deadline could
    /// do the opposite and extend an older partial's bound, so only the
    /// earlier of the two is retained.
    fn mark_complete(&mut self, bytes: &[u8], now: Instant) -> Absorbed {
        self.deadline = if self.has_pending_partials() {
            let fresh = now.checked_add(self.timeout).unwrap_or(now);
            Some(self.deadline.map_or(fresh, |existing| existing.min(fresh)))
        } else {
            None
        };
        Absorbed::Complete(BytesMut::from(bytes))
    }

    /// Return whether either layer still retains incomplete state.
    fn has_pending_partials(&self) -> bool {
        let fragments_pending = self
            .reassembler
            .as_ref()
            .is_some_and(|reassembler| reassembler.buffered_len() > 0);
        let messages_pending = self
            .assembly_state
            .as_ref()
            .is_some_and(|state| state.buffered_count() > 0);
        fragments_pending || messages_pending
    }

    /// Sweep both layers, returning how many partials were evicted.
    fn purge_expired_at(&mut self, now: Instant) -> Purged {
        let fragments = self
            .reassembler
            .as_mut()
            .map_or(0, |reassembler| reassembler.purge_expired_at(now).len());
        let messages = self
            .assembly_state
            .as_mut()
            .map_or(0, |state| state.purge_expired_at(now).buffered().len());
        Purged {
            fragments,
            messages,
        }
    }

    /// Discard expired partials and build the typed abandonment error.
    pub(crate) fn timeout_error(&mut self) -> ClientError {
        self.deadline = None;
        let purged = self.purge_expired_at(clock_now());
        self.rearm_deadline();
        ClientError::AssemblyTimeout {
            fragments: purged.fragments,
            messages: purged.messages,
        }
    }
}

impl<S> ClientAssembly<S> {
    /// Rearm the deadline after a sweep that released the retained partials.
    ///
    /// A later partial can be the first thing left behind by a frame that does
    /// not itself leave one, such as a completed message that finished while
    /// another series was still live. Its own admission cannot rearm the timer,
    /// so the earliest remaining partial's deadline is restored here.
    fn rearm_deadline(&mut self) { self.deadline = self.earliest_partial_deadline(); }

    /// Return the earliest deadline among the retained partials, if any.
    ///
    /// The fragment layer stores a start time per partial, while the protocol
    /// layer already exposes the earliest expiry across buffered and streaming
    /// assemblies. Reducing both to deadlines keeps the two comparable.
    fn earliest_partial_deadline(&self) -> Option<Instant> {
        let fragment_deadline = self
            .reassembler
            .as_ref()
            .and_then(Reassembler::first_partial_start)
            .and_then(|start| start.checked_add(self.timeout));
        let message_deadline = self
            .assembly_state
            .as_ref()
            .and_then(MessageAssemblyState::next_expiry);
        match (fragment_deadline, message_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Read the current time from the clock that drives the deadline timer.
///
/// Tokio can pause its clock in tests. The retained sleep and every expiry
/// check must share that timeline, so deadlines and sweeps use Tokio's clock
/// rather than reading [`std::time::Instant`] directly.
fn clock_now() -> Instant { tokio::time::Instant::now().into_std() }

/// Build a fragment reassembler with the configured bounds.
fn new_reassembler(config: FragmentationConfig) -> Reassembler {
    Reassembler::new(
        config.max_message_size,
        config.reassembly_timeout,
        config.max_concurrent_partials,
        config.max_buffered_bytes,
    )
}

/// Outbound preparation for the fragment stage.
impl<S> ClientAssembly<S> {
    /// Decode a serialized outbound message into its shared packet owner.
    pub(crate) fn decode_outbound(
        &self,
        serializer: &S,
        bytes: &[u8],
    ) -> Result<SharedPacket, ClientError> {
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(ClientError::assembly_disabled)?;
        ops.decode(serializer, bytes)
            .map(|(envelope, _consumed)| SharedPacket::from_parts(envelope.into_fragment_parts()))
            .map_err(ClientError::FragmentPrepare)
    }

    /// Split a shared packet into transport fragments, or return `None` when
    /// it fits in one frame and should be sent unchanged.
    pub(crate) fn fragment_outbound(
        &self,
        packet: &SharedPacket,
    ) -> Result<Option<Vec<SharedFragment>>, ClientError> {
        let Some(fragmenter) = self.fragmenter.as_ref() else {
            return Ok(None);
        };
        let batch = fragmenter
            .fragment_shared(packet.payload())
            .map_err(|err| ClientError::FragmentPrepare(Box::new(err)))?;
        Ok(batch.into_fragmented())
    }
}
