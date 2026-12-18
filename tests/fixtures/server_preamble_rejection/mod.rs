//! Real TCP fixture for consumer-typed preamble replies and framework timeouts.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::future::BoxFuture;
use rstest::fixture;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    time::{Duration, timeout},
};
use wireframe::{
    app::WireframeApp,
    preamble::{PreambleDecodeStep, PreambleRejection},
    server::WireframeServer,
};
pub use wireframe_testing::TestResult;
use wireframe_testing::{RunningWireframeServer, spawn_wireframe_server};

const OBSERVE: Duration = Duration::from_secs(5);

/// Consumer reasons selecting silence or a protocol-specific reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    /// A peer speaking another protocol receives silence.
    WrongMagic,
    /// An unsupported version receives `A`.
    UnsupportedVersion,
    /// A missing capability receives `B`.
    MissingCapability,
}

/// Classification observed by the actual server callback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Observed {
    Consumer(Reason),
    TimedOut,
}

/// Scenario-owned server, callback observations, and peer response.
#[derive(Debug, Default)]
pub struct ServerPreambleRejectionWorld {
    server: Option<RunningWireframeServer>,
    receiver: Option<mpsc::UnboundedReceiver<Observed>>,
    observed: Option<Observed>,
    reply: Vec<u8>,
    callbacks: Arc<AtomicUsize>,
    dispatches: Arc<AtomicUsize>,
}

/// Supply a fresh world without spawning work outside the scenario runtime.
#[fixture]
pub fn server_preamble_rejection_world() -> ServerPreambleRejectionWorld {
    ServerPreambleRejectionWorld::default()
}

/// Interpret one handshake byte without reading from the transport.
const fn decode(bytes: &[u8]) -> PreambleDecodeStep<u8, Reason> {
    match bytes {
        [] => PreambleDecodeStep::NeedMore { additional: 1 },
        [0, ..] => PreambleDecodeStep::Reject(Reason::WrongMagic),
        [1, ..] => PreambleDecodeStep::Reject(Reason::UnsupportedVersion),
        [2, ..] => PreambleDecodeStep::Reject(Reason::MissingCapability),
        [value, ..] => PreambleDecodeStep::Complete {
            value: *value,
            consumed: 1,
        },
    }
}

/// Match typed variants before constructing the asynchronous reply future.
fn classify(rejection: &PreambleRejection<Reason>) -> std::io::Result<(Observed, &'static [u8])> {
    match rejection {
        PreambleRejection::Rejected(Reason::WrongMagic) => {
            Ok((Observed::Consumer(Reason::WrongMagic), b""))
        }
        PreambleRejection::Rejected(Reason::UnsupportedVersion) => {
            Ok((Observed::Consumer(Reason::UnsupportedVersion), b"A"))
        }
        PreambleRejection::Rejected(Reason::MissingCapability) => {
            Ok((Observed::Consumer(Reason::MissingCapability), b"B"))
        }
        PreambleRejection::TimedOut => Ok((Observed::TimedOut, b"T")),
        other => Err(std::io::Error::other(format!(
            "unexpected preamble rejection: {other:?}"
        ))),
    }
}

/// Record the classification and write its exact reply on the rejected stream.
fn respond<'a>(
    rejection: &'a PreambleRejection<Reason>,
    stream: &'a mut TcpStream,
    sender: &mpsc::UnboundedSender<Observed>,
    callbacks: &AtomicUsize,
) -> BoxFuture<'a, std::io::Result<()>> {
    callbacks.fetch_add(1, Ordering::SeqCst);
    let outcome = classify(rejection).and_then(|(observed, reply)| {
        sender.send(observed).map_err(std::io::Error::other)?;
        Ok(reply)
    });
    Box::pin(async move { stream.write_all(outcome?).await })
}

impl ServerPreambleRejectionWorld {
    /// Start a server whose callback selects a reply from typed variants.
    ///
    /// # Errors
    ///
    /// Returns an error if application configuration, binding, or readiness fails.
    pub async fn start(&mut self) -> TestResult {
        let dispatches = Arc::clone(&self.dispatches);
        let app: WireframeApp = WireframeApp::default();
        let configured_app = app.on_connection_setup(move |_connection| {
            let calls = Arc::clone(&dispatches);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
            }
        })?;
        let (sender, receiver) = mpsc::unbounded_channel();
        let callbacks = Arc::clone(&self.callbacks);
        let server = WireframeServer::from_app(configured_app)
            .workers(1)
            .with_preamble::<u8>()
            .preamble_timeout(Duration::from_millis(500))
            .with_preamble_decoder(decode, move |rejection, stream| {
                respond(rejection, stream, &sender, &callbacks)
            });
        self.server = Some(spawn_wireframe_server(server).await?);
        self.receiver = Some(receiver);
        Ok(())
    }

    /// Send a rejection byte, or leave the read open until the framework deadline.
    ///
    /// # Errors
    ///
    /// Returns an error if the server is absent, transport fails, or observation times out.
    pub async fn exchange(&mut self, byte: Option<u8>) -> TestResult {
        let address = self
            .server
            .as_ref()
            .ok_or("typed preamble server was not started")?
            .local_addr();
        let mut stream = TcpStream::connect(address).await?;
        if let Some(preamble_byte) = byte {
            stream.write_all(&[preamble_byte]).await?;
            stream.shutdown().await?;
        }
        timeout(OBSERVE, stream.read_to_end(&mut self.reply)).await??;
        let receiver = self
            .receiver
            .as_mut()
            .ok_or("callback receiver was not installed")?;
        self.observed = Some(
            timeout(OBSERVE, receiver.recv())
                .await?
                .ok_or("callback did not report a rejection")?,
        );
        Ok(())
    }

    /// Verify the peer received exactly the chosen reply, including silence.
    ///
    /// # Errors
    ///
    /// Returns an error containing actual and expected bytes when they differ.
    pub fn verify_reply(&self, expected: &[u8]) -> TestResult {
        if self.reply == expected {
            Ok(())
        } else {
            Err(format!("expected reply {expected:?}, received {:?}", self.reply).into())
        }
    }

    /// Verify the callback received the specific consumer reason.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback observed another rejection.
    pub fn verify_reason(&self, expected: Reason) -> TestResult {
        self.verify_observed(Observed::Consumer(expected))
    }

    /// Verify a timeout arrived as a framework variant without inspecting I/O.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback observed another rejection.
    pub fn verify_timeout(&self) -> TestResult { self.verify_observed(Observed::TimedOut) }

    /// Preserve diagnostics when callback classification differs from the scenario.
    fn verify_observed(&self, expected: Observed) -> TestResult {
        if self.observed == Some(expected) {
            Ok(())
        } else {
            Err(format!(
                "expected typed rejection {expected:?}, observed {:?}",
                self.observed
            )
            .into())
        }
    }

    /// Drain the owned server and prove exactly one callback with no app setup.
    ///
    /// # Errors
    ///
    /// Returns an error on shutdown failure or an unexpected callback or setup count.
    pub async fn finish(&mut self) -> TestResult {
        let mut server = self
            .server
            .take()
            .ok_or("typed preamble server was not started")?;
        timeout(OBSERVE, server.shutdown()).await??;
        let callbacks = self.callbacks.load(Ordering::SeqCst);
        let dispatches = self.dispatches.load(Ordering::SeqCst);
        if callbacks == 1 && dispatches == 0 {
            Ok(())
        } else {
            Err(format!(
                "expected one rejection callback and no app setup, got {callbacks} callbacks and \
                 {dispatches} setups"
            )
            .into())
        }
    }
}
