//! Frame admission for [`MessageAssemblyState`].
//!
//! The first-frame and continuation entry points live here, apart from the
//! state's storage, constructors, and purge path. Admission order — duplicate,
//! declaration, size, cap, then budget — is therefore decided in one place,
//! and both entry points mutate the buffered tracker and the streaming map
//! through the state's own helpers.

use std::time::Instant;

use super::{
    super::{
        budget::{
            ContinuationLimits,
            aggregate_overflow_error,
            check_aggregate_budgets,
            check_size_limit,
            checked_first_frame_charge,
        },
        error::{MessageAssemblyError, MessageSeriesError, MessageSeriesStatus},
        partial::PartialAssembly,
        types::{AssembledMessage, FirstFrameInput},
        validation,
    },
    MessageAssemblyState,
};
use crate::message_assembler::ContinuationFrameHeader;

impl MessageAssemblyState {
    /// Process a first frame, starting a new assembly.
    ///
    /// Returns `Ok(Some(msg))` if the first frame is also the last (single-
    /// frame message), `Ok(None)` if assembly is in progress, or an error if
    /// the key already has an active assembly or the frame exceeds the size
    /// limit.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::DuplicateFirstFrame`] if an assembly
    /// for this key is already in progress,
    /// [`MessageAssemblyError::MessageTooLarge`] if the retained metadata plus
    /// the larger of the frame's body and its declared total exceeds the
    /// configured limit, a declared-total error when the declaration is
    /// unsatisfiable or not honoured,
    /// [`MessageAssemblyError::TooManyConcurrentAssemblies`] when a valid
    /// partial would exceed the concurrent-assembly cap, or
    /// [`MessageAssemblyError::ConnectionBudgetExceeded`] or
    /// [`MessageAssemblyError::InFlightBudgetExceeded`] when a buffered partial
    /// would exceed the applicable byte budget, or
    /// [`MessageAssemblyError::SharedMemoryBudgetExceeded`] when the shared
    /// storage budget cannot admit retained message storage. A single-frame
    /// message never consumes an assembly cap slot, but its storage uses the
    /// shared storage budget when one is configured.
    pub fn accept_first_frame(
        &mut self,
        input: FirstFrameInput<'_>,
    ) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
        self.accept_first_frame_at(input, Instant::now())
    }
    /// Process a first frame with an explicit timestamp.
    ///
    /// See [`accept_first_frame`](Self::accept_first_frame) for details.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::DuplicateFirstFrame`] if an assembly
    /// for this key is already in progress,
    /// [`MessageAssemblyError::MessageTooLarge`] if the retained metadata plus
    /// the larger of the frame's body and its declared total exceeds the
    /// configured limit, a declared-total error when the declaration is
    /// unsatisfiable or not honoured,
    /// [`MessageAssemblyError::TooManyConcurrentAssemblies`] when a valid
    /// partial would exceed the concurrent-assembly cap, or
    /// [`MessageAssemblyError::ConnectionBudgetExceeded`] or
    /// [`MessageAssemblyError::InFlightBudgetExceeded`] when a buffered partial
    /// would exceed the applicable byte budget. A single-frame message never
    /// consumes an assembly cap slot, but its storage participates in the
    /// shared storage budget when one is configured. A shared-budget refusal or
    /// payload allocation failure is reported by the corresponding error
    /// variant.
    pub fn accept_first_frame_at(
        &mut self,
        input: FirstFrameInput<'_>,
        now: Instant,
    ) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
        self.purge_deferring_streaming(now);
        let key = input.header.message_key;

        // Check for a duplicate first frame across both buffered and
        // streaming assemblies: a key belongs to exactly one message.
        if self.assemblies.contains_key(key) || self.streaming_assemblies.contains_key(&key) {
            return Err(MessageAssemblyError::DuplicateFirstFrame { key });
        }

        // A declared total is a protocol commitment: reject declarations that
        // the first frame already contradicts before consulting size limits.
        validation::validate_first_frame(input.header, input.body.len())?;

        // Validate message size. The cap counts what the assembly retains —
        // metadata plus body — and a declared total may only tighten it: a
        // larger declaration is counted in place of the actual body so that
        // an undersized first frame cannot understate the message.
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

        // A single-frame message bypasses the in-flight cap, but its returned
        // storage remains charged to the shared storage budget.
        if input.header.is_last {
            let reservation = self.assemblies.reserve_single_frame_storage(
                key,
                input.metadata.capacity(),
                input.body.len(),
            )?;
            let message = if let Some(charge) = reservation {
                AssembledMessage::try_copy_with_charge(input, charge)?
            } else {
                AssembledMessage::new(key, input.routing, input.metadata, input.body.to_vec())
            };
            return Ok(Some(message));
        }

        // Enforce the concurrent-assembly cap before charging or retaining
        // anything. Single-frame messages returned above never enter the map
        // and bypass the cap; a duplicate key was rejected earlier.
        self.assert_within_concurrent_limit(key)?;

        // Check aggregate budgets before buffering. Single-frame messages are
        // returned above and never counted. The running total makes this O(1),
        // and the checked arithmetic refuses an unrepresentable total even
        // when no aggregate budget is configured.
        let Some(current_total) = self.assemblies.checked_total_charged_bytes() else {
            return Err(aggregate_overflow_error(key, &self.budgets));
        };
        let Some(incoming_bytes) =
            checked_first_frame_charge(input.metadata.len(), input.body.len())
        else {
            return Err(aggregate_overflow_error(key, &self.budgets));
        };
        check_aggregate_budgets(key, current_total, incoming_bytes, &self.budgets)?;

        self.assemblies.start_partial(input, now)?;
        debug_assert_eq!(
            self.assemblies.checked_total_charged_bytes(),
            current_total.checked_add(incoming_bytes),
            "admitted first frame must be reflected in the charged total"
        );

        Ok(None)
    }
    /// Process a continuation frame.
    ///
    /// Returns `Ok(Some(msg))` if the message is now complete, `Ok(None)` if
    /// more frames are expected, or an error if validation fails.
    ///
    /// # Errors
    ///
    /// Returns an error if no assembly exists for this key, if continuity
    /// validation fails, or if the size limit would be exceeded. The limit
    /// counts the retained first-frame metadata plus the body, so
    /// [`MessageAssemblyError::MessageTooLarge`] takes precedence over the
    /// declared-total checks when both would fire. Returns
    /// [`MessageAssemblyError::DeclaredTotalExceeded`] when the frame would
    /// carry the body past its declared total, or
    /// [`MessageAssemblyError::DeclaredTotalMismatch`] when the completing
    /// frame leaves the body short of the declaration. Returns
    /// [`MessageAssemblyError::SharedMemoryBudgetExceeded`] if the shared
    /// storage budget cannot admit the body capacity, or
    /// [`MessageAssemblyError::BufferAllocationFailed`] if the body buffer
    /// cannot grow. Either storage failure removes the partial and releases
    /// its existing reservation.
    pub fn accept_continuation_frame(
        &mut self,
        header: &ContinuationFrameHeader,
        body: &[u8],
    ) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
        self.accept_continuation_frame_at(header, body, Instant::now())
    }
    /// Whether a continuity error is unrecoverable and requires assembly removal.
    ///
    /// Unrecoverable errors (`KeyMismatch`, `SequenceOverflow`, etc.) indicate the
    /// assembly is corrupted. Recoverable errors (`DuplicateFrame`, `SequenceMismatch`,
    /// `SeriesComplete`) may be transient and the assembly is retained for recovery
    /// or timeout-based cleanup.
    const fn is_unrecoverable_continuity_error(error: &MessageSeriesError) -> bool {
        matches!(
            error,
            MessageSeriesError::KeyMismatch { .. }
                | MessageSeriesError::SequenceOverflow { .. }
                | MessageSeriesError::MissingFirstFrame { .. }
                | MessageSeriesError::MissingSequence { .. }
                | MessageSeriesError::ContinuationBodyLengthMismatch { .. }
        )
    }

    /// Process a continuation frame with an explicit timestamp.
    ///
    /// See [`accept_continuation_frame`](Self::accept_continuation_frame) for
    /// details.
    ///
    /// # Errors
    ///
    /// Returns an error if no assembly exists for this key, if continuity
    /// validation fails, or if the size limit would be exceeded. The limit
    /// counts the retained first-frame metadata plus the body, so
    /// [`MessageAssemblyError::MessageTooLarge`] takes precedence over the
    /// declared-total checks when both would fire. Returns
    /// [`MessageAssemblyError::DeclaredTotalExceeded`] when the frame would
    /// carry the body past its declared total, or
    /// [`MessageAssemblyError::DeclaredTotalMismatch`] when the completing
    /// frame leaves the body short of the declaration. Returns
    /// [`MessageAssemblyError::SharedMemoryBudgetExceeded`] if the shared
    /// storage budget cannot admit the body capacity, or
    /// [`MessageAssemblyError::BufferAllocationFailed`] if the body buffer
    /// cannot grow. Either storage failure removes the partial and releases
    /// its existing reservation.
    pub fn accept_continuation_frame_at(
        &mut self,
        header: &ContinuationFrameHeader,
        body: &[u8],
        now: Instant,
    ) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
        self.purge_deferring_streaming(now);

        let key = header.message_key;

        // Validate header body_len matches actual payload. The assembly is
        // deliberately retained: that is the pre-cap behaviour, and a direct
        // caller may retry with a valid continuation. A peer can already hold
        // a cap slot by not sending a continuation, so retention adds no new
        // flood vector.
        if header.body_len != body.len() {
            return Err(MessageAssemblyError::Series(
                MessageSeriesError::ContinuationBodyLengthMismatch {
                    key,
                    header_len: header.body_len,
                    actual_len: body.len(),
                },
            ));
        }

        // Snapshot budget state before the mutable borrow. The running total
        // makes this O(1), and the checked read carries an unrepresentable
        // total to the aggregate step instead of saturating it.
        let limits = ContinuationLimits {
            max_message_size: self.max_message_size,
            budgets: self.budgets,
        };
        let buffered_total = self.assemblies.checked_total_charged_bytes();

        let Some(partial) = self.assemblies.get_mut(key) else {
            return Err(MessageAssemblyError::Series(
                MessageSeriesError::MissingFirstFrame { key },
            ));
        };

        // Validate continuity
        let status = match partial.accept_continuation(header) {
            Ok(s) => s,
            Err(e) => {
                if Self::is_unrecoverable_continuity_error(&e) {
                    self.assemblies.take(key);
                }
                return Err(MessageAssemblyError::Series(e));
            }
        };

        if let Err(e) = partial.admit_continuation(body.len(), buffered_total, limits) {
            self.assemblies.take(key);
            return Err(e);
        }
        let capacity_limit = partial.body_capacity_limit(limits.max_message_size.get());
        if let Err(e) = self.assemblies.append_body(key, body, capacity_limit) {
            // The partial could not be charged. Free it through the same path
            // as an admission rejection so its previous charge is released.
            self.assemblies.take(key);
            return Err(e);
        }
        debug_assert_eq!(
            self.assemblies.checked_total_charged_bytes(),
            buffered_total.and_then(|total| total.checked_add(body.len())),
            "admitted continuation must be reflected in the charged total"
        );

        let MessageSeriesStatus::Complete = status else {
            return Ok(None);
        };
        self.assemblies
            .take(key)
            .map_or(Ok(None), PartialAssembly::into_message)
    }
}
