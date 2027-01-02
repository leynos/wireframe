//! Stateful tracker for multiple concurrent message assemblies.
//!
//! `MessageAssemblyState` manages in-flight message assemblies keyed by
//! [`MessageKey`]. It routes incoming frames to the appropriate series,
//! validates continuity, and tracks completion.

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use super::{
    AssemblyBudget,
    MessageKey,
    accounting::AssemblyTracker,
    budget::AggregateBudgets,
    streaming::{StreamingAssembly, StreamingAssemblyId},
    streaming_state::PurgedAssemblies,
};

/// Stateful manager for multiple concurrent message assemblies.
///
/// Tracks in-flight assemblies keyed by [`MessageKey`], applying continuity
/// validation and enforcing size and timeout limits.
///
/// # Examples
///
/// ```
/// use std::{num::NonZeroUsize, time::Duration};
///
/// use wireframe::message_assembler::{
///     ContinuationFrameHeader,
///     EnvelopeId,
///     EnvelopeRouting,
///     FirstFrameHeader,
///     FirstFrameInput,
///     FrameSequence,
///     MessageAssemblyState,
///     MessageKey,
/// };
///
/// let mut state = MessageAssemblyState::new(
///     NonZeroUsize::new(1024).expect("non-zero message size"),
///     Duration::from_secs(30),
/// );
///
/// // Start assembly for key 1
/// let first = FirstFrameHeader {
///     message_key: MessageKey(1),
///     metadata_len: 2,
///     body_len: 5,
///     total_body_len: Some(10),
///     is_last: false,
/// };
/// let routing = EnvelopeRouting {
///     envelope_id: EnvelopeId(1),
///     correlation_id: None,
/// };
/// let input = FirstFrameInput::new(&first, routing, vec![0x01, 0x02], b"hello")
///     .expect("header lengths match");
/// let msg = state
///     .accept_first_frame(input)
///     .expect("first frame accepted");
/// assert!(msg.is_none()); // Not yet complete
///
/// // Complete with continuation
/// let cont = ContinuationFrameHeader {
///     message_key: MessageKey(1),
///     sequence: Some(FrameSequence(1)),
///     body_len: 5,
///     is_last: true,
/// };
/// let msg = state
///     .accept_continuation_frame(&cont, b"world")
///     .expect("continuation accepted")
///     .expect("message should complete");
/// assert_eq!(msg.body(), b"helloworld");
/// ```
#[derive(Debug)]
pub struct MessageAssemblyState {
    /// Maximum bytes retained for one logical message.
    ///
    /// Counts the first frame's metadata plus the body bytes, so the two
    /// cannot be traded against each other to exceed the cap.
    pub(super) max_message_size: NonZeroUsize,
    /// Age after which incomplete assemblies are removed.
    pub(super) timeout: Duration,
    /// Active buffered assemblies with their running byte total and deadline index.
    pub(super) assemblies: AssemblyTracker,
    /// Streaming assemblies. These retain ordering state only, so they are
    /// deliberately excluded from aggregate budget accounting.
    pub(super) streaming_assemblies: HashMap<MessageKey, StreamingAssembly>,
    /// Generation handed to the next streaming assembly.
    ///
    /// A key can be reused once its assembly is dropped, so every streaming
    /// partial carries a generation that lets a later notification name the
    /// instance it belongs to.
    pub(super) streaming_generation: u64,
    /// One `(started_at, id)` record per live streaming assembly, ordered by
    /// deadline so a purge visits only the expired prefix.
    pub(super) streaming_expiries: BTreeSet<(Instant, StreamingAssemblyId)>,
    /// Streaming assemblies evicted by a purge that ran during admission.
    ///
    /// Admission enforces the timeout for its own state, but only a reporting
    /// purge can hand a streaming identity to the connection loop. Evictions
    /// made on the admission path are retained here and returned by the next
    /// reporting purge, so each identity is delivered exactly once.
    pub(super) deferred_streaming_evictions: Vec<StreamingAssemblyId>,
    /// Optional cap on the number of concurrently in-flight assemblies.
    pub(super) max_concurrent_assemblies: Option<NonZeroUsize>,
    /// Aggregate limits protecting connection and in-flight memory.
    budgets: AggregateBudgets,
}
impl MessageAssemblyState {
    /// Create a new assembly state manager.
    ///
    /// # Arguments
    ///
    /// * `max_message_size` - Maximum bytes retained for one logical message, counting the first
    ///   frame's metadata plus its body. A declared `total_body_len` larger than the body is
    ///   counted in place of the body.
    /// * `timeout` - Duration after which partial assemblies are purged.
    #[must_use]
    pub fn new(max_message_size: NonZeroUsize, timeout: Duration) -> Self {
        Self::with_budgets(max_message_size, timeout, None, None)
    }
    /// Create a new assembly state manager with optional aggregate budgets.
    ///
    /// When `connection_budget` or `in_flight_budget` is `Some`, a buffered
    /// frame whose charged total would exceed the respective limit is
    /// rejected. The charge is the retained payload plus a fixed
    /// [`MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES`](crate::message_assembler::MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES)
    /// entry cost, so an assembly carrying no payload is not free. A total
    /// equal to the limit is admitted, and one byte beyond it is rejected. A
    /// total that `usize` cannot represent is rejected with
    /// `attempted: usize::MAX` even when a limit is `NonZeroUsize::MAX` or
    /// neither budget is configured; the connection budget is reported before
    /// the in-flight budget. A refused first frame retains no incoming partial
    /// and leaves the state produced by the admission call's expiry sweep
    /// unchanged.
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
    ///     MessageAssemblyState,
    ///     MessageKey,
    /// };
    ///
    /// // One entry carrying a two-byte body charges 64 + 2 bytes.
    /// let mut state = MessageAssemblyState::with_budgets(
    ///     NonZeroUsize::new(1024).expect("non-zero message size"),
    ///     Duration::from_secs(30),
    ///     NonZeroUsize::new(66),
    ///     None,
    /// );
    /// let header = FirstFrameHeader {
    ///     message_key: MessageKey(1),
    ///     metadata_len: 0,
    ///     body_len: 2,
    ///     total_body_len: None,
    ///     is_last: false,
    /// };
    /// let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"ab")
    ///     .expect("header lengths match");
    /// state
    ///     .accept_first_frame(input)
    ///     .expect("a charge equal to the limit is admitted");
    /// assert_eq!(state.total_charged_bytes(), 66);
    /// ```
    #[must_use]
    pub fn with_budgets(
        max_message_size: NonZeroUsize,
        timeout: Duration,
        connection_budget: Option<NonZeroUsize>,
        in_flight_budget: Option<NonZeroUsize>,
    ) -> Self {
        Self::with_budget_limits(
            max_message_size,
            timeout,
            AggregateBudgets {
                connection: connection_budget,
                in_flight: in_flight_budget,
            },
            None,
        )
    }

    /// Create a state manager with aggregate and shared storage budgets.
    ///
    /// When `storage_budget` is present, each retained partial holds one item
    /// and reserves its retained metadata and body bytes in that shared
    /// budget. The reservation counts the metadata and body vector capacities,
    /// including spare capacity. Continuations reserve their additional body
    /// capacity before copying bytes into the buffer. Dropping, rejecting,
    /// or expiring a partial releases the reservation through its
    /// guard. The layout budget may be shared with
    /// [`crate::layout::LayoutSession`] so both paths draw from the same
    /// hierarchical byte and item limits.
    ///
    /// Completion transfers the charge to the message. Single-frame messages
    /// use this same storage budget but skip the partial-assembly limits.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::{num::NonZeroUsize, time::Duration};
    ///
    /// use wireframe::{
    ///     layout::LayoutBudget,
    ///     message_assembler::{AggregateBudgets, MessageAssemblyState},
    /// };
    ///
    /// let shared = LayoutBudget::new(
    ///     NonZeroUsize::new(4096).expect("non-zero byte limit"),
    ///     NonZeroUsize::new(16).expect("non-zero item limit"),
    /// );
    /// let _state = MessageAssemblyState::with_budget_limits(
    ///     NonZeroUsize::new(1024).expect("non-zero message limit"),
    ///     Duration::from_secs(30),
    ///     AggregateBudgets::default(),
    ///     Some(Box::new(shared)),
    /// );
    /// ```
    #[must_use]
    pub fn with_budget_limits(
        max_message_size: NonZeroUsize,
        timeout: Duration,
        budgets: AggregateBudgets,
        storage_budget: Option<Box<dyn AssemblyBudget>>,
    ) -> Self {
        Self {
            max_message_size,
            timeout,
            assemblies: AssemblyTracker::new(storage_budget),
            streaming_assemblies: HashMap::new(),
            streaming_generation: 0,
            streaming_expiries: BTreeSet::new(),
            deferred_streaming_evictions: Vec::new(),
            max_concurrent_assemblies: None,
            budgets,
        }
    }

    /// Remove any partial assemblies that exceeded the configured timeout.
    ///
    /// Returns every eviction, buffered and streaming.
    pub fn purge_expired(&mut self) -> PurgedAssemblies { self.purge_expired_at(Instant::now()) }

    /// Remove expired assemblies using an explicit clock reading.
    ///
    /// Returns every eviction this call reports: those made by this sweep and
    /// any streaming identity deferred by a purge that ran during admission.
    ///
    /// Admission enforces the timeout for its own state but cannot hand a
    /// streaming identity to the connection loop, so it defers the identity to
    /// the next reporting purge.
    pub fn purge_expired_at(&mut self, now: Instant) -> PurgedAssemblies {
        self.purge_expired_reporting(now)
    }
}

#[path = "state_accessors.rs"]
mod accessors;

#[path = "state_flow.rs"]
mod flow;

#[cfg(test)]
#[path = "state_test_support.rs"]
mod test_support;
