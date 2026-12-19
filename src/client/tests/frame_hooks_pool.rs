//! Pooled-client coverage for contextual hook rejection recycling.

use std::{
    sync::{PoisonError, atomic::Ordering},
    time::Duration,
};

use rstest::rstest;
use tokio::time::timeout;

use crate::{
    client::{ClientError, ClientPoolConfig, FrameOrigin},
    test_helpers::{
        ContextualPoolControls,
        Ping,
        Pong,
        PoolServerBehavior,
        PoolTestServer,
        build_contextual_pool,
        build_stateless_rejecting_pool,
        run_pool_server_scenario,
    },
    testkit::TestResult,
};

/// Bound on pooled operations that must resolve promptly.
const PROMPT: Duration = Duration::from_secs(1);

/// Read the generations observed so far.
fn observed_generations(controls: &ContextualPoolControls) -> Vec<usize> {
    let guard = controls
        .observed_generations
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.clone()
}

/// Pooled request-rejection scenario.
#[derive(Clone, Copy, Debug)]
enum StatefulRejection {
    /// Reject without touching the setup state.
    Unchanged,
    /// Mutate the setup state in an earlier hook, then reject.
    Mutated,
}

impl StatefulRejection {
    /// Whether the scenario mutates the connection state first.
    const fn mutates(self) -> bool { matches!(self, Self::Mutated) }

    /// Expected generations observed on the original and replacement sockets.
    fn expected_generations(self) -> Vec<usize> {
        match self {
            Self::Unchanged => vec![1, 2],
            Self::Mutated => vec![101, 2],
        }
    }
}

#[rstest]
#[case::unchanged(StatefulRejection::Unchanged)]
#[case::mutated(StatefulRejection::Mutated)]
#[tokio::test]
async fn stateful_request_rejection_recycles(#[case] scenario: StatefulRejection) -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async |server| {
        let (pool, controls) =
            build_contextual_pool(server.addr, ClientPoolConfig::default().pool_size(1)).await?;

        if scenario.mutates() {
            controls.mutate_next_request.store(true, Ordering::SeqCst);
        }
        controls.reject_next_request.store(true, Ordering::SeqCst);

        let first_lease = pool.acquire().await?;
        let error = timeout(PROMPT, first_lease.call::<Ping, Pong>(&Ping(1)))
            .await?
            .expect_err("the hook must reject the first call");
        assert!(
            matches!(
                error,
                ClientError::HookRejected {
                    origin: FrameOrigin::Request,
                    ..
                }
            ),
            "expected a request hook rejection, got {error:?}"
        );
        assert!(
            error.should_recycle_connection(),
            "every hook rejection must discard the connection"
        );
        assert_eq!(
            controls.signing_sequence.load(Ordering::SeqCst),
            1,
            "the earlier hook advanced captured state before the rejection"
        );
        drop(first_lease);

        let second_lease = pool.acquire().await?;
        let reply: Pong = timeout(PROMPT, second_lease.call(&Ping(2))).await??;
        assert_eq!(reply, Pong(2), "a fresh socket must serve the next call");
        drop(second_lease);

        assert_replacement_connection(server, &controls, scenario);
        Ok(())
    })
    .await
}

/// Assert a rejection forced a fresh connection with fresh setup state.
fn assert_replacement_connection(
    server: &PoolTestServer,
    controls: &ContextualPoolControls,
    scenario: StatefulRejection,
) {
    assert_eq!(
        server.connection_count(),
        2,
        "a hook rejection must force a replacement connection"
    );
    assert_eq!(
        server.preamble_count(),
        2,
        "a replacement connection replays the preamble"
    );
    assert_eq!(
        controls.setup_count.load(Ordering::SeqCst),
        2,
        "connection setup must run again for the replacement socket"
    );
    assert_eq!(
        observed_generations(controls),
        scenario.expected_generations(),
        "the replacement socket must expose a fresh setup generation"
    );
    assert_eq!(
        controls.signing_sequence.load(Ordering::SeqCst),
        2,
        "captured hook state is shared across connections and is not reset"
    );
}

/// A pooled rejection with no connection state must still recycle.
///
/// A stateless rejection could look safe to reuse, but a hook can still
/// advance state captured in its closure before a later hook rejects. The
/// socket must be discarded regardless of whether the client has setup state.
#[rstest]
#[tokio::test]
async fn stateless_request_rejection_recycles() -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async |server| {
        let (pool, reject_next_request) =
            build_stateless_rejecting_pool(server.addr, ClientPoolConfig::default().pool_size(1))
                .await?;

        reject_next_request.store(true, Ordering::SeqCst);

        let first_lease = pool.acquire().await?;
        let error = timeout(PROMPT, first_lease.call::<Ping, Pong>(&Ping(1)))
            .await?
            .expect_err("the hook must reject the first call");
        assert!(
            matches!(
                error,
                ClientError::HookRejected {
                    origin: FrameOrigin::Request,
                    ..
                }
            ),
            "expected a request hook rejection, got {error:?}"
        );
        assert!(
            error.should_recycle_connection(),
            "a stateless rejection must not leave the socket in the pool"
        );
        drop(first_lease);

        let second_lease = pool.acquire().await?;
        let reply: Pong = timeout(PROMPT, second_lease.call(&Ping(2))).await??;
        assert_eq!(reply, Pong(2), "a fresh socket must serve the next call");
        drop(second_lease);

        assert_eq!(
            server.connection_count(),
            2,
            "even a stateless rejection must force a replacement connection"
        );
        assert_eq!(
            server.preamble_count(),
            2,
            "a replacement connection replays the preamble"
        );
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn response_rejection_reconnects_with_fresh_state() -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async |server| {
        let (pool, controls) =
            build_contextual_pool(server.addr, ClientPoolConfig::default().pool_size(1)).await?;

        controls.reject_next_response.store(true, Ordering::SeqCst);

        let first_lease = pool.acquire().await?;
        let error = timeout(PROMPT, first_lease.call::<Ping, Pong>(&Ping(1)))
            .await?
            .expect_err("the inbound hook must reject the first response");
        assert!(
            matches!(
                error,
                ClientError::HookRejected {
                    origin: FrameOrigin::Response,
                    ..
                }
            ),
            "expected a response hook rejection, got {error:?}"
        );
        assert!(
            error.should_recycle_connection(),
            "a consumed inbound frame must discard the socket"
        );
        drop(first_lease);

        let second_lease = pool.acquire().await?;
        let reply: Pong = timeout(PROMPT, second_lease.call(&Ping(2))).await??;
        assert_eq!(reply, Pong(2), "a fresh socket must serve the next call");
        drop(second_lease);

        assert_eq!(
            server.connection_count(),
            2,
            "the rejected response must force a replacement connection"
        );
        assert_eq!(
            server.preamble_count(),
            2,
            "a replacement connection replays the preamble"
        );
        assert_eq!(
            controls.setup_count.load(Ordering::SeqCst),
            2,
            "connection setup must run again for the replacement socket"
        );
        assert_eq!(
            observed_generations(&controls),
            vec![1, 2],
            "the replacement socket must expose a fresh setup generation"
        );
        Ok(())
    })
    .await
}
