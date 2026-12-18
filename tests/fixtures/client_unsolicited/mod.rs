//! `ClientUnsolicitedWorld` fixture for routed client BDD tests.
//!
//! Each scenario starts a scripted TCP server that replays canned frames to a
//! connected `WireframeClient`. The world drives `call_correlated_routed` and
//! `call_streaming_routed` through a router whose sink is configurable in
//! capacity or deliberately closed, then records the routed reply, stream
//! frames, sink frames and any rejected packet for the step definitions in
//! `tests/steps/client_unsolicited_steps.rs` to assert. The scenarios that use
//! it live in `tests/scenarios/client_unsolicited_scenarios.rs`; verification
//! helpers shared by the steps are in the `verify` submodule.

use std::{net::SocketAddr, num::NonZeroUsize};

use futures::{SinkExt, StreamExt};
use rstest::fixture;
use tokio::{
    net::TcpListener,
    sync::mpsc,
    time::{Duration, Instant, timeout, timeout_at},
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    client::{ClientError, CorrelationClassifier, UnsolicitedRouter, WireframeClient},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::ServerTaskGuard,
};
/// Result and error types shared by the step definitions.
pub use wireframe_testing::{TestError, TestResult};

use super::unsolicited_envelope::TestEnvelope;

mod verify;

/// Route identifier for the single-reply call.
pub const CALL_ROUTE: u32 = 1;
/// Route identifier for the streamed reply.
pub const STREAM_ROUTE: u32 = 2;
/// Message identifier carried by a pushed notification.
pub const PUSH_ROUTE: u32 = 7;
/// Correlation identifier used by every routed request.
pub const CORRELATION: u64 = 42;
/// Deadline for one routed operation, so a stalled client fails the step.
const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Build a request for `route`.
pub const fn request(route: u32) -> TestEnvelope {
    TestEnvelope::new(route, Some(CORRELATION), Vec::new())
}

/// Build a reply frame carrying [`CORRELATION`].
pub fn reply(payload: u8) -> TestEnvelope {
    TestEnvelope::new(CALL_ROUTE, Some(CORRELATION), vec![payload])
}

/// Build an unsolicited frame with no correlation identifier.
pub fn push(payload: u8) -> TestEnvelope { TestEnvelope::new(PUSH_ROUTE, None, vec![payload]) }

/// Build a terminator with no correlation identifier.
pub const fn terminator() -> TestEnvelope { TestEnvelope::new(0, None, Vec::new()) }

/// Test world for routed client scenarios.
pub struct ClientUnsolicitedWorld {
    /// Runtime used by every step.
    runtime: tokio::runtime::Runtime,
    /// Address of the scripted server, once started.
    addr: Option<SocketAddr>,
    /// The scripted server task.
    server: Option<ServerTaskGuard<()>>,
    /// Connected client, once a routed operation needs it.
    client: Option<WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>>,
    /// Caller-owned router for the next routed operation.
    router: Option<UnsolicitedRouter<TestEnvelope>>,
    /// Application side of the unsolicited sink.
    sink: Option<mpsc::Receiver<TestEnvelope>>,
    /// Configured sink capacity for the next connection.
    sink_capacity: usize,
    /// Whether the next connection's sink receiver is dropped.
    closed_sink: bool,
    /// Reply returned by the last routed call.
    reply: Option<TestEnvelope>,
    /// Reply frames yielded by the last routed stream, in order.
    stream_frames: Vec<TestEnvelope>,
    /// Sink frame count observed after each stream reply frame.
    sink_counts_after_frames: Vec<usize>,
    /// Every sink frame observed so far, in arrival order.
    sink_observed: Vec<TestEnvelope>,
    /// Error returned by the last routed operation.
    last_error: Option<ClientError>,
    /// Whether the routed stream ended through its terminator.
    stream_terminated: bool,
}

impl std::fmt::Debug for ClientUnsolicitedWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientUnsolicitedWorld")
            .field("addr", &self.addr)
            .field("stream_frames", &self.stream_frames.len())
            .field("sink_observed", &self.sink_observed.len())
            .finish_non_exhaustive()
    }
}

impl Drop for ClientUnsolicitedWorld {
    fn drop(&mut self) {
        self.client.take();
        self.router.take();
        let Some(server) = self.server.take() else {
            return;
        };
        let _cleanup = self.runtime.block_on(server.abort_and_join());
    }
}

/// Send every scripted frame, stopping at the first encode or write failure.
async fn send_scripted_frames<T>(
    frames: Vec<TestEnvelope>,
    transport: &mut Framed<T, LengthDelimitedCodec>,
) where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for frame in frames {
        let Ok(bytes) = frame.to_bytes() else {
            return;
        };
        if transport.send(bytes).await.is_err() {
            return;
        }
    }
}

/// Read one stream item before `deadline`.
///
/// `timeout_at` can return an already-ready item even after the deadline has
/// elapsed, so the deadline is checked explicitly as well; otherwise an
/// endlessly immediately-ready stream would never be cut off.
async fn next_before_deadline<S>(stream: &mut S, deadline: Instant) -> TestResult<Option<S::Item>>
where
    S: futures::Stream + Unpin,
{
    if Instant::now() >= deadline {
        return Err(TestError::Msg(
            "the routed stream did not finish before the deadline".into(),
        ));
    }
    timeout_at(deadline, stream.next()).await.map_or_else(
        |_| {
            Err(TestError::Msg(
                "the routed stream stalled before its terminator".into(),
            ))
        },
        Ok,
    )
}

/// Fixture for `ClientUnsolicitedWorld`.
#[rustfmt::skip]
#[fixture]
pub fn client_unsolicited_world() -> TestResult<ClientUnsolicitedWorld> {
    Ok(ClientUnsolicitedWorld {
        runtime: tokio::runtime::Runtime::new()
            .map_err(|error| TestError::Msg(format!("client unsolicited fixture setup failed: {error}")))?,
        addr: None,
        server: None,
        client: None,
        router: None,
        sink: None,
        sink_capacity: 8,
        closed_sink: false,
        reply: None,
        stream_frames: Vec::new(),
        sink_counts_after_frames: Vec::new(),
        sink_observed: Vec::new(),
        last_error: None,
        stream_terminated: false,
    })
}

impl ClientUnsolicitedWorld {
    /// Return a handle for driving async steps on the scenario's runtime.
    pub fn handle(&self) -> tokio::runtime::Handle { self.runtime.handle().clone() }

    /// Set the capacity used when the next connection's sink is created.
    pub const fn set_sink_capacity(&mut self, capacity: usize) { self.sink_capacity = capacity; }

    /// Mark the next connection's sink receiver as dropped.
    pub const fn close_sink(&mut self) { self.closed_sink = true; }

    /// Start a scripted server that sends `frames` after one request.
    pub async fn start_server(&mut self, frames: Vec<TestEnvelope>) -> TestResult {
        self.abort_server().await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let mut transport = Framed::new(stream, LengthDelimitedCodec::new());
            let _request = transport.next().await;
            send_scripted_frames(frames, &mut transport).await;
        });
        self.addr = Some(addr);
        self.server = Some(ServerTaskGuard::new(handle));
        Ok(())
    }

    /// Stop and await the current server, reporting any panic.
    pub async fn abort_server(&mut self) -> TestResult {
        let Some(server) = self.server.take() else {
            return Ok(());
        };
        let _cleanup = server.abort_and_join().await?;
        Ok(())
    }

    /// Connect a client and build its router if they do not exist yet.
    async fn ensure_connected(&mut self) -> TestResult {
        if self.client.is_some() {
            return Ok(());
        }
        let addr = self
            .addr
            .ok_or_else(|| TestError::Msg("server not started".into()))?;
        let client = WireframeClient::builder().connect(addr).await?;
        if self.closed_sink {
            let (sender, receiver) = mpsc::channel(1);
            drop(receiver);
            self.router = Some(UnsolicitedRouter::new(CorrelationClassifier, sender));
            self.sink = None;
        } else {
            let capacity = NonZeroUsize::new(self.sink_capacity)
                .ok_or_else(|| TestError::Msg("sink capacity must be non-zero".into()))?;
            let (router, sink) = UnsolicitedRouter::channel(capacity);
            self.router = Some(router);
            self.sink = Some(sink);
        }
        self.client = Some(client);
        Ok(())
    }

    /// Run one routed correlated call and record its outcome.
    pub async fn routed_call(&mut self) -> TestResult {
        self.reset_operation();
        self.ensure_connected().await?;
        let mut client = self
            .client
            .take()
            .ok_or_else(|| TestError::Msg("client not connected".into()))?;
        let mut router = self
            .router
            .take()
            .ok_or_else(|| TestError::Msg("router not configured".into()))?;
        let result = timeout(
            OPERATION_TIMEOUT,
            client.call_correlated_routed(request(CALL_ROUTE), &mut router),
        )
        .await;
        self.client = Some(client);
        self.router = Some(router);
        match result {
            Ok(Ok(reply)) => self.reply = Some(reply),
            Ok(Err(error)) => self.last_error = Some(error),
            Err(_) => {
                return Err(TestError::Msg(
                    "the routed call did not complete before the deadline".into(),
                ));
            }
        }
        let drained = self.drain_sink();
        self.sink_observed.extend(drained);
        Ok(())
    }

    /// Run one routed stream, recording the sink state after each reply frame.
    pub async fn routed_stream(&mut self) -> TestResult {
        self.reset_operation();
        self.ensure_connected().await?;
        let mut client = self
            .client
            .take()
            .ok_or_else(|| TestError::Msg("client not connected".into()))?;
        let mut router = self
            .router
            .take()
            .ok_or_else(|| TestError::Msg("router not configured".into()))?;
        let deadline = Instant::now() + OPERATION_TIMEOUT;
        let started = timeout_at(
            deadline,
            client.call_streaming_routed::<TestEnvelope, _>(request(STREAM_ROUTE), &mut router),
        )
        .await;
        let mut stream = match started {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                self.client = Some(client);
                self.router = Some(router);
                self.last_error = Some(error);
                return Ok(());
            }
            Err(_) => {
                self.client = Some(client);
                self.router = Some(router);
                return Err(TestError::Msg(
                    "the routed stream did not start before the deadline".into(),
                ));
            }
        };
        loop {
            let next = next_before_deadline(&mut stream, deadline).await?;
            match next {
                Some(Ok(frame)) => {
                    self.stream_frames.push(frame);
                    let drained = self.drain_sink();
                    self.sink_observed.extend(drained);
                    self.sink_counts_after_frames.push(self.sink_observed.len());
                }
                Some(Err(error)) => {
                    self.last_error = Some(error);
                    let drained = self.drain_sink();
                    self.sink_observed.extend(drained);
                    break;
                }
                None => {
                    self.stream_terminated = true;
                    let drained = self.drain_sink();
                    self.sink_observed.extend(drained);
                    break;
                }
            }
        }
        self.client = Some(client);
        self.router = Some(router);
        Ok(())
    }

    /// Clear per-operation observations.
    fn reset_operation(&mut self) {
        self.reply = None;
        self.stream_frames.clear();
        self.sink_counts_after_frames.clear();
        self.sink_observed.clear();
        self.last_error = None;
        self.stream_terminated = false;
    }

    /// Drain every currently queued sink frame.
    fn drain_sink(&mut self) -> Vec<TestEnvelope> {
        let Some(sink) = self.sink.as_mut() else {
            return Vec::new();
        };
        let mut drained = Vec::new();
        while let Ok(frame) = sink.try_recv() {
            drained.push(frame);
        }
        drained
    }
}

#[cfg(test)]
mod tests {
    //! Regression tests for the routed BDD deadlines.

    use std::time::Duration;

    use futures::stream;

    use super::*;

    #[tokio::test]
    async fn an_immediately_ready_stream_hits_the_deadline() {
        let deadline = Instant::now() + Duration::from_millis(1);
        let mut endless = stream::repeat(1u8);
        tokio::time::sleep(Duration::from_millis(2)).await;

        let result = next_before_deadline(&mut endless, deadline).await;

        assert!(
            result.is_err(),
            "an endlessly immediately-ready stream must hit the deadline"
        );
    }
}
