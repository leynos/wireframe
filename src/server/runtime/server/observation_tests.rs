//! Coverage for supervisor terminal observation.

use std::{error::Error as _, future::pending, io, net::SocketAddr, sync::Arc, time::Duration};

#[cfg(feature = "metrics")]
use metrics::with_local_recorder;
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    runtime::Builder,
    sync::{Notify, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::{codec::Framed, sync::CancellationToken};
use tracing_test::traced_test;
#[cfg(feature = "metrics")]
use wireframe_testing::ObservabilityHandle;
use wireframe_testing::{encode_frame, unused_listener, wait_for_server_readiness};

use super::{ServerError, ServerShutdown, observe_supervisor_termination};
#[cfg(feature = "metrics")]
use crate::metrics::SERVER_SUPERVISOR_ABNORMAL_TERMINATIONS;
use crate::{
    app::{Envelope, ResponseHandler, WireframeApp},
    close::DrainSignal,
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
    server::{ServerTerminal, WireframeServer},
};

/// Panics after yielding so the supervisor observer receives a join failure.
async fn panic_supervisor() -> Result<(), ServerError> {
    tokio::task::yield_now().await;
    panic!("supervisor test panic");
}

/// Runs a panicking supervisor through the terminal observation path.
async fn panicking_supervisor_outcome() -> Result<(), ServerError> {
    let supervisor = tokio::spawn(panic_supervisor());
    observe_supervisor_outcome(supervisor).await
}

/// Runs an aborted supervisor through the terminal observation path.
async fn cancelled_supervisor_outcome() -> Result<(), ServerError> {
    let supervisor = tokio::spawn(pending::<Result<(), ServerError>>());
    supervisor.abort();
    observe_supervisor_outcome(supervisor).await
}

/// Runs a supervisor returning a typed failure through terminal observation.
async fn failed_supervisor_outcome() -> Result<(), ServerError> {
    let supervisor = tokio::spawn(async {
        Err(ServerError::Accept(io::Error::other(
            "synthetic accept failure",
        )))
    });
    observe_supervisor_outcome(supervisor).await
}

/// Observes one supervisor task and awaits the public terminal result.
async fn observe_supervisor_outcome(
    supervisor: JoinHandle<Result<(), ServerError>>,
) -> Result<(), ServerError> {
    let (terminal_tx, terminal_rx) = watch::channel(None);
    observe_supervisor_termination(supervisor, terminal_tx).await;

    ServerShutdown::new(
        CancellationToken::new(),
        DrainSignal::default(),
        terminal_rx,
    )
    .drained()
    .await
}

/// Builds the current-thread runtime used by synchronous observability tests.
fn observation_runtime() -> io::Result<tokio::runtime::Runtime> {
    Builder::new_current_thread().enable_all().build()
}

/// Checks the typed abnormal outcome and returns it for source-chain checks.
fn require_abnormal_termination(
    result: Result<(), ServerError>,
    expected_message: &str,
) -> io::Result<ServerError> {
    match result {
        Err(error)
            if matches!(
                &error,
                ServerError::AbnormalTermination { message, .. }
                    if message.contains(expected_message)
            ) =>
        {
            Ok(error)
        }
        Err(error) => Err(io::Error::other(format!(
            "unexpected supervisor error: {error}"
        ))),
        Ok(()) => Err(io::Error::other(
            "failed supervisor unexpectedly completed cleanly",
        )),
    }
}

#[traced_test]
#[test]
fn panicking_supervisor_reports_terminal_error_and_observability() {
    #[cfg(feature = "metrics")]
    let mut observability = ObservabilityHandle::new();
    let runtime = observation_runtime().expect("build current-thread runtime");
    #[cfg(feature = "metrics")]
    let result = with_local_recorder(observability.recorder(), || {
        runtime.block_on(panicking_supervisor_outcome())
    });
    #[cfg(not(feature = "metrics"))]
    let result = runtime.block_on(panicking_supervisor_outcome());

    let _error = require_abnormal_termination(result, "supervisor test panic")
        .expect("expected abnormal termination");
    #[cfg(feature = "metrics")]
    {
        observability.snapshot();
        observability
            .assert_counter(SERVER_SUPERVISOR_ABNORMAL_TERMINATIONS, [], 1)
            .expect("abnormal termination metric missing");
    }
    logs_assert(|lines: &[&str]| {
        lines
            .iter()
            .any(|line| {
                line.contains("server_supervisor_abnormal_termination")
                    && line.contains("supervisor test panic")
            })
            .then_some(())
            .ok_or_else(|| "abnormal termination trace event missing".to_owned())
    });
}

#[traced_test]
#[test]
fn cancelled_supervisor_reports_error_without_abnormal_termination_metric() {
    #[cfg(feature = "metrics")]
    let mut observability = ObservabilityHandle::new();
    let runtime = observation_runtime().expect("build current-thread runtime");
    #[cfg(feature = "metrics")]
    let result = with_local_recorder(observability.recorder(), || {
        runtime.block_on(cancelled_supervisor_outcome())
    });
    #[cfg(not(feature = "metrics"))]
    let result = runtime.block_on(cancelled_supervisor_outcome());

    let _error =
        require_abnormal_termination(result, "cancelled").expect("expected abnormal termination");
    #[cfg(feature = "metrics")]
    {
        observability.snapshot();
        observability
            .assert_counter(SERVER_SUPERVISOR_ABNORMAL_TERMINATIONS, [], 0)
            .expect("cancelled supervisor incremented the abnormal termination metric");
    }
    logs_assert(|lines: &[&str]| {
        let has_cancellation_event = lines
            .iter()
            .any(|line| line.contains("server_supervisor_cancelled"));
        let has_abnormal_termination_event = lines
            .iter()
            .any(|line| line.contains("server_supervisor_abnormal_termination"));

        (has_cancellation_event && !has_abnormal_termination_event)
            .then_some(())
            .ok_or_else(|| "supervisor cancellation event classification was incorrect".to_owned())
    });
}

#[test]
fn returned_supervisor_error_is_preserved_as_the_abnormal_error_source() {
    let error = require_abnormal_termination(
        observation_runtime()
            .expect("build current-thread runtime")
            .block_on(failed_supervisor_outcome()),
        "accept error: synthetic accept failure",
    )
    .expect("expected abnormal termination");
    let source = error
        .source()
        .expect("returned error source must be retained");
    assert_eq!(
        source.to_string(),
        "accept error: synthetic accept failure",
        "source.to_string() should equal \"accept error: synthetic accept failure\""
    );
    assert_eq!(
        source
            .source()
            .expect("underlying I/O error must remain in the source chain")
            .to_string(),
        "synthetic accept failure",
        "source .source() .expect(\"underlying I/O error must remain in the source chain\") \
         .to_string() should equal \"synthetic accept failure\""
    );
}

/// Route whose parked handler keeps a streamed response in flight.
const HELD_ROUTE: u32 = 62;
/// Payload the parked handler answers with.
const REPLY: u8 = 4;
/// Maximum frame length used by the transport.
const MAX_FRAME_LENGTH: usize = 2048;
/// Upper bound for the handler to report that it started.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for the published terminal outcome after release.
const TERMINAL_TIMEOUT: Duration = Duration::from_secs(5);
/// Window used to show that the terminal outcome has not resolved yet.
const NOT_YET: Duration = Duration::from_millis(100);

/// Result type for the drain test, which mixes crate and helper errors.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Application type shared by the request builder and the server under test.
type TestApp = WireframeApp<BincodeSerializer, (), Envelope>;
/// Client stream type for the length-delimited transport used here.
type HeldClient = Framed<TcpStream, <LengthDelimitedFrameCodec as FrameCodec>::Decoder>;

/// Handle a request with a stream that stalls after its first frame.
fn held_handler(started: Arc<Notify>, release: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let handler_started = Arc::clone(&started);
        let handler_release = Arc::clone(&release);
        Box::pin(async move {
            let stream: FrameStream<Envelope, ()> = Box::pin(async_stream::try_stream! {
                yield Envelope::new(HELD_ROUTE, None, vec![REPLY]);
                handler_started.notify_one();
                handler_release.notified().await;
                yield Envelope::new(HELD_ROUTE, None, vec![REPLY + 1]);
            });
            Response::Stream(stream)
        })
    })
}

/// Build an application whose only route parks until the test releases it.
fn held_app(started: Arc<Notify>, release: Arc<Notify>) -> TestResult<TestApp> {
    Ok(TestApp::default().route_response(HELD_ROUTE, held_handler(started, release))?)
}

/// Encode an empty request for `route` in the transport's frame format.
fn build_request(route: u32) -> TestResult<Vec<u8>> {
    let encoded = BincodeSerializer.serialize(&Envelope::new(route, Some(7), Vec::new()))?;
    let mut codec = TestApp::default().length_codec();
    Ok(encode_frame(&mut codec, encoded)?)
}

/// Connect, send the held request, and wait for its handler to start.
async fn park_request(addr: SocketAddr, started: &Arc<Notify>) -> TestResult<HeldClient> {
    let stream = TcpStream::connect(addr)
        .await
        .map_err(|error| io::Error::other(format!("connect to {addr} failed: {error}")))?;
    let mut client = Framed::new(
        stream,
        LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH).decoder(),
    );
    client
        .get_mut()
        .write_all(&build_request(HELD_ROUTE)?)
        .await
        .map_err(|error| io::Error::other(format!("sending the held request failed: {error}")))?;
    timeout(START_TIMEOUT, started.notified())
        .await
        .map_err(|_| io::Error::other("the handler never started for the held request"))?;
    Ok(client)
}

/// Wait until the observer publishes the terminal outcome.
async fn await_terminal(
    terminal: &mut watch::Receiver<Option<ServerTerminal>>,
) -> TestResult<ServerTerminal> {
    loop {
        if let Some(outcome) = terminal.borrow_and_update().clone() {
            return Ok(outcome);
        }
        terminal
            .changed()
            .await
            .map_err(|_| io::Error::other("the terminal observer ended without an outcome"))?;
    }
}

/// Require that no terminal outcome has been published yet.
async fn ensure_terminal_pending(
    terminal: &mut watch::Receiver<Option<ServerTerminal>>,
) -> TestResult {
    match timeout(NOT_YET, terminal.changed()).await {
        Err(_) => Ok(()),
        Ok(Ok(())) => Err(io::Error::other(
            "the terminal outcome resolved while the request was still in flight",
        )
        .into()),
        Ok(Err(_)) => {
            Err(io::Error::other("the terminal observer ended without an outcome").into())
        }
    }
}

/// Dropping the final control publishes a clean outcome after the drain.
///
/// The receiver retains only the terminal watch channel, so it does not act as
/// a control: the drop above is what requests shutdown, and the observed
/// outcome is the same one `drained()` reads.
#[tokio::test]
async fn dropping_the_last_control_publishes_a_clean_terminal_outcome_after_the_drain() -> TestResult
{
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = held_app(Arc::clone(&started), Arc::clone(&release))?;
    let listener = unused_listener()?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .bind_existing_listener(listener)?;
    let addr = server.local_addr().ok_or("server local address missing")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let control = server.ready_signal(ready_tx).spawn().await?;
    let mut terminal = control.terminal_receiver();
    wait_for_server_readiness(ready_rx).await?;

    let _client = park_request(addr, &started).await?;
    drop(control);
    ensure_terminal_pending(&mut terminal).await?;

    release.notify_one();
    let outcome = timeout(TERMINAL_TIMEOUT, await_terminal(&mut terminal))
        .await
        .map_err(|_| io::Error::other("the terminal outcome did not arrive after the drain"))??;
    match outcome {
        ServerTerminal::Clean => Ok(()),
        other => Err(
            io::Error::other(format!("expected a clean terminal outcome, got {other:?}")).into(),
        ),
    }
}
