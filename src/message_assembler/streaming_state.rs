//! Streaming entry points on
//! [`MessageAssemblyState`](crate::message_assembler::MessageAssemblyState).
//!
//! These methods keep streaming partials in their own map so they never
//! contribute to the aggregate assembly budgets, and report evicted streaming
//! keys separately so the connection can fail a waiting handler's body.

use std::time::Instant;

use super::{
    ContinuationFrameHeader,
    MessageAssemblyError,
    MessageKey,
    MessageSeriesError,
    StreamingContinuation,
    StreamingFailure,
    StreamingFirstFrame,
    budget::check_size_limit,
    streaming::{StreamingAssembly, StreamingAssemblyId},
    validation,
};
use crate::metrics::assembly_expiries::{ExpiredAssemblyKind, add_expired_assemblies};

/// Keys evicted by
/// [`MessageAssemblyState::purge_expired_detailed`](crate::message_assembler::MessageAssemblyState::purge_expired_detailed).
///
/// Streaming assemblies are reported separately so the connection can fail the
/// handler's body with a timeout instead of leaving it waiting forever. They
/// are reported by identity rather than by key, because the key may already
/// have been reused by a replacement assembly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgedAssemblies {
    /// Buffered assemblies that were discarded.
    buffered: Vec<MessageKey>,
    /// Streaming assemblies whose consumer must be notified.
    streaming: Vec<StreamingAssemblyId>,
}

impl PurgedAssemblies {
    /// Return the evicted buffered assembly keys.
    #[must_use]
    pub fn buffered(&self) -> &[MessageKey] { &self.buffered }

    /// Return the evicted streaming assemblies.
    #[must_use]
    pub fn streaming(&self) -> &[StreamingAssemblyId] { &self.streaming }

    /// Return whether no assembly was evicted.
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.buffered.is_empty() && self.streaming.is_empty() }
}

impl super::MessageAssemblyState {
    /// Admit a first frame for immediate delivery to a streaming route.
    ///
    /// A single-frame message is returned without inserting any partial state.
    /// A multi-frame message inserts a streaming partial that retains only its
    /// ordering and byte-count state, so it contributes nothing to
    /// [`total_buffered_bytes`](Self::total_buffered_bytes).
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::DuplicateFirstFrame`] when the key is
    /// already assembling, [`MessageAssemblyError::MessageTooLarge`] when the
    /// declared message cannot fit the per-message cap, or a declared-total
    /// error when the first frame contradicts its declaration.
    pub fn accept_streaming_first_frame<'a>(
        &mut self,
        input: super::FirstFrameInput<'a>,
    ) -> Result<StreamingFirstFrame<'a>, MessageAssemblyError> {
        self.accept_streaming_first_frame_at(input, Instant::now())
    }

    /// Admit a streaming first frame using an explicit clock reading.
    ///
    /// # Errors
    ///
    /// See [`accept_streaming_first_frame`](Self::accept_streaming_first_frame).
    pub fn accept_streaming_first_frame_at<'a>(
        &mut self,
        input: super::FirstFrameInput<'a>,
        now: Instant,
    ) -> Result<StreamingFirstFrame<'a>, MessageAssemblyError> {
        self.purge_deferring_streaming(now);
        let key = input.header.message_key;

        if self.assemblies.contains_key(key) || self.streaming_assemblies.contains_key(&key) {
            return Err(MessageAssemblyError::DuplicateFirstFrame { key });
        }

        validation::validate_first_frame(input.header, input.body.len())?;

        // The cap counts what the message retains — metadata plus body — and a
        // declared total may only tighten it. Counting the larger of the two
        // stops an undersized first frame from understating the message, and
        // the checked helper rejects an unrepresentable sum instead of
        // saturating it to a value a `usize::MAX` limit would accept.
        let counted_body_len = input
            .header
            .total_body_len
            .unwrap_or(0)
            .max(input.body.len());
        check_size_limit(
            self.max_message_size,
            key,
            input.metadata.len(),
            counted_body_len,
        )?;

        let chunk = input.body;
        let is_last = input.header.is_last;
        let routing = input.routing;
        // A single-frame message tracks no partial, so it has no identity to
        // evict or discard later.
        let mut assembly = None;
        if !is_last {
            self.assert_within_concurrent_limit(key)?;
            self.streaming_generation = self.streaming_generation.wrapping_add(1);
            let id = StreamingAssemblyId::new(key, self.streaming_generation);
            let partial = StreamingAssembly::from_first_frame(id, &input, chunk.len(), now);
            self.insert_streaming(key, partial);
            assembly = Some(id);
        }
        Ok(StreamingFirstFrame {
            key,
            assembly,
            routing,
            metadata: input.metadata,
            chunk,
            is_last,
        })
    }

    /// Admit a continuation frame for an existing streaming message.
    ///
    /// # Errors
    ///
    /// Returns a [`StreamingFailure`] when continuity, size, or declared-total
    /// validation fails. `is_terminal` reports whether the partial was removed
    /// and the handler's stream must be closed.
    pub fn accept_streaming_continuation<'a>(
        &mut self,
        header: &ContinuationFrameHeader,
        body: &'a [u8],
    ) -> Result<StreamingContinuation<'a>, StreamingFailure> {
        self.accept_streaming_continuation_at(header, body, Instant::now())
    }

    /// Admit a streaming continuation using an explicit clock reading.
    ///
    /// # Errors
    ///
    /// See [`accept_streaming_continuation`](Self::accept_streaming_continuation).
    pub fn accept_streaming_continuation_at<'a>(
        &mut self,
        header: &ContinuationFrameHeader,
        body: &'a [u8],
        now: Instant,
    ) -> Result<StreamingContinuation<'a>, StreamingFailure> {
        let evicted = self.purge_deferring_streaming(now);
        let key = header.message_key;

        if header.body_len != body.len() {
            return Err(StreamingFailure::new(
                key,
                MessageAssemblyError::Series(MessageSeriesError::ContinuationBodyLengthMismatch {
                    key,
                    header_len: header.body_len,
                    actual_len: body.len(),
                }),
                false,
            ));
        }

        let Some(partial) = self.streaming_assemblies.get_mut(&key) else {
            let source =
                MessageAssemblyError::Series(MessageSeriesError::MissingFirstFrame { key });
            // A key this admission sweep evicted expired; reporting it as a
            // protocol violation would deliver the wrong outcome to the body.
            return Err(if evicted.iter().any(|id| id.key() == key) {
                StreamingFailure::new_expired(key, source, true)
            } else {
                StreamingFailure::new(key, source, true)
            });
        };

        let outcome = partial.accept_continuation(header, body, self.max_message_size);
        match outcome {
            Ok(Some(chunk)) => {
                let is_last = chunk.is_last;
                if is_last {
                    self.remove_streaming(key);
                }
                Ok(StreamingContinuation::Chunk {
                    key,
                    chunk: chunk.body,
                    is_last,
                })
            }
            Ok(None) => {
                let complete = partial.is_complete();
                if complete {
                    self.remove_streaming(key);
                }
                Ok(StreamingContinuation::Discarded { key })
            }
            Err(failure) => {
                if failure.is_terminal() {
                    self.remove_streaming(key);
                }
                Err(failure)
            }
        }
    }

    /// Return whether `key` is currently assembling for a streaming route.
    #[must_use]
    pub fn is_streaming_key(&self, key: MessageKey) -> bool {
        self.streaming_assemblies.contains_key(&key)
    }

    /// Switch `key` into discard mode so remaining frames are validated but
    /// not delivered.
    ///
    /// Use this only when the caller's frame was validated against the
    /// assembly currently registered for `key`. A notification raised earlier
    /// must use [`Self::discard_streaming_if`] instead, because the key may
    /// have been reused by a replacement assembly in the meantime.
    ///
    /// Returns `false` when no streaming assembly exists for the key.
    pub fn discard_streaming(&mut self, key: MessageKey) -> bool {
        self.streaming_assemblies
            .get_mut(&key)
            .is_some_and(|partial| {
                partial.begin_discard();
                true
            })
    }

    /// Switch one specific assembly into discard mode.
    ///
    /// Returns `false` when the assembly is gone or when the key now names a
    /// replacement, leaving that replacement untouched.
    pub fn discard_streaming_if(&mut self, id: StreamingAssemblyId) -> bool {
        self.streaming_assemblies
            .get_mut(&id.key())
            .is_some_and(|partial| {
                if partial.id() != id {
                    return false;
                }
                partial.begin_discard();
                true
            })
    }

    /// Number of streaming assemblies currently tracked.
    #[must_use]
    pub fn streaming_count(&self) -> usize { self.streaming_assemblies.len() }

    /// Enforce the timeout during admission, deferring streaming notifications.
    ///
    /// Admission must not deliver an expired streaming partial, so it sweeps
    /// both indexes here. It cannot hand the identity to the consumer waiting
    /// on that body — only the connection loop can fail the body — so the
    /// identity is queued for the next reporting purge rather than dropped.
    pub(super) fn purge_deferring_streaming(&mut self, now: Instant) -> Vec<StreamingAssemblyId> {
        let (_, streaming) = self.purge_expired_internal(now);
        self.deferred_streaming_evictions
            .extend(streaming.iter().copied());
        streaming
    }

    /// Sweep both indexes and report every eviction, including deferred ones.
    ///
    /// Identities evicted during admission are returned here and cleared, so a
    /// consumer learns about each eviction exactly once.
    pub(super) fn purge_expired_reporting(&mut self, now: Instant) -> PurgedAssemblies {
        let (buffered, streaming) = self.purge_expired_internal(now);
        let deferred = self.deferred_streaming_evictions.len();
        let mut report = PurgedAssemblies::default();
        report
            .streaming
            .append(&mut self.deferred_streaming_evictions);
        report.streaming.extend(streaming);
        report.buffered = buffered;
        if !report.streaming.is_empty() {
            tracing::debug!(
                deferred,
                newly_evicted = report.streaming.len().saturating_sub(deferred),
                "streaming message assemblies expired"
            );
        }
        report
    }

    /// Remove expired buffered and streaming assemblies.
    #[must_use]
    pub fn purge_expired_detailed(&mut self) -> PurgedAssemblies {
        self.purge_expired_detailed_at(Instant::now())
    }

    /// Remove expired assemblies using an explicit clock reading.
    ///
    /// This is the reporting form of [`Self::purge_expired_at`].
    #[must_use]
    pub fn purge_expired_detailed_at(&mut self, now: Instant) -> PurgedAssemblies {
        self.purge_expired_at(now)
    }

    /// Sweep both deadline indexes and return the newly evicted records.
    ///
    /// Every expiry passes through here, on the admission path as well as the
    /// reporting one, so this is where each eviction is counted exactly once.
    pub(super) fn purge_expired_internal(
        &mut self,
        now: Instant,
    ) -> (Vec<MessageKey>, Vec<StreamingAssemblyId>) {
        let timeout = self.timeout;
        let buffered = self.assemblies.purge_expired_at(now, timeout);
        let mut streaming = Vec::new();
        while let Some(&(started_at, id)) = self.streaming_expiries.first() {
            if now.saturating_duration_since(started_at) < timeout {
                break;
            }
            self.streaming_expiries.remove(&(started_at, id));
            let key = id.key();
            // A replacement that reused the key has its own index record, so
            // only the assembly this record names may be evicted.
            if self
                .streaming_assemblies
                .get(&key)
                .is_some_and(|partial| partial.id() == id)
            {
                self.streaming_assemblies.remove(&key);
                streaming.push(id);
            }
        }
        add_expired_assemblies(ExpiredAssemblyKind::Buffered, buffered.len());
        add_expired_assemblies(ExpiredAssemblyKind::Streaming, streaming.len());
        (buffered, streaming)
    }

    /// Register a streaming partial and its deadline record.
    fn insert_streaming(&mut self, key: MessageKey, partial: StreamingAssembly) {
        let started_at = partial.started_at;
        let id = partial.id();
        self.streaming_expiries.insert((started_at, id));
        if let Some(previous) = self.streaming_assemblies.insert(key, partial) {
            debug_assert!(false, "streaming assembly inserted for a live key");
            self.streaming_expiries
                .remove(&(previous.started_at, previous.id()));
        }
    }

    /// Remove a streaming partial and its deadline record.
    fn remove_streaming(&mut self, key: MessageKey) {
        if let Some(partial) = self.streaming_assemblies.remove(&key) {
            self.streaming_expiries
                .remove(&(partial.started_at, partial.id()));
        }
    }
}
