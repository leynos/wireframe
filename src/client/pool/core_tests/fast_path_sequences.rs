//! Generated sequences for the caller-side immediate grant.
//!
//! A unit example can describe one interleaving; this property covers many.
//! Each operation runs against the real `PoolCore` permits and the real pending
//! counter, so the invariants are checked on the same state the production path
//! uses rather than on a separate model:
//!
//! - no grant is made while an actor-routed acquisition is pending;
//! - an in-flight probe is rejected by its post-probe re-check;
//! - a close or failure refuses the fast path;
//! - every permit held by a dropped or rejected acquisition returns to the pool.

use std::sync::Arc;

use proptest::{
    prelude::*,
    test_runner::{Config as ProptestConfig, TestCaseResult, TestRunner},
};

use super::support::test_core;
use crate::{
    client::pool::{
        churn::PoolTaskChurnCounts,
        core::PoolCore,
        handle::PoolHandle,
        lease::PooledClientLease,
        scheduler::{PendingAcquisition, SchedulerHandle, SchedulerStatus},
    },
    serializer::BincodeSerializer,
};

/// Slots in the generated core; each slot issues exactly one permit.
const SLOTS: usize = 4;

/// Run a synchronous body with a current-thread reactor installed.
///
/// The test slots create a `bb8` reaper interval eagerly, which needs a time
/// driver even though the model never awaits and spawns no task.
fn with_reactor<T>(body: impl FnOnce() -> T) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the model's reactor runtime should build");
    runtime.block_on(async { body() })
}

/// A handle whose actor is represented only by an unread mailbox.
///
/// The model calls only the fast-path and pending-gate helpers, none of which
/// sends a command, so it needs no runtime and no scheduler task. Dropping the
/// receiver is harmless: a send would fail, but no send happens.
fn model_handle(
    core: &Arc<PoolCore<BincodeSerializer, (), ()>>,
) -> PoolHandle<BincodeSerializer, (), ()> {
    let churn = Arc::new(PoolTaskChurnCounts::default());
    let status = Arc::new(SchedulerStatus::new(churn));
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    drop(receiver);
    let scheduler = SchedulerHandle::new(sender, status);
    PoolHandle::new(scheduler, Arc::clone(core), 1)
}

/// One modelled operation and the index it applies to.
type Operation = (u8, usize);

/// Mutable state the generated operations act on.
struct Model<'a> {
    /// Handle whose fast path and pending gate are exercised.
    handle: &'a PoolHandle<BincodeSerializer, (), ()>,
    /// Core holding the permits and the shutdown flag.
    core: &'a Arc<PoolCore<BincodeSerializer, (), ()>>,
    /// Leases currently held by the model.
    held: Vec<PooledClientLease<BincodeSerializer, (), ()>>,
    /// Actor-routed acquisitions the model has begun.
    pending: Vec<PendingAcquisition>,
    /// Whether shutdown or failure has refused the fast path.
    is_refused: bool,
}

/// Apply one generated operation to the model.
fn apply_operation(operation: Operation, model: &mut Model<'_>) -> TestCaseResult {
    let (kind, index) = operation;
    // `wrapping_rem` is the lint-permitted spelling of an integer remainder;
    // both divisors are non-zero constants or guarded lengths.
    match kind.wrapping_rem(7) {
        0 => immediate_attempt(model)?,
        1 => begin_slow_acquisition(model),
        2 => release_slow_acquisition(model, index),
        3 => release_held_lease(model, index),
        4 => interleaved_attempt(model)?,
        5 => {
            model.core.shutdown();
            model.is_refused = true;
        }
        _ => {
            model.handle.mark_failed_for_test();
            model.is_refused = true;
        }
    }
    Ok(())
}

/// Exercise one isolated caller-side immediate attempt.
fn immediate_attempt(model: &mut Model<'_>) -> TestCaseResult {
    let attempted = model.handle.try_immediate_grant_now();
    if model.is_refused {
        prop_assert!(
            attempted.is_none(),
            "a refused pool must not grant from the caller"
        );
    }
    if let Some(lease) = attempted {
        prop_assert!(
            model.pending.is_empty(),
            "a fast grant must not be made while an acquisition is pending"
        );
        model.held.push(lease);
    }
    Ok(())
}

/// Begin one actor-routed acquisition without sending a command.
fn begin_slow_acquisition(model: &mut Model<'_>) {
    let pending = model.handle.begin_pending_acquisition();
    model.pending.push(pending);
}

/// Drop one modelled pending acquisition.
fn release_slow_acquisition(model: &mut Model<'_>, index: usize) {
    if !model.pending.is_empty() {
        let drop_index = index.wrapping_rem(model.pending.len());
        drop(model.pending.swap_remove(drop_index));
    }
}

/// Drop one modelled held lease.
fn release_held_lease(model: &mut Model<'_>, index: usize) {
    if !model.held.is_empty() {
        let drop_index = index.wrapping_rem(model.held.len());
        drop(model.held.swap_remove(drop_index));
    }
}

/// Report whether the gate allows an interleaved probe.
fn can_interleave(model: &Model<'_>) -> bool { !model.is_refused && model.pending.is_empty() }

/// Take a permit, let another acquisition enter the gate, then re-check.
fn interleaved_attempt(model: &mut Model<'_>) -> TestCaseResult {
    if !can_interleave(model) {
        return Ok(());
    }
    let Some(probe) = model.handle.begin_immediate_grant() else {
        return Ok(());
    };
    let pending = model.handle.begin_pending_acquisition();
    model.pending.push(pending);
    let grant = model.handle.finish_immediate_grant(probe);
    prop_assert!(
        grant.is_none(),
        "the post-probe re-check must reject a grant once an acquisition is pending"
    );
    drop(model.pending.pop());
    Ok(())
}

/// Run one generated sequence and check its invariants after every step.
fn run_model(operations: Vec<Operation>) -> TestCaseResult {
    let core = test_core(SLOTS);
    let handle = model_handle(&core);
    let mut model = Model {
        handle: &handle,
        core: &core,
        held: Vec::new(),
        pending: Vec::new(),
        is_refused: false,
    };

    for operation in operations {
        apply_operation(operation, &mut model)?;

        prop_assert_eq!(
            handle.pending_acquisitions(),
            model.pending.len(),
            "the pending counter must match the acquisitions the model holds"
        );
        prop_assert!(
            model.held.len() <= SLOTS,
            "a {}-slot core must never issue more than {SLOTS} permits",
            SLOTS
        );
        if model.is_refused {
            prop_assert!(
                handle.try_immediate_grant_now().is_none(),
                "a refused pool must not grant from the caller"
            );
        }
    }

    // Return every modelled acquisition, then prove the whole capacity is
    // available again. A probe rejected by its re-check drops its permit, so a
    // leak would show up here as a missing permit.
    let Model {
        held,
        pending,
        is_refused,
        ..
    } = model;
    drop(held);
    drop(pending);
    let mut returned = Vec::new();
    while let Some(permit) = core.try_acquire_permit() {
        returned.push(permit);
        prop_assert!(
            returned.len() <= SLOTS,
            "the core issued more permits than it has capacity"
        );
    }
    if is_refused && core.is_shutdown() {
        prop_assert_eq!(returned.len(), 0, "shutdown must refuse every permit");
    } else {
        prop_assert_eq!(
            returned.len(),
            SLOTS,
            "every dropped or rejected acquisition must return its permit"
        );
    }
    Ok(())
}

/// Generated fast-path sequences preserve admission, priority, and capacity.
#[test]
fn generated_fast_path_sequences_preserve_the_gate() {
    with_reactor(|| {
        let mut runner = TestRunner::new(ProptestConfig {
            cases: 64,
            ..ProptestConfig::default()
        });
        let operations = prop::collection::vec((0_u8..7, any::<usize>()), 1..64);

        runner
            .run(&operations, run_model)
            .expect("generated fast-path sequences must preserve the fast-path invariants");
    });
}

/// The gate itself must be reachable without a live actor task.
///
/// `model_handle` represents the actor with an unread mailbox; this proves the
/// helper still builds a usable handle, so a later change cannot turn every
/// generated case into an accidental no-op.
#[test]
fn the_model_handle_grants_while_uncontended() {
    with_reactor(|| {
        let core = test_core(1);
        let handle = model_handle(&core);
        let lease = handle
            .try_immediate_grant_now()
            .expect("a fresh uncontended core must grant immediately");
        drop(lease);
        assert_eq!(
            handle.pending_acquisitions(),
            0,
            "the immediate grant must not leave an acquisition pending"
        );
    });
}
