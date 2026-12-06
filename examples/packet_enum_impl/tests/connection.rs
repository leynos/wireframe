//! Connection-level failure-threshold coverage.

use std::{collections::HashMap, io, time::Duration};

use rstest::{fixture, rstest};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use wireframe::{
    app::{Envelope, PreparedApp},
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::decode_frames;

use super::{CORRELATION_ID, encode_inner, huge_header_count_payload, wire_frame};
use crate::packet_enum_impl::{
    app::{ROUTE_ID, build_app},
    packet::{ExamplePacket, Frame},
    serializer::PacketEnumSerializer,
};

/// Bound on a connection drive so a stalled pipeline fails rather than hangs.
const DRIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Prepared application type used by the connection-level fixtures.
type Prepared = PreparedApp<PacketEnumSerializer, (), Envelope>;

/// Build and prepare a fresh application for one connection test.
#[fixture]
async fn prepared_app() -> Prepared {
    build_app()
        .expect("build app")
        .prepare()
        .await
        .expect("prepare")
}

/// Drive one prepared connection, writing `frames` and collecting the output.
async fn drive(prepared: &Prepared, frames: &[Vec<u8>]) -> io::Result<Vec<u8>> {
    let (mut client, server) = duplex(4096);
    let server_fut = prepared.handle_connection_result(server);
    let client_fut = async {
        for frame in frames {
            client.write_all(frame).await?;
        }
        client.shutdown().await?;
        let mut output = Vec::new();
        client.read_to_end(&mut output).await?;
        io::Result::Ok(output)
    };
    let (server_result, client_result) = tokio::join!(server_fut, client_fut);
    server_result?;
    client_result
}

/// Decode the response payload and correlation identifier from `output`.
fn response_envelopes(output: &[u8]) -> Vec<Envelope> {
    decode_frames(output)
        .expect("decode response frames")
        .into_iter()
        .map(|frame| {
            BincodeSerializer
                .deserialize::<Envelope>(&frame)
                .expect("decode response envelope")
                .0
        })
        .collect()
}

/// Build one malformed request, one valid request, and the valid inner payload.
fn malformed_and_valid(correlation_id: u64) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let valid_payload = valid_payload();
    (
        wire_frame(ROUTE_ID, Some(correlation_id), huge_header_count_payload()),
        wire_frame(ROUTE_ID, Some(correlation_id), valid_payload.clone()),
        valid_payload,
    )
}

/// Build a fresh valid Ping payload.
fn valid_payload() -> Vec<u8> {
    encode_inner(&Frame {
        headers: HashMap::new(),
        packet: ExamplePacket::Ping,
    })
}

#[rstest]
#[tokio::test]
async fn nine_failures_then_a_valid_frame_completes(#[future] prepared_app: Prepared) {
    let prepared = prepared_app.await;
    let (malformed, valid, expected_payload) = malformed_and_valid(CORRELATION_ID);
    let mut frames = vec![malformed; 9];
    frames.push(valid);
    let output = tokio::time::timeout(DRIVE_TIMEOUT, drive(&prepared, &frames))
        .await
        .expect("drive must finish")
        .expect("nine failures must not close the connection");
    let responses = response_envelopes(&output);
    assert_eq!(responses.len(), 1, "one response expected");
    let response = responses.first().expect("one response expected");
    assert_eq!(
        response.correlation_id(),
        Some(CORRELATION_ID),
        "response must preserve the correlation id"
    );
    assert_eq!(
        response.payload_bytes(),
        expected_payload,
        "response must echo the valid payload"
    );
}

#[rstest]
#[tokio::test]
async fn ten_failures_close_the_connection(#[future] prepared_app: Prepared) {
    let prepared = prepared_app.await;
    let (malformed, ..) = malformed_and_valid(CORRELATION_ID);
    let frames = vec![malformed; 10];
    let error = tokio::time::timeout(DRIVE_TIMEOUT, drive(&prepared, &frames))
        .await
        .expect("drive must finish")
        .expect_err("ten failures must close the connection");
    assert_eq!(
        error.kind(),
        io::ErrorKind::InvalidData,
        "unexpected error kind"
    );
    assert!(
        error
            .to_string()
            .contains("too many deserialization failures"),
        "unexpected message: {error}"
    );
}

#[rstest]
#[tokio::test]
async fn a_valid_frame_resets_the_failure_count(#[future] prepared_app: Prepared) {
    let prepared = prepared_app.await;
    let (malformed, valid, _) = malformed_and_valid(CORRELATION_ID);
    let mut frames = vec![malformed.clone(); 9];
    frames.push(valid);
    frames.extend(std::iter::repeat_n(malformed, 9));
    frames.push(wire_frame(
        ROUTE_ID,
        Some(CORRELATION_ID + 1),
        valid_payload(),
    ));
    let output = tokio::time::timeout(DRIVE_TIMEOUT, drive(&prepared, &frames))
        .await
        .expect("drive must finish")
        .expect("a completed message must reset the counter");
    assert_eq!(
        response_envelopes(&output).len(),
        2,
        "two responses expected"
    );
}

#[rstest]
#[tokio::test]
async fn exhausted_connection_does_not_affect_another_connection(#[future] prepared_app: Prepared) {
    let prepared = prepared_app.await;
    let (malformed, valid, _) = malformed_and_valid(CORRELATION_ID);
    let exhausted = vec![malformed; 10];
    tokio::time::timeout(DRIVE_TIMEOUT, drive(&prepared, &exhausted))
        .await
        .expect("drive B must finish")
        .expect_err("connection B must be closed");
    let request = vec![valid];
    let output = tokio::time::timeout(DRIVE_TIMEOUT, drive(&prepared, &request))
        .await
        .expect("drive A must finish")
        .expect("connection A must complete");
    assert_eq!(
        response_envelopes(&output).len(),
        1,
        "connection A responds"
    );
}
