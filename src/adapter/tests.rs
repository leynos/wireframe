//! Unit tables for the action sink, pending table and ticket freshness.
//!
//! A minimal adapter isolates the driver’s admission rules from transport I/O.
//! The cases check that rejected actions leave the pending ledger consistent.

use rstest::rstest;

use super::{
    AbandonCause,
    ActionSink,
    AdapterContractError,
    CloseMode,
    Disposition,
    NativeAdapter,
    NativeSessionError,
    Operation,
    OutboundSink,
    ResourceKind,
    action::QueuedAction,
    ledger::LedgerError,
    pending::PendingOperations,
    ticket::next_generation,
};
use crate::app::ConnectionView;

/// Adapter error used only to satisfy the contract.
#[derive(Debug, thiserror::Error)]
#[error("dummy adapter error")]
struct DummyError;

/// Adapter type whose methods are never invoked by these sink tests.
struct DummyAdapter;

impl NativeAdapter for DummyAdapter {
    type Inbound = ();
    type Outbound = ();
    type Request = u8;
    type Completion = ();
    type ReplyContext = u8;
    type State = ();
    type Error = DummyError;

    fn open(&self, _connection: &ConnectionView<'_>) {}

    fn classify(
        &self,
        _state: &mut (),
        _frame: (),
        _actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), DummyError> {
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut (),
        _operation: Operation<u8>,
        _completion: (),
        _out: &mut OutboundSink<'_, ()>,
    ) -> Result<Disposition, DummyError> {
        Ok(Disposition::Continue)
    }

    fn abandon(&self, _state: &mut (), _operation: Operation<u8>, _cause: AbandonCause) {}
}

#[rstest]
#[case::action_limit(1, 4, 2, ResourceKind::Actions)]
#[case::pending_limit(4, 1, 2, ResourceKind::PendingOperations)]
fn dispatch_over_a_limit_is_rejected(
    #[case] action_limit: usize,
    #[case] pending_limit: usize,
    #[case] pushes: usize,
    #[case] expected: ResourceKind,
) {
    let mut actions: Vec<QueuedAction<DummyAdapter>> = Vec::new();
    let mut pending: PendingOperations<u8> =
        PendingOperations::new(pending_limit, next_generation).expect("fresh generation");
    let mut sink = ActionSink::new(&mut actions, &mut pending, action_limit);
    for _ in 0..pushes {
        sink.dispatch(1, 9);
    }
    let violation = sink.take_violation();
    assert!(
        matches!(
            violation,
            Some(NativeSessionError::ResourceExhausted { kind }) if kind == expected
        ),
        "expected resource exhaustion {expected}, got {violation:?}"
    );
    assert_eq!(actions.len(), 1);
    assert_eq!(pending.len(), 1);
}

#[test]
fn push_after_close_is_rejected_without_issuing_a_ticket() {
    let mut actions: Vec<QueuedAction<DummyAdapter>> = Vec::new();
    let mut pending: PendingOperations<u8> =
        PendingOperations::new(4, next_generation).expect("fresh generation");
    let mut sink = ActionSink::new(&mut actions, &mut pending, 4);
    sink.close(CloseMode::Graceful);
    sink.dispatch(1, 9);
    let violation = sink.take_violation();
    assert!(matches!(
        violation,
        Some(NativeSessionError::Contract(
            AdapterContractError::ActionAfterClose
        ))
    ));
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions.first(),
        Some(QueuedAction::Close(CloseMode::Graceful))
    ));
    assert_eq!(pending.len(), 0);
}

#[test]
fn control_actions_do_not_consume_pending_slots() {
    let mut actions: Vec<QueuedAction<DummyAdapter>> = Vec::new();
    let mut pending: PendingOperations<u8> =
        PendingOperations::new(4, next_generation).expect("fresh generation");
    let mut sink = ActionSink::new(&mut actions, &mut pending, 4);
    sink.send_control(());
    sink.send_control(());
    assert!(sink.take_violation().is_none());
    assert_eq!(actions.len(), 2);
    assert_eq!(pending.len(), 0);
}

#[test]
fn tickets_from_distinct_tables_are_not_interchangeable() {
    let mut first: PendingOperations<u8> =
        PendingOperations::new(1, next_generation).expect("fresh generation");
    let mut second: PendingOperations<u8> =
        PendingOperations::new(1, next_generation).expect("fresh generation");
    let ticket = first.reserve(7).expect("first table accepts one context");
    assert_ne!(first.generation(), second.generation());
    assert!(matches!(
        second.take(ticket),
        Err(LedgerError::ForeignSession)
    ));
    let operation = first.take(ticket).expect("the issuing table settles it");
    assert_eq!(operation.context(), &7);
}
