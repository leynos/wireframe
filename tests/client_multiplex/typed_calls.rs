//! Typed-call tests for the multiplexed client.
//!
//! These tests prove that `call_with` uses the supplied serializer on both
//! directions, including a serializer that transforms the bytes around the
//! message codec.

use tokio::time::timeout;
use wireframe::{
    message::{DecodeWith, DeserializeContext, EncodeWith},
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

use crate::support::{
    CALL_TIMEOUT,
    HEADER_LEN,
    Session,
    check,
    check_eq,
    parse_header,
    read_frame,
    write_reply,
};

/// Request payload carried by the typed-call tests.
#[derive(bincode::Encode, bincode::Decode, Copy, Clone, Debug, PartialEq, Eq)]
struct Ping(u8);

/// Reply payload carried by the typed-call tests.
#[derive(bincode::Encode, bincode::Decode, Copy, Clone, Debug, PartialEq, Eq)]
struct Pong(u8);

/// A serializer that inverts every byte around the bincode message codec.
///
/// It models a custom serializer whose `serialize` and `deserialize` apply a
/// reversible transform; decoding a reply through the message codec alone
/// would return the untransformed bytes.
struct XorSerializer;

impl Serializer for XorSerializer {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        let mut bytes = value.encode_with(self)?;
        invert(&mut bytes);
        Ok(bytes)
    }

    fn deserialize<M>(
        &self,
        bytes: &[u8],
    ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        let mut plain = bytes.to_vec();
        invert(&mut plain);
        M::decode_with(self, &plain, &DeserializeContext::empty())
    }
}

impl EncodeWith<XorSerializer> for Ping {
    fn encode_with(
        &self,
        _serializer: &XorSerializer,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(bincode::encode_to_vec(self, bincode::config::standard())?)
    }
}

impl DecodeWith<XorSerializer> for Pong {
    fn decode_with(
        _serializer: &XorSerializer,
        bytes: &[u8],
        _context: &DeserializeContext<'_>,
    ) -> Result<(Self, usize), Box<dyn std::error::Error + Send + Sync>> {
        Ok(bincode::decode_from_slice(
            bytes,
            bincode::config::standard(),
        )?)
    }
}

/// Invert every byte in `bytes`.
fn invert(bytes: &mut [u8]) {
    for byte in bytes {
        *byte ^= 0xff;
    }
}

#[tokio::test]
async fn typed_call_decodes_the_reply_through_the_codec_payload() -> TestResult {
    let mut session = Session::new(2);
    let mut peer = session.take_peer()?;
    let handle = session.handle.clone();
    let call =
        tokio::spawn(async move { handle.call_with(&BincodeSerializer, 21, &Ping(9)).await });

    let raw = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    let header = parse_header(&raw)?;
    check_eq(header.transaction_id, 21, "typed request key")?;
    let payload = raw.get(HEADER_LEN..).ok_or("payload missing")?;
    let (request, _) = bincode::decode_from_slice::<Ping, _>(payload, bincode::config::standard())?;
    check_eq(
        request,
        Ping(9),
        "the payload must be the serialized request",
    )?;

    let encoded = bincode::encode_to_vec(Pong(9), bincode::config::standard())?;
    write_reply(&mut peer, 21, &encoded).await?;

    let reply: Pong = timeout(CALL_TIMEOUT, call).await???;
    check_eq(reply, Pong(9), "typed reply")?;
    session.shutdown().await
}

#[tokio::test]
async fn typed_call_reverses_a_custom_serializer_transform() -> TestResult {
    let mut session = Session::new(2);
    let mut peer = session.take_peer()?;
    let handle = session.handle.clone();
    let call = tokio::spawn(async move { handle.call_with(&XorSerializer, 31, &Ping(7)).await });

    let raw = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    let header = parse_header(&raw)?;
    check_eq(header.transaction_id, 31, "custom-serializer request key")?;
    let payload = raw.get(HEADER_LEN..).ok_or("payload missing")?;
    let mut plain = payload.to_vec();
    invert(&mut plain);
    let (request, _) = bincode::decode_from_slice::<Ping, _>(&plain, bincode::config::standard())?;
    check(request == Ping(7), "the request must be bincode plus XOR")?;

    let mut reply = bincode::encode_to_vec(Pong(7), bincode::config::standard())?;
    invert(&mut reply);
    write_reply(&mut peer, 31, &reply).await?;

    let response: Pong = timeout(CALL_TIMEOUT, call).await???;
    check(
        response == Pong(7),
        "the serializer must reverse its transform before decoding",
    )?;
    session.shutdown().await
}
