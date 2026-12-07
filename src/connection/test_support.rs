//! Helpers for exercising private connection actor paths in integration tests.

// These helpers compile only for crate tests or the `test-support` feature so
// integration tests can exercise private connection actor paths.

use std::{fmt::Debug, io};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    ConnectionActor,
    ConnectionChannels,
    drain::ActorStep,
    multi_packet::MultiPacketTerminationReason,
    state::ActorState,
};
use crate::{
    NoProtocolError,
    app::{Packet, PacketParts},
    correlation::CorrelatableFrame,
    hooks::ProtocolHooks,
    push::{FrameLike, PushConfigError, PushQueues},
    response::{Response, WireframeError},
};

// CorrelatableFrame for u8 and Vec<u8> is implemented in correlation.rs.

impl Packet for u8 {
    fn id(&self) -> u32 { 0 }

    fn into_parts(self) -> PacketParts { PacketParts::new(0, None, vec![self]) }

    fn from_parts(parts: PacketParts) -> Self {
        parts.into_payload().first().copied().unwrap_or_default()
    }
}

impl Packet for Vec<u8> {
    fn id(&self) -> u32 { 0 }

    fn into_parts(self) -> PacketParts { PacketParts::new(0, None, self) }

    fn from_parts(parts: PacketParts) -> Self { parts.into_payload() }
}

/// Build a connection actor configured with the supplied protocol hooks.
///
/// # Errors
///
/// Returns an error if the push queues cannot be constructed.
pub fn create_test_actor_with_hooks(
    hooks: ProtocolHooks<u8, NoProtocolError>,
) -> Result<ConnectionActor<u8>, PushConfigError> {
    let (queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(4)
        .low_capacity(4)
        .build()?;
    Ok(ConnectionActor::with_hooks(
        ConnectionChannels::new(queues, handle),
        None,
        CancellationToken::new(),
        hooks,
    ))
}

/// Drive one response through a fresh actor and return the frames it wrote.
///
/// The actor is built with its own hook owner, so a reply inherits
/// `correlation_id` exactly as it does on a directly driven connection. A
/// [`Response::WithFollowUps`] composition is split by the actor, and each
/// follow-up keeps the identifier it carries.
///
/// # Errors
///
/// Returns [`WireframeError::Io`] if the push queues cannot be built or the
/// response cannot be installed.
pub async fn install_response<F, E>(
    response: Response<F, E>,
    correlation_id: Option<u64>,
) -> Result<Vec<F>, WireframeError<E>>
where
    F: FrameLike + CorrelatableFrame + Packet + Send + 'static,
    E: Debug,
{
    let (queues, handle) = PushQueues::<F>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .map_err(|error| WireframeError::Io(io::Error::other(error)))?;
    let mut actor: ConnectionActor<F, E> =
        ConnectionActor::new(queues, handle, None, CancellationToken::new());
    let mut frames = Vec::new();
    actor
        .install_response(response, correlation_id, &mut frames)
        .await?;
    Ok(frames)
}

/// Convenience harness wrapping an actor, its state, and buffered output.
pub struct ActorHarness {
    /// Actor under test, retaining the real queue and lifecycle logic.
    actor: ConnectionActor<u8>,
    /// Mutable lifecycle state supplied to direct drain helpers.
    state: ActorState,
    /// Frames emitted by the actor during tests, preserved for assertions.
    pub out: Vec<u8>,
}

impl ActorHarness {
    /// Create a harness with custom hooks and state flags.
    ///
    /// # Errors
    ///
    /// Returns an error if the push queues cannot be constructed.
    pub fn new_with_state(
        hooks: ProtocolHooks<u8, NoProtocolError>,
        has_response: bool,
        has_multi_packet: bool,
    ) -> Result<Self, PushConfigError> {
        let actor = create_test_actor_with_hooks(hooks)?;
        Ok(Self {
            actor,
            state: ActorState::new(has_response, has_multi_packet),
            out: Vec::new(),
        })
    }

    /// Create a harness using default hooks and no active streams.
    ///
    /// # Errors
    ///
    /// Returns an error if the push queues cannot be constructed.
    pub fn new() -> Result<Self, PushConfigError> {
        Self::new_with_state(
            ProtocolHooks::<u8, NoProtocolError>::default(),
            false,
            false,
        )
    }

    /// Snapshot the internal actor state.
    #[must_use]
    pub const fn snapshot(&self) -> ActorStateSnapshot {
        ActorStateSnapshot {
            is_active: self.state.is_active(),
            is_shutting_down: self.state.is_shutting_down(),
            is_done: self.state.is_done(),
            total_sources: self.state.total_sources(),
            closed_sources: self.state.closed_sources(),
        }
    }
    /// Replace the low-priority receiver.
    pub fn set_low_queue(&mut self, queue: Option<mpsc::Receiver<u8>>) {
        self.actor.set_low_queue(queue);
    }

    /// Replace the multi-packet receiver.
    ///
    /// # Errors
    ///
    /// Returns [`crate::connection::ConnectionStateError`] if a response stream
    /// is currently active.
    pub fn set_multi_queue(
        &mut self,
        queue: Option<mpsc::Receiver<u8>>,
    ) -> Result<(), crate::connection::ConnectionStateError> {
        self.actor.set_multi_packet(queue)
    }

    /// Returns `true` when the low-priority queue is still available.
    #[must_use]
    pub const fn has_low_queue(&self) -> bool { self.actor.low_rx.is_some() }

    /// Returns `true` when the multi-packet queue is still available.
    #[must_use]
    pub const fn has_multi_queue(&self) -> bool { self.actor.active_output.is_multi_packet() }

    /// Process a multi-packet poll result.
    pub fn process_multi_packet(&mut self, res: Option<u8>) {
        // The harness has no queued pushes, so the push buffer is scratch.
        let mut pushes = Vec::new();
        let mut step = ActorStep {
            state: &mut self.state,
            out: &mut self.out,
            pushes: &mut pushes,
        };
        self.actor.process_multi_packet(res, &mut step);
        self.run_deferred_command_end();
    }

    /// Handle closure of the multi-packet receiver.
    pub fn handle_multi_packet_closed(&mut self) {
        self.actor.handle_multi_packet_closed(
            MultiPacketTerminationReason::Drained,
            &mut self.state,
            &mut self.out,
        );
        self.run_deferred_command_end();
    }

    /// Run the completion hook deferred until the buffered frames are written.
    ///
    /// Production runs this immediately after the sink accepts a batch. The
    /// harness writes into `out` synchronously, so it applies the same boundary
    /// here; hook-count assertions then match the real driver.
    fn run_deferred_command_end(&mut self) { self.actor.run_deferred_command_end(); }

    /// Trigger shutdown handling on the underlying actor.
    pub fn start_shutdown(&mut self) {
        self.actor.start_shutdown(&mut self.state);
        self.run_deferred_command_end();
    }

    /// Attempt a low-priority opportunistic drain.
    pub fn try_drain_low(&mut self) -> bool {
        let state = &mut self.state;
        let out = &mut self.out;
        let drained = self.actor.try_opportunistic_low_drain(state, out);
        self.run_deferred_command_end();
        drained
    }

    /// Attempt a multi-packet opportunistic drain.
    pub fn try_drain_multi(&mut self) -> bool {
        let state = &mut self.state;
        let out = &mut self.out;
        let drained = self.actor.try_opportunistic_multi_drain(state, out);
        self.run_deferred_command_end();
        drained
    }

    /// Access the underlying actor mutably.
    pub const fn actor_mut(&mut self) -> &mut ConnectionActor<u8> { &mut self.actor }
}

/// Snapshot of the actor lifecycle flags and counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActorStateSnapshot {
    /// `true` while the actor is still polling its sources.
    pub is_active: bool,
    /// `true` after shutdown has begun but before sources finish.
    pub is_shutting_down: bool,
    /// `true` once all sources have closed and the actor can exit.
    pub is_done: bool,
    /// Total number of sources being tracked for completion.
    pub total_sources: usize,
    /// Number of sources observed as closed so far.
    pub closed_sources: usize,
}

/// Harness around `ActorState` for integration tests.
pub struct ActorStateHarness {
    /// Lifecycle state exercised by verification helpers.
    state: ActorState,
}

impl ActorStateHarness {
    /// Construct a harness with the provided active sources.
    #[must_use]
    pub fn new(has_response: bool, has_multi_packet: bool) -> Self {
        Self {
            state: ActorState::new(has_response, has_multi_packet),
        }
    }

    /// Mark a source as closed.
    pub const fn mark_closed(&mut self) { self.state.mark_closed(); }

    /// Begin shutdown, transitioning an active state to shutting-down.
    pub const fn start_shutdown(&mut self) { self.state.start_shutdown(); }

    /// Observe the current state snapshot.
    #[must_use]
    pub const fn snapshot(&self) -> ActorStateSnapshot {
        ActorStateSnapshot {
            is_active: self.state.is_active(),
            is_shutting_down: self.state.is_shutting_down(),
            is_done: self.state.is_done(),
            total_sources: self.state.total_sources(),
            closed_sources: self.state.closed_sources(),
        }
    }
}

/// Await a frame from the provided queue, returning `None` when absent.
pub async fn poll_queue_next(rx: Option<&mut mpsc::Receiver<u8>>) -> Option<u8> {
    ConnectionActor::<u8, ()>::poll_queue(rx).await
}

#[cfg(test)]
mod tests {
    //! Unit tests for the `ActorHarness` fixture using parameterized `rstest` cases.

    use rstest::{fixture, rstest};
    use tokio::sync::mpsc;

    use super::*;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[fixture]
    fn harness() -> TestResult<ActorHarness> {
        // Provides an ActorHarness for parameterized multi-queue state tests.
        ActorHarness::new().map_err(Into::into)
    }

    #[rstest]
    #[case::default(false, false, false)]
    #[case::install(true, false, true)]
    #[case::clear(true, true, false)]
    fn has_multi_queue_states(
        #[case] install: bool,
        #[case] clear: bool,
        #[case] expected: bool,
        harness: TestResult<ActorHarness>,
    ) -> TestResult<()> {
        let mut actor_harness = harness?;
        if install {
            let (_tx, rx) = mpsc::channel(1);
            actor_harness.set_multi_queue(Some(rx))?;
        }
        if clear {
            actor_harness.set_multi_queue(None)?;
        }
        if actor_harness.has_multi_queue() != expected {
            return Err("multi-packet queue state mismatch".into());
        }
        Ok(())
    }
}
