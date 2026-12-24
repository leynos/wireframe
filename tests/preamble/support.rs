//! Shared fixtures for the preamble integration tests.
//!
//! [`HotlinePreamble`] and its encoders build the handshake the tests send,
//! [`request_frame`] builds the framed request they write afterwards, and
//! [`connect_announcing`] opens a connection that has already announced a
//! client version. The callback helpers signal through a shared holder so a
//! test can observe the server's success or failure path. [`WAIT_LIMIT`]
//! bounds every wait so a regression fails instead of hanging, and
//! [`SetupCounter`] with [`wait_for_setups`] tells a test when the server has
//! finished the handshake before it sends a request.

use std::{
    error::Error,
    io,
    net::SocketAddr,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
};

use bincode::error::DecodeError;
use futures::{FutureExt, future::BoxFuture};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{oneshot, watch},
    time::{Duration, timeout},
};
use wireframe::{
    app::{Envelope, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    serializer::{BincodeSerializer, Serializer},
    server::{AppFactory, WireframeServer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestResult, encode_frame, unused_listener};

#[derive(Debug, Clone, PartialEq, Eq, bincode::Encode, bincode::Decode)]
pub(crate) struct HotlinePreamble {
    /// Should always be `b"TRTPHOTL"`.
    pub(crate) magic: [u8; 8],
    /// Minimum server version this client supports.
    pub(crate) min_version: u16,
    /// Client version.
    pub(crate) client_version: u16,
}

impl HotlinePreamble {
    pub(crate) const MAGIC: [u8; 8] = *b"TRTPHOTL";

    pub(crate) fn validate(&self) -> Result<(), DecodeError> {
        if self.magic != Self::MAGIC {
            return Err(DecodeError::Other("invalid hotline preamble"));
        }
        Ok(())
    }
}

/// Route the preamble tests send their requests to.
pub(crate) const ROUTE: u32 = 1;

/// Encode a preamble announcing `client_version`, as the server decodes it.
pub(crate) fn preamble_bytes(client_version: u16) -> TestResult<Vec<u8>> {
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
pub(crate) fn request_frame() -> TestResult<Vec<u8>> {
    let envelope = Envelope::new(ROUTE, Some(7), vec![b'X']);
    let encoded = BincodeSerializer.serialize(&envelope)?;
    let mut codec = WireframeApp::<BincodeSerializer, (), Envelope>::default().length_codec();
    Ok(encode_frame(&mut codec, encoded)?)
}

/// Connect and complete the handshake, leaving the connection open.
pub(crate) async fn connect_announcing(
    addr: SocketAddr,
    client_version: u16,
) -> TestResult<TcpStream> {
    let mut stream = timeout(WAIT_LIMIT, TcpStream::connect(addr)).await??;
    stream.write_all(&preamble_bytes(client_version)?).await?;
    stream.flush().await?;
    Ok(stream)
}

/// Create a server configured with `HotlinePreamble` handlers.
pub(crate) fn server_with_handlers<F, S, E>(
    factory: F,
    success: S,
    failure: E,
) -> WireframeServer<F, HotlinePreamble>
where
    F: Fn() -> WireframeApp + Send + Sync + Clone + 'static,
    S: for<'a> Fn(&'a HotlinePreamble, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static,
    E: for<'a> Fn(&'a DecodeError, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static,
{
    WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_success(success)
        .on_preamble_decode_failure(failure)
}

/// Run the provided server while executing `block`.
pub(crate) async fn with_running_server<F, T, Fut, B>(
    server: WireframeServer<F, T>,
    block: B,
) -> TestResult
where
    F: AppFactory<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>,
    T: wireframe::preamble::Preamble,
    Fut: std::future::Future<Output = TestResult>,
    B: FnOnce(std::net::SocketAddr) -> Fut,
{
    with_running_stateful_server(server, block).await
}

/// Run a server whose application keeps connection state `C`.
///
/// [`with_running_server`] fixes `C` to `()` so its many callers need no
/// annotation; a test whose setup callback builds state names it through this
/// function instead.
pub(crate) async fn with_running_stateful_server<F, C, T, Fut, B>(
    server: WireframeServer<
        F,
        T,
        wireframe::server::Unbound,
        wireframe::serializer::BincodeSerializer,
        C,
    >,
    block: B,
) -> TestResult
where
    F: wireframe::server::AppFactory<
            wireframe::serializer::BincodeSerializer,
            C,
            wireframe::app::Envelope,
            wireframe::codec::LengthDelimitedFrameCodec,
        >,
    C: Send + 'static,
    T: wireframe::preamble::Preamble,
    Fut: std::future::Future<Output = TestResult>,
    B: FnOnce(std::net::SocketAddr) -> Fut,
{
    let listener = unused_listener()?;
    let bound_server = server.bind_existing_listener(listener)?;
    let addr = bound_server
        .local_addr()
        .ok_or_else(|| Box::<dyn Error + Send + Sync>::from("server missing local addr"))?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let handle = ServerTaskGuard::new(tokio::spawn(async move {
        bound_server
            .run_with_shutdown(async {
                drop(shutdown_rx.await);
            })
            .await
    }));

    let result = AssertUnwindSafe(async {
        let result = block(addr).await;
        let _shutdown_sent = shutdown_tx.send(());
        result
    })
    .catch_unwind()
    .await;
    let outcome = match result {
        Ok(Ok(())) => handle.join_within(WAIT_LIMIT).await,
        Ok(Err(error)) => {
            let _cleanup = handle.abort_and_join().await;
            return Err(error);
        }
        Err(payload) => {
            let _cleanup = handle.abort_and_join().await;
            std::panic::resume_unwind(payload);
        }
    };
    match outcome {
        JoinOutcome::Finished(joined_result) => {
            joined_result?;
            Ok(())
        }
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::TimedOut => Err("the server did not stop within the wait limit".into()),
    }
}

/// Alternate preamble used to verify handler overrides.
///
/// # Examples
/// ```rust,ignore
/// let preamble = OtherPreamble(1);
/// assert_eq!(preamble.0, 1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, bincode::Encode, bincode::Decode)]
pub(crate) struct OtherPreamble(pub(crate) u8);

/// Shared oneshot sender holder used by callbacks.
pub(crate) type Holder = Arc<Mutex<Option<oneshot::Sender<()>>>>;

/// Create a callback sender holder with its paired receiver.
///
/// # Examples
/// ```rust,ignore
/// let (holder, rx) = channel_holder();
/// assert!(holder.lock().unwrap().is_some());
/// drop(rx);
/// ```
pub(crate) fn channel_holder() -> (Holder, oneshot::Receiver<()>) {
    let (tx, rx) = oneshot::channel();
    (Arc::new(Mutex::new(Some(tx))), rx)
}

/// Take the sender from a mutex, returning an IO error on poison.
///
/// # Examples
/// ```rust,ignore
/// use std::sync::Mutex;
///
/// let holder = Mutex::new(Some(1));
/// let value = take_sender_io(&holder).unwrap();
/// assert_eq!(value, Some(1));
/// ```
pub(crate) fn take_sender_io<T>(holder: &Mutex<Option<T>>) -> io::Result<Option<T>> {
    holder
        .lock()
        .map_err(|e| io::Error::other(format!("lock poisoned: {e}")))
        .map(|mut guard| guard.take())
}

/// Signal the holder if a sender is still available.
///
/// # Examples
/// ```rust,ignore
/// let (holder, _rx) = channel_holder();
/// notify_holder(&holder).unwrap();
/// ```
pub(crate) fn notify_holder(holder: &Holder) -> io::Result<()> {
    if let Some(tx) = take_sender_io(holder)? {
        let _signal_sent = tx.send(());
    }
    Ok(())
}

/// Await a oneshot receiver within the provided duration.
///
/// # Examples
/// ```rust,ignore
/// # use tokio::sync::oneshot;
/// # use tokio::time::Duration;
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// let (tx, rx) = oneshot::channel();
/// let _ = tx.send(42);
/// let value = recv_within(Duration::from_millis(50), rx).await?;
/// assert_eq!(value, 42);
/// # Ok(())
/// # }
/// ```
pub(crate) async fn recv_within<T>(duration: Duration, rx: oneshot::Receiver<T>) -> TestResult<T> {
    Ok(timeout(duration, rx).await??)
}

/// Build a success callback that signals through a shared holder.
///
/// # Examples
/// ```rust,ignore
/// let (holder, _rx) = channel_holder();
/// let callback = success_cb::<HotlinePreamble>(holder);
/// ```
pub(crate) fn success_cb<P>(
    holder: Arc<Mutex<Option<oneshot::Sender<()>>>>,
) -> impl for<'a> Fn(&'a P, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> + Send + Sync + 'static
{
    move |_, _| {
        let signal_holder = holder.clone();
        Box::pin(async move {
            if let Some(tx) = take_sender_io(&signal_holder)? {
                let _signal_sent = tx.send(());
            }
            Ok(())
        })
    }
}

/// Build a failure callback that signals through a shared holder.
///
/// # Examples
/// ```rust,ignore
/// let (holder, _rx) = channel_holder();
/// let callback = failure_cb(holder);
/// ```
pub(crate) fn failure_cb(
    holder: Arc<Mutex<Option<oneshot::Sender<()>>>>,
) -> impl for<'a> Fn(&'a DecodeError, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>
+ Send
+ Sync
+ 'static {
    move |_, _| {
        let signal_holder = holder.clone();
        Box::pin(async move {
            if let Some(tx) = take_sender_io(&signal_holder)? {
                let _signal_sent = tx.send(());
            }
            Ok(())
        })
    }
}

/// Upper bound on any single wait, so a regression fails instead of hanging.
pub(crate) const WAIT_LIMIT: Duration = Duration::from_secs(5);

/// Counts the connections whose protocol setup hook has run.
///
/// Setup runs after the handshake has handed the connection to the
/// application, so a test that waits on the count knows the server has
/// finished the handshake, not merely that the client finished writing.
pub(crate) struct SetupCounter(watch::Sender<usize>);

impl SetupCounter {
    /// Create a counter and the receiver a test waits on.
    pub(crate) fn new() -> (Self, watch::Receiver<usize>) {
        let (tx, rx) = watch::channel(0);
        (Self(tx), rx)
    }

    /// Record one completed setup.
    pub(crate) fn record(&self) { self.0.send_modify(|count| *count += 1); }
}

/// Wait until `expected` connections have completed protocol setup.
pub(crate) async fn wait_for_setups(
    setups: &mut watch::Receiver<usize>,
    expected: usize,
) -> TestResult {
    let reached = timeout(WAIT_LIMIT, setups.wait_for(|count| *count >= expected)).await;
    match reached {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(closed)) => Err(format!("setup counter closed: {closed}").into()),
        Err(_) => Err(format!("fewer than {expected} connections completed setup").into()),
    }
}
