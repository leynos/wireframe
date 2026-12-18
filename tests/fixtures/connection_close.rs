//! `ConnectionCloseWorld` fixture for server-initiated close BDD tests.
//!
//! The world runs a real server over TCP, so each scenario observes a close
//! the way a peer does: the frames it reads, then the end of the stream. The
//! transport and assertion helpers are the ones the end-to-end close tests
//! use.

use std::{net::SocketAddr, pin::Pin, sync::Arc};

use bytes::Bytes;
use rstest::fixture;
use tokio::{net::TcpStream, time::timeout};
use wireframe::{
    app::{Envelope, ResponseHandler},
    close::{CloseMode, CloseOutcome},
    correlation::CorrelatableFrame,
    push::PushHandle,
    response::Response,
    server::ServerShutdown,
};
use wireframe_testing::TestResult;

#[path = "../common/connection_close_support.rs"]
mod support;

use support::{
    CloseFixture,
    DRAIN_DEADLINE,
    EVENT_TIMEOUT,
    expect_end_of_stream,
    expect_frame,
    only_connection,
    read_reply,
    send_request,
    spawn_server,
    stop,
    wait_until_registry_empty,
};

/// Route whose handler replies and then closes its own connection.
const FAREWELL_ROUTE: u32 = 30;
/// Reply payload the farewell route writes before it closes.
const FAREWELL: &[u8] = b"farewell";
/// Frame pushed from outside the connection before a close.
const FINAL_FRAME: &[u8] = b"final";

/// Test world for server-initiated close scenarios.
pub struct ConnectionCloseWorld {
    /// Runtime the server, the client, and every step share.
    runtime: Option<tokio::runtime::Runtime>,
    /// Why the runtime could not be built, when it could not.
    runtime_error: Option<String>,
    /// Observations recorded by the application under test.
    fixture: Option<CloseFixture>,
    /// Address the server accepts connections on.
    addr: Option<SocketAddr>,
    /// Control used to stop the server.
    shutdown: Option<ServerShutdown>,
    /// The peer's end of the connection under test.
    client: Option<TcpStream>,
    /// Push handle of the connection under test.
    handle: Option<PushHandle<Bytes>>,
    /// Outcome of the most recent close a step waited for.
    outcome: Option<CloseOutcome>,
}

impl std::fmt::Debug for ConnectionCloseWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionCloseWorld")
            .field("addr", &self.addr)
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// Fixture for `ConnectionCloseWorld`.
///
/// The body stays on its own line because the single-line form makes the
/// `#[fixture]` expansion trip `unused_braces`; `rustfmt` would otherwise
/// collapse it.
#[fixture]
#[rustfmt::skip]
pub fn connection_close_world() -> ConnectionCloseWorld {
    ConnectionCloseWorld::new()
}

/// Build the handler that replies with [`FAREWELL`] and closes gracefully.
fn farewell_handler() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let correlation = request.correlation_id();
        Box::pin(async move {
            Response::Single(Envelope::new(
                FAREWELL_ROUTE,
                correlation,
                FAREWELL.to_vec(),
            ))
            .close_after(CloseMode::graceful(DRAIN_DEADLINE))
        })
    })
}

impl ConnectionCloseWorld {
    /// Build a world with a fresh current-thread runtime.
    fn new() -> Self {
        let (runtime, runtime_error) = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => (Some(runtime), None),
            Err(error) => (None, Some(format!("failed to create runtime: {error}"))),
        };
        Self {
            runtime,
            runtime_error,
            fixture: None,
            addr: None,
            shutdown: None,
            client: None,
            handle: None,
            outcome: None,
        }
    }

    /// Run a future on the shared runtime while yielding world ownership.
    pub fn block_on<T>(
        &mut self,
        f: impl for<'a> FnOnce(&'a mut Self) -> Pin<Box<dyn std::future::Future<Output = T> + 'a>>,
    ) -> TestResult<T> {
        let error = self
            .runtime_error
            .as_deref()
            .unwrap_or("runtime unavailable");
        let runtime = self.runtime.take().ok_or(error)?;
        // Restore the runtime even when the future panics, so world teardown
        // can still await the paired server before the panic resumes.
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(f(self))));
        self.runtime = Some(runtime);
        Ok(result.unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    }

    /// Start the server with the farewell route installed.
    pub async fn start_server(&mut self) -> TestResult {
        let (fixture, app) = CloseFixture::new()?;
        let (addr, shutdown) =
            spawn_server(app.route_response(FAREWELL_ROUTE, farewell_handler())?).await?;
        self.fixture = Some(fixture);
        self.addr = Some(addr);
        self.shutdown = Some(shutdown);
        Ok(())
    }

    /// Connect the client and record its connection's push handle.
    pub async fn connect_client(&mut self) -> TestResult {
        let addr = self.addr.ok_or("server not started")?;
        let fixture = self.fixture.as_ref().ok_or("server not started")?;
        self.client = Some(TcpStream::connect(addr).await?);
        let (_, handle) = only_connection(&fixture.protocol).await?;
        self.handle = Some(handle);
        Ok(())
    }

    /// Borrow the peer's end of the connection.
    fn client(&mut self) -> TestResult<&mut TcpStream> {
        self.client
            .as_mut()
            .ok_or_else(|| "client not connected".into())
    }

    /// Borrow the push handle of the connection under test.
    fn handle(&self) -> TestResult<&PushHandle<Bytes>> {
        self.handle
            .as_ref()
            .ok_or_else(|| "client not connected".into())
    }

    /// Request the route that replies and then closes its connection.
    pub async fn request_farewell(&mut self) -> TestResult {
        send_request(self.client()?, FAREWELL_ROUTE, b"").await
    }

    /// Push [`FINAL_FRAME`] to the connection from outside it.
    async fn push_final_frame(&self) -> TestResult {
        self.handle()?
            .push_high_priority(Bytes::from_static(FINAL_FRAME))
            .await
            .map_err(|error| format!("the final frame should be accepted: {error:?}").into())
    }

    /// Close the connection with `mode` and record how it ended.
    async fn close(&mut self, mode: CloseMode) -> TestResult {
        let outcome = timeout(EVENT_TIMEOUT, self.handle()?.close(mode))
            .await
            .map_err(|_| "the close did not finish in time")?
            .map_err(|error| format!("the close was refused: {error}"))?;
        self.outcome = Some(outcome);
        Ok(())
    }

    /// Push a final frame, then close the connection gracefully.
    pub async fn push_and_close_gracefully(&mut self) -> TestResult {
        self.push_final_frame().await?;
        self.close(CloseMode::graceful(DRAIN_DEADLINE)).await
    }

    /// Close the connection without writing anything further.
    pub async fn close_immediately(&mut self) -> TestResult {
        self.close(CloseMode::Immediate).await
    }

    /// Queue a final frame, then stop the server with a drain deadline.
    pub async fn queue_frame_and_drain(&mut self) -> TestResult {
        self.push_final_frame().await?;
        self.shutdown
            .as_ref()
            .ok_or("server not started")?
            .stop_with_drain(DRAIN_DEADLINE);
        Ok(())
    }

    /// Require the peer to read the farewell route's reply.
    pub async fn expect_farewell_reply(&mut self) -> TestResult {
        let reply = read_reply(self.client()?).await?;
        if reply == FAREWELL {
            Ok(())
        } else {
            Err(format!("peer read reply {reply:?}, expected {FAREWELL:?}").into())
        }
    }

    /// Require the peer to read the frame pushed before the close.
    pub async fn expect_final_frame(&mut self) -> TestResult {
        expect_frame(self.client()?, FINAL_FRAME).await
    }

    /// Require the peer to observe a clean end of stream.
    pub async fn expect_end_of_stream(&mut self) -> TestResult {
        expect_end_of_stream(self.client()?).await
    }

    /// Require the most recent close to have ended with `expected`.
    pub fn expect_outcome(&self, expected: CloseOutcome) -> TestResult {
        match self.outcome {
            Some(outcome) if outcome == expected => Ok(()),
            other => Err(format!("close ended with {other:?}, expected {expected:?}").into()),
        }
    }

    /// Require the application teardown hook to have run exactly once.
    pub async fn expect_one_teardown(&mut self) -> TestResult {
        self.fixture
            .as_ref()
            .ok_or("server not started")?
            .expect_teardowns(1)
            .await
    }

    /// Require the server to finish draining with no connection registered.
    pub async fn expect_drained(&mut self) -> TestResult {
        let shutdown = self.shutdown.as_ref().ok_or("server not started")?;
        timeout(EVENT_TIMEOUT, shutdown.drained())
            .await
            .map_err(|_| "the server did not finish draining")??;
        let fixture = self.fixture.as_ref().ok_or("server not started")?;
        wait_until_registry_empty(&fixture.registry).await
    }
}

impl Drop for ConnectionCloseWorld {
    /// Stop the server so its tasks end before the runtime is dropped.
    fn drop(&mut self) {
        let (Some(runtime), Some(shutdown)) = (self.runtime.take(), self.shutdown.take()) else {
            return;
        };
        // A scenario that already drained the server reports a clean stop
        // again; one that failed part-way must not turn into a second failure
        // here, so the result is deliberately left unexamined.
        drop(runtime.block_on(stop(&shutdown)));
    }
}
