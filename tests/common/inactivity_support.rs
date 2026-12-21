//! Harness for the connection inactivity tests.
//!
//! Each test drives one prepared connection over an in-memory duplex stream on
//! a paused Tokio clock. The clock is the injected one the deadline runs on, so
//! every instant the tests assert is exact virtual time rather than a
//! tolerance around a real sleep. Include this module with
//! `#[path = "common/inactivity_support.rs"] mod inactivity_support;`.

use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, DuplexStream, duplex},
    time::{Instant, timeout},
};
use wireframe::{
    app::{Envelope, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    inactivity::{InactivityDecision, InactivityExpiry},
    push::PushHandle,
    serializer::BincodeSerializer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestResult, encode_frame};

/// Inactivity period every test configures.
pub const PERIOD: Duration = Duration::from_secs(60);

/// Longest a test waits for the server to close, far past any expected close.
pub const CLOSE_BOUND: Duration = Duration::from_hours(24);

/// Route the tests register a handler on.
pub const ROUTE: u32 = 1;

/// Application type before lifecycle hooks are attached.
pub type InactivityApp = WireframeApp<BincodeSerializer, (), Envelope>;

/// Lock `mutex`, recovering the guard if an earlier holder panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Callback a test runs when the scripted protocol's connection is set up.
type SetupProbe = Box<dyn Fn(&PushHandle<Bytes>, &ConnectionContext) + Send + Sync>;

/// Idle time each expiry reported to a [`ScriptedProtocol`], in order.
#[derive(Clone, Default)]
pub struct ExpiryLog(Arc<Mutex<Vec<Duration>>>);

impl ExpiryLog {
    /// Return the idle time each expiry reported, in delivery order.
    pub fn expiries(&self) -> Vec<Duration> { lock(&self.0).clone() }
}

/// A slot a setup probe fills with something it found on the connection.
///
/// Tests use it to carry a handle out of `on_connection_setup`.
pub struct Captured<T>(Arc<Mutex<Option<T>>>);

impl<T> Clone for Captured<T> {
    fn clone(&self) -> Self { Self(Arc::clone(&self.0)) }
}

impl<T> Default for Captured<T> {
    fn default() -> Self { Self(Arc::new(Mutex::new(None))) }
}

impl<T: Clone> Captured<T> {
    /// Store `value`, replacing anything captured earlier.
    pub fn set(&self, value: Option<T>) { *lock(&self.0) = value; }

    /// Return the captured value.
    ///
    /// # Errors
    ///
    /// Returns an error when setup has not run or found nothing to capture.
    pub fn get(&self) -> TestResult<T> {
        lock(&self.0)
            .clone()
            .ok_or_else(|| "setup captured nothing for this connection".into())
    }
}

/// Protocol that answers each expiry from a script.
///
/// Every expiry queues the configured frame, if any, and takes the next
/// decision from the script; an exhausted script closes the connection.
pub struct ScriptedProtocol {
    /// Decisions returned for successive expiries.
    decisions: Mutex<VecDeque<InactivityDecision>>,
    /// Frame queued on every expiry.
    frame: Option<Bytes>,
    /// Idle times the expiries reported.
    log: ExpiryLog,
    /// Probe run by the setup callback, when a test installed one.
    setup: Option<SetupProbe>,
}

impl ScriptedProtocol {
    /// Build a protocol that returns `decisions` in order, then closes.
    pub fn new(decisions: &[InactivityDecision], frame: Option<&'static [u8]>) -> Self {
        Self {
            decisions: Mutex::new(decisions.iter().copied().collect()),
            frame: frame.map(Bytes::from_static),
            log: ExpiryLog::default(),
            setup: None,
        }
    }

    /// Run `probe` when the connection is set up.
    #[must_use]
    pub fn with_setup<P>(mut self, probe: P) -> Self
    where
        P: Fn(&PushHandle<Bytes>, &ConnectionContext) + Send + Sync + 'static,
    {
        self.setup = Some(Box::new(probe));
        self
    }

    /// Return the log this protocol records its expiries into.
    pub fn log(&self) -> ExpiryLog { self.log.clone() }
}

impl WireframeProtocol for ScriptedProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, ctx: &mut ConnectionContext) {
        if let Some(probe) = &self.setup {
            probe(&handle, ctx);
        }
    }

    fn on_inactivity_expired(
        &self,
        expiry: &mut InactivityExpiry<Self::Frame>,
        _ctx: &mut ConnectionContext,
    ) -> InactivityDecision {
        lock(&self.log.0).push(expiry.idle_for());
        if let Some(frame) = &self.frame {
            expiry.push_frame(frame.clone());
        }
        lock(&self.decisions)
            .pop_front()
            .unwrap_or(InactivityDecision::Close)
    }
}

/// The peer half of a prepared connection, lent to a guarded test body.
pub struct ConnectionPeer {
    /// The peer's end of the stream.
    pub client: DuplexStream,
    /// Virtual instant at which the connection started.
    started: Instant,
}

impl ConnectionPeer {
    /// Return the virtual time since the connection started.
    pub fn elapsed(&self) -> Duration { self.started.elapsed() }

    /// Read until the server closes, returning the bytes and the closing time.
    ///
    /// The time is virtual and measured from the start of the connection.
    ///
    /// # Errors
    ///
    /// Returns an error when the server has not closed within [`CLOSE_BOUND`],
    /// so a deadline that never fires fails the test instead of hanging it.
    pub async fn read_until_closed(&mut self) -> TestResult<(Vec<u8>, Duration)> {
        let mut received = Vec::new();
        timeout(CLOSE_BOUND, self.client.read_to_end(&mut received))
            .await
            .map_err(|_| "the server did not close the connection within the bound")??;
        Ok((received, self.elapsed()))
    }
}

/// One prepared connection driven over an in-memory stream.
///
/// The server task is guarded from the moment it is spawned. Tests must run
/// every fallible step against the peer through [`Self::run`] or
/// [`Self::run_within`], which abort and await the server task before
/// propagating a body error or panic.
pub struct Connection {
    /// The peer's end of the stream.
    peer: ConnectionPeer,
    /// Task running the server side of the connection, guarded so a failed
    /// assertion still aborts and awaits it.
    server: ServerTaskGuard<io::Result<()>>,
    /// Number of times the application's teardown callback ran.
    teardowns: Arc<AtomicUsize>,
}

impl Connection {
    /// Prepare `app` with a counting teardown and start one connection.
    pub async fn start(app: InactivityApp) -> TestResult<Self> {
        Self::start_with_buffer(app, 4096).await
    }

    /// Start one connection whose stream buffers at most `buffer` bytes.
    ///
    /// A buffer smaller than a frame makes the server's write block until the
    /// peer reads, which is how a test stands in for a peer that stopped
    /// reading.
    pub async fn start_with_buffer(app: InactivityApp, buffer: usize) -> TestResult<Self> {
        let teardowns = Arc::new(AtomicUsize::new(0));
        let tally = Arc::clone(&teardowns);
        let prepared = app
            .on_connection_setup(|_| async { 0_u8 })?
            .on_connection_teardown(move |_state| {
                let teardown_count = Arc::clone(&tally);
                async move {
                    teardown_count.fetch_add(1, Ordering::SeqCst);
                }
            })?
            .prepare()
            .await
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
        let (client, server_stream) = duplex(buffer);
        let started = Instant::now();
        let server = ServerTaskGuard::new(tokio::spawn(async move {
            prepared.handle_connection_result(server_stream).await
        }));
        Ok(Self {
            peer: ConnectionPeer { client, started },
            server,
            teardowns,
        })
    }

    /// Run `body` against the peer half and join the server within
    /// [`CLOSE_BOUND`].
    ///
    /// # Errors
    ///
    /// Returns the body's error, the connection task's panic or I/O error, or
    /// an error when the task does not finish within [`CLOSE_BOUND`].
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the connection task is aborted and
    /// awaited.
    pub async fn run<R, F>(self, body: F) -> TestResult<(R, usize)>
    where
        F: AsyncFnOnce(&mut ConnectionPeer) -> TestResult<R>,
    {
        self.run_within(CLOSE_BOUND, body).await
    }

    /// Run `body` against the peer half and join the server within `bound`.
    ///
    /// The body owns every fallible step after spawning. A body error or panic
    /// aborts and awaits the connection task before being propagated; a
    /// successful body joins the task under `bound`, aborting and awaiting it
    /// first if the bound expires.
    ///
    /// # Errors
    ///
    /// Returns the body's error, the connection task's panic or I/O error, or
    /// an error when the task does not finish within `bound`.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the connection task is aborted and
    /// awaited.
    pub async fn run_within<R, F>(self, bound: Duration, body: F) -> TestResult<(R, usize)>
    where
        F: AsyncFnOnce(&mut ConnectionPeer) -> TestResult<R>,
    {
        let Self {
            mut peer,
            server,
            teardowns,
        } = self;
        let outcome = server
            .run_and_join_within(bound, async { body(&mut peer).await })
            .await?;
        let value = match outcome {
            (value, JoinOutcome::Finished(result)) => {
                result?;
                value
            }
            (_, JoinOutcome::Failed(error)) => return Err(error.into()),
            (_, JoinOutcome::TimedOut) => {
                return Err(format!("the connection did not finish within {bound:?}").into());
            }
        };
        Ok((value, teardowns.load(Ordering::SeqCst)))
    }
}

/// Encode `payload` as one length-delimited frame, as the peer would see it.
pub fn wire_frame(payload: &[u8]) -> TestResult<Vec<u8>> {
    let mut codec = tokio_util::codec::LengthDelimitedCodec::builder()
        .max_frame_length(1024)
        .new_codec();
    Ok(encode_frame(&mut codec, payload.to_vec())?)
}

/// Return every byte of a request frame but its last.
///
/// The peer has started a frame and not finished it, so the codec decodes
/// nothing from these bytes.
pub fn unfinished_request() -> TestResult<Vec<u8>> {
    let mut request = crate::protocol_request::request_frame(ROUTE)?;
    request.pop().ok_or("a request frame is never empty")?;
    Ok(request)
}
