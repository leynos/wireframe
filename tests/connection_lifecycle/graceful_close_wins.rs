//! A graceful close request and a due inactivity expiry meet one boundary.
//!
//! The handler parks with its reply in flight after queueing its own pushes.
//! While it is parked, another task requests a graceful close and the
//! inactivity deadline falls due. Releasing the handler therefore leaves both
//! outcomes pending at the same lifecycle boundary. The documented contract
//! ([ADR 026](../../docs/adrs/adr-0026-per-connection-inactivity-deadline.md)
//! and the users' guide's "Closing idle connections") is that the close
//! request is carried out first: the reply and its ordered follow-ups are
//! written, accepted pushes are flushed, EOF follows the final frame, teardown
//! runs exactly once, and the expiry is never delivered. This is the
//! composition regression for issue #931.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::FutureExt;
use tokio::{
    net::TcpStream,
    time::{Instant, sleep},
};
use wireframe::{
    app::WireframeApp,
    close::{CloseMode, CloseOutcome, CloseRequest},
    correlation::CorrelatableFrame,
    inactivity::InactivityConfig,
    serializer::BincodeSerializer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::TestResult;

use super::harness::{
    EXPECTED_FRAMES,
    EXPIRY_NOTICE,
    FIRST_FOLLOW_UP,
    GRACE,
    Lifecycle,
    LifecycleProtocol,
    OTHER_CORRELATION,
    PERIOD,
    PUSH_A,
    PUSH_B,
    REPLY,
    REQUEST_CORRELATION,
    ROUTE,
    SECOND_FOLLOW_UP,
    decode_envelope,
    lifecycle_handler,
    read_until_eof,
    send_request,
};
use crate::{
    fallible_check_equal::check_equal,
    server_harness::{EVENT_TIMEOUT, spawn_server, stop},
};

/// Build the application under test, counting teardowns.
fn lifecycle_app(shared: &Lifecycle, teardowns: Arc<AtomicUsize>) -> TestResult<WireframeApp> {
    let app: WireframeApp = WireframeApp::<BincodeSerializer, ()>::new()?
        .route_response(ROUTE, lifecycle_handler(shared.clone()))?
        .with_protocol(LifecycleProtocol::new(shared.clone()))
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let teardown_count = Arc::clone(&teardowns);
            async move {
                teardown_count.fetch_add(1, Ordering::SeqCst);
            }
        })?
        .inactivity(InactivityConfig::new(PERIOD));
    Ok(app)
}

/// Wait until teardown has run `expected` times, then confirm it ran no more.
async fn expect_teardowns(count: &AtomicUsize, expected: usize) -> TestResult {
    let deadline = Instant::now() + EVENT_TIMEOUT;
    while count.load(Ordering::SeqCst) < expected {
        if Instant::now() >= deadline {
            let observed = count.load(Ordering::SeqCst);
            return Err(format!("teardown ran {observed} times, expected {expected}").into());
        }
        sleep(Duration::from_millis(10)).await;
    }
    let observed = count.load(Ordering::SeqCst);
    if observed != expected {
        return Err(format!("teardown ran {observed} times, expected exactly {expected}").into());
    }
    Ok(())
}

/// The index of the frame that is the reply or follow-up `payload`.
fn composed_index(frames: &[Vec<u8>], followed: &[u8], correlation: Option<u64>) -> Option<usize> {
    frames.iter().position(|frame| {
        decode_envelope(frame).is_some_and(|envelope| {
            envelope.payload_bytes() == followed && envelope.correlation_id() == correlation
        })
    })
}

/// The index of the frame that is the raw push `payload`.
fn push_index(frames: &[Vec<u8>], payload: &[u8]) -> Option<usize> {
    frames.iter().position(|frame| frame.as_slice() == payload)
}

/// The positions of the reply and its follow-ups in written order.
struct ComposedIndices {
    /// Position of the reply.
    reply: usize,
    /// Position of the first follow-up.
    first: usize,
    /// Position of the second follow-up.
    second: usize,
}

/// Return the positions of the reply and its two follow-ups.
fn composed_indices(frames: &[Vec<u8>]) -> TestResult<ComposedIndices> {
    let reply = composed_index(frames, REPLY, Some(REQUEST_CORRELATION))
        .ok_or("the reply must be written with the request correlation")?;
    let first = composed_index(frames, FIRST_FOLLOW_UP, Some(OTHER_CORRELATION))
        .ok_or("the first follow-up must keep its own correlation")?;
    let second = composed_index(frames, SECOND_FOLLOW_UP, None)
        .ok_or("the second follow-up must keep its absent correlation")?;
    Ok(ComposedIndices {
        reply,
        first,
        second,
    })
}

/// Assert the reply and its follow-ups keep their written order.
fn assert_composed_order(indices: &ComposedIndices) -> TestResult {
    if !in_order(indices) {
        return Err(format!(
            "the reply and follow-ups must keep their order: reply={}, first={}, second={}",
            indices.reply, indices.first, indices.second
        )
        .into());
    }
    Ok(())
}

/// Return whether the reply precedes each follow-up in turn.
fn in_order(indices: &ComposedIndices) -> bool {
    if indices.reply >= indices.first {
        return false;
    }
    indices.first < indices.second
}

/// Assert both accepted pushes reached the wire.
fn assert_accepted_pushes(frames: &[Vec<u8>]) -> TestResult {
    push_index(frames, PUSH_A).ok_or("the first accepted push must be flushed")?;
    push_index(frames, PUSH_B).ok_or("the second accepted push must be flushed")?;
    Ok(())
}

/// Assert the completed graceful wire holds exactly the composed frames.
///
/// The indices used above come from positions in the frames read until EOF, so
/// finding them also proves they preceded it.
fn assert_frame_composition(frames: &[Vec<u8>]) -> TestResult {
    if frames.len() != EXPECTED_FRAMES {
        return Err(format!(
            "the wire must carry exactly the reply, two follow-ups and two pushes, got {} frames",
            frames.len()
        )
        .into());
    }
    for (index, frame) in frames.iter().enumerate() {
        if frame.as_slice() == EXPIRY_NOTICE {
            return Err(format!("an expiry frame was written at index {index}").into());
        }
    }
    Ok(())
}

/// Assert the promised order, the accepted pushes, and no expiry frame.
fn assert_composed_wire(frames: &[Vec<u8>]) -> TestResult {
    let indices = composed_indices(frames)?;
    assert_composed_order(&indices)?;
    assert_accepted_pushes(frames)?;
    assert_frame_composition(frames)
}

/// A graceful close request wins over an inactivity expiry due at the same boundary.
#[tokio::test]
async fn a_graceful_close_request_wins_over_a_due_inactivity_expiry() -> TestResult {
    let shared = Lifecycle::default();
    let teardowns = Arc::new(AtomicUsize::new(0));
    let app = lifecycle_app(&shared, Arc::clone(&teardowns))?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    send_request(&mut client, ROUTE).await?;

    shared.wait_entered().await?;
    shared.wait_queued().await?;
    if shared.push_failed() {
        return Err("the handler's own pushes were refused while the reply was in flight".into());
    }

    let handle = shared
        .handle()
        .ok_or("connection setup must capture the push handle")?;
    let requested = handle
        .request_close(CloseMode::graceful(GRACE))
        .map_err(|error| format!("the graceful close was refused: {error:?}"))?;
    check_equal(&requested, &CloseRequest::Accepted, "close request")?;
    // Wait from before the handler is released: once the connection has
    // ended, a fresh `close` would report the no-op `AlreadyClosed`.
    let closing = ServerTaskGuard::new(tokio::spawn({
        let closing_handle = handle.clone();
        async move { closing_handle.close(CloseMode::graceful(GRACE)).await }
    }));
    let release_shared = shared.clone();
    let guarded = AssertUnwindSafe(closing.run_and_join_within(EVENT_TIMEOUT, async move {
        // The reply stays in flight until the deadline is well past.
        sleep(PERIOD * 3).await;
        release_shared.release();

        read_until_eof(&mut client).await
    }))
    .catch_unwind()
    .await;
    let (frames, outcome) = match guarded {
        Ok(Ok(pair)) => {
            stop(&shutdown).await?;
            pair
        }
        Ok(Err(error)) => {
            let _cleanup = stop(&shutdown).await;
            return Err(error);
        }
        Err(payload) => {
            let _cleanup = stop(&shutdown).await;
            resume_unwind(payload);
        }
    };
    let close_outcome = match outcome {
        JoinOutcome::Finished(result) => {
            result.map_err(|error| format!("the graceful close failed: {error:?}"))?
        }
        JoinOutcome::Failed(error) => {
            return Err(format!("the close task failed: {error}").into());
        }
        JoinOutcome::TimedOut => return Err("the graceful close never finished".into()),
    };
    check_equal(&close_outcome, &CloseOutcome::Flushed, "close outcome")?;

    assert_composed_wire(&frames)?;
    check_equal(&shared.expiries(), &0, "inactivity expiries delivered")?;
    expect_teardowns(&teardowns, 1).await
}
