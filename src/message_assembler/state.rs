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
    MessageKey,
    accounting::AssemblyTracker,
    budget::AggregateBudgets,
    streaming::{StreamingAssembly, StreamingAssemblyId},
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
    /// Admission purges expired state for self-maintenance, but the caller that
    /// can act on an eviction — the connection loop — only observes
    /// [`Self::purge_expired_detailed`]. Evictions made on the admission path
    /// are therefore retained here until that call reports them.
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
    /// When `connection_budget` or `in_flight_budget` is `Some`, frames that
    /// would cause the total buffered bytes across all in-flight assemblies
    /// to exceed the respective limit are rejected.
    #[must_use]
    pub fn with_budgets(
        max_message_size: NonZeroUsize,
        timeout: Duration,
        connection_budget: Option<NonZeroUsize>,
        in_flight_budget: Option<NonZeroUsize>,
    ) -> Self {
        Self {
            max_message_size,
            timeout,
            assemblies: AssemblyTracker::new(),
            streaming_assemblies: HashMap::new(),
            streaming_generation: 0,
            streaming_expiries: BTreeSet::new(),
            deferred_streaming_evictions: Vec::new(),
            max_concurrent_assemblies: None,
            budgets: AggregateBudgets {
                connection: connection_budget,
                in_flight: in_flight_budget,
            },
        }
    }

    /// Remove any partial assemblies that exceeded the configured timeout.
    ///
    /// Returns the keys of evicted assemblies.
    pub fn purge_expired(&mut self) -> Vec<MessageKey> { self.purge_expired_at(Instant::now()) }

    /// Remove expired assemblies using an explicit clock reading.
    ///
    /// Returns the keys of evicted buffered assemblies. A streaming eviction
    /// cannot be reported through this signature, but its consumer is waiting
    /// on a body that will never complete, so the identity stays deferred and
    /// the next [`Self::purge_expired_detailed_at`] still reports it. Callers
    /// that mix the two APIs therefore do not lose the notification.
    pub fn purge_expired_at(&mut self, now: Instant) -> Vec<MessageKey> {
        // Re-defer only the streaming evictions this sweep produced. Going
        // through the detailed purge would drain and copy the whole deferred
        // backlog on every call, which a direct caller could turn into
        // quadratic work.
        let (buffered, streaming) = self.purge_expired_internal(now);
        self.deferred_streaming_evictions.extend(streaming);
        buffered
    }
}

#[path = "state_accessors.rs"]
mod accessors;

#[path = "state_flow.rs"]
mod flow;

#[cfg(test)]
#[path = "state_test_support.rs"]
mod test_support;
