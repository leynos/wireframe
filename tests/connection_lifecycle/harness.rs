//! Shared state and wire helpers for the lifecycle composition regression.
//!
//! One connection is observed through a real socket. The protocol double
//! captures the connection's push handle, and the handler queues its pushes
//! there before it parks, holding the reply in flight. The test releases it
//! only after the close request and the inactivity deadline are both pending.

use std::{
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    time::timeout,
};
use wireframe::{
    app::{Envelope, ResponseHandler},
    byte_order::read_network_u32,
    correlation::CorrelatableFrame,
    hooks::{ConnectionContext, WireframeProtocol},
    inactivity::{InactivityDecision, InactivityExpiry},
    push::PushHandle,
    response::Response,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

use crate::{protocol_request::request_frame, server_harness::EVENT_TIMEOUT};

/// Route the regression dispatches to.
pub const ROUTE: u32 = 41;

/// Correlation identifier the client sends and the reply inherits.
pub const REQUEST_CORRELATION: u64 = 7;

/// Correlation identifier the first follow-up carries.
pub const OTHER_CORRELATION: u64 = 99;

/// Inactivity period, short enough to fall due while the reply is parked.
pub const PERIOD: Duration = Duration::from_millis(200);

/// Graceful close deadline, long enough to cover the drag.
pub const GRACE: Duration = Duration::from_secs(5);

/// Reply payload the handler returns.
pub const REPLY: &[u8] = b"reply";

/// First ordered follow-up payload.
pub const FIRST_FOLLOW_UP: &[u8] = b"follow-1";

/// Second ordered follow-up payload.
pub const SECOND_FOLLOW_UP: &[u8] = b"follow-2";

/// First push the handler queues on its own connection.
pub const PUSH_A: &[u8] = b"push-a";

/// Second push the handler queues on its own connection.
pub const PUSH_B: &[u8] = b"push-b";

/// Frame the protocol would push if an expiry were delivered.
pub const EXPIRY_NOTICE: &[u8] = b"expired";

/// Frames the completed graceful path must carry in total.
pub const EXPECTED_FRAMES: usize = 5;

/// Lock a mutex, recovering the guard if an earlier holder panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// State shared by the protocol double, the handler, and the test.
#[derive(Clone, Default)]
pub struct Lifecycle {
    /// Push handle captured during connection setup.
    handle: Arc<Mutex<Option<PushHandle<Bytes>>>>,
    /// Number of inactivity expiries the protocol observed.
    expiries: Arc<AtomicUsize>,
    /// Whether the handler failed to queue a push.
    push_failed: Arc<AtomicBool>,
    /// Fired when the handler starts.
    entered: Arc<Notify>,
    /// Fired once the handler's own pushes were accepted.
    queued: Arc<Notify>,
    /// Fired by the test to let the parked handler return its reply.
    release: Arc<Notify>,
}

impl Lifecycle {
    /// Store the handle connection setup received.
    fn set_handle(&self, handle: PushHandle<Bytes>) { *lock(&self.handle) = Some(handle); }

    /// Clone the captured handle, if setup has run.
    pub fn handle(&self) -> Option<PushHandle<Bytes>> { lock(&self.handle).clone() }

    /// Return the number of expiries the protocol observed.
    pub fn expiries(&self) -> usize { self.expiries.load(Ordering::SeqCst) }

    /// Return whether the handler failed to queue a push.
    pub fn push_failed(&self) -> bool { self.push_failed.load(Ordering::SeqCst) }

    /// Wait until the handler starts, failing after the event bound.
    pub async fn wait_entered(&self) -> TestResult {
        timeout(EVENT_TIMEOUT, self.entered.notified())
            .await
            .map_err(|_| "the handler never started")?;
        Ok(())
    }

    /// Wait until the handler's own pushes are queued.
    pub async fn wait_queued(&self) -> TestResult {
        timeout(EVENT_TIMEOUT, self.queued.notified())
            .await
            .map_err(|_| "the handler never queued its pushes")?;
        Ok(())
    }

    /// Release the parked handler so it returns its reply.
    pub fn release(&self) { self.release.notify_one(); }

    /// Queue the handler's own pushes, recording a refusal.
    async fn queue_own_pushes(&self, handle: &PushHandle<Bytes>) {
        for push in [PUSH_A, PUSH_B] {
            if handle
                .push_high_priority(Bytes::from_static(push))
                .await
                .is_err()
            {
                self.push_failed.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Await the release signal from inside the handler.
    async fn await_release(&self) { self.release.notified().await; }
}

/// Protocol double that captures the push handle and observes expiries.
#[derive(Clone, Default)]
pub struct LifecycleProtocol {
    /// State shared with the test and the handler.
    shared: Lifecycle,
}

impl LifecycleProtocol {
    /// Build the protocol over `shared`.
    pub fn new(shared: Lifecycle) -> Self { Self { shared } }
}

impl WireframeProtocol for LifecycleProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {
        self.shared.set_handle(handle);
    }

    fn on_inactivity_expired(
        &self,
        expiry: &mut InactivityExpiry<Self::Frame>,
        _ctx: &mut ConnectionContext,
    ) -> InactivityDecision {
        self.shared.expiries.fetch_add(1, Ordering::SeqCst);
        expiry.push_frame(Bytes::from_static(EXPIRY_NOTICE));
        InactivityDecision::Close
    }
}

/// Build the handler that parks with its reply in flight.
///
/// The handler queues both pushes before parking, so the close finds accepted
/// output already waiting. On release it returns the reply with its ordered
/// follow-ups.
pub fn lifecycle_handler(state: Lifecycle) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let shared = state.clone();
        let correlation = request.correlation_id();
        Box::pin(async move {
            shared.entered.notify_one();
            let Some(handle) = shared.handle() else {
                shared.push_failed.store(true, Ordering::SeqCst);
                shared.queued.notify_one();
                shared.await_release().await;
                return Response::Empty;
            };
            shared.queue_own_pushes(&handle).await;
            shared.queued.notify_one();
            shared.await_release().await;
            Response::Single(Envelope::new(ROUTE, correlation, REPLY.to_vec())).with_follow_ups(
                vec![
                    Envelope::new(ROUTE, Some(OTHER_CORRELATION), FIRST_FOLLOW_UP.to_vec()),
                    Envelope::new(ROUTE, None, SECOND_FOLLOW_UP.to_vec()),
                ],
            )
        })
    })
}

/// Decode one length-delimited payload as an envelope, when it is one.
pub fn decode_envelope(payload: &[u8]) -> Option<Envelope> {
    BincodeSerializer
        .deserialize::<Envelope>(payload)
        .ok()
        .map(|(envelope, _)| envelope)
}

/// Read length-delimited frames until the peer closes the stream.
///
/// A frame is only recorded once its payload has been read in full, so the
/// end of the stream after the last frame is the peer's EOF.
pub async fn read_until_eof(client: &mut TcpStream) -> TestResult<Vec<Vec<u8>>> {
    let mut frames = Vec::new();
    loop {
        let mut prefix = [0_u8; 4];
        match timeout(EVENT_TIMEOUT, client.read_exact(&mut prefix)).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err("the connection never reached EOF".into()),
        }
        let length = usize::try_from(read_network_u32(
            prefix
                .as_slice()
                .try_into()
                .map_err(|_| "frame prefix should be four bytes")?,
        ))
        .map_err(|_| "a frame length must fit a usize")?;
        let mut payload = vec![0_u8; length];
        timeout(EVENT_TIMEOUT, client.read_exact(&mut payload))
            .await
            .map_err(|_| "a frame was not flushed in full")??;
        frames.push(payload);
    }
    Ok(frames)
}

/// Send one request for `route`.
pub async fn send_request(client: &mut TcpStream, route: u32) -> TestResult {
    client.write_all(&request_frame(route)?).await?;
    Ok(())
}
