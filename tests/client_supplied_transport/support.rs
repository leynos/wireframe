//! Scripted peer helpers for the supplied-transport tests.

use std::io;

use futures::{FutureExt, future::BoxFuture};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::oneshot,
};

use super::{RAW_AFTER_HANDOVER, RAW_TAIL, ServerAck, TestPreamble};

/// Encode a value the way the wire format writes it.
pub(super) fn encode_wire<T: bincode::Encode>(
    value: T,
) -> Result<Vec<u8>, bincode::error::EncodeError> {
    let mut bytes = Vec::new();
    bincode::encode_into_std_write(
        value,
        &mut bytes,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    Ok(bytes)
}

/// Verify the client preamble, then write the acknowledgement and raw tail.
pub(super) async fn verify_preamble_and_write(
    mut peer: DuplexStream,
    expected_preamble: Vec<u8>,
    first_write: Vec<u8>,
    handover: oneshot::Receiver<()>,
) -> io::Result<()> {
    let mut observed = vec![0_u8; expected_preamble.len()];
    peer.read_exact(&mut observed).await?;
    assert_eq!(
        observed, expected_preamble,
        "the peer must receive the client's bincode preamble"
    );
    peer.write_all(&first_write).await?;
    let _handover = handover.await;
    peer.write_all(RAW_AFTER_HANDOVER).await
}

/// Validate the server acknowledgement and buffer the coalesced raw suffix.
pub(super) fn validate_ack<'a>(
    _preamble: &'a TestPreamble,
    stream: &'a mut DuplexStream,
) -> BoxFuture<'a, io::Result<Vec<u8>>> {
    async move {
        let mut ack = [0_u8; 4];
        stream.read_exact(&mut ack).await?;
        let (decoded, _) = bincode::borrow_decode_from_slice::<ServerAck, _>(
            &ack,
            bincode::config::standard()
                .with_big_endian()
                .with_fixed_int_encoding(),
        )
        .map_err(|_| io::Error::other("acknowledgement decode failed"))?;
        if decoded != ServerAck(1) {
            return Err(io::Error::other("peer rejected the handshake"));
        }
        Ok(RAW_TAIL.to_vec())
    }
    .boxed()
}
