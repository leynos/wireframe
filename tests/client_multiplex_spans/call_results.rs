//! Typed calls record one span across serialization, exchange and decode.
//!
//! These tests reuse the root test module's adapter, frame writer and bounded
//! waits, so each failure path is exercised over the same fixed-header codec.

use tokio::{
    io::{AsyncReadExt, duplex},
    time::timeout,
};
use wireframe::{
    client::{MultiplexConfig, multiplex},
    codec::examples::FixedHeaderFrameCodec,
    message::{DecodeWith, DeserializeContext, EncodeWith},
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

use crate::{
    FixedHeaderIds,
    HEADER_LEN,
    WAIT,
    fallible_check::check,
    support::{has_field, install, log},
    write_reply,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct TypedPing(u8);

#[derive(bincode::Encode, bincode::Decode)]
struct TypedPong(u8);

/// A serializer whose request encoding always fails.
struct FailingSerializer;

impl Serializer for FailingSerializer {
    fn serialize<M>(&self, _value: &M) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        Err("serialize failed".into())
    }

    fn deserialize<M>(
        &self,
        _bytes: &[u8],
    ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        Err("deserialize failed".into())
    }
}

/// Request type for the failing serializer.
struct FailingRequest;

impl EncodeWith<FailingSerializer> for FailingRequest {
    fn encode_with(
        &self,
        _serializer: &FailingSerializer,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Vec::new())
    }
}

/// Reply type for the failing serializer.
struct FailingReply;

impl DecodeWith<FailingSerializer> for FailingReply {
    fn decode_with(
        _serializer: &FailingSerializer,
        _bytes: &[u8],
        _context: &DeserializeContext<'_>,
    ) -> Result<(Self, usize), Box<dyn std::error::Error + Send + Sync>> {
        Err("deserialize failed".into())
    }
}

#[tokio::test]
async fn a_serialization_failure_is_recorded_inside_the_call_span() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (client, _peer) = duplex(4096);
    let (handle, _driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let outcome: Result<FailingReply, _> = handle
        .call_with(&FailingSerializer, 11, &FailingRequest)
        .await;
    check(outcome.is_err(), "the serializer must reject the request")?;

    check(
        has_field(&log, "multiplex_call", "key", "11"),
        "the serialization failure must be inside the call span",
    )?;
    check(
        has_field(&log, "multiplex_call", "result", "err"),
        "the serialization failure must record an error result",
    )?;
    Ok(())
}

#[tokio::test]
async fn a_reply_decode_failure_records_an_error_result() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        let reply: Result<TypedPong, _> = call_handle
            .call_with(&BincodeSerializer, 13, &TypedPing(7))
            .await;
        reply
    });
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;
    write_reply(&mut peer, 13, b"").await?;

    let outcome = timeout(WAIT, call).await??;
    check(outcome.is_err(), "an undecodable reply must fail the call")?;
    handle.close();
    let driver_outcome = timeout(WAIT, driver_task).await??;
    driver_outcome?;

    check(
        has_field(&log, "multiplex_call", "key", "13"),
        "the decode failure must be inside the call span",
    )?;
    check(
        has_field(&log, "multiplex_call", "result", "err"),
        "the decode failure must record an error result",
    )?;
    Ok(())
}
