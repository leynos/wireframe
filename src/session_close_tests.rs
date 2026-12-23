//! Unit coverage for closing a connection through the registry.
//!
//! The registry maps a published `ConnectionId` to its push handle. These
//! cases pin that an unknown identifier is a reported no-op, that an entry
//! nobody drives is refused rather than silently dropped, and that a
//! registered connection is closed through its identifier. The server-level
//! close path lives in `tests/connection_close`.

use std::time::Duration;

use rstest::rstest;

use crate::{
    close::{CloseError, CloseMode, CloseOutcome, CloseRequest, ClosedGuard},
    push::{PushHandle, PushQueues},
    session::{ConnectionId, SessionRegistry},
};

/// Deadline long enough that no test waits for it by accident.
const LONG: Duration = Duration::from_secs(3600);

/// Build queues and the handle that keeps their registry entry live.
fn live_handle() -> (PushQueues<u8>, PushHandle<u8>) {
    PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .expect("failed to build PushQueues")
}

#[rstest]
#[case::graceful(CloseMode::graceful(LONG))]
#[case::immediate(CloseMode::Immediate)]
#[tokio::test]
async fn an_unknown_identifier_is_a_reported_no_op(#[case] mode: CloseMode) {
    let registry = SessionRegistry::<u8>::default();
    let id = ConnectionId::new(9);

    assert_eq!(
        registry.request_close(&id, mode),
        Ok(CloseRequest::AlreadyClosed),
        "an identifier with no connection behind it has nothing to close"
    );
    assert_eq!(
        registry.close(&id, mode).await,
        Ok(CloseOutcome::AlreadyClosed),
        "waiting on an identifier with no connection returns at once"
    );
}

#[tokio::test]
async fn a_hand_inserted_entry_nobody_drives_is_refused() {
    let registry = SessionRegistry::<u8>::default();
    let (_queues, handle) = live_handle();
    let id = registry.allocate_and_publish(&handle);

    assert_eq!(
        registry.request_close(&id, CloseMode::Immediate),
        Err(CloseError::Unattached),
        "queues no server connection drives cannot be closed"
    );
    assert_eq!(
        registry.close(&id, CloseMode::Immediate).await,
        Err(CloseError::Unattached),
        "the wait must be refused instead of hanging for ever"
    );
}

#[tokio::test]
async fn a_registered_connection_is_closed_by_its_identifier() {
    let registry = SessionRegistry::<u8>::default();
    let (_queues, handle) = live_handle();
    let guard = ClosedGuard::attach(handle.close_control());
    let id = registry.allocate_and_publish(&handle);

    assert_eq!(
        registry.request_close(&id, CloseMode::graceful(LONG)),
        Ok(CloseRequest::Accepted),
        "the request reaches the connection registered under the identifier"
    );
    assert!(
        handle.close_control().is_closing(),
        "the connection's own control records the close"
    );

    // The connection task ending is what resolves a waiting caller.
    drop(guard);
    assert_eq!(
        registry.close(&id, CloseMode::Immediate).await,
        Ok(CloseOutcome::AlreadyClosed),
        "a connection that has ended is a reported no-op"
    );
}
