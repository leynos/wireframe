//! Property coverage for per-connection preamble isolation.
//!
//! The example tests in `carried.rs` pin two concurrent connections. This
//! companion samples any number of connections and any run of distinct client
//! versions: every connection must read back exactly the preamble its own
//! handshake announced. A task-local, a process-wide registry, or a
//! "latest preamble wins" slot would let one connection observe another's
//! value for some sampled case, so the property fails against each of them.

use std::{io, sync::Arc};

use bytes::Bytes;
use proptest::{
    prelude::*,
    test_runner::{TestCaseError, TestCaseResult},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Duration, timeout},
};
use wireframe::{
    app::{Envelope, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    server::WireframeServer,
};
use wireframe_testing::{TestResult, decode_frames};

use crate::support::{
    HotlinePreamble,
    ROUTE,
    SetupCounter,
    WAIT_LIMIT,
    connect_announcing,
    request_frame,
    wait_for_setups,
    with_running_server,
};

/// Highest version the generator starts from, leaving room for the run.
const MAX_START_VERSION: u16 = 60_000;

/// Upper bound on one whole generated case, independent of the code under test.
///
/// The individual steps already carry [`WAIT_LIMIT`], but a future that never
/// resolves outside them would otherwise hang the suite instead of failing the
/// case with a printed counter-example.
const CASE_LIMIT: Duration = Duration::from_secs(60);

/// Protocol that reports the preamble its own connection carries.
///
/// One instance serves every connection, so it holds no per-connection state:
/// the version stamped on a reply comes from that reply's `ConnectionContext`.
struct IsolationProtocol {
    /// Tells the test how many connections have completed setup.
    completed: SetupCounter,
}

impl WireframeProtocol for IsolationProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, _handle: PushHandle<Bytes>, _ctx: &mut ConnectionContext) {
        self.completed.record();
    }

    /// Replace every reply with the version from this connection's preamble.
    ///
    /// Decimal text keeps the reply readable in a failure report and avoids
    /// the workspace's ban on endianness-specific byte conversions. `none`
    /// means the connection carried no preamble of the server's type, so a
    /// generated version never resembles it.
    fn before_send(&self, frame: &mut Bytes, ctx: &mut ConnectionContext) {
        let version = ctx.preamble::<HotlinePreamble>().map_or_else(
            || String::from("none"),
            |preamble| preamble.client_version.to_string(),
        );
        *frame = Bytes::from(version);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 12,
        .. ProptestConfig::default()
    })]

    /// Each concurrent connection reports only the version it announced.
    #[test]
    fn every_connection_reads_only_its_own_preamble(
        start in 1u16..=MAX_START_VERSION,
        count in 1u16..=8,
    ) {
        let versions: Vec<u16> = (0..count).map(|offset| start + offset).collect();
        run_isolation_case(&versions)?;
    }
}

/// Drive one generated version run on a deterministic Tokio runtime.
fn run_isolation_case(versions: &[u16]) -> TestCaseResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    // The timer must be created inside the runtime: `timeout` panics with
    // "there is no reactor running" when built beforehand.
    let case = runtime.block_on(async {
        timeout(CASE_LIMIT, exercise_isolation(versions))
            .await
            .map_err(|_| TestCaseError::fail(format!("case exceeded {CASE_LIMIT:?}")))
    })?;
    case.map_err(|error| TestCaseError::fail(error.to_string()))
}

/// Open one connection per generated version and check every reply.
async fn exercise_isolation(versions: &[u16]) -> TestResult {
    let (counter, mut completed) = SetupCounter::new();
    let app: WireframeApp = WireframeApp::new()?
        .route(ROUTE, Arc::new(|_: &Envelope, _| Box::pin(async {})))?
        .with_protocol(IsolationProtocol { completed: counter });
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<HotlinePreamble>();

    with_running_server(server, |addr| async move {
        let mut streams = Vec::with_capacity(versions.len());
        for &version in versions {
            streams.push((version, connect_announcing(addr, version).await?));
        }
        // Setup runs after the handshake hands the connection to the
        // application, so this waits for every handshake to finish before any
        // request is sent.
        wait_for_setups(&mut completed, versions.len()).await?;

        let replies =
            futures::future::join_all(streams.into_iter().map(|(announced, stream)| async move {
                (announced, request_version(stream).await)
            }))
            .await;
        check_replies(replies)
    })
    .await
}

/// Fail unless every reply reported the version its own connection announced.
fn check_replies(replies: Vec<(u16, TestResult<u16>)>) -> TestResult {
    let reported = replies
        .into_iter()
        .map(|(announced, response)| response.map(|version| (announced, version)))
        .collect::<TestResult<Vec<_>>>()?;
    let Some((announced, version)) = reported
        .into_iter()
        .find(|(announced, version)| announced != version)
    else {
        return Ok(());
    };
    Err(format!("connection announcing {announced} received {version}'s preamble").into())
}

/// Send one request and return the version its reply reported.
async fn request_version(mut stream: TcpStream) -> TestResult<u16> {
    stream.write_all(&request_frame()?).await?;
    stream.shutdown().await?;
    let mut response = Vec::new();
    timeout(WAIT_LIMIT, stream.read_to_end(&mut response)).await??;
    let frames = decode_frames(&response)?;
    let [frame] = frames.as_slice() else {
        return Err(format!("expected one reply frame, got {}", frames.len()).into());
    };
    let reported = std::str::from_utf8(frame)?;
    if reported == "none" {
        return Err(io::Error::other("reply reported no preamble").into());
    }
    Ok(reported.parse()?)
}
