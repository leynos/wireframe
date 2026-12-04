//! The preamble a server decodes reaches the connection that follows it.
//!
//! These tests drive real TCP connections through `WireframeServer` and read
//! the preamble back from the `ConnectionContext` the protocol hooks receive.
//! Nothing here passes the value through a global, a task-local, or a registry
//! keyed by task: the hooks see only what their own connection carries.

use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
};

use bytes::Bytes;
use rstest::{fixture, rstest};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    time::{Duration, timeout},
};
use wireframe::{
    app::{Envelope, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
    session::ConnectionId,
};
use wireframe_testing::{TestResult, decode_frames, encode_frame};

use crate::support::{
    HotlinePreamble,
    OtherPreamble,
    SetupCounter,
    wait_for_setups,
    with_running_server,
};

/// Route every test request is sent to.
const ROUTE: u32 = 1;

/// Upper bound on any single client step, so a regression fails, not hangs.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// First client version that speaks the modern dialect in these tests.
const MODERN_SINCE: u16 = 2;

/// Dialect a connection's handshake selected, as stamped on its replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Dialect {
    /// The connection carried no preamble of the expected type.
    Unknown = 0x00,
    /// The peer announced a client version older than [`MODERN_SINCE`].
    Legacy = 0x4c,
    /// The peer announced [`MODERN_SINCE`] or newer.
    Modern = 0x4d,
}

impl Dialect {
    /// Choose the dialect from this connection's own handshake.
    fn negotiated(ctx: &ConnectionContext) -> Self {
        match ctx.preamble::<HotlinePreamble>() {
            Some(preamble) if preamble.client_version >= MODERN_SINCE => Self::Modern,
            Some(_) => Self::Legacy,
            None => Self::Unknown,
        }
    }

    /// Recover the dialect from the byte a reply was stamped with.
    fn from_stamp(stamp: u8) -> Option<Self> {
        [Self::Unknown, Self::Legacy, Self::Modern]
            .into_iter()
            .find(|dialect| *dialect as u8 == stamp)
    }
}

/// What connection setup saw for one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SetupObservation {
    /// Connection the setup hook ran for.
    connection_id: Option<ConnectionId>,
    /// Client version carried by that connection's preamble.
    client_version: Option<u16>,
    /// Whether a preamble of an unrelated type was reported.
    saw_unrelated_type: bool,
}

/// Setup observations shared between a protocol and its test.
type SetupLog = Arc<Mutex<Vec<SetupObservation>>>;

/// Protocol whose behaviour depends on each connection's preamble.
///
/// One instance serves every connection, so it holds no per-connection state:
/// everything it knows about a connection comes from the context.
struct DialectProtocol {
    /// Record of what `on_connection_setup` observed, in call order.
    setups: SetupLog,
    /// Tells the test how many connections have completed setup.
    completed: SetupCounter,
}

impl WireframeProtocol for DialectProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, _handle: PushHandle<Bytes>, ctx: &mut ConnectionContext) {
        let observation = SetupObservation {
            connection_id: ctx.connection_id(),
            client_version: ctx
                .preamble::<HotlinePreamble>()
                .map(|preamble| preamble.client_version),
            saw_unrelated_type: ctx.preamble::<OtherPreamble>().is_some(),
        };
        self.setups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(observation);
        self.completed.record();
    }

    fn before_send(&self, frame: &mut Bytes, ctx: &mut ConnectionContext) {
        let mut stamped = frame.to_vec();
        stamped.push(Dialect::negotiated(ctx) as u8);
        *frame = Bytes::from(stamped);
    }
}

/// The application under test with the handles its tests observe it through.
struct DialectFixture {
    /// Application every test connection is served by.
    app: WireframeApp,
    /// What `on_connection_setup` observed, in call order.
    setups: SetupLog,
    /// Count of connections whose setup hook has run.
    completed: watch::Receiver<usize>,
}

/// Build the dialect application and its observation handles.
#[fixture]
fn dialect() -> wireframe::app::Result<DialectFixture> {
    let setups = SetupLog::default();
    let (counter, completed) = SetupCounter::new();
    let app = WireframeApp::new()?
        .route(ROUTE, Arc::new(|_: &Envelope| Box::pin(async {})))?
        .with_protocol(DialectProtocol {
            setups: Arc::clone(&setups),
            completed: counter,
        });
    Ok(DialectFixture {
        app,
        setups,
        completed,
    })
}

/// Encode a preamble announcing `client_version`, as the server decodes it.
fn preamble_bytes(client_version: u16) -> TestResult<Vec<u8>> {
    let config = bincode::config::standard()
        .with_big_endian()
        .with_fixed_int_encoding();
    let preamble = HotlinePreamble {
        magic: HotlinePreamble::MAGIC,
        min_version: 1,
        client_version,
    };
    Ok(bincode::encode_to_vec(preamble, config)?)
}

/// Encode one request frame for [`ROUTE`].
fn request_frame() -> TestResult<Vec<u8>> {
    let envelope = Envelope::new(ROUTE, Some(7), vec![b'X']);
    let encoded = BincodeSerializer.serialize(&envelope)?;
    let mut codec = WireframeApp::<BincodeSerializer, (), Envelope>::default().length_codec();
    Ok(encode_frame(&mut codec, encoded)?)
}

/// Connect and complete the handshake, leaving the connection open.
async fn connect_announcing(addr: SocketAddr, client_version: u16) -> TestResult<TcpStream> {
    let mut stream = timeout(STEP_TIMEOUT, TcpStream::connect(addr)).await??;
    stream.write_all(&preamble_bytes(client_version)?).await?;
    stream.flush().await?;
    Ok(stream)
}

/// Send one request and return the dialect its reply was stamped with.
async fn request_dialect(mut stream: TcpStream) -> TestResult<Dialect> {
    stream.write_all(&request_frame()?).await?;
    stream.shutdown().await?;
    let mut response = Vec::new();
    timeout(STEP_TIMEOUT, stream.read_to_end(&mut response)).await??;
    let frames = decode_frames(&response)?;
    let [frame] = frames.as_slice() else {
        return Err(format!("expected one reply frame, got {}", frames.len()).into());
    };
    let stamp = *frame
        .last()
        .ok_or_else(|| io::Error::other("reply frame was empty"))?;
    Dialect::from_stamp(stamp).ok_or_else(|| format!("unrecognized stamp {stamp:#04x}").into())
}

/// Snapshot the setup log.
fn observed(setups: &SetupLog) -> Vec<SetupObservation> {
    setups
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Fail unless `actual` equals `expected`.
fn check_dialect(actual: Dialect, expected: Dialect, connection: &str) -> TestResult {
    if actual == expected {
        return Ok(());
    }
    Err(format!("{connection} connection: expected {expected:?}, got {actual:?}").into())
}

/// Two connections that are open at the same time, having sent different
/// preambles, each see their own preamble for the whole connection.
#[rstest]
#[tokio::test]
async fn concurrent_connections_branch_on_their_own_preamble(
    dialect: wireframe::app::Result<DialectFixture>,
) -> TestResult {
    let DialectFixture {
        app,
        setups,
        mut completed,
    } = dialect?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<HotlinePreamble>();

    with_running_server(server, |addr| async move {
        // The server completes both handshakes before either request is
        // sent, and the requests go out in the opposite order, so neither a
        // "latest preamble wins" nor a "first preamble wins" slot could pass.
        let legacy = connect_announcing(addr, 1).await?;
        let modern = connect_announcing(addr, 2).await?;
        wait_for_setups(&mut completed, 2).await?;
        let (modern_reply, legacy_reply) =
            tokio::join!(request_dialect(modern), request_dialect(legacy));

        check_dialect(legacy_reply?, Dialect::Legacy, "legacy")?;
        check_dialect(modern_reply?, Dialect::Modern, "modern")
    })
    .await?;

    let mut versions: Vec<_> = observed(&setups)
        .iter()
        .map(|observation| observation.client_version)
        .collect();
    versions.sort_unstable();
    if versions != [Some(1), Some(2)] {
        return Err(format!("setup saw client versions {versions:?}").into());
    }
    Ok(())
}

/// Connection setup receives the preamble for its own connection, and a query
/// for a type the server never decoded reports nothing.
#[rstest]
#[tokio::test]
async fn connection_setup_receives_the_accepted_preamble(
    dialect: wireframe::app::Result<DialectFixture>,
) -> TestResult {
    let DialectFixture { app, setups, .. } = dialect?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<HotlinePreamble>();

    with_running_server(server, |addr| async move {
        let stream = connect_announcing(addr, 9).await?;
        check_dialect(request_dialect(stream).await?, Dialect::Modern, "only")
    })
    .await?;

    let observations = observed(&setups);
    let [observation] = observations.as_slice() else {
        return Err(format!("expected one setup call, got {observations:?}").into());
    };
    if observation.connection_id.is_none() {
        return Err("setup should run for a published connection".into());
    }
    if observation.client_version != Some(9) {
        return Err(format!("setup saw {:?}", observation.client_version).into());
    }
    if observation.saw_unrelated_type {
        return Err("a preamble of an unrelated type must not be reported".into());
    }
    Ok(())
}

/// A server left on the default `()` preamble carries no application value.
#[rstest]
#[tokio::test]
async fn default_preamble_reports_no_application_value(
    dialect: wireframe::app::Result<DialectFixture>,
) -> TestResult {
    let DialectFixture { app, .. } = dialect?;
    let server = WireframeServer::from_app(app).workers(1);

    with_running_server(server, |addr| async move {
        let stream = timeout(STEP_TIMEOUT, TcpStream::connect(addr)).await??;
        check_dialect(request_dialect(stream).await?, Dialect::Unknown, "plain")
    })
    .await
}
