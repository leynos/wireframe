//! Integration tests for the in-process server and client pair harness.
//!
//! These tests prove that [`spawn_wireframe_pair`] correctly orchestrates a
//! loopback server/client lifecycle and that the resulting [`WireframePair`]
//! exposes a usable client for request/response assertions.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;
use wireframe::message::Message;
use wireframe_testing::{
    CommonTestEnvelope,
    Echo,
    TestError,
    TestResult,
    echo_app_factory,
    spawn_wireframe_pair,
    spawn_wireframe_pair_default,
};

#[path = "common/pair_scenario.rs"]
mod pair_scenario;
use pair_scenario::run_pair;

// ── Default round trip ────────────────────────────────────────────────

#[rstest]
#[tokio::test]
async fn round_trip_via_pair_harness() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let factory = echo_app_factory(&counter);

    let running = spawn_wireframe_pair_default(factory).await?;

    run_pair(running, async move |pair| {
        let payload_bytes = Echo(42).to_bytes()?;
        let request = CommonTestEnvelope::new(1, Some(7), payload_bytes);
        let response: CommonTestEnvelope = pair.client_mut()?.call(&request).await?;

        if response.correlation_id != Some(7) {
            return Err("expected correlation id 7 on response".into());
        }
        let (echo, _) = Echo::from_bytes(&response.payload)?;
        if echo != Echo(42) {
            return Err("expected echo payload to match request".into());
        }
        if counter.load(Ordering::SeqCst) != 1 {
            return Err("expected handler to be invoked exactly once".into());
        }

        Ok(())
    })
    .await
}

// ── Client-builder customization ──────────────────────────────────────

#[rstest]
#[tokio::test]
async fn custom_max_frame_length_via_pair_harness() -> TestResult<()> {
    use wireframe_testing::{CommonTestApp, echo_handler};

    let counter = Arc::new(AtomicUsize::new(0));

    // Create a factory that builds an app with a larger buffer capacity to
    // handle frames exceeding the default 4096-byte limit.
    let handler = echo_handler(&counter);
    let factory = move || -> TestResult<CommonTestApp> {
        let app = CommonTestApp::new()?.buffer_capacity(8192);
        Ok(app.route(1, handler.clone())?)
    };

    // Use a payload large enough to exceed the default 4096-byte frame limit.
    // Create a 5000-byte payload that will push the total frame size over the
    // default limit, requiring the custom max_frame_length(8192).
    let running = spawn_wireframe_pair(factory, |builder| builder.max_frame_length(8192)).await?;

    run_pair(running, async move |pair| {
        let large_payload = vec![42u8; 5000];
        let request = CommonTestEnvelope::new(1, Some(42), large_payload.clone());
        let response: CommonTestEnvelope = pair.client_mut()?.call(&request).await?;

        if response.correlation_id != Some(42) {
            return Err("expected correlation id 42 on response".into());
        }
        if response.payload != large_payload {
            return Err("expected echoed payload to match request".into());
        }

        Ok(())
    })
    .await
}

// ── Explicit shutdown ────────────────────────────────────────────────

#[rstest]
#[tokio::test]
async fn explicit_shutdown_completes_cleanly() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let factory = echo_app_factory(&counter);

    let running = spawn_wireframe_pair_default(factory).await?;

    run_pair(running, async move |pair| {
        // Verify the address is a valid loopback port.
        let addr = pair.local_addr();
        if !addr.ip().is_loopback() {
            return Err(format!("expected loopback address, got {addr}").into());
        }
        if addr.port() == 0 {
            return Err("expected a non-zero bound port".into());
        }

        pair.shutdown().await?;

        // Verify that client_mut returns an error after shutdown.
        if pair.client_mut().is_ok() {
            return Err("expected client_mut to return Err after shutdown".into());
        }

        Ok(())
    })
    .await
}

// ── Drop safety net ──────────────────────────────────────────────────

#[rstest]
#[tokio::test]
async fn drop_without_explicit_shutdown_does_not_hang() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let factory = echo_app_factory(&counter);

    let pair = spawn_wireframe_pair_default(factory).await?;

    // Drop without calling shutdown — the Drop impl should clean up
    // without blocking the test.
    drop(pair);

    // Yield so the runtime can process the shutdown signal.
    tokio::task::yield_now().await;
    Ok(())
}

// ── Delegated lifecycle ──────────────────────────────────────────────

// The pair delegates to the server harness; these traits are what callers
// move across tasks, so pin them for the harness types as well as the pair.
static_assertions::assert_impl_all!(wireframe_testing::WireframePair: Send, Sync, Unpin);
static_assertions::assert_impl_all!(wireframe_testing::RunningWireframeServer: Send, Sync, Unpin);

/// Handle a request with a stream that stalls after its first frame.
fn gated_handler(
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    completed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> wireframe::app::ResponseHandler<wireframe::app::Envelope> {
    std::sync::Arc::new(move |_request: &wireframe::app::Envelope, _| {
        let handler_started = std::sync::Arc::clone(&started);
        let handler_release = std::sync::Arc::clone(&release);
        let handler_completed = std::sync::Arc::clone(&completed);
        Box::pin(async move {
            let stream: wireframe::response::FrameStream<wireframe::app::Envelope, ()> =
                Box::pin(async_stream::try_stream! {
                    yield wireframe::app::Envelope::new(1, Some(7), vec![1]);
                    handler_started.notify_one();
                    handler_release.notified().await;
                    handler_completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    yield wireframe::app::Envelope::new(1, Some(7), vec![2]);
                });
            wireframe::response::Response::Stream(stream)
        })
    })
}

/// Dropping the pair with a response in flight releases the listener promptly.
///
/// The handler streams one frame and then parks, so the response has provably
/// started when the pair is dropped. The pair historically aborted its server
/// task after a 100 ms grace period; with the handle delegation the guarantee
/// comes from the control's synchronous cancellation plus the server releasing
/// its listener when the accept loops exit.
#[rstest]
#[tokio::test]
async fn drop_with_request_in_flight_releases_listener() -> TestResult {
    use std::{sync::Arc, time::Duration};

    use futures::StreamExt;
    use tokio::{sync::Notify, time::timeout};
    use wireframe::app::Envelope;
    use wireframe_testing::wait_for_listener_release;

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler = gated_handler(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&completed),
    );
    let factory = move || -> TestResult<wireframe_testing::TestApp> {
        let app = wireframe_testing::TestApp::new()?;
        Ok(app.route_response(1, handler.clone())?)
    };

    let mut pair = spawn_wireframe_pair_default(factory).await?;
    let addr = pair.local_addr();
    let request = Envelope::new(1, Some(7), vec![1]);
    {
        let client = pair.client_mut()?;
        let mut stream = client.call_streaming::<Envelope>(request).await?;
        let first = timeout(Duration::from_secs(1), stream.next())
            .await
            .map_err(|_| "the gated response never produced its first frame".to_owned())?
            .transpose()
            .map_err(|error| format!("read first frame: {error}"))?
            .ok_or("the gated response ended before its first frame")?;
        if first.payload_bytes() != [1] {
            return Err("the first frame did not carry the expected payload".into());
        }
    }
    timeout(Duration::from_secs(1), started.notified())
        .await
        .map_err(|_| "the gated handler never started".to_owned())?;

    drop(pair);
    wait_for_listener_release(addr).await?;

    // The producer is still parked, so the response was in flight when the
    // listener closed; a response that had already finished would have
    // incremented the counter.
    if completed.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        return Err("the response finished before the listener was released".into());
    }
    release.notify_one();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while completed.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        if std::time::Instant::now() >= deadline {
            return Err("the parked response never resumed after release".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Assert a pair startup failure is a message with both required texts.
///
/// The pair re-wraps only the second half of startup, so a caller's error is
/// always `TestError::Msg`; the prefix identifies the stage and the second
/// string is the diagnostic the original failure carried.
fn ensure_startup_message(error: TestError, prefix: &str, diagnostic: &str) -> TestResult {
    match error {
        TestError::Msg(message) => {
            if !message.starts_with(prefix) {
                return Err(format!("unexpected startup prefix: {message}").into());
            }
            if !message.contains(diagnostic) {
                return Err(format!("the startup diagnostic was not preserved: {message}").into());
            }
        }
        other => return Err(format!("expected a message failure, got {other:?}").into()),
    }
    Ok(())
}

/// A panicking factory keeps the pair's historical startup failure shape.
///
/// Before the delegation the pair started the server in a task, so a factory
/// panic surfaced as a join error rather than unwinding into the caller.
/// Startup still runs in a task, wrapped in a guard that aborts it if the pair
/// future is cancelled, so the join-error text survives and a cancelled startup
/// cannot detach a listener-owning task.
#[rstest]
#[tokio::test]
async fn panicking_factory_reports_a_startup_failure() -> TestResult {
    let factory = || -> wireframe_testing::TestApp {
        panic!("factory refused by the test");
    };

    let error = spawn_wireframe_pair_default(factory)
        .await
        .err()
        .ok_or("a panicking factory must fail the pair startup")?;
    ensure_startup_message(
        error,
        "server task failed to start: task ",
        "panicked with message \"factory refused by the test\"",
    )
}

/// A factory error keeps the pair's historical startup message.
///
/// The harness reports a typed `ServerError::FactoryBuild`; the pair must
/// re-wrap only that second half of startup, so existing callers keep seeing
/// the `server failed to start: ...` message they match today.
#[rstest]
#[tokio::test]
async fn factory_error_reports_the_pair_startup_message() -> TestResult {
    let factory = || -> Result<wireframe::app::WireframeApp, std::io::Error> {
        Err(std::io::Error::other("factory refused by the test"))
    };

    let error = spawn_wireframe_pair_default(factory)
        .await
        .err()
        .ok_or("a failing factory must fail the pair startup")?;
    ensure_startup_message(
        error,
        "server failed to start: ",
        "factory refused by the test",
    )
}
