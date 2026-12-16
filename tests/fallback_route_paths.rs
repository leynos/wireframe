//! Fallback coverage for the prepared and deprecated connection paths.
//!
//! The two drive helpers in `wireframe_testing` reach the dispatch loop by
//! different routes: one prepares the application first, the other rebuilds
//! route chains per connection. Both must consult the fallback identically, so
//! every case here runs once per path.

#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::sync::Arc;

use rstest::rstest;
use tokio_util::codec::LengthDelimitedCodec;
use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{
    TestResult,
    decode_frames,
    drive_with_frames,
    encode_frame,
    prepare_and_drive_with_frames,
};

/// Concrete application type driven by these cases.
type TestApp = WireframeApp<BincodeSerializer, (), Envelope>;

/// Identifier of a request that has no registered route.
const UNKNOWN_ID: u32 = 9_001;
/// Identifier of the registered control route.
const CONTROL_ID: u32 = 1;
/// Correlation identifier carried by every request.
const CORRELATION_ID: Option<u64> = Some(42);

/// Which connection path a case exercises.
#[derive(Clone, Copy, Debug)]
enum Path {
    /// Prepare once, then drive the prepared application.
    Prepared,
    /// Rebuild route chains per connection through the deprecated entrypoint.
    Deprecated,
}

/// Drive `app` over one in-memory connection on `path`.
async fn drive(app: TestApp, path: Path, frames: Vec<Vec<u8>>) -> TestResult<Vec<u8>> {
    match path {
        Path::Prepared => Ok(prepare_and_drive_with_frames(app, frames).await?),
        Path::Deprecated => Ok(drive_with_frames(app, frames).await?),
    }
}

/// Encode one request envelope into a length-delimited frame.
fn request_frame(id: u32, payload: &[u8]) -> TestResult<Vec<u8>> {
    let bytes =
        BincodeSerializer.serialize(&Envelope::new(id, CORRELATION_ID, payload.to_vec()))?;
    let mut codec = LengthDelimitedCodec::builder()
        .max_frame_length(2048)
        .new_codec();
    Ok(encode_frame(&mut codec, bytes)?)
}

/// Decode one response frame into its envelope.
fn decode_envelope(frame: &[u8]) -> TestResult<Envelope> {
    let (envelope, consumed): (Envelope, usize) = BincodeSerializer.deserialize(frame)?;
    if consumed != frame.len() {
        return Err("trailing bytes after the response envelope".into());
    }
    Ok(envelope)
}

/// Build an application whose fallback names the identifier it received.
fn app_with_replying_fallback() -> TestResult<TestApp> {
    let fallback: ResponseHandler<Envelope> = Arc::new(|request: &Envelope, _| {
        let reply = Envelope::new(
            request.id(),
            request.correlation_id(),
            format!("seen:{}", request.id()).into_bytes(),
        );
        Box::pin(async move { Response::Single(reply) })
    });
    Ok(WireframeApp::new()?.fallback(fallback))
}

/// Build an application whose fallback stays silent, plus a control route.
fn app_with_empty_fallback() -> TestResult<TestApp> {
    let fallback: ResponseHandler<Envelope> =
        Arc::new(|_: &Envelope, _| Box::pin(async { Response::Empty }));
    let control: ResponseHandler<Envelope> = Arc::new(|request: &Envelope, _| {
        let reply = Envelope::new(request.id(), request.correlation_id(), b"known".to_vec());
        Box::pin(async move { Response::Single(reply) })
    });
    Ok(WireframeApp::new()?
        .route_response(CONTROL_ID, control)?
        .fallback(fallback))
}

/// The fallback answers, and an empty fallback is silent, on both paths.
#[rstest]
#[case::prepared(Path::Prepared)]
#[case::deprecated(Path::Deprecated)]
#[tokio::test]
async fn both_connection_paths_answer_unknown_identifiers(#[case] path: Path) -> TestResult {
    let replies = drive_and_decode(
        path,
        app_with_replying_fallback()?,
        vec![request_frame(UNKNOWN_ID, b"ping")?],
    )
    .await?;
    let [reply] = replies.as_slice() else {
        return Err(format!("expected one reply frame, got {}", replies.len()).into());
    };
    assert_reply(reply, UNKNOWN_ID, format!("seen:{UNKNOWN_ID}").as_bytes());

    let silent_replies = drive_and_decode(
        path,
        app_with_empty_fallback()?,
        vec![
            request_frame(UNKNOWN_ID, b"ping")?,
            request_frame(CONTROL_ID, b"ping")?,
        ],
    )
    .await?;
    let [control_reply] = silent_replies.as_slice() else {
        return Err(format!("expected one reply frame, got {}", silent_replies.len()).into());
    };
    assert_reply(control_reply, CONTROL_ID, b"known");
    Ok(())
}

/// Drive one connection and decode every reply frame into its envelope.
async fn drive_and_decode(
    path: Path,
    app: TestApp,
    frames: Vec<Vec<u8>>,
) -> TestResult<Vec<Envelope>> {
    let bytes = drive(app, path, frames).await?;
    decode_frames(&bytes)?
        .iter()
        .map(|frame| decode_envelope(frame))
        .collect()
}

/// Assert a reply carried the expected identity and payload.
fn assert_reply(reply: &Envelope, id: u32, payload: &[u8]) {
    assert_eq!(reply.id(), id, "the reply identifier");
    assert_eq!(
        reply.correlation_id(),
        CORRELATION_ID,
        "the reply correlation"
    );
    assert_eq!(reply.payload_bytes(), payload, "the reply payload");
}
