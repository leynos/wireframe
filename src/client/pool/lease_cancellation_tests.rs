//! Cancellation regressions for a retained pooled-client lease.
//!
//! A cancelled operation must not strand the lease-owned protocol permit.
//! These tests keep the originating lease alive and prove that both it and a
//! second lease on the same slot make progress afterwards, for each
//! self-contained follow-up operation a caller can issue on the retained
//! lease.

use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::time::timeout;

use super::{GRACE, TestError, TestResult};
use crate::{
    client::{ClientError, ClientPoolConfig, PooledClientLease},
    serializer::BincodeSerializer,
    test_helpers::{
        ClientHello,
        Ping,
        Pong,
        PoolServerBehavior,
        PoolTestServer,
        TestClientPool,
        build_pooled_client,
        run_pool_server_scenario,
    },
};

/// Lease type produced by the shared pooled-client fixture.
type TestLease = PooledClientLease<BincodeSerializer, ClientHello, ()>;

/// Operation a test runs on the retained lease after a cancellation.
///
/// The issue requires that *any* operation succeed on the same lease after a
/// cancellation. `receive` is excluded because it would legitimately block
/// waiting for a reply the cancelled operation never completed; `call` and
/// `send` both prove the protocol gate returned to the slot without the lease
/// having to be dropped.
#[derive(Clone, Copy, Debug)]
enum FollowUpOperation {
    /// Whole request-response exchange on the retained lease.
    Call,
    /// Split-phase send on the retained lease.
    Send,
}

/// Build the single-slot pool shared by the retained-lease regressions.
async fn build_retained_lease_pool(
    server: &PoolTestServer,
    max_in_flight: usize,
    preamble_callback_count: Arc<AtomicUsize>,
) -> Result<TestClientPool, ClientError> {
    build_pooled_client(
        server.addr,
        ClientPoolConfig::default()
            .pool_size(1)
            .max_in_flight_per_socket(max_in_flight),
        preamble_callback_count,
    )
    .await
}

/// Run the selected follow-up operation and assert its terminal permit state.
///
/// The two follow-ups straddle the lease's protocol-gate lifecycle. A whole
/// `call` completes its exchange and releases the gate, so the slot has its
/// one permit free again. A split-phase `send` leaves a reply unread, so the
/// lease keeps the gate held. Asserting the terminal state after each
/// operation is what distinguishes a correct follow-up from one that made
/// progress only because the gate was wrongly released.
async fn run_follow_up(lease: &TestLease, operation: FollowUpOperation) -> TestResult {
    let slot = lease.slot().ok_or("lease slot must resolve")?;
    match operation {
        FollowUpOperation::Call => {
            let response: Pong = timeout(GRACE, lease.call(&Ping(2))).await??;
            assert_eq!(response, Pong(2), "follow-up call must reach the fixture");
            assert_eq!(
                slot.available_protocol_permits(),
                1,
                "a completed whole call must release the protocol gate"
            );
        }
        FollowUpOperation::Send => {
            timeout(GRACE, lease.send(&Ping(2))).await??;
            assert_eq!(
                slot.available_protocol_permits(),
                0,
                "a split-phase send leaves its reply unread, so the gate stays held"
            );
            assert!(
                lease.pending_response_permit.lock().await.is_some(),
                "the lease must keep the gate for the reply its send will receive"
            );
        }
    }
    Ok(())
}

/// Assert the cancelled socket was discarded and replaced by a fresh one.
///
/// A replacement proves the cancelled exchange did not reach the next
/// operation, and that the follow-up work ran over a newly established
/// connection rather than the abandoned socket.
fn assert_replacement_socket(server: &PoolTestServer, preamble_callback_count: &AtomicUsize) {
    assert_eq!(
        server.connection_count(),
        2,
        "cancellation must force a fresh physical connection"
    );
    assert_eq!(
        server.preamble_count(),
        2,
        "the replacement socket must rerun the preamble"
    );
    assert_eq!(
        preamble_callback_count.load(Ordering::SeqCst),
        2,
        "the preamble callback must run once per physical connection"
    );
}

/// Deliver one call to the fixture, then cancel it after checkout.
///
/// The future is pinned and raced against the server's delivery signal, so the
/// cancellation provably happens while the operation holds the checked-out
/// connection. Only the operation future is dropped; the caller keeps the
/// lease for a follow-up operation.
async fn cancel_checked_out_call(server: &PoolTestServer, lease: &TestLease) -> TestResult {
    {
        // The block owns the pinned future, so leaving it cancels the call:
        // the armed connection is dropped and the permit guard runs. The
        // watchdog keeps a missing delivery signal from hanging the test.
        let request = Ping(1);
        let mut call = pin!(lease.call::<Ping, Pong>(&request));
        let delivered: TestResult = timeout(GRACE, async {
            tokio::select! {
                result = &mut call => {
                    return Err(format!("call completed before cancellation: {result:?}").into());
                }
                () = server.wait_for_delayed_first_response() => {}
            }
            Ok(())
        })
        .await?;
        delivered?;
    }
    server.release_delayed_first_response();
    timeout(GRACE, server.wait_for_delayed_first_response_attempt()).await?;
    Ok(())
}

/// A cancelled checked-out call must not strand the protocol permit, so the
/// retained lease itself can run another operation.
///
/// Regression for the deadlock where `SlotConnection::drop` cleared the
/// pending count but left the permit in `pending_response_permit`, making the
/// next `admit_operation` wait forever on the size-one protocol gate. This is
/// the configuration recorded in
/// [#943](https://github.com/leynos/wireframe/issues/943): one pooled socket
/// admitting one caller at a time.
///
/// The two rows differ in what the lease must do next, not merely in input.
/// A follow-up `call` reserves the gate, completes a whole exchange, and
/// releases it again, while a follow-up `send` takes a *new* reservation and
/// must leave it held with the reply still unread. Both prove the cancellation
/// returned the gate rather than leaving the lease to wait on itself.
#[rstest]
#[case::whole_call(FollowUpOperation::Call)]
#[case::split_phase_send(FollowUpOperation::Send)]
#[tokio::test]
async fn cancelled_checked_out_call_allows_same_lease_to_progress(
    #[case] follow_up: FollowUpOperation,
) -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::LateFirstResponse, async |server| {
        let preamble_callback_count = Arc::new(AtomicUsize::new(0));
        let pool =
            build_retained_lease_pool(server, 1, Arc::clone(&preamble_callback_count)).await?;
        let lease = pool.acquire().await?;

        cancel_checked_out_call(server, &lease).await?;

        run_follow_up(&lease, follow_up).await?;
        assert_replacement_socket(server, &preamble_callback_count);
        Ok(())
    })
    .await
}

/// A second lease on the same slot must proceed once the first lease's
/// cancelled operation releases the protocol gate.
#[rstest]
#[tokio::test]
async fn cancelled_checked_out_call_allows_second_lease_to_progress() -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::LateFirstResponse, async |server| {
        let preamble_callback_count = Arc::new(AtomicUsize::new(0));
        let pool =
            build_retained_lease_pool(server, 2, Arc::clone(&preamble_callback_count)).await?;
        let first_lease = pool.acquire().await?;

        cancel_checked_out_call(server, &first_lease).await?;

        let second_lease = timeout(GRACE, pool.acquire()).await??;
        let response: Pong = timeout(GRACE, second_lease.call(&Ping(2))).await??;
        assert_eq!(
            response,
            Pong(2),
            "another lease on the same slot must complete after cancellation"
        );
        assert_replacement_socket(server, &preamble_callback_count);
        // Keep the cancelled lease alive until here: the second lease must not
        // depend on the first lease being dropped to regain the protocol gate.
        drop(first_lease);
        Ok(())
    })
    .await
}

/// Cancelling a blocked checkout with no reply pending must release the
/// protocol permit the operation acquired but never used.
#[rstest]
#[tokio::test]
async fn checkout_cancellation_without_pending_response_releases_protocol_permit() -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async |server| {
        let preamble_callback_count = Arc::new(AtomicUsize::new(0));
        let pool = build_retained_lease_pool(server, 2, preamble_callback_count).await?;
        let lease = pool.acquire().await?;
        let slot = lease.slot().ok_or("lease slot must resolve")?;
        let held = slot.pool.get().await.map_err(|error| match error {
            bb8::RunError::User(cause) => TestError::Client(cause),
            bb8::RunError::TimedOut => {
                TestError::Msg("pooled connection checkout timed out".to_owned())
            }
        })?;

        {
            // The held socket forces the call to block in checkout after it has
            // acquired the protocol gate. Polling once witnesses that state
            // before the block ends and cancels the call.
            let request = Ping(1);
            let mut call = pin!(lease.call::<Ping, Pong>(&request));
            assert!(
                futures::poll!(call.as_mut()).is_pending(),
                "call must block on the socket checked out elsewhere"
            );
            assert_eq!(
                slot.available_protocol_permits(),
                0,
                "a checkout-blocked call must hold the protocol gate"
            );
        }
        assert!(
            lease.pending_response_permit.lock().await.is_none(),
            "cancelled checkout must not retain a permit without a pending reply"
        );
        assert_eq!(
            slot.available_protocol_permits(),
            1,
            "the protocol gate must return to the slot after cancellation"
        );

        drop(held);
        let response: Pong = timeout(GRACE, lease.call(&Ping(2))).await??;
        assert_eq!(
            response,
            Pong(2),
            "the retained lease must complete after the socket is released"
        );
        Ok(())
    })
    .await
}
