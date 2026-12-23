//! The accepted preamble reaches connection setup and route handlers.
//!
//! `carried.rs` proves protocol hooks read the preamble from their
//! `ConnectionContext`. These tests prove the same value reaches the two
//! application surfaces that receive a `ConnectionView` instead: the setup
//! callback, which builds per-connection state from it, and a real route
//! handler, which branches on it. Both drive TCP connections through
//! `WireframeServer`, and nothing passes the value through a global or a
//! task-local.

use std::sync::Arc;

use rstest::{fixture, rstest};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    time::timeout,
};
use wireframe::{
    app::{ConnectionView, Envelope, ResponseHandler, WireframeApp},
    response::Response,
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
};
use wireframe_testing::{TestResult, decode_frames};

use crate::support::{
    HotlinePreamble,
    OtherPreamble,
    ROUTE,
    SetupCounter,
    WAIT_LIMIT,
    connect_announcing,
    request_frame,
    wait_for_setups,
    with_running_stateful_server,
};

/// What connection setup learned from its own connection's preamble.
struct Negotiated {
    /// Client version the setup callback read from the view.
    client_version: Option<u16>,
    /// Whether setup was offered a preamble of a type the server never decoded.
    saw_unrelated_type: bool,
}

/// Application type whose connection state is built from the preamble.
type NegotiatedApp = WireframeApp<BincodeSerializer, Negotiated, Envelope>;

/// First client version the handler serves with the extended behaviour.
const EXTENDED_SINCE: u16 = 2;

/// Behaviour the route handler selects from its connection's preamble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    /// The connection announced no application preamble.
    Plain,
    /// The client announced a version older than [`EXTENDED_SINCE`].
    Legacy,
    /// The client announced [`EXTENDED_SINCE`] or newer.
    Extended,
}

impl Dialect {
    /// Choose the behaviour for a client that announced `version`.
    const fn for_version(version: Option<u16>) -> Self {
        match version {
            None => Self::Plain,
            Some(announced) if announced < EXTENDED_SINCE => Self::Legacy,
            Some(_) => Self::Extended,
        }
    }

    /// Return the reply field naming this behaviour.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Legacy => "legacy",
            Self::Extended => "extended",
        }
    }

    /// Parse one field written by [`Dialect::as_str`].
    fn parse(field: &str) -> TestResult<Self> {
        [Self::Plain, Self::Legacy, Self::Extended]
            .into_iter()
            .find(|dialect| dialect.as_str() == field)
            .ok_or_else(|| format!("unexpected dialect {field:?}").into())
    }
}

/// What one reply says its connection observed.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    /// Behaviour the route handler selected from its view's preamble.
    dialect: Dialect,
    /// Client version the route handler read from its view's preamble.
    handler: Option<u16>,
    /// Client version setup stored in the state the view lends.
    setup: Option<u16>,
    /// Whether setup or the handler saw a preamble of an unrelated type.
    saw_unrelated_type: bool,
}

/// Render an optional version as one field of the reply payload.
fn version_field(version: Option<u16>) -> String {
    version.map_or_else(|| String::from("none"), |value| value.to_string())
}

/// Parse one field written by [`version_field`].
fn parse_version(field: &str) -> TestResult<Option<u16>> {
    if field == "none" {
        return Ok(None);
    }
    Ok(Some(field.parse()?))
}

/// Reply with what this connection's view and setup state report.
///
/// The handler reads the preamble itself, so its answer does not depend on
/// setup having copied the value correctly, and it branches on the announced
/// version: the reply names the behaviour that version selected.
fn report_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection: ConnectionView<'_>| {
        Box::pin(async move {
            // Yield first: the view, its preamble, and the state it lends must
            // all survive an await.
            tokio::task::yield_now().await;
            let handler = connection
                .preamble::<HotlinePreamble>()
                .map(|preamble| preamble.client_version);
            let negotiated = connection.state::<Negotiated>();
            let setup = negotiated.and_then(|state| state.client_version);
            let saw_unrelated_type = connection.preamble::<OtherPreamble>().is_some()
                || negotiated.is_some_and(|state| state.saw_unrelated_type);
            let payload = format!(
                "{};{};{};{saw_unrelated_type}",
                Dialect::for_version(handler).as_str(),
                version_field(handler),
                version_field(setup),
            );
            Response::Single(Envelope::new(ROUTE, None, payload.into_bytes()))
        })
    })
}

/// The application under test and the count of completed setups.
struct ViewFixture {
    /// Application every test connection is served by.
    app: NegotiatedApp,
    /// Count of connections whose setup callback has run.
    completed: watch::Receiver<usize>,
}

/// Build an application whose setup reads the preamble from its view.
#[fixture]
fn negotiated() -> wireframe::app::Result<ViewFixture> {
    let (counter, completed) = SetupCounter::new();
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route_response(ROUTE, report_handler())?
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            // Recorded when setup starts: the handshake has handed the
            // connection over by then, which is all the test waits for.
            counter.record();
            async move {
                Negotiated {
                    client_version: connection
                        .preamble::<HotlinePreamble>()
                        .map(|preamble| preamble.client_version),
                    saw_unrelated_type: connection.preamble::<OtherPreamble>().is_some(),
                }
            }
        })?;
    Ok(ViewFixture { app, completed })
}

/// Send one request and decode what its reply says the connection observed.
async fn request_observation(mut stream: TcpStream) -> TestResult<Observed> {
    stream.write_all(&request_frame()?).await?;
    stream.shutdown().await?;
    let mut response = Vec::new();
    timeout(WAIT_LIMIT, stream.read_to_end(&mut response)).await??;
    let frames = decode_frames(&response)?;
    let [frame] = frames.as_slice() else {
        return Err(format!("expected one reply frame, got {}", frames.len()).into());
    };
    let (reply, _): (Envelope, usize) = BincodeSerializer.deserialize(frame)?;
    let text = String::from_utf8(reply.payload_bytes().to_vec())?;
    let [dialect, handler, setup, unrelated] = text.split(';').collect::<Vec<_>>()[..] else {
        return Err(format!("unexpected reply payload {text:?}").into());
    };
    Ok(Observed {
        dialect: Dialect::parse(dialect)?,
        handler: parse_version(handler)?,
        setup: parse_version(setup)?,
        saw_unrelated_type: unrelated
            .parse()
            .map_err(|error| format!("unexpected flag {unrelated:?}: {error}"))?,
    })
}

/// Fail unless a connection observed `version` in both setup and its handler,
/// and its handler selected `dialect` from it.
fn check_observed(
    actual: &Observed,
    version: Option<u16>,
    dialect: Dialect,
    connection: &str,
) -> TestResult {
    let expected = Observed {
        dialect,
        handler: version,
        setup: version,
        saw_unrelated_type: false,
    };
    if *actual == expected {
        return Ok(());
    }
    Err(format!("{connection} connection: expected {expected:?}, got {actual:?}").into())
}

/// Two connections open at once, having sent different preambles, each read
/// their own preamble in setup and in a route handler, and each handler call
/// takes the branch its own connection's version selects.
#[rstest]
#[tokio::test]
async fn concurrent_connections_read_their_own_preamble_in_setup_and_handlers(
    negotiated: wireframe::app::Result<ViewFixture>,
) -> TestResult {
    let ViewFixture { app, mut completed } = negotiated?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<HotlinePreamble>();

    with_running_stateful_server(server, |addr| async move {
        // Both handshakes complete before either request is sent, and the
        // requests go out in the opposite order, so neither a "latest
        // preamble wins" nor a "first preamble wins" slot could pass.
        let older = connect_announcing(addr, 1).await?;
        let newer = connect_announcing(addr, 2).await?;
        wait_for_setups(&mut completed, 2).await?;
        let (newer_reply, older_reply) =
            tokio::try_join!(request_observation(newer), request_observation(older))?;

        check_observed(&older_reply, Some(1), Dialect::Legacy, "older")?;
        check_observed(&newer_reply, Some(2), Dialect::Extended, "newer")
    })
    .await
}

/// A server left on the default `()` preamble offers no application value to
/// setup or to a handler.
#[rstest]
#[tokio::test]
async fn default_preamble_reports_no_value_to_setup_or_handlers(
    negotiated: wireframe::app::Result<ViewFixture>,
) -> TestResult {
    let ViewFixture { app, .. } = negotiated?;
    let server = WireframeServer::from_app(app).workers(1);

    with_running_stateful_server(server, |addr| async move {
        let stream = timeout(WAIT_LIMIT, TcpStream::connect(addr)).await??;
        check_observed(
            &request_observation(stream).await?,
            None,
            Dialect::Plain,
            "plain",
        )
    })
    .await
}
