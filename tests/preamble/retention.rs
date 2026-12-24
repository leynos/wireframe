//! A preamble is retained only for a connection that reaches the application.
//!
//! A connection handed to a raw phase never reaches it, so its preamble is
//! released before that phase runs. Each test decodes a preamble type that counts its own live
//! instances, so a value left behind by a failed or rejected handshake shows up as a census
//! that never returns to zero. Every test owns a distinct preamble type and
//! census, which keeps the counts independent when tests share a process.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bincode::error::DecodeError;
use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    time::{Duration, sleep, timeout},
};
use wireframe::{
    app::WireframeApp,
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    server::{PreambleOutcome, WireframeServer},
};
use wireframe_testing::{TestResult, factory};

use crate::support::{
    SetupCounter,
    WAIT_LIMIT,
    channel_holder,
    notify_holder,
    recv_within,
    wait_for_setups,
    with_running_server,
};

#[path = "../../wireframe_testing/src/test_runtime.rs"]
mod test_runtime;

/// Version byte the tracked preambles refuse after constructing themselves.
const REFUSED_VERSION: u8 = 0xff;

/// Counts the instances of one tracked preamble type.
struct Census {
    /// Instances constructed so far.
    decoded: AtomicUsize,
    /// Instances constructed and not yet dropped.
    live: AtomicUsize,
}

impl Census {
    const fn new() -> Self {
        Self {
            decoded: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
        }
    }

    fn record_decoded(&self) {
        self.decoded.fetch_add(1, Ordering::SeqCst);
        self.live.fetch_add(1, Ordering::SeqCst);
    }

    fn record_dropped(&self) { self.live.fetch_sub(1, Ordering::SeqCst); }

    fn decoded(&self) -> usize { self.decoded.load(Ordering::SeqCst) }

    fn live(&self) -> usize { self.live.load(Ordering::SeqCst) }

    /// Wait until `live` reaches `expected`, or fail after [`WAIT_LIMIT`].
    async fn wait_for_live(&self, expected: usize) -> TestResult {
        let reached = async {
            while self.live() != expected {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(WAIT_LIMIT, reached).await.map_err(|_| {
            format!(
                "live preambles stayed at {} instead of reaching {expected}",
                self.live()
            )
            .into()
        })
    }

    /// Fail unless exactly `expected` preambles were ever constructed.
    ///
    /// Guards against a vacuous pass: a census that never counted a value
    /// would also report nothing retained.
    fn check_decoded(&self, expected: usize) -> TestResult {
        let decoded = self.decoded();
        if decoded == expected {
            return Ok(());
        }
        Err(format!("expected {expected} decoded preambles, got {decoded}").into())
    }
}

/// Define a one-byte preamble type whose instances are counted by `$census`.
///
/// Decoding constructs the value before it validates the version, so a
/// refused version exercises the path where a value existed and had to go.
macro_rules! tracked_preamble {
    ($name:ident, $census:ident) => {
        static $census: Census = Census::new();

        struct $name;

        impl<'de> bincode::BorrowDecode<'de, ()> for $name {
            fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = ()>>(
                decoder: &mut D,
            ) -> Result<Self, DecodeError> {
                let version = <u8 as bincode::Decode<()>>::decode(decoder)?;
                $census.record_decoded();
                let preamble = Self;
                if version == REFUSED_VERSION {
                    return Err(DecodeError::Other("refused preamble version"));
                }
                Ok(preamble)
            }
        }

        impl Drop for $name {
            fn drop(&mut self) { $census.record_dropped(); }
        }
    };
}

tracked_preamble!(ServedPreamble, SERVED);
tracked_preamble!(RejectedPreamble, REJECTED);
tracked_preamble!(UndecodablePreamble, UNDECODABLE);
tracked_preamble!(AbandonedPreamble, ABANDONED);
tracked_preamble!(HandedOverPreamble, HANDED_OVER);

/// Open a connection and send a one-byte preamble.
async fn connect_with_version(addr: SocketAddr, version: u8) -> TestResult<TcpStream> {
    let mut stream = timeout(WAIT_LIMIT, TcpStream::connect(addr)).await??;
    stream.write_all(&[version]).await?;
    stream.flush().await?;
    Ok(stream)
}

/// Wait for the server to close its side of `stream`.
async fn wait_for_close(stream: &mut TcpStream) -> TestResult {
    let mut rest = Vec::new();
    timeout(WAIT_LIMIT, stream.read_to_end(&mut rest)).await??;
    Ok(())
}

/// Protocol that reports when the application has taken a connection.
struct HandOffSignal(SetupCounter);

impl WireframeProtocol for HandOffSignal {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, _handle: PushHandle<Bytes>, _ctx: &mut ConnectionContext) {
        self.0.record();
    }
}

/// An accepted preamble lives exactly as long as its connection.
#[tokio::test]
async fn accepted_preamble_is_dropped_with_its_connection() -> TestResult {
    let (counter, mut handed_off) = SetupCounter::new();
    let app: WireframeApp = WireframeApp::new()?.with_protocol(HandOffSignal(counter));
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<ServedPreamble>();

    with_running_server(server, |addr| async move {
        let mut stream = connect_with_version(addr, 1).await?;
        // Wait until the application owns the connection, so the live value
        // is the one the connection carries and not the decoder's temporary.
        wait_for_setups(&mut handed_off, 1).await?;
        SERVED.wait_for_live(1).await?;

        stream.shutdown().await?;
        wait_for_close(&mut stream).await?;
        SERVED.wait_for_live(0).await
    })
    .await?;

    SERVED.check_decoded(1)
}

/// A preamble the success callback rejects is not kept.
#[tokio::test]
async fn rejected_preamble_is_not_retained() -> TestResult {
    let server = WireframeServer::new(factory())
        .workers(1)
        .with_preamble::<RejectedPreamble>()
        .on_preamble_decode_success(|_: &RejectedPreamble, _| {
            Box::pin(async { Err(io::Error::other("peer refused by policy")) })
        });

    with_running_server(server, |addr| async move {
        let mut stream = connect_with_version(addr, 1).await?;
        wait_for_close(&mut stream).await?;
        // The server is still running here, so nothing but the handshake's own
        // clean-up can have released the value.
        REJECTED.wait_for_live(0).await
    })
    .await?;

    REJECTED.check_decoded(1)
}

/// A preamble that fails to decode after it was constructed is not kept.
#[tokio::test]
async fn undecodable_preamble_is_not_retained() -> TestResult {
    let server = WireframeServer::new(factory())
        .workers(1)
        .with_preamble::<UndecodablePreamble>();

    with_running_server(server, |addr| async move {
        let mut stream = connect_with_version(addr, REFUSED_VERSION).await?;
        wait_for_close(&mut stream).await?;
        UNDECODABLE.wait_for_live(0).await
    })
    .await?;

    UNDECODABLE.check_decoded(1)
}

/// A handshake abandoned by server shutdown while its success callback is
/// still pending does not keep the preamble it was lending.
#[test]
fn preamble_of_a_handshake_abandoned_by_shutdown_is_not_retained() -> TestResult {
    test_runtime::run(
        async move {
            let (entered, callback_entered) = channel_holder();
            let server = WireframeServer::new(factory())
                .workers(1)
                .with_preamble::<AbandonedPreamble>()
                .on_preamble_decode_success(move |_: &AbandonedPreamble, _| {
                    let entered_signal = Arc::clone(&entered);
                    Box::pin(async move {
                        notify_holder(&entered_signal)?;
                        std::future::pending::<io::Result<()>>().await
                    })
                });

            let serving = with_running_server(server, |addr| async move {
                let _stream = connect_with_version(addr, 1).await?;
                // The callback has started and never resolves, so the handshake is
                // lending the value until the shutdown after this block abandons it.
                recv_within(WAIT_LIMIT, callback_entered).await?;
                ABANDONED.wait_for_live(1).await
            });
            // Retain the operation after its watchdog expires so even the failure
            // path observes the server's cleanup before reporting the expired bound.
            tokio::pin!(serving);
            if let Ok(result) = timeout(WAIT_LIMIT, serving.as_mut()).await {
                result?;
            } else {
                let _cleanup = serving.await;
                return Err("server did not stop while the success callback was pending".into());
            }

            // The server task has been joined, which guarantees the handshake future
            // was dropped; the value it was lending must have gone with it.
            ABANDONED.wait_for_live(0).await?;
            ABANDONED.check_decoded(1)
        },
        WAIT_LIMIT + Duration::from_secs(2),
    )?
}

/// Hand the connection to a raw phase that reports its start through
/// `entered` and then keeps the stream until `release` fires.
fn held_raw_phase(entered: Arc<Notify>, release: Arc<Notify>) -> PreambleOutcome {
    PreambleOutcome::handover(move |stream, _unread| {
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            drop(stream);
        })
    })
}

/// A connection handed to a raw phase never enters the application, so its
/// preamble is released before that phase runs instead of living as long as
/// the connection does.
#[tokio::test]
async fn handed_over_preamble_is_not_carried_into_the_raw_phase() -> TestResult {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (raw_entered, raw_release) = (Arc::clone(&entered), Arc::clone(&release));
    let server = WireframeServer::new(factory())
        .workers(1)
        .with_preamble::<HandedOverPreamble>()
        .on_preamble_decode_outcome(move |_: &HandedOverPreamble, _| {
            let entered_signal = Arc::clone(&raw_entered);
            let release_signal = Arc::clone(&raw_release);
            Box::pin(async move { Ok(held_raw_phase(entered_signal, release_signal)) })
        });

    with_running_server(server, |addr| async move {
        let mut stream = connect_with_version(addr, 1).await?;
        timeout(WAIT_LIMIT, entered.notified())
            .await
            .map_err(|_| "the raw phase never started")?;
        // The raw phase still owns the stream here, so only the hand-over
        // itself can have released the value.
        HANDED_OVER.wait_for_live(0).await?;
        release.notify_one();
        wait_for_close(&mut stream).await
    })
    .await?;

    HANDED_OVER.check_decoded(1)
}
