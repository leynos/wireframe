//! Pooled-client coverage for contextual hook rejection recycling.

use std::{sync::PoisonError, time::Duration};

use rstest::rstest;
use tokio::time::timeout;

use super::helpers::TestResult;
use crate::{
    client::{ClientError, ClientPoolConfig, FrameOrigin},
    test_helpers::{ContextualPoolControls, Ping, Pong, PoolTestServer, build_contextual_pool},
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

#[rstest]
#[tokio::test]
async fn request_rejection_with_state_recycles() -> TestResult {
    let server = PoolTestServer::start().await?;
    let (pool, controls) =
        build_contextual_pool(server.addr, ClientPoolConfig::default().pool_size(1)).await?;

    controls
        .reject_next_request
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let first_lease = pool.acquire().await?;
    let error = timeout(PROMPT, first_lease.call::<Ping, Pong>(&Ping(1)))
        .await?
        .expect_err("the request hook must reject the first call");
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
        "a stateful client cannot prove a rejected request left state unchanged"
    );
    drop(first_lease);

    let second_lease = pool.acquire().await?;
    let reply: Pong = timeout(PROMPT, second_lease.call(&Ping(2))).await??;
    assert_eq!(reply, Pong(2), "a fresh socket must serve the next call");
    drop(second_lease);

    assert_eq!(
        server.connection_count(),
        2,
        "a stateful request rejection must force a replacement connection"
    );
    assert_eq!(
        server.preamble_count(),
        2,
        "a replacement connection replays the preamble"
    );
    assert_eq!(
        controls
            .setup_count
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "connection setup must run again for the replacement socket"
    );
    assert_eq!(
        observed_generations(&controls),
        vec![1, 2],
        "the replacement socket must expose a fresh setup generation"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn state_mutation_before_rejection_recycles() -> TestResult {
    let server = PoolTestServer::start().await?;
    let (pool, controls) =
        build_contextual_pool(server.addr, ClientPoolConfig::default().pool_size(1)).await?;

    controls
        .mutate_next_request
        .store(true, std::sync::atomic::Ordering::SeqCst);
    controls
        .reject_next_request
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let first_lease = pool.acquire().await?;
    let error = timeout(PROMPT, first_lease.call::<Ping, Pong>(&Ping(1)))
        .await?
        .expect_err("the later hook must reject the mutated request");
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
        "a mutated state may be ahead of the peer and must not be reused"
    );
    drop(first_lease);

    let second_lease = pool.acquire().await?;
    let reply: Pong = timeout(PROMPT, second_lease.call(&Ping(2))).await??;
    assert_eq!(reply, Pong(2), "a fresh socket must serve the next call");
    drop(second_lease);

    assert_eq!(
        server.connection_count(),
        2,
        "the mutated connection must be replaced"
    );
    assert_eq!(
        controls
            .setup_count
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the replacement socket must run setup again"
    );
    assert_eq!(
        observed_generations(&controls),
        vec![101, 2],
        "the mutated generation must be discarded with its connection"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn response_rejection_reconnects_with_fresh_state() -> TestResult {
    let server = PoolTestServer::start().await?;
    let (pool, controls) =
        build_contextual_pool(server.addr, ClientPoolConfig::default().pool_size(1)).await?;

    controls
        .reject_next_response
        .store(true, std::sync::atomic::Ordering::SeqCst);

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
        controls
            .setup_count
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "connection setup must run again for the replacement socket"
    );
    assert_eq!(
        observed_generations(&controls),
        vec![1, 2],
        "the replacement socket must expose a fresh setup generation"
    );
    Ok(())
}
