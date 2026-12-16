//! A two-frame response fixture that parks its handler between frames.
//!
//! The first frame proves the server has started responding; the handler then
//! waits for `release` before yielding the second. A test can therefore hold a
//! request in flight for longer than a drain bound, and observe the listener
//! released while the response is still parked.
//!
//! Include this module with
//! `#[path = "common/parked_response.rs"] mod parked_response;`.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use futures::StreamExt;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Notify, time::timeout};
use tokio_util::codec::Framed;
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{TestError, TestResult, encode_frame};

/// Request route whose handler parks its response between frames.
const HELD_ROUTE: u32 = 63;
/// First frame payload, sent before the handler parks.
const FIRST: u8 = 5;
/// Second frame payload, sent when the test releases the handler.
const SECOND: u8 = 6;
/// Maximum frame length used by the transport.
const MAX_FRAME_LENGTH: usize = 2048;
/// Upper bound for a frame or a step that must complete.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Client stream type for the length-delimited transport.
pub type HeldClient = Framed<TcpStream, <LengthDelimitedFrameCodec as FrameCodec>::Decoder>;

/// Handle a request with a stream that stalls after its first frame.
fn held_handler(release: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let handler_release = Arc::clone(&release);
        Box::pin(async move {
            let stream: FrameStream<Envelope, ()> = Box::pin(async_stream::try_stream! {
                yield Envelope::new(HELD_ROUTE, None, vec![FIRST]);
                handler_release.notified().await;
                yield Envelope::new(HELD_ROUTE, None, vec![SECOND]);
            });
            Response::Stream(stream)
        })
    })
}

/// Build the parked-request application.
pub fn held_app(release: Arc<Notify>) -> TestResult<WireframeApp<BincodeSerializer, (), Envelope>> {
    Ok(WireframeApp::default().route_response(HELD_ROUTE, held_handler(release))?)
}

/// Encode an empty request for the held route.
pub fn build_request() -> TestResult<Vec<u8>> {
    let encoded = BincodeSerializer.serialize(&Envelope::new(HELD_ROUTE, Some(7), Vec::new()))?;
    let mut codec = WireframeApp::<BincodeSerializer, (), Envelope>::default().length_codec();
    Ok(encode_frame(&mut codec, encoded)?)
}

/// Send the held request and wait until its first frame arrives.
pub async fn open_held_request(addr: SocketAddr, request: &[u8]) -> TestResult<HeldClient> {
    let mut client = Framed::new(
        TcpStream::connect(addr).await?,
        LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH).decoder(),
    );
    client.get_mut().write_all(request).await?;
    let received = timeout(STEP_TIMEOUT, client.next())
        .await
        .map_err(|_| TestError::Msg("the parked request never produced a frame".to_owned()))?
        .transpose()?;
    let frame = received
        .ok_or_else(|| TestError::Msg("the connection ended before its first frame".to_owned()))?;
    if frame.is_empty() {
        return Err(TestError::Msg(
            "the first frame carried no payload".to_owned(),
        ));
    }
    Ok(client)
}

/// Release the handler and require its second frame.
pub async fn release_handler(mut client: HeldClient, release: &Notify) -> TestResult {
    release.notify_one();
    let received = timeout(STEP_TIMEOUT, client.next())
        .await
        .map_err(|_| TestError::Msg("the parked request was never completed".to_owned()))?
        .transpose()?;
    let frame = received
        .ok_or_else(|| TestError::Msg("the connection ended before its second frame".to_owned()))?;
    if frame.is_empty() {
        return Err(TestError::Msg(
            "the second frame carried no payload".to_owned(),
        ));
    }
    Ok(())
}
