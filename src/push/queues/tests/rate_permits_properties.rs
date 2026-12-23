//! Property coverage for the shared push rate budget.
//!
//! One limiter serves both push styles and both priorities. These cases check
//! that a window admits exactly its budget however the attempts are split
//! across lanes and handles, and that a closed connection outranks an
//! exhausted window.

use proptest::{prelude::*, test_runner::TestCaseError};
use tokio::runtime::{Builder, Runtime};

use super::super::PushQueues;
use crate::push::{PushError, PushHandle, PushPolicy, PushPriority};

/// Build a current-thread runtime whose clock only moves when asked.
///
/// The limiter refills once a second, so a runtime that advanced time on its
/// own could admit a push from the next window and hide an overdraw.
fn paused_runtime() -> Result<Runtime, TestCaseError> {
    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .map_err(|error| TestCaseError::fail(format!("a paused runtime must build: {error}")))
}

/// Build queues that admit `budget` pushes per window with room for every
/// generated attempt in either lane.
fn ticketed_queues(budget: u8) -> Result<(PushQueues<u8>, PushHandle<u8>), TestCaseError> {
    PushQueues::<u8>::builder()
        .high_capacity(64)
        .low_capacity(64)
        .rate(Some(usize::from(budget)))
        .build()
        .map_err(|error| TestCaseError::fail(format!("the queues must build: {error}")))
}

// However the attempts are split across lanes and cloned handles, one window
// admits exactly its budget and never more.
proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn a_window_never_admits_more_pushes_than_its_budget(
        budget in 1u8..=8,
        plan in proptest::collection::vec((any::<bool>(), any::<bool>()), 1..=32),
    ) {
        let runtime = paused_runtime()?;
        let (count, admitted) = runtime.block_on(async move {
            let (_queues, handle) = ticketed_queues(budget)?;
            let clone = handle.clone();
            let count = plan.len();
            let mut admitted = 0usize;
            for (is_high, use_clone) in plan {
                let priority = if is_high {
                    PushPriority::High
                } else {
                    PushPriority::Low
                };
                let sender = if use_clone { &clone } else { &handle };
                if sender
                    .try_push(1, priority, PushPolicy::ReturnErrorIfFull)
                    .is_ok()
                {
                    admitted += 1;
                }
            }
            Ok::<_, TestCaseError>((count, admitted))
        })?;

        let allowance = usize::from(budget);
        prop_assert!(
            admitted <= allowance,
            "{admitted} pushes were admitted in one window with a budget of {allowance}"
        );
        prop_assert_eq!(
            admitted,
            count.min(allowance),
            "every attempt a fresh window can admit must be admitted"
        );
    }
}

/// Two handles share one window, so a budget of one admits only one frame.
///
/// The generated property above samples both handles; this case pins the
/// boundary deterministically.
#[test]
fn handles_share_one_window() {
    let runtime = paused_runtime().expect("a paused runtime must build");
    let (first, second) = runtime.block_on(async {
        let (_queues, handle) = ticketed_queues(1).expect("the queues must build");
        let clone = handle.clone();
        let first = handle
            .try_push(1, PushPriority::High, PushPolicy::ReturnErrorIfFull)
            .is_ok();
        let second = clone
            .try_push(2, PushPriority::Low, PushPolicy::ReturnErrorIfFull)
            .is_ok();
        (first, second)
    });

    assert_eq!(
        (first, second),
        (true, false),
        "the second handle must see the permit the first spent"
    );
}

// A closed connection is reported before an exhausted window, for either lane
// and any budget: `RateLimited` invites a retry that can never succeed once the
// receiver is gone.
proptest! {
    #[test]
    fn a_closed_connection_outranks_an_exhausted_window(
        budget in 1u8..=8,
        is_high in any::<bool>(),
    ) {
        let runtime = paused_runtime()?;
        let error = runtime.block_on(async move {
            let (queues, handle) = ticketed_queues(budget)?;
            for _ in 0..budget {
                handle
                    .try_push(1, PushPriority::High, PushPolicy::ReturnErrorIfFull)
                    .map_err(|error| TestCaseError::fail(format!("the budget must admit the frame: {error}")))?;
            }
            drop(queues);
            let priority = if is_high {
                PushPriority::High
            } else {
                PushPriority::Low
            };
            Ok::<_, TestCaseError>(handle.try_push(2, priority, PushPolicy::ReturnErrorIfFull))
        })?;

        prop_assert_eq!(error, Err(PushError::Closed));
    }
}
