//! Unit tests for the multiplexed client's pending-reply table.
//!
//! These tests drive the table directly, without a transport, so each state
//! transition and rejection order is exercised deterministically. The
//! end-to-end acceptance criteria live in `tests/client_multiplex.rs`.

use super::super::multiplex::pending::PendingTable;
use crate::client::{ClientError, MultiplexConfig};

/// Assert that `error` is a session close with the expected publication state.
fn assert_session_closed(error: &ClientError, expected_published: bool) {
    match error {
        ClientError::SessionClosed { published } => assert_eq!(
            *published, expected_published,
            "session close must report the entry's publication state"
        ),
        other => panic!("expected SessionClosed, got {other:?}"),
    }
}

/// Await a waiter that must fail, returning its error.
async fn expect_wait_error<K, F>(
    waiter: super::super::multiplex::pending::PendingWaiter<'_, K, F>,
) -> ClientError
where
    K: Eq + std::hash::Hash + Clone,
{
    match waiter.wait().await {
        Ok(_) => panic!("the settled waiter must not yield a reply"),
        Err(error) => error,
    }
}

#[test]
fn pending_limit_is_clamped_to_the_channel_bound() {
    assert_eq!(
        MultiplexConfig::default()
            .max_pending(0)
            .max_pending_value(),
        1
    );
    assert_eq!(
        MultiplexConfig::default()
            .max_pending(8)
            .max_pending_value(),
        8
    );
    assert_eq!(
        MultiplexConfig::default()
            .max_pending(usize::MAX)
            .max_pending_value(),
        tokio::sync::Semaphore::MAX_PERMITS
    );
}

#[tokio::test]
async fn duplicate_key_is_rejected_before_the_pending_limit() {
    let table = PendingTable::<String, u8>::new(1);
    let _first = table
        .register("alpha".to_owned())
        .expect("first registration");

    let error = table
        .register("alpha".to_owned())
        .err()
        .expect("a duplicate key must be rejected");
    assert!(
        matches!(error, ClientError::DuplicateCorrelationKey),
        "a duplicate key must win over the capacity check, got {error:?}"
    );

    let limit_error = table
        .register("beta".to_owned())
        .err()
        .expect("a full table must reject a new key");
    match limit_error {
        ClientError::PendingLimitReached { limit } => assert_eq!(limit, 1),
        other => panic!("expected PendingLimitReached, got {other:?}"),
    }
}

#[tokio::test]
async fn limit_rejection_leaves_occupancy_unchanged() {
    let table = PendingTable::<u32, u8>::new(2);
    let _first = table.register(1).expect("first registration");
    let _second = table.register(2).expect("second registration");

    let _error = table
        .register(3)
        .err()
        .expect("third registration is over limit");

    assert_eq!(
        table.pending_count(),
        2,
        "a refused registration must not occupy a slot"
    );
}

#[tokio::test]
async fn closed_table_rejects_new_registrations_as_unpublished() {
    let table = PendingTable::<u32, u8>::new(4);
    table.fence();

    let error = table
        .register(1)
        .err()
        .expect("a closed session must reject new work");
    assert_session_closed(&error, false);
    assert_eq!(table.pending_count(), 0);
}

#[tokio::test]
async fn dropping_a_queued_waiter_releases_its_capacity() {
    let table = PendingTable::<u32, u8>::new(1);
    let queued = table.register(1).expect("first registration");
    drop(queued);

    assert_eq!(table.pending_count(), 0, "a queued key must be released");
    let _replacement = table.register(2).expect("capacity must be available again");
}

#[tokio::test]
async fn dropping_a_published_waiter_retains_its_key() {
    let table = PendingTable::<u32, u8>::new(2);
    let published = table.register(7).expect("registration");
    let registration = published.registration();
    assert!(
        table.mark_published(&7, registration),
        "the entry must publish"
    );
    drop(published);

    assert_eq!(
        table.pending_count(),
        1,
        "a published key stays reserved for its late reply"
    );
    let error = table
        .register(7)
        .err()
        .expect("a retained key must reject reuse");
    assert!(matches!(error, ClientError::DuplicateCorrelationKey));
}

#[tokio::test]
async fn a_late_reply_releases_an_abandoned_key() {
    let table = PendingTable::<u32, u8>::new(1);
    let abandoned = table.register(9).expect("registration");
    let registration = abandoned.registration();
    assert!(table.mark_published(&9, registration));
    drop(abandoned);

    assert!(
        !table.complete(&9, 42),
        "a reply that reaches no waiter is unmatched"
    );
    assert_eq!(
        table.pending_count(),
        0,
        "the late reply must still release the key"
    );
    let _reused = table.register(9).expect("the key must be reusable");
}

#[tokio::test]
async fn a_reply_to_a_queued_key_is_not_delivered() {
    let table = PendingTable::<u32, u8>::new(1);
    let queued = table.register(5).expect("registration");

    assert!(
        !table.complete(&5, 1),
        "an unwritten request must not accept a reply"
    );
    assert_eq!(table.pending_count(), 1, "the queued entry must survive");
    drop(queued);
}

#[tokio::test]
async fn mark_published_reports_a_missing_entry() {
    let table = PendingTable::<u32, u8>::new(1);
    let queued = table.register(3).expect("registration");
    let registration = queued.registration();
    drop(queued);

    assert!(
        !table.mark_published(&3, registration),
        "the driver must skip a write whose waiter is gone"
    );
}

#[tokio::test]
async fn a_close_fence_blocks_publication_and_delivery() {
    let table = PendingTable::<u32, u8>::new(2);
    let queued = table.register(1).expect("queued registration");
    let queued_registration = queued.registration();
    let published = table.register(2).expect("published registration");
    let published_registration = published.registration();
    assert!(table.mark_published(&2, published_registration));

    table.fence();

    assert!(
        !table.mark_published(&1, queued_registration),
        "a closed table must not publish a queued request"
    );
    assert!(
        !table.complete(&2, 7),
        "a closed table must not deliver a ready reply"
    );
    assert_eq!(table.pending_count(), 2, "the entries are preserved");

    table.settle_all();

    assert_session_closed(&expect_wait_error(queued).await, false);
    assert_session_closed(&expect_wait_error(published).await, true);
}

#[tokio::test]
async fn a_stale_command_cannot_publish_a_reused_key() {
    let table = PendingTable::<u32, u8>::new(2);
    let stale = table.register(4).expect("first registration");
    let stale_registration = stale.registration();
    drop(stale);

    let replacement = table.register(4).expect("the key is reusable");
    let replacement_registration = replacement.registration();
    assert!(
        !table.mark_published(&4, stale_registration),
        "the queued command of a cancelled request must not publish its replacement"
    );
    assert_eq!(
        table.pending_count(),
        1,
        "the replacement must still be queued"
    );

    assert!(table.mark_published(&4, replacement_registration));
    assert!(table.complete(&4, 9), "the replacement's reply must arrive");
    let reply = replacement.wait().await.expect("the replacement resolves");
    assert_eq!(reply, 9, "the replacement must receive its own reply");
}

#[tokio::test]
async fn a_stale_waiter_drop_cannot_abandon_a_replacement() {
    let table = PendingTable::<u32, u8>::new(2);
    let original = table.register(6).expect("first registration");
    let stale_registration = original.registration();
    assert!(table.mark_published(&6, stale_registration));
    assert!(table.complete(&6, 1), "the first reply removes the entry");

    let replacement = table.register(6).expect("the key is reusable");
    let replacement_registration = replacement.registration();
    table.abandon(&6, stale_registration);
    assert_eq!(
        table.pending_count(),
        1,
        "a stale waiter drop must leave the replacement alone"
    );

    table.abandon(&6, replacement_registration);
    assert_eq!(table.pending_count(), 0);
}

#[tokio::test]
async fn unmatched_frames_are_counted() {
    let table = PendingTable::<u32, u8>::new(1);
    assert_eq!(table.unmatched_frames(), 0);

    table.record_unmatched();
    table.record_unmatched();

    assert_eq!(table.unmatched_frames(), 2);
}

#[tokio::test]
async fn settle_all_reports_each_entry_publication_state() {
    let table = PendingTable::<u32, u8>::new(3);
    let queued = table.register(1).expect("queued registration");
    let published = table.register(2).expect("published registration");
    let published_registration = published.registration();
    assert!(table.mark_published(&2, published_registration));
    let abandoned = table.register(3).expect("abandoned registration");
    let abandoned_registration = abandoned.registration();
    assert!(table.mark_published(&3, abandoned_registration));
    drop(abandoned);

    table.settle_all();

    assert_eq!(table.pending_count(), 0, "settlement must drain the table");
    assert_session_closed(&expect_wait_error(queued).await, false);
    assert_session_closed(&expect_wait_error(published).await, true);
}

#[tokio::test]
async fn settle_all_is_idempotent_and_fences_admission() {
    let table = PendingTable::<u32, u8>::new(2);
    let waiter = table.register(1).expect("registration");

    table.settle_all();
    table.settle_all();

    assert_eq!(table.pending_count(), 0);
    assert_session_closed(&expect_wait_error(waiter).await, false);

    let error = table.register(2).err().expect("settled table rejects work");
    assert_session_closed(&error, false);
}

#[tokio::test]
async fn settlement_reaches_every_entry_exactly_once() {
    let table = PendingTable::<u32, u8>::new(3);
    let first = table.register(1).expect("first registration");
    let second = table.register(2).expect("second registration");
    let third = table.register(3).expect("third registration");

    table.settle_all();

    assert_session_closed(&expect_wait_error(first).await, false);
    assert_session_closed(&expect_wait_error(second).await, false);
    assert_session_closed(&expect_wait_error(third).await, false);
    assert_eq!(table.pending_count(), 0);
}
