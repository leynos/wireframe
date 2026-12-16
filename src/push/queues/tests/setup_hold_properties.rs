//! Property coverage for the setup hold on the push lanes.
//!
//! One generated sequence interleaves pushes, drains, holding, and releasing.
//! The model it checks is the hold's contract: a lane with room accepts at
//! once whether or not setup is running; a full held lane refuses at once and
//! queues nothing; a full released lane waits; and neither lane's behaviour
//! changes the other's. Accepted frames are delivered per lane in push order.
//!
//! The fixed cases in `setup_hold` remain the documented examples. These cases
//! exist because the invariant covers every ordering of the same operations,
//! and one fill-then-push order cannot demonstrate that.

use futures::FutureExt;
use proptest::{prelude::*, test_runner::TestCaseError};

use super::super::{PushHandle, PushQueues};
use crate::push::{PushError, PushPriority};

/// One generated step against a queue pair.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Attempt an awaited push on the selected lane.
    Push {
        /// Whether the push targets the high-priority lane.
        high: bool,
    },
    /// Drain one frame, taking the lane the queue itself would take.
    Recv,
    /// Record that nothing drains the queues until setup finishes.
    Hold,
    /// Record that the connection is about to drain the queues.
    Release,
}

/// Generate one step for a sequence.
fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        any::<bool>().prop_map(|high| Step::Push { high }),
        Just(Step::Recv),
        Just(Step::Hold),
        Just(Step::Release),
    ]
}

/// Require a push with room to queue its frame.
fn accept(
    frame: u8,
    outcome: Option<Result<(), PushError>>,
    lane: &mut Vec<u8>,
) -> Result<(), TestCaseError> {
    if outcome != Some(Ok(())) {
        return Err(TestCaseError::fail(format!(
            "a lane with room must accept at once, got {outcome:?}"
        )));
    }
    lane.push(frame);
    Ok(())
}

/// Require a full held lane to refuse at once.
fn expect_refusal(outcome: Option<Result<(), PushError>>) -> Result<(), TestCaseError> {
    if outcome != Some(Err(PushError::QueueFull)) {
        return Err(TestCaseError::fail(format!(
            "a full held lane must refuse at once, got {outcome:?}"
        )));
    }
    Ok(())
}

/// Require a full released lane to wait for capacity.
fn expect_wait(outcome: Option<Result<(), PushError>>) -> Result<(), TestCaseError> {
    if outcome.is_some() {
        return Err(TestCaseError::fail(format!(
            "a full released lane must wait for capacity, got {outcome:?}"
        )));
    }
    Ok(())
}

/// Expected queue contents and hold state after each applied step.
struct Model {
    /// Frames the high-priority lane should hold, in push order.
    high: Vec<u8>,
    /// Frames the low-priority lane should hold, in push order.
    low: Vec<u8>,
    /// Capacity of the high-priority lane.
    high_capacity: usize,
    /// Capacity of the low-priority lane.
    low_capacity: usize,
    /// Whether setup is still holding the queues.
    held: bool,
    /// Next frame value, so a delivered frame's order is observable.
    next_frame: u8,
}

impl Model {
    /// Start with empty lanes and no hold.
    const fn new(high_capacity: usize, low_capacity: usize) -> Self {
        Self {
            high: Vec::new(),
            low: Vec::new(),
            high_capacity,
            low_capacity,
            held: false,
            next_frame: 0,
        }
    }

    /// Apply one awaited push and require the outcome the model predicts.
    fn push(&mut self, handle: &PushHandle<u8>, high: bool) -> Result<(), TestCaseError> {
        let frame = self.next_frame;
        self.next_frame = self.next_frame.wrapping_add(1);
        let outcome = if high {
            handle.push_high_priority(frame).now_or_never()
        } else {
            handle.push_low_priority(frame).now_or_never()
        };
        let held = self.held;
        let (lane, capacity) = self.lane_and_capacity(high);
        match (lane.len() < capacity, held) {
            (true, _) => accept(frame, outcome, lane),
            (false, true) => expect_refusal(outcome),
            (false, false) => expect_wait(outcome),
        }
    }

    /// Return the selected lane and its capacity.
    fn lane_and_capacity(&mut self, high: bool) -> (&mut Vec<u8>, usize) {
        if high {
            (&mut self.high, self.high_capacity)
        } else {
            (&mut self.low, self.low_capacity)
        }
    }

    /// Apply one drain and require the frame and lane the model predicts.
    fn recv(&mut self, queues: &mut PushQueues<u8>) -> Result<(), TestCaseError> {
        let model_frame = match (self.high.first(), self.low.first()) {
            (Some(&frame), _) => Some((PushPriority::High, frame)),
            (None, Some(&frame)) => Some((PushPriority::Low, frame)),
            (None, None) => None,
        };
        let drained = queues.recv().now_or_never();
        match (model_frame, drained) {
            (Some(expected_frame), Some(actual)) if Some(expected_frame) == actual => {
                if expected_frame.0 == PushPriority::High {
                    self.high.remove(0);
                } else {
                    self.low.remove(0);
                }
                Ok(())
            }
            (None, None) => Ok(()),
            (expected_frame, actual) => Err(TestCaseError::fail(format!(
                "a drain must take the queue's own next frame: expected {expected_frame:?}, got \
                 {actual:?}"
            ))),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn the_setup_hold_obeys_its_queue_model(
        high_capacity in 1usize..=3,
        low_capacity in 1usize..=3,
        plan in proptest::collection::vec(step_strategy(), 1..=24),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|error| TestCaseError::fail(format!("the runtime must build: {error}")))?;
        runtime.block_on(async move {
            let (mut queues, handle) = PushQueues::<u8>::builder()
                .high_capacity(high_capacity)
                .low_capacity(low_capacity)
                .unlimited()
                .build()
                .map_err(|error| TestCaseError::fail(format!("the queues must build: {error}")))?;
            let mut model = Model::new(high_capacity, low_capacity);
            for step in plan {
                match step {
                    Step::Push { high } => model.push(&handle, high)?,
                    Step::Recv => model.recv(&mut queues)?,
                    Step::Hold => {
                        handle.hold_for_setup();
                        model.held = true;
                    }
                    Step::Release => {
                        handle.release_after_setup();
                        model.held = false;
                    }
                }
            }
            // Drain what the model accepted, then require the queue to be
            // empty: a frame the hold refused must never surface later.
            while !model.high.is_empty() || !model.low.is_empty() {
                model.recv(&mut queues)?;
            }
            model.recv(&mut queues)?;
            Ok::<(), TestCaseError>(())
        })?;
    }
}
