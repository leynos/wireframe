//! In-flight message assembly state.
//!
//! [`PartialAssembly`] holds the bytes and routing metadata accumulated
//! between a first frame and the frame that completes the message. Keeping
//! this state in its own module lets [`MessageAssemblyState`] concentrate on
//! admission decisions while the completion check lives next to the data it
//! validates.
//!
//! [`MessageAssemblyState`]: super::state::MessageAssemblyState

use std::time::Instant;

use super::{
    ContinuationFrameHeader,
    MessageKey,
    budget::{
        ContinuationLimits,
        aggregate_overflow_error,
        check_aggregate_budgets,
        check_size_limit,
    },
    error::{MessageAssemblyError, MessageSeriesError, MessageSeriesStatus},
    series::MessageSeries,
    types::{AssembledMessage, EnvelopeRouting, FirstFrameInput},
    validation,
};
use crate::layout::Reservation;

/// Partial message assembly in progress.
#[derive(Debug)]
pub(super) struct PartialAssembly {
    /// Ordering state that rejects gaps, duplicates, and post-completion data.
    series: MessageSeries,
    /// Envelope routing retained until the assembled message is emitted.
    routing: EnvelopeRouting,
    /// First-frame metadata kept separate from the body for reconstruction.
    metadata: Vec<u8>,
    /// Ordered body bytes accumulated from first and continuation frames.
    body: Vec<u8>,
    /// Shared accounting for the retained metadata and body allocation.
    layout_reservation: Option<Reservation>,
    /// Start time used to discard incomplete peer-controlled state.
    pub(super) started_at: Instant,
}

impl PartialAssembly {
    /// Start a new assembly from an admitted first frame.
    ///
    /// The input's header has already been validated against its payloads and
    /// its declared total. A shared-budget path reserves the body capacity
    /// before making its exact-size copy. The budget tracks `Vec` capacity,
    /// while allocator rounding beyond that reported capacity is opaque to
    /// Rust collections and outside this accounting boundary.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::BufferAllocationFailed`] when fallible
    /// body allocation fails.
    pub(super) fn from_first_frame(
        input: FirstFrameInput<'_>,
        started_at: Instant,
        layout_reservation: Option<Reservation>,
    ) -> Result<Self, MessageAssemblyError> {
        let key = input.header.message_key;
        let body = if layout_reservation.is_some() {
            Self::copy_body_for_shared_budget(input.body, key)?
        } else {
            input.body.to_vec()
        };
        let series = MessageSeries::from_first_frame(input.header);
        Ok(Self {
            series,
            routing: input.routing,
            metadata: input.metadata,
            body,
            layout_reservation,
            started_at,
        })
    }

    /// Copy the initial body after reserving its exact reported capacity.
    fn copy_body_for_shared_budget(
        source: &[u8],
        key: MessageKey,
    ) -> Result<Vec<u8>, MessageAssemblyError> {
        let mut body = Vec::new();
        body.try_reserve_exact(source.len())
            .map_err(|_| MessageAssemblyError::BufferAllocationFailed { key })?;
        body.extend_from_slice(source);
        Ok(body)
    }

    /// Body bytes buffered so far, excluding metadata.
    pub(super) const fn body_len(&self) -> usize { self.body.len() }

    /// Clock reading at which this assembly began.
    pub(super) const fn started_at(&self) -> Instant { self.started_at }

    /// Declared total body length, if the first frame supplied one.
    pub(super) const fn declared_total(&self) -> Option<usize> { self.series.expected_total() }

    /// Validate continuity and report whether the series is now complete.
    pub(super) fn accept_continuation(
        &mut self,
        header: &ContinuationFrameHeader,
    ) -> Result<MessageSeriesStatus, MessageSeriesError> {
        self.series.accept_continuation(header)
    }

    /// Apply size, budget, and declared-total admission checks to a
    /// continuation body before it is buffered.
    ///
    /// The per-message cap measures everything the assembly retains: the
    /// first frame's metadata plus the body accumulated so far. The declared
    /// total measures body bytes only, because that is what the protocol
    /// declares.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::MessageTooLarge`] or an aggregate
    /// budget error when the frame cannot be retained, and
    /// [`MessageAssemblyError::DeclaredTotalExceeded`] when it would push the
    /// accumulated body past the declared total. An unrepresentable charged
    /// total — reported by the caller as `None` — is refused with the
    /// aggregate overflow error, even when no budget is configured. The caller
    /// frees the assembly on any error.
    pub(super) fn admit_continuation(
        &self,
        body_len: usize,
        charged_total: Option<usize>,
        limits: ContinuationLimits,
    ) -> Result<(), MessageAssemblyError> {
        let key = self.series.message_key();
        // Size first: it is the only check that also counts retained metadata,
        // so it must win when both it and the declaration are violated.
        check_size_limit(
            limits.max_message_size,
            key,
            self.buffered_bytes(),
            body_len,
        )?;
        let Some(buffered_total) = charged_total else {
            return Err(aggregate_overflow_error(key, &limits.budgets));
        };
        check_aggregate_budgets(key, buffered_total, body_len, &limits.budgets)?;

        // Enforce the declared total before buffering so an oversized
        // continuation cannot be retained even briefly.
        if let Some(declared) = self.declared_total() {
            validation::validate_continuation(key, declared, self.body_len(), body_len)?;
        }
        Ok(())
    }

    /// Append an admitted continuation body.
    pub(super) fn prepare_body_growth(
        &mut self,
        key: MessageKey,
        continuation: &[u8],
    ) -> Result<(), MessageAssemblyError> {
        let Some(reservation) = self.layout_reservation.as_mut() else {
            self.body.extend_from_slice(continuation);
            return Ok(());
        };
        let required_len = self
            .body
            .len()
            .checked_add(continuation.len())
            .ok_or(MessageAssemblyError::BufferAllocationFailed { key })?;
        let old_capacity = self.body.capacity();
        if required_len <= old_capacity {
            self.body.extend_from_slice(continuation);
            return Ok(());
        }

        reservation
            // The old allocation remains live while the replacement is made.
            // Charge the complete new buffer before allocating it.
            .grow_bytes(required_len)
            .map_err(|_| MessageAssemblyError::SharedLayoutBudgetExceeded { key })?;
        let mut replacement = Vec::new();
        if replacement.try_reserve_exact(required_len).is_err() {
            reservation
                .shrink_bytes(required_len)
                .map_err(|_| MessageAssemblyError::SharedLayoutBudgetExceeded { key })?;
            return Err(MessageAssemblyError::BufferAllocationFailed { key });
        }
        replacement.extend_from_slice(&self.body);
        replacement.extend_from_slice(continuation);
        let old_body = std::mem::replace(&mut self.body, replacement);
        drop(old_body);
        reservation
            .shrink_bytes(old_capacity)
            .map_err(|_| MessageAssemblyError::SharedLayoutBudgetExceeded { key })?;
        Ok(())
    }

    /// Bytes retained for this assembly, including metadata.
    pub(super) const fn buffered_bytes(&self) -> usize { self.retained_len() }

    /// Body and metadata lengths added without wrapping.
    ///
    /// A sum that `usize` cannot represent is reported as [`usize::MAX`]. The
    /// ledger refuses such a reservation, so a live partial never reaches this
    /// fallback; it exists to keep the addition total.
    pub(super) const fn retained_len(&self) -> usize {
        match self.metadata.len().checked_add(self.body.len()) {
            Some(total) => total,
            None => usize::MAX,
        }
    }

    /// Backing capacity retained by the payload vectors.
    #[cfg(test)]
    pub(super) const fn backing_capacity_bytes(&self) -> Option<usize> {
        self.metadata.capacity().checked_add(self.body.capacity())
    }

    /// Shared reservation bytes retained for the payload vectors.
    #[cfg(test)]
    pub(super) fn shared_reserved_bytes(&self) -> Option<usize> {
        self.layout_reservation.as_ref().map(Reservation::bytes)
    }

    /// First-frame metadata retained by this partial.
    #[cfg(test)]
    pub(super) fn metadata(&self) -> &[u8] { &self.metadata }

    /// Body bytes accumulated so far.
    #[cfg(test)]
    pub(super) fn body(&self) -> &[u8] { &self.body }

    /// Debug rendering of the ordering state.
    #[cfg(test)]
    pub(super) fn series_debug(&self) -> String { format!("{:?}", self.series) }

    /// Consume the assembly, enforcing any declared total.
    ///
    /// The partial state is always freed. A mismatch is reported instead of
    /// dispatching a body whose length contradicts the peer's declaration.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::DeclaredTotalMismatch`] when the
    /// assembled body length differs from the declared total.
    pub(super) fn into_message(self) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
        let key: MessageKey = self.series.message_key();
        if let Some(declared) = self.series.expected_total() {
            validation::validate_completion(key, declared, self.body.len())?;
        }

        let message = match self.layout_reservation {
            Some(reservation) => AssembledMessage::with_layout_reservation(
                key,
                self.routing,
                super::types::BudgetedMessageStorage {
                    metadata: self.metadata,
                    body: self.body,
                    _reservation: reservation,
                },
            ),
            None => AssembledMessage::new(key, self.routing, self.metadata, self.body),
        };
        Ok(Some(message))
    }
}
