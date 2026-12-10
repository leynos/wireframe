//! Classification and delivery of unsolicited inbound frames.
//!
//! A server may send frames that no request asked for: notifications,
//! server-initiated events, or protocol control traffic. The correlated
//! `call_correlated` and `call_streaming` operations read one frame at a time,
//! so a non-matching frame would otherwise be mistaken for the reply, or end a
//! stream that is still running.
//!
//! This module supplies the opt-in routing contract used by the
//! `*_routed` operations. Each decoded frame is classified by a
//! protocol-supplied [`InboundClassifier`] before its correlation identifier
//! is checked. Unsolicited frames are delivered to a bounded channel owned by
//! the caller; ignored frames are dropped. The operation keeps waiting for its
//! reply.
//!
//! # Overflow policy
//!
//! Delivery is fail-fast. When the bounded sink is full, or its receiver has
//! been dropped, the rejected packet is retained by the router and the
//! operation returns [`ClientError::UnsolicitedSink`]. The retained packet is
//! recoverable with [`UnsolicitedRouter::take_rejected`], and the next routed
//! operation refuses to start until it has been taken. A full or closed sink
//! leaves the connection unsafe for pooled reuse because a frame was consumed
//! from the wire without reaching the application; a retained packet alone
//! does not, because the application can still recover it.
//!
//! # Coincident identifiers
//!
//! The bundled [`CorrelationClassifier`] treats a frame carrying the in-flight
//! identifier as a reply. Some protocols reuse numeric identifiers across
//! replies and notifications, so identifier equality alone cannot classify
//! them. Those protocols supply a classifier that inspects the protocol's own
//! reply marker or message type.
//!
//! # Examples
//!
//! ```no_run
//! use std::num::NonZeroUsize;
//!
//! use wireframe::{
//!     app::{Envelope, Packet},
//!     client::{ClientError, UnsolicitedRouter, WireframeClient},
//! };
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), ClientError> {
//! # let addr: std::net::SocketAddr = "127.0.0.1:9000".parse().expect("valid address");
//! let mut client = WireframeClient::builder().connect(addr).await?;
//! let (mut router, mut notifications) = UnsolicitedRouter::<Envelope>::channel(NonZeroUsize::MIN);
//!
//! let request = Envelope::new(1, None, vec![]);
//! let reply = client.call_correlated_routed(request, &mut router).await?;
//! assert_eq!(reply.id(), 1);
//!
//! // Frames the server sent without a matching identifier are queued here.
//! while let Ok(notification) = notifications.try_recv() {
//!     println!("notification {}", notification.id());
//! }
//! # Ok(())
//! # }
//! ```

use std::num::NonZeroUsize;

use tokio::sync::{
    Semaphore,
    mpsc::{self, error::TrySendError},
};

use super::{ClientError, unsolicited_sink::UnsolicitedSinkError};
use crate::{
    app::Packet,
    metrics::client_unsolicited::{inc_outcome, inc_sink_failure},
};

/// How a routed operation should treat one decoded inbound frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InboundClass {
    /// The frame is a reply to the operation that is waiting.
    Reply,
    /// The frame is a server-initiated message for the application sink.
    Unsolicited,
    /// The frame is protocol control traffic that the operation consumes and
    /// discards.
    Ignore,
}

/// Protocol-supplied classification of inbound frames for a routed operation.
///
/// A classifier sees the decoded packet and the correlation identifier of the
/// operation that is waiting. It must not consume or mutate the packet; the
/// router owns it after classification.
///
/// # Stream terminators
///
/// [`RoutedResponseStream`](crate::client::RoutedResponseStream) applies the
/// `#833` terminator rule only to frames this classifier returns as
/// [`InboundClass::Reply`]. The bundled [`CorrelationClassifier`] does that,
/// but a custom classifier that returns `Unsolicited` or `Ignore` for the
/// protocol's terminator routes or discards it and the stream keeps waiting.
/// A classifier that expects a routed stream to terminate must return `Reply`
/// for the protocol's terminator.
///
/// Any `FnMut(&P, u64) -> InboundClass` closure is a classifier, so a protocol
/// can pass a closure directly:
///
/// ```rust
/// use wireframe::client::{InboundClass, InboundClassifier};
///
/// let mut classifier = |id: &u32, expected: u64| {
///     if u64::from(*id) == expected {
///         InboundClass::Reply
///     } else {
///         InboundClass::Unsolicited
///     }
/// };
/// assert_eq!(classifier.classify(&7, 7), InboundClass::Reply);
/// assert_eq!(classifier.classify(&8, 7), InboundClass::Unsolicited);
/// ```
pub trait InboundClassifier<P> {
    /// Classify `packet` for an operation waiting on `expected`.
    fn classify(&mut self, packet: &P, expected: u64) -> InboundClass;
}

impl<P, F> InboundClassifier<P> for F
where
    F: FnMut(&P, u64) -> InboundClass,
{
    fn classify(&mut self, packet: &P, expected: u64) -> InboundClass { self(packet, expected) }
}

/// Default classifier based on the frame's correlation identifier.
///
/// Stream terminators and frames carrying `Some(expected)` are replies. Every
/// other frame is unsolicited. Protocols whose identifiers can coincide must
/// supply their own classifier.
#[derive(Debug, Default, Clone, Copy)]
pub struct CorrelationClassifier;

impl<P> InboundClassifier<P> for CorrelationClassifier
where
    P: Packet,
{
    fn classify(&mut self, packet: &P, expected: u64) -> InboundClass {
        if packet.is_stream_terminator() || packet.correlation_id() == Some(expected) {
            InboundClass::Reply
        } else {
            InboundClass::Unsolicited
        }
    }
}

/// Caller-owned classifier, bounded sink, and rejection slot for one
/// connection's unsolicited inbound frames.
///
/// Construct the router with [`Self::channel`] for the default classifier, or
/// with [`Self::with_classifier`] / [`Self::new`] for a protocol-specific one.
/// The same router may be reused across successive routed operations; the
/// application drains the receiver independently.
///
/// # Examples
///
/// ```rust
/// use std::num::NonZeroUsize;
///
/// use wireframe::{app::Envelope, client::UnsolicitedRouter};
///
/// let (mut router, mut notifications) = UnsolicitedRouter::<Envelope>::channel(NonZeroUsize::MIN);
/// assert!(!router.has_rejected());
/// assert!(notifications.try_recv().is_err());
/// assert!(router.take_rejected().is_none());
/// ```
pub struct UnsolicitedRouter<P, K = CorrelationClassifier> {
    /// Protocol-supplied classifier applied before correlation rejection.
    classifier: K,
    /// Bounded channel the application drains for unsolicited frames.
    sender: mpsc::Sender<P>,
    /// Packet a failed delivery retained rather than silently dropping.
    rejected: Option<P>,
    /// Encoded size of the retained packet, when one is held.
    rejected_bytes: usize,
}

impl<P> UnsolicitedRouter<P, CorrelationClassifier> {
    /// Create a bounded router using the default classifier.
    ///
    /// A zero capacity is rejected: [`NonZeroUsize`] makes an unusable sink
    /// unrepresentable.
    #[must_use]
    pub fn channel(capacity: NonZeroUsize) -> (Self, mpsc::Receiver<P>) {
        Self::with_classifier(CorrelationClassifier, capacity)
    }
}

impl<P, K> UnsolicitedRouter<P, K> {
    /// Create a router over an existing bounded sender.
    ///
    /// Use this when the caller already owns the channel, for example to share
    /// one receiver between several operations or to test a closed sink.
    #[must_use]
    pub const fn new(classifier: K, sender: mpsc::Sender<P>) -> Self {
        Self {
            classifier,
            sender,
            rejected: None,
            rejected_bytes: 0,
        }
    }

    /// Create a bounded router and receiver with a protocol-specific
    /// classifier.
    #[must_use]
    pub fn with_classifier(classifier: K, capacity: NonZeroUsize) -> (Self, mpsc::Receiver<P>) {
        // Tokio's channel panics above its semaphore bound; clamping keeps a
        // silly capacity usable instead of aborting the caller.
        let bounded = capacity.get().min(Semaphore::MAX_PERMITS);
        let (sender, receiver) = mpsc::channel(bounded);
        (Self::new(classifier, sender), receiver)
    }

    /// Borrow the classifier.
    #[must_use]
    pub const fn classifier(&self) -> &K { &self.classifier }

    /// Report whether a packet from an earlier failed delivery is retained.
    #[must_use]
    pub const fn has_rejected(&self) -> bool { self.rejected.is_some() }

    /// Take the packet retained by an earlier failed delivery.
    ///
    /// Recovering the packet does not restore request/reply synchronization:
    /// the failed operation's reply may still be unread on the connection.
    /// Close and reconnect before another exchange; a pooled connection that
    /// lost a frame is also unsafe to reuse.
    pub const fn take_rejected(&mut self) -> Option<P> {
        let taken = self.rejected.take();
        self.rejected_bytes = 0;
        taken
    }

    /// Refuse a new routed operation while a packet is retained.
    pub(crate) fn ensure_ready(&self, correlation_id: u64) -> Result<(), ClientError> {
        if self.has_rejected() {
            tracing::debug!(
                outcome = "rejected_pending",
                correlation_id,
                frame.bytes = self.rejected_bytes,
                "routed operation blocked by a retained unsolicited frame"
            );
            inc_sink_failure("rejected_pending");
            Err(ClientError::unsolicited_sink(
                UnsolicitedSinkError::RejectedPending,
            ))
        } else {
            Ok(())
        }
    }

    /// Classify one decoded packet and either return it as the reply or
    /// consume it.
    ///
    /// A returned [`InboundClass::Reply`] is handed back to the caller for the
    /// existing correlation check. Unsolicited packets are delivered with
    /// `try_send`; a failed delivery retains the packet and returns the sink
    /// error. Ignored packets are consumed without delivery.
    pub(crate) fn route(
        &mut self,
        packet: P,
        expected: u64,
        frame_bytes: usize,
    ) -> Result<Option<P>, ClientError>
    where
        K: InboundClassifier<P>,
    {
        match self.classifier.classify(&packet, expected) {
            InboundClass::Reply => {
                inc_outcome("reply");
                Ok(Some(packet))
            }
            InboundClass::Unsolicited => {
                inc_outcome("unsolicited");
                self.deliver(packet, expected, frame_bytes)?;
                Ok(None)
            }
            InboundClass::Ignore => {
                inc_outcome("ignore");
                Ok(None)
            }
        }
    }

    /// Deliver one unsolicited packet, retaining it if the sink refuses it.
    fn deliver(&mut self, packet: P, expected: u64, frame_bytes: usize) -> Result<(), ClientError> {
        match self.sender.try_send(packet) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(refused)) => {
                self.rejected = Some(refused);
                self.rejected_bytes = frame_bytes;
                tracing::warn!(
                    outcome = "full",
                    correlation_id = expected,
                    frame.bytes = frame_bytes,
                    "unsolicited frame rejected by a full sink"
                );
                inc_sink_failure("full");
                Err(ClientError::unsolicited_sink(UnsolicitedSinkError::Full))
            }
            Err(TrySendError::Closed(refused)) => {
                self.rejected = Some(refused);
                self.rejected_bytes = frame_bytes;
                tracing::warn!(
                    outcome = "closed",
                    correlation_id = expected,
                    frame.bytes = frame_bytes,
                    "unsolicited frame rejected by a closed sink"
                );
                inc_sink_failure("closed");
                Err(ClientError::unsolicited_sink(UnsolicitedSinkError::Closed))
            }
        }
    }
}
