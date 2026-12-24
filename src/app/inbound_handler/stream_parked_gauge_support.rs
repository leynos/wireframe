//! Setup shared by the parked-gauge scenarios.
//!
//! A scenario needs the same application, handlers and paired connections;
//! the pieces live here so each scenario reads as the ending it drives and
//! the scheduler stays small enough to review.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, resume_unwind},
};

use futures::FutureExt as _;
use wireframe::test_helpers::JoinOutcome;

use super::{super::watch_support::run_setup, *};
use crate::{session::SessionRegistry, test_helpers::ServerTaskGuard, testkit::TestError};

/// What a streaming handler does once its body is released.
#[derive(Clone, Copy)]
pub(super) enum AfterRelease {
    /// Drain the body and answer, which is the ordinary ending.
    Reply,
    /// Unwind through the connection task, which is the ending under test.
    Panic,
}

/// Read a body to its end and answer it, failing if the peer truncated it.
pub(super) async fn answer_body(body: &mut RequestBodyStream) -> Option<Bytes> {
    while let Some(item) = body.next().await {
        item.ok()?;
    }
    Some(Bytes::from_static(b"live"))
}

/// Handler that holds the dispatch slot until released, then does `finish`.
///
/// Both endings share their whole setup: the handler signals that it started,
/// waits for the release, and only then behaves differently. Keeping the shared
/// part in one function is what lets each ending read as the one line that
/// distinguishes it.
pub(super) fn holding_handler(
    started: Arc<Notify>,
    release: Arc<Notify>,
    finish: AfterRelease,
) -> StreamingHandler {
    Arc::new(
        move |_parts: RequestParts, mut body: RequestBodyStream, _| {
            let start_signal = Arc::clone(&started);
            let release_signal = Arc::clone(&release);
            Box::pin(async move {
                start_signal.notify_one();
                release_signal.notified().await;
                match finish {
                    AfterRelease::Reply => answer_body(&mut body).await,
                    AfterRelease::Panic => panic!("the streaming handler panicked"),
                }
            })
        },
    )
}

/// Reply handler for the parked route that holds one reply until released.
///
/// The drain answers parked messages one at a time, so holding the first reply
/// back freezes the gauge at the count the drain has already removed.
pub(super) fn parked_reply(gated: Arc<Notify>, release: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let is_gated = request.payload_bytes() == GATED_PAYLOAD;
        let gated_signal = Arc::clone(&gated);
        let release_signal = Arc::clone(&release);
        Box::pin(async move {
            if is_gated {
                gated_signal.notify_one();
                release_signal.notified().await;
            }
            Response::Single(Envelope::new(PARKED_ROUTE, None, b"done".to_vec()))
        })
    })
}

/// Build the two-route application an ending drives.
pub(super) fn scenario_app(
    handler: StreamingHandler,
    gated: Arc<Notify>,
    release: Arc<Notify>,
) -> TestResult<App> {
    WireframeApp::new()
        .map(|app| app.with_message_assembler(TestAssembler))
        .and_then(|app| app.streaming_route(LIVE_ROUTE, handler))
        .and_then(|app| app.route_response(PARKED_ROUTE, parked_reply(gated, release)))
        .map_err(|error| TestError::Msg(format!("build the application: {error}")))
}

/// Park one complete message behind the live body.
pub(super) async fn park_one(client: &mut Client, key: u64, body: &[u8]) -> TestResult {
    send_complete(client, PARKED_ROUTE, key, body).await
}

/// One connection under test, with two messages parked behind a live body.
pub(super) struct Paired {
    /// Client end of the connection under test.
    pub(super) client: Client,
    /// Task driving it, guarded so an ending can abort or await it.
    pub(super) connection: ServerTaskGuard<io::Result<()>>,
    /// Frees the live handler when notified.
    pub(super) release: Arc<Notify>,
    /// Signalled when the drain reaches the gated parked reply.
    pub(super) gated: Arc<Notify>,
    /// Frees the gated parked reply when notified.
    pub(super) gate_release: Arc<Notify>,
    /// Registry the connection publishes its handle to.
    pub(super) registry: Arc<SessionRegistry<Bytes>>,
}

/// How a scenario expects its paired connection to end.
#[derive(Clone, Copy)]
pub(super) enum PairedEnding {
    /// The connection finishes normally within the step wait.
    Join,
    /// The scenario cancels the connection task and awaits it.
    Abort,
    /// A handler panic ends the connection task.
    HandlerPanic,
}

impl Paired {
    /// Run `body` against the pair, then reap the connection with `ending`.
    ///
    /// A body error or panic aborts and awaits the connection task before
    /// being propagated, so no path drops the guard without awaiting it.
    ///
    /// # Errors
    ///
    /// Returns the body's error, the connection task's panic or I/O error, or
    /// an error when the ending does not match what the connection did.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the connection task is aborted and
    /// awaited.
    pub(super) async fn run<R, F>(mut self, ending: PairedEnding, body: F) -> TestResult<R>
    where
        F: AsyncFnOnce(&mut Self) -> TestResult<R>,
    {
        let outcome = AssertUnwindSafe(async { body(&mut self).await })
            .catch_unwind()
            .await;
        let connection = self.connection;
        settle_outcome(outcome, connection, |guard, value| async move {
            finish_paired(ending, guard).await?;
            Ok(value)
        })
        .await
    }
}

/// Settle a guarded body against `connection`, aborting and awaiting it before
/// propagating a body error or panic.
async fn settle_outcome<T, R, S, SFut>(
    outcome: Result<TestResult<T>, Box<dyn std::any::Any + Send>>,
    connection: ServerTaskGuard<io::Result<()>>,
    on_success: S,
) -> TestResult<R>
where
    S: FnOnce(ServerTaskGuard<io::Result<()>>, T) -> SFut,
    SFut: Future<Output = TestResult<R>>,
{
    match outcome {
        Ok(Ok(value)) => on_success(connection, value).await,
        Ok(Err(error)) => {
            let _cleanup = connection.abort_and_join().await;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = connection.abort_and_join().await;
            resume_unwind(payload)
        }
    }
}

/// Reap the paired connection according to how the scenario expects it to end.
async fn finish_paired(
    ending: PairedEnding,
    connection: ServerTaskGuard<io::Result<()>>,
) -> TestResult {
    match ending {
        PairedEnding::Join => settle_connection(STEP_WAIT, connection).await,
        PairedEnding::Abort => abort_paired(connection).await,
        PairedEnding::HandlerPanic => join_handler_panic(connection).await,
    }
}

/// Abort and await the connection, requiring that the task was running.
async fn abort_paired(connection: ServerTaskGuard<io::Result<()>>) -> TestResult {
    match connection.abort_and_join().await {
        Ok(None) => Ok(()),
        Ok(Some(Ok(()))) => Err("the connection task must end because it was cancelled".into()),
        Ok(Some(Err(error))) => Err(error.into()),
        Err(error) => Err(error.into()),
    }
}

/// Join the connection, requiring that a handler panic ended its task.
async fn join_handler_panic(connection: ServerTaskGuard<io::Result<()>>) -> TestResult {
    match connection.join_within(STEP_WAIT).await {
        JoinOutcome::Failed(error) if error.is_panic() => Ok(()),
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::Finished(result) => {
            result?;
            Err("the handler panic must end the connection task".into())
        }
        JoinOutcome::TimedOut => Err("the connection task did not finish within STEP_WAIT".into()),
    }
}

/// Spawn the connection under test and park two messages behind its body.
///
/// `finish` selects what the live handler does when it is released, so the
/// panic ending shares this setup rather than repeating it.
pub(super) async fn parked_pair(finish: AfterRelease) -> TestResult<Paired> {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gated = Arc::new(Notify::new());
    let gate_release = Arc::new(Notify::new());
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app = scenario_app(
        holding_handler(Arc::clone(&started), Arc::clone(&release), finish),
        Arc::clone(&gated),
        Arc::clone(&gate_release),
    )?
    .with_session_registry(Arc::clone(&registry));
    let spawned = spawn_connection(app).await?;
    let (Scenario { client, connection }, ()) = run_setup(spawned, async |scenario| {
        open_body(&mut scenario.client, LIVE_ROUTE, LIVE_KEY, &started).await?;
        park_one(&mut scenario.client, FIRST_KEY, GATED_PAYLOAD).await?;
        park_one(&mut scenario.client, SECOND_KEY, SECOND_PAYLOAD).await
    })
    .await?;
    Ok(Paired {
        client,
        connection,
        release,
        gated,
        gate_release,
        registry,
    })
}

/// Free the live body and read its reply, stopping when the drain starts.
///
/// The drain pops the gated message first and holds its reply, which is what
/// makes the intermediate parked count observable.
pub(super) async fn answer_live_body(paired: &mut Paired) -> TestResult {
    paired.release.notify_one();
    send_request(
        &mut paired.client,
        LIVE_ROUTE,
        &continuation_frame_payload(LIVE_KEY.into(), 1.into(), b"end", true)?,
    )
    .await?;
    ensure(
        read_reply(&mut paired.client, "the live reply").await? == b"live".to_vec(),
        "the live body must be answered before the parked messages",
    )?;
    bounded_for(
        STEP_WAIT,
        "the drain reaching its first reply",
        paired.gated.notified(),
    )
    .await
}

/// Release the gated reply and read both parked replies.
pub(super) async fn answer_parked_pair(paired: &mut Paired) -> TestResult {
    paired.gate_release.notify_one();
    ensure(
        read_reply(&mut paired.client, "the first parked reply").await? == b"done".to_vec(),
        "the gated parked message must be answered once released",
    )?;
    ensure(
        read_reply(&mut paired.client, "the second parked reply").await? == b"done".to_vec(),
        "the second parked message must be answered",
    )
}

/// A second connection kept alive with one message parked.
///
/// Its parked count is the baseline every scenario measures against. Without
/// it, an extra release on the connection under test would take the gauge to
/// zero, which is where a gauge saturates: the mistake would be invisible. The
/// connection is held for the rest of the scenario and reaped explicitly by
/// [`Self::reap`], because dropping it would end the connection and release
/// the sentinel's count.
pub(super) struct Sentinel {
    /// The parked connection, reaped after the body finishes.
    connection: Scenario,
    /// Live handler's start signal, held so the body stays open.
    _started: Arc<Notify>,
    /// Release signal, deliberately never notified.
    _release: Arc<Notify>,
}

impl Sentinel {
    /// Run `body` while the sentinel stays parked, then reap the sentinel.
    ///
    /// # Errors
    ///
    /// Returns the body's error, or the sentinel connection's panic or I/O
    /// error after a clean body.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the sentinel connection is aborted and
    /// awaited.
    pub(super) async fn run<R, F, Fut>(self, body: F) -> TestResult<R>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = TestResult<R>>,
    {
        let Self {
            connection:
                Scenario {
                    connection: sentinel,
                    ..
                },
            _started,
            _release,
        } = self;
        let outcome = AssertUnwindSafe(async { body().await })
            .catch_unwind()
            .await;
        settle_outcome(outcome, sentinel, |guard, value| async move {
            reap_connection(guard).await?;
            Ok(value)
        })
        .await
    }
}

/// Abort and await the sentinel connection and surface its I/O result.
async fn reap_connection(connection: ServerTaskGuard<io::Result<()>>) -> TestResult<()> {
    match connection.abort_and_join().await {
        Ok(None | Some(Ok(()))) => Ok(()),
        Ok(Some(Err(error))) => Err(error.into()),
        Err(error) => Err(error.into()),
    }
}

/// Spawn the sentinel connection and park one message on it.
pub(super) async fn parked_sentinel() -> TestResult<Sentinel> {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = scenario_app(
        holding_handler(
            Arc::clone(&started),
            Arc::clone(&release),
            AfterRelease::Reply,
        ),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    )?;
    let spawned = spawn_connection(app).await?;
    let (connection, ()) = run_setup(spawned, async |scenario| {
        open_body(
            &mut scenario.client,
            LIVE_ROUTE,
            SENTINEL_LIVE_KEY,
            &started,
        )
        .await?;
        park_one(&mut scenario.client, SENTINEL_PARKED_KEY, b"sentinel").await
    })
    .await?;
    Ok(Sentinel {
        connection,
        _started: started,
        _release: release,
    })
}
