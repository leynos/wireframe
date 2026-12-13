//! Configuration and accounting accessors for [`MessageAssemblyState`].
//!
//! These live in a child module so configuration and accounting reads are
//! defined beside the state they describe, apart from the admission decisions
//! that mutate it. They read the buffered assembly tracker and the streaming
//! map directly, keeping the two totals and the concurrent cap consistent with
//! the state.

use std::num::NonZeroUsize;

use super::MessageAssemblyState;
use crate::message_assembler::{MessageAssemblyError, MessageKey};

impl MessageAssemblyState {
    /// Cap the number of assemblies that may be in flight at once.
    ///
    /// The cap counts buffered and streaming assemblies together and is
    /// checked only when a first frame would start a new one. `None` leaves the
    /// count uncapped, the default for [`Self::new`] and [`Self::with_budgets`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::{num::NonZeroUsize, time::Duration};
    ///
    /// use wireframe::message_assembler::{
    ///     EnvelopeRouting,
    ///     FirstFrameHeader,
    ///     FirstFrameInput,
    ///     MessageAssemblyError,
    ///     MessageAssemblyState,
    ///     MessageKey,
    /// };
    ///
    /// let cap = NonZeroUsize::new(1).expect("non-zero cap");
    /// let mut state = MessageAssemblyState::new(
    ///     NonZeroUsize::new(1024).expect("non-zero size"),
    ///     Duration::from_secs(30),
    /// )
    /// .with_max_concurrent_assemblies(Some(cap));
    ///
    /// let header = FirstFrameHeader {
    ///     message_key: MessageKey(1),
    ///     metadata_len: 0,
    ///     body_len: 0,
    ///     total_body_len: None,
    ///     is_last: false,
    /// };
    /// let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
    ///     .expect("header lengths match");
    /// state
    ///     .accept_first_frame(input)
    ///     .expect("first assembly fits");
    ///
    /// let second = FirstFrameHeader {
    ///     message_key: MessageKey(2),
    ///     ..header
    /// };
    /// let input = FirstFrameInput::new(&second, EnvelopeRouting::default(), vec![], b"")
    ///     .expect("header lengths match");
    /// let error = state
    ///     .accept_first_frame(input)
    ///     .expect_err("the cap rejects a second assembly");
    /// assert!(matches!(
    ///     error,
    ///     MessageAssemblyError::TooManyConcurrentAssemblies { .. }
    /// ));
    /// ```
    #[must_use]
    pub const fn with_max_concurrent_assemblies(mut self, limit: Option<NonZeroUsize>) -> Self {
        self.max_concurrent_assemblies = limit;
        self
    }

    /// Reject a first frame that would exceed the concurrent-assembly cap.
    ///
    /// Single-frame messages never reach this check because they retain no
    /// partial state; a duplicate key has already been rejected by its caller.
    pub(in crate::message_assembler) fn assert_within_concurrent_limit(
        &self,
        key: MessageKey,
    ) -> Result<(), MessageAssemblyError> {
        if let Some(limit) = self.max_concurrent_assemblies {
            let attempted = self
                .assemblies
                .len()
                .saturating_add(self.streaming_assemblies.len())
                .saturating_add(1);
            if attempted > limit.get() {
                return Err(MessageAssemblyError::TooManyConcurrentAssemblies {
                    key,
                    attempted,
                    limit,
                });
            }
        }
        Ok(())
    }

    /// Total payload and metadata bytes retained across all buffered assemblies.
    ///
    /// Read from the running ledger, never recomputed by scanning. The figure
    /// counts logical payload lengths, not the capacity of the backing `Vec`s,
    /// allocator overhead, or any shared-buffer lifetime. Streaming assemblies
    /// retain no payload and are excluded.
    #[must_use]
    pub const fn total_buffered_bytes(&self) -> usize { self.assemblies.total_buffered_bytes() }

    /// Bytes charged against the aggregate budgets.
    ///
    /// [`Self::total_buffered_bytes`] plus a fixed per-entry charge, so a
    /// buffered assembly carrying no payload is not free. Admission refuses a
    /// charged total that `usize` cannot represent, so any state produced by
    /// admission reports a representable value here. A directly seeded ledger
    /// falls back to `usize::MAX`; debug builds assert the invariant first.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::{num::NonZeroUsize, time::Duration};
    ///
    /// use wireframe::message_assembler::{
    ///     EnvelopeRouting,
    ///     FirstFrameHeader,
    ///     FirstFrameInput,
    ///     MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    ///     MessageAssemblyState,
    ///     MessageKey,
    /// };
    ///
    /// let mut state = MessageAssemblyState::new(
    ///     NonZeroUsize::new(1024).expect("non-zero size"),
    ///     Duration::from_secs(30),
    /// );
    /// let header = FirstFrameHeader {
    ///     message_key: MessageKey(1),
    ///     metadata_len: 0,
    ///     body_len: 0,
    ///     total_body_len: None,
    ///     is_last: false,
    /// };
    /// let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
    ///     .expect("header lengths match");
    /// state
    ///     .accept_first_frame(input)
    ///     .expect("empty assembly is admitted");
    ///
    /// assert_eq!(state.total_buffered_bytes(), 0);
    /// assert_eq!(
    ///     state.total_charged_bytes(),
    ///     MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES
    /// );
    /// ```
    #[must_use]
    pub fn total_charged_bytes(&self) -> usize { self.assemblies.total_charged_bytes() }

    /// Number of buffered partial assemblies currently retained.
    #[must_use]
    pub fn buffered_count(&self) -> usize { self.assemblies.len() }

    /// Start time of the oldest buffered assembly, if any.
    ///
    /// The buffered expiry index is ordered by start time, so its first record
    /// names the assembly that reaches its deadline first.
    #[must_use]
    pub fn first_partial_start(&self) -> Option<std::time::Instant> {
        self.assemblies.first_partial_start()
    }
}
