//! A typed protocol error raised by a streamed reply reaches `handle_error`.
//!
//! A protocol may declare any `ProtocolError` type. These scenarios install
//! one with a non-unit error on a real server connection and fix what the
//! error hook observes: the exact value a `route_fallible_response` handler raised,
//! after the frames that preceded it, and nothing at all when the handler
//! raises a type the protocol does not declare.

use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use rstest::rstest;
use tokio::{io::AsyncWriteExt, sync::oneshot};
use tokio_util::codec::Framed;
use wireframe::{
    WireframeError,
    app::{Envelope, ResponseHandler},
    codec::FrameCodec,
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
};
use wireframe_testing::TestResult;

use super::harness::{
    ROUTE,
    TestApp,
    await_connection_end,
    build_request,
    client_codec,
    ended_notifier,
    ensure,
    next_frame,
    start_server,
};

/// Typed error the protocol under test declares.
#[derive(Clone, Debug, PartialEq, Eq)]
enum QueryError {
    /// The query was cancelled before its result set completed.
    Cancelled,
    /// A row exceeded the frame budget by the recorded number of bytes.
    RowTooLarge { bytes: usize },
}

/// What the protocol observed, in the order it observed it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Observed {
    /// `handle_error` received this typed value.
    Error(QueryError),
    /// `on_command_end` ran.
    CommandEnd,
}

/// Shared record of the protocol's observations.
type ObservedLog = Arc<Mutex<Vec<Observed>>>;

/// Protocol whose error type is not `()`.
struct QueryProtocol {
    /// Record the hooks append to.
    log: ObservedLog,
}

impl QueryProtocol {
    /// Append one observation to the shared record.
    fn record(&self, observed: Observed) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(observed);
    }
}

impl WireframeProtocol for QueryProtocol {
    type Frame = Bytes;
    type ProtocolError = QueryError;

    fn handle_error(&self, error: QueryError, _ctx: &mut ConnectionContext) {
        self.record(Observed::Error(error));
    }

    fn on_command_end(&self, _ctx: &mut ConnectionContext) { self.record(Observed::CommandEnd); }
}

/// Handler that streams one frame and then fails with `error`.
fn failing_after_one_frame<PE>(error: PE) -> ResponseHandler<Envelope, PE>
where
    PE: Clone + Send + Sync + 'static,
{
    Arc::new(move |_request: &Envelope, _| {
        let raised = error.clone();
        Box::pin(async move {
            let stream: FrameStream<Envelope, PE> = Box::pin(futures::stream::iter(vec![
                Ok(Envelope::new(ROUTE, None, vec![1])),
                Err(WireframeError::Protocol(raised)),
            ]));
            Response::Stream(stream)
        })
    })
}

/// Serve one request with `handler` and return what the protocol observed.
///
/// The client reads the frame that precedes the failure, then waits for the
/// connection's teardown, which runs after the completion sequence. The
/// record is therefore complete when it is returned.
async fn observe_failed_stream<PE>(
    handler: ResponseHandler<Envelope, PE>,
) -> TestResult<Vec<Observed>>
where
    PE: std::fmt::Debug + Send + Sync + 'static,
{
    let log = ObservedLog::default();
    let (ended_tx, ended) = oneshot::channel();
    let app = TestApp::default()
        .route_fallible_response(ROUTE, handler)?
        .with_protocol(QueryProtocol {
            log: Arc::clone(&log),
        })
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(ended_notifier(ended_tx))?;
    let server = start_server(app).await?;

    let mut client = tokio::net::TcpStream::connect(server.addr).await?;
    client.write_all(&build_request(ROUTE)?).await?;
    let mut frames = Framed::new(client, client_codec().decoder());
    let _first = next_frame(&mut frames).await?;
    // A failed stream stops the connection, so teardown follows without the
    // client closing first.
    await_connection_end(ended).await?;
    drop(frames);
    server.stop().await?;

    let observed = log.lock().unwrap_or_else(PoisonError::into_inner).clone();
    Ok(observed)
}

/// The error hook receives the typed value the streamed reply raised.
#[rstest]
#[case::unit_variant(QueryError::Cancelled)]
#[case::payload_variant(QueryError::RowTooLarge { bytes: 4096 })]
#[tokio::test]
async fn handle_error_receives_the_typed_error_a_streamed_reply_raised(
    #[case] raised: QueryError,
) -> TestResult {
    let observed = observe_failed_stream(failing_after_one_frame(raised.clone())).await?;

    ensure(
        observed == vec![Observed::Error(raised), Observed::CommandEnd],
        format!("the error hook must receive the raised value, then command end: {observed:?}"),
    )
}

/// An error of a type the protocol does not declare never reaches the hook.
///
/// Routes and the protocol are registered independently, so the mismatch is
/// only detectable at run time. The command still completes.
#[tokio::test]
async fn an_undeclared_error_type_skips_the_error_hook() -> TestResult {
    let observed = observe_failed_stream(failing_after_one_frame("undeclared")).await?;

    ensure(
        observed == vec![Observed::CommandEnd],
        format!("an undeclared error type must skip the error hook: {observed:?}"),
    )
}
