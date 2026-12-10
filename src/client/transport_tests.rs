//! Property tests for the client transport hand-over.
//!
//! The tests drive `WireframeClient::into_transport` in
//! `src/client/transport.rs` over an in-memory duplex stream. They check that
//! an incomplete frame stays in the framing buffer and is returned with the
//! transport in wire order.

use std::time::Duration;

use futures::FutureExt;
use proptest::prelude::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    runtime::Builder,
};

use super::unread_bytes;
use crate::client::WireframeClient;

/// Preamble used by the hand-over property.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct PropertyPreamble {
    /// Arbitrary version number.
    version: u16,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// The returned bytes are exactly the unconsumed frame prefix.
    #[test]
    fn into_transport_returns_exactly_the_unconsumed_bytes(
        declared in 1_u32..32,
        sent in 0_usize..32,
        payload in proptest::collection::vec(any::<u8>(), 0..32),
    ) {
        let declared_len = usize::try_from(declared).expect("the declaration fits usize");
        let kept_payload_len = sent.min(declared_len - 1);
        let mut partial = crate::byte_order::write_network_u32(declared).to_vec();
        partial.extend(payload.into_iter().take(kept_payload_len));
        let expected = partial.clone();

        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build a current-thread runtime");
        let unread = runtime.block_on(async move {
            let (stream, mut peer) = duplex(4096);
            let mut first_write = crate::byte_order::write_network_u32(1).to_vec();
            first_write.extend_from_slice(&partial);
            peer.write_all(&first_write)
                .await
                .expect("write the acknowledgement and frame prefix");

            let partial_len = partial.len();
            let mut client = WireframeClient::builder()
                .for_stream::<DuplexStream>()
                .with_preamble(PropertyPreamble { version: 1 })
                .on_preamble_success(move |_preamble, client_stream: &mut DuplexStream| {
                    async move {
                        let mut combined = vec![0_u8; 4 + partial_len];
                        client_stream.read_exact(&mut combined).await?;
                        Ok(combined.split_off(4))
                    }
                    .boxed()
                })
                .connect_with(stream)
                .await
                .expect("connect with the supplied stream");

            // Poll once so the incomplete frame enters the framed read
            // buffer; the timeout means the frame stayed incomplete.
            let _timed_out = tokio::time::timeout(
                Duration::from_millis(20),
                client.receive::<crate::app::Envelope>(),
            )
            .await;
            let (_stream, unread) = client
                .into_transport()
                .await
                .expect("hand over the transport");
            unread
        });

        prop_assert_eq!(unread, expected);
    }

    /// Framing-buffer bytes come first, then the rewind leftover.
    #[test]
    fn hand_over_bytes_follow_wire_order(
        read_buf in proptest::collection::vec(any::<u8>(), 0..64),
        leftover in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let mut expected = read_buf.clone();
        expected.extend_from_slice(&leftover);

        prop_assert_eq!(unread_bytes(&read_buf, leftover), expected);
    }
}
