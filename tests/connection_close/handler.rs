//! A handler closes the connection it is answering.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::rstest;
use tokio::{
    net::TcpStream,
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    close::CloseMode,
    correlation::CorrelatableFrame,
    response::{FrameStream, Response},
};
use wireframe_testing::TestResult;

use super::{
    FAREWELL,
    FAREWELL_ROUTE,
    farewell_handler,
    stalled_peer::{MAX_FRAME_LENGTH, connect_stalled_client, queue_unreadable_push},
    support::{
        self,
        CloseFixture,
        DRAIN_DEADLINE,
        EVENT_TIMEOUT,
        decode_reply,
        expect_end_of_stream,
        only_connection,
        read_reply,
        send_request,
        spawn_server,
        stop,
    },
};

/// Serve `app`, send one farewell request, and expect a close after its reply.
///
/// The peer reads the reply and then the end of the stream, and teardown runs
/// once. With nothing else queued, a graceful and an immediate close after the
/// reply look the same to the peer.
async fn assert_farewell_closes(fixture: &CloseFixture, app: WireframeApp) -> TestResult {
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;

    send_request(&mut client, FAREWELL_ROUTE, b"").await?;

    if read_reply(&mut client).await? != FAREWELL {
        return Err("the peer should read the reply before the close".into());
    }
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}

/// A handler closes its own connection after its reply.
#[rstest]
#[case::graceful(CloseMode::graceful(DRAIN_DEADLINE))]
#[case::immediate(CloseMode::Immediate)]
#[tokio::test]
async fn a_handler_closes_its_own_connection_after_its_reply(
    #[case] mode: CloseMode,
) -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let routed = app.route_response(FAREWELL_ROUTE, farewell_handler(mode))?;
    assert_farewell_closes(&fixture, routed).await
}

/// An immediate reply-close stops the request buffered behind it.
///
/// Both requests are sent before the first reply is read, so the second is
/// already buffered when the handler's immediate close is recorded. The peer
/// must read the first reply and then the end of the stream: serving the
/// buffered request would answer a connection the close has already ended.
#[tokio::test]
async fn an_immediate_reply_close_stops_the_buffered_request() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let routed = app.route_response(FAREWELL_ROUTE, farewell_handler(CloseMode::Immediate))?;
    let (addr, shutdown) = spawn_server(routed).await?;
    let mut client = TcpStream::connect(addr).await?;

    send_request(&mut client, FAREWELL_ROUTE, b"").await?;
    send_request(&mut client, FAREWELL_ROUTE, b"").await?;

    if read_reply(&mut client).await? != FAREWELL {
        return Err("the peer should read the first reply before the close".into());
    }
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}

/// A fallback handler closes the connection after its reply.
///
/// No route is registered, so the buffered dispatch reaches the application's
/// fallback. Its `Response::close_after` must be delivered like any other
/// reply.
#[rstest]
#[case::graceful(CloseMode::graceful(DRAIN_DEADLINE))]
#[case::immediate(CloseMode::Immediate)]
#[tokio::test]
async fn a_fallback_handler_closes_the_connection_after_its_reply(
    #[case] mode: CloseMode,
) -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    assert_farewell_closes(&fixture, app.fallback(farewell_handler(mode))).await
}

/// A handler that replies and asks for a short graceful close once released.
fn deadline_bound_handler(
    entered: Arc<Notify>,
    release: Arc<Notify>,
    deadline: Duration,
) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let correlation = request.correlation_id();
        let handler_entered = Arc::clone(&entered);
        let handler_release = Arc::clone(&release);
        Box::pin(async move {
            handler_entered.notify_one();
            handler_release.notified().await;
            Response::Single(Envelope::new(
                FAREWELL_ROUTE,
                correlation,
                FAREWELL.to_vec(),
            ))
            .close_after(CloseMode::graceful(deadline))
        })
    })
}

/// A blocked push cannot hold a handler's close past its deadline.
///
/// The handler returns a graceful close while a push write has stalled on a
/// peer that stopped reading. The deadline starts when the handler returns, so
/// the connection must end within it rather than waiting for the write to
/// drain.
#[tokio::test]
async fn a_blocked_push_cannot_outlive_the_handler_close_deadline() -> TestResult {
    /// Deadline the handler asks its connection to honour.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let handler = deadline_bound_handler(Arc::clone(&entered), Arc::clone(&release), DEADLINE);
    let (addr, shutdown) = spawn_server(app.route_response(FAREWELL_ROUTE, handler)?).await?;
    let mut client = connect_stalled_client(addr).await?;

    send_request(&mut client, FAREWELL_ROUTE, b"").await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "the farewell handler never started")?;
    queue_unreadable_push(&fixture, &client).await?;

    release.notify_one();
    timeout(DEADLINE + SLACK, fixture.expect_teardowns(1))
        .await
        .map_err(|_| "a blocked push held the handler's close past its deadline")??;

    drop(client);
    stop(&shutdown).await
}

/// Signal `entered`, wait for `release`, then reply and close gracefully.
async fn gated_farewell(
    correlation: Option<u64>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> Response<Envelope, ()> {
    entered.notify_one();
    release.notified().await;
    Response::Single(Envelope::new(
        FAREWELL_ROUTE,
        correlation,
        FAREWELL.to_vec(),
    ))
    .close_after(CloseMode::graceful(DRAIN_DEADLINE))
}

/// Build a handler that holds its reply until the test releases it.
///
/// The pause is what lets a test queue a push while the handler is running,
/// so the push is known to precede the close the handler asks for.
fn gated_farewell_handler(entered: Arc<Notify>, release: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        Box::pin(gated_farewell(
            request.correlation_id(),
            Arc::clone(&entered),
            Arc::clone(&release),
        ))
    })
}

/// Frame pushed while the farewell handler is running.
const NOTICE: &[u8] = b"notice";

/// A graceful close requested by a handler still writes pushes queued before it.
#[tokio::test]
async fn a_handler_requested_graceful_close_writes_pushes_already_queued() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let handler = gated_farewell_handler(Arc::clone(&entered), Arc::clone(&release));
    let (addr, shutdown) = spawn_server(app.route_response(FAREWELL_ROUTE, handler)?).await?;
    let mut client = TcpStream::connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;

    send_request(&mut client, FAREWELL_ROUTE, b"").await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "the farewell handler never started")?;
    handle
        .push_low_priority(Bytes::from_static(NOTICE))
        .await
        .map_err(|error| format!("the push should be accepted: {error:?}"))?;
    release.notify_one();

    // The push and the reply race for the wire while the handler runs, so the
    // peer may read them in either order; both must arrive before the close.
    let mut kinds = Vec::with_capacity(2);
    for _ in 0..2 {
        let frame = timeout(EVENT_TIMEOUT, support::read_frame(&mut client))
            .await
            .map_err(|_| "a frame accepted before the close was not written")??;
        if frame == NOTICE {
            kinds.push("push");
        } else if decode_reply(&frame)? == FAREWELL {
            kinds.push("reply");
        } else {
            return Err(format!("peer read an unexpected frame: {frame:?}").into());
        }
    }
    kinds.sort_unstable();
    if kinds != ["push", "reply"] {
        return Err(format!("peer should read one push and one reply, read {kinds:?}").into());
    }
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await
}

/// A graceful deadline also bounds a streamed reply that stops yielding.
///
/// The reply never produces a frame, so only the deadline the handler stated
/// can end it. The connection must close once that deadline has passed.
#[tokio::test]
async fn a_graceful_deadline_bounds_a_reply_that_never_yields() -> TestResult {
    /// Deadline the handler gives its own close.
    const DEADLINE: Duration = Duration::from_millis(300);
    let (fixture, app) = CloseFixture::new()?;
    let handler: ResponseHandler<Envelope> = Arc::new(|_request: &Envelope, _| {
        Box::pin(async {
            let never: FrameStream<Envelope, ()> = Box::pin(futures::stream::pending());
            Response::Stream(never).close_after(CloseMode::graceful(DEADLINE))
        })
    });
    let (addr, shutdown) = spawn_server(app.route_response(FAREWELL_ROUTE, handler)?).await?;
    let mut client = TcpStream::connect(addr).await?;

    let started = Instant::now();
    send_request(&mut client, FAREWELL_ROUTE, b"").await?;
    expect_end_of_stream(&mut client).await?;

    if started.elapsed() < DEADLINE {
        return Err("the reply should keep the whole deadline before it is abandoned".into());
    }
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}
