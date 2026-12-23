//! Where a close and an overdue expiry meet work that has already started.
//!
//! A close recorded by awaited work is carried out at the next boundary, before
//! the deadline is judged, and an expiry that falls due while awaited work runs
//! is judged before the connection starts more of that work. These cases drive
//! prepared connections on a paused clock so both boundaries are exact.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::AsyncWriteExt,
    sync::Notify,
    time::{sleep, timeout},
};
use wireframe::{
    app::{Envelope, ResponseHandler, StreamingHandler},
    close::CloseMode,
    correlation::CorrelatableFrame,
    hooks::ConnectionContext,
    inactivity::{ActivityRule, InactivityConfig, InactivityHandle},
    request::{RequestBodyStream, RequestParts},
    response::Response,
    test_helpers::TestAssembler,
};
use wireframe_testing::TestResult;

use super::buffered::{CHANNEL_CAPACITY, continuation_frame};
use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{
        Captured,
        Connection,
        ExpiryLog,
        InactivityApp,
        PERIOD,
        ROUTE,
        ScriptedProtocol,
    },
    streaming_support::{STREAMING_ROUTE, assembly_frame},
};

/// Close deadline a parked handler asks for.
const CLOSE_DEADLINE: Duration = Duration::from_secs(60);

/// Period just after the stalled-body bound, so the deadline passes while the
/// failed body's handler is still being awaited.
const STALLED_PERIOD: Duration = Duration::from_millis(30_050);

/// Read timeout long enough for the failed body's handler wait to span the
/// deadline.
const STALLED_READ_TIMEOUT_MS: u64 = 40_000;

/// Await `future`, bounding it so a stuck scenario fails instead of hanging.
async fn bounded<T>(step: &str, future: impl std::future::Future<Output = T>) -> TestResult<T> {
    timeout(Duration::from_hours(24), future)
        .await
        .map_err(|_| format!("{step} did not complete").into())
}

/// Streaming handler that signals it started and holds its body unread.
///
/// The body channel fills, so a later chunk cannot be admitted and the body
/// stalls until the connection gives up on it.
fn stalling_stream(started: Arc<Notify>) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, body: RequestBodyStream, _| {
        let start_signal = Arc::clone(&started);
        Box::pin(async move {
            start_signal.notify_one();
            let _unread = body;
            std::future::pending::<()>().await;
            None
        })
    })
}

/// Streaming handler that signals it started, then answers once released.
fn releasable_stream(started: Arc<Notify>, release: Arc<Notify>) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream, _| {
        let start_signal = Arc::clone(&started);
        let release_signal = Arc::clone(&release);
        Box::pin(async move {
            start_signal.notify_one();
            release_signal.notified().await;
            Some(Bytes::from_static(b"live"))
        })
    })
}

/// Parked handler that signals it started, then closes after being released.
fn closing_parked(entered: Arc<Notify>, release: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let entered_signal = Arc::clone(&entered);
        let release_signal = Arc::clone(&release);
        let correlation = request.correlation_id();
        Box::pin(async move {
            entered_signal.notify_one();
            release_signal.notified().await;
            Response::Single(Envelope::new(ROUTE, correlation, b"parked".to_vec()))
                .close_after(CloseMode::graceful(CLOSE_DEADLINE))
        })
    })
}

/// Parked handler that touches the connection's deadline before answering.
fn touching_parked(
    captured: Captured<InactivityHandle>,
    touches: Arc<AtomicUsize>,
) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let deadline = captured.clone();
        let touch_count = Arc::clone(&touches);
        let correlation = request.correlation_id();
        Box::pin(async move {
            if let Ok(handle) = deadline.get() {
                handle.touch();
                touch_count.fetch_add(1, Ordering::SeqCst);
            }
            Response::Single(Envelope::new(ROUTE, correlation, b"parked".to_vec()))
        })
    })
}

/// A connection whose live body stalls and whose parked handler would touch
/// the deadline.
struct StalledFixture {
    /// Connection driven by the case.
    connection: Connection,
    /// Expiries the scripted protocol observed.
    log: ExpiryLog,
    /// Times the parked handler touched the deadline.
    touches: Arc<AtomicUsize>,
    /// Signals that the stalled handler started.
    live_started: Arc<Notify>,
}

/// Prepare the two stalled-body boundary cases.
async fn stalled_fixture() -> TestResult<StalledFixture> {
    let captured = Captured::<InactivityHandle>::default();
    let touches = Arc::new(AtomicUsize::new(0));
    let protocol = ScriptedProtocol::new(&[], None).with_setup({
        let capture_slot = captured.clone();
        move |_handle, ctx: &ConnectionContext| {
            capture_slot.set(ctx.inactivity().cloned());
        }
    });
    let live_started = Arc::new(Notify::new());
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(STALLED_PERIOD).rearm_on(ActivityRule::Manual))
        .with_message_assembler(TestAssembler)
        .streaming_route(STREAMING_ROUTE, stalling_stream(Arc::clone(&live_started)))?
        .route_response(ROUTE, touching_parked(captured, Arc::clone(&touches)))?
        .with_protocol(protocol)
        .read_timeout_ms(STALLED_READ_TIMEOUT_MS);
    let connection = Connection::start(app).await?;
    Ok(StalledFixture {
        connection,
        log,
        touches,
        live_started,
    })
}

/// A close requested by parked work is carried out before a due expiry.
///
/// The parked handler records the close while the drain runs, and the deadline
/// falls due during that same drain. The close is carried out at the next
/// boundary; the expiry hook is never delivered.
#[tokio::test(start_paused = true)]
async fn a_close_requested_by_parked_work_wins_over_a_due_expiry() -> TestResult {
    let live_started = Arc::new(Notify::new());
    let live_release = Arc::new(Notify::new());
    let parked_entered = Arc::new(Notify::new());
    let parked_release = Arc::new(Notify::new());
    let protocol = ScriptedProtocol::new(&[], None);
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD).rearm_on(ActivityRule::Manual))
        .with_message_assembler(TestAssembler)
        .streaming_route(
            STREAMING_ROUTE,
            releasable_stream(Arc::clone(&live_started), Arc::clone(&live_release)),
        )?
        .route_response(
            ROUTE,
            closing_parked(Arc::clone(&parked_entered), Arc::clone(&parked_release)),
        )?
        .with_protocol(protocol);
    let connection = Connection::start(app).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The live body owns the slot; a complete request parks behind it.
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            bounded("the live handler starting", live_started.notified()).await?;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;
            live_release.notify_one();
            bounded("the parked handler entering", parked_entered.notified()).await?;

            // The deadline falls due while the parked handler is running.
            sleep(PERIOD + Duration::from_secs(1)).await;
            parked_release.notify_one();

            let (received, _closed_at) = peer.read_until_closed().await?;
            check(
                received
                    .windows(b"parked".len())
                    .any(|window| window == b"parked"),
                "the close must write the parked reply",
            )?;
            Ok(check_equal(
                &log.expiries().len(),
                &0,
                "expiries delivered",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// An expiry already overdue when a stalled body is failed is judged first.
///
/// The failed body's handler is awaited for forty seconds, so the deadline
/// passes during that wait. The parked handler would touch the handle and
/// postpone the deadline if it ran first; the expiry closes the connection
/// before the parked work starts.
#[tokio::test(start_paused = true)]
async fn an_overdue_expiry_is_judged_before_parked_work_after_a_stall() -> TestResult {
    let StalledFixture {
        connection,
        log,
        touches,
        live_started,
    } = stalled_fixture().await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The first frame and the continuations fill the body channel; the
            // next chunk cannot be admitted, and the body stalls until the
            // connection gives up on it thirty seconds later.
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            bounded("the stalled handler starting", live_started.notified()).await?;
            for sequence in 1..=CHANNEL_CAPACITY {
                peer.client
                    .write_all(&continuation_frame(1, sequence)?)
                    .await?;
            }
            // A complete request for the touching handler arrives after the
            // deadline but before the stalled body's failure finishes waiting,
            // so it is buffered rather than dispatched.
            sleep(STALLED_PERIOD + Duration::from_secs(5)).await;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;

            let (_received, closed_at) = peer.read_until_closed().await?;

            check_equal(&log.expiries().len(), &1, "expiries delivered")?;
            check_equal(&touches.load(Ordering::SeqCst), &0, "parked handler runs")?;
            Ok(check(
                closed_at >= STALLED_PERIOD,
                format!("closed after {closed_at:?}, before the overdue deadline"),
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// A request parked before a stall is not run after the body is failed.
///
/// The touching request parks behind the live body while the body is still
/// healthy, so it is not a frame the read path buffered. Failing the stalled
/// body then waits on its handler past the deadline. The overdue expiry is
/// judged before the parked queue can hand the request to a handler that
/// would touch the handle and replace the expired deadline.
#[tokio::test(start_paused = true)]
async fn an_expiry_overdue_after_a_stall_precedes_an_already_parked_request() -> TestResult {
    let StalledFixture {
        connection,
        log,
        touches,
        live_started,
    } = stalled_fixture().await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The live body starts, then a complete request for the touching
            // handler arrives while the body is still live, so it parks behind
            // the body. Filling the body's channel afterwards makes the
            // admission stall.
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            bounded("the stalled handler starting", live_started.notified()).await?;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;
            for sequence in 1..=CHANNEL_CAPACITY {
                peer.client
                    .write_all(&continuation_frame(1, sequence)?)
                    .await?;
            }

            let (_received, closed_at) = peer.read_until_closed().await?;

            check_equal(&log.expiries().len(), &1, "expiries delivered")?;
            check_equal(&touches.load(Ordering::SeqCst), &0, "parked handler runs")?;
            Ok(check(
                closed_at >= STALLED_PERIOD,
                format!("closed after {closed_at:?}, before the overdue deadline"),
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
