//! The inactivity deadline on a real server, socket, and clock.
//!
//! The other tests in this binary inject a paused clock into a prepared
//! connection. This one runs the whole server over TCP in real time, to show
//! that the accept path arms the deadline and that a peer sees the close.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
    time::Duration,
};

use futures::FutureExt as _;
use tokio::{io::AsyncReadExt, net::TcpStream, time::Instant};
use wireframe::{
    app::{Envelope, Handler},
    inactivity::{InactivityConfig, InactivityDecision},
};
use wireframe_testing::{TestError, TestResult};

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{InactivityApp, ROUTE, ScriptedProtocol},
    server_harness::{EVENT_TIMEOUT, read_frame, spawn_server, stop},
};

/// Real-time period, short enough to keep the test quick.
const PERIOD: Duration = Duration::from_millis(200);

/// Frame the protocol sends before the server closes the connection.
const NOTICE: &[u8] = b"idle";

#[tokio::test]
async fn a_server_closes_an_idle_tcp_connection_after_its_notice() -> TestResult {
    let handler: Handler<Envelope> = Arc::new(|_env: &Envelope, _| Box::pin(async {}));
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], Some(NOTICE));
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .route(ROUTE, handler)?
        .with_protocol(protocol);
    let (addr, shutdown) = spawn_server(app).await?;
    let outcome = AssertUnwindSafe(async {
        let connected = Instant::now();
        let mut client = TcpStream::connect(addr).await?;
        let notice = tokio::time::timeout(EVENT_TIMEOUT, read_frame(&mut client))
            .await
            .map_err(|_| "the server never sent its notice")??;
        let mut trailing = Vec::new();
        tokio::time::timeout(EVENT_TIMEOUT, client.read_to_end(&mut trailing))
            .await
            .map_err(|_| "the server never closed the idle connection")??;
        let closed_after = connected.elapsed();

        check_equal(&notice.as_slice(), &NOTICE, "frame read before the close")?;
        check(trailing.is_empty(), "nothing follows the closing notice")?;
        check(
            closed_after >= PERIOD,
            format!("closed after {closed_after:?}, before the {PERIOD:?} period"),
        )?;
        check_equal(&log.expiries().len(), &1, "expiries the protocol observed")?;
        Ok::<(), TestError>(())
    })
    .catch_unwind()
    .await;
    match outcome {
        Ok(Ok(())) => stop(&shutdown).await,
        Ok(Err(error)) => {
            let _cleanup = stop(&shutdown).await;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = stop(&shutdown).await;
            resume_unwind(payload)
        }
    }
}
