//! Exercise the current Vec contract separately from the proposed hand-off.

use std::error::Error;

use bytes::Bytes;
use protocol::{
    app::{Envelope, WireframeApp},
    benchmark_counters as counters,
    client::WireframeClient,
    message::EncodeWith,
    serializer::BincodeSerializer,
};
use tokio::io::{AsyncReadExt, DuplexStream, duplex};
use tokio_util::codec::Framed;

struct Recorded(Bytes);

impl EncodeWith<BincodeSerializer> for Recorded {
    fn encode_with(&self, _: &BincodeSerializer) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
        Ok(self.0.to_vec())
    }
}

async fn check(mut peer: DuplexStream, expected: &[u8], path: &str) -> std::io::Result<()> {
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).await?;
    assert_eq!(&wire[..4], &(expected.len() as u32).to_be_bytes());
    assert_eq!(&wire[4..], expected);
    println!("{path} wire={} {:?}", wire.len(), counters::snapshot());
    Ok(())
}

pub(super) async fn exercise() -> Result<(), Box<dyn Error>> {
    let bytes = layouts::encode_pattern(64, 64).map_err(|_| "fixture encoding")?;
    let message = Recorded(bytes.clone());
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?;
    let (mut stream, peer) = duplex(1024);
    counters::reset();
    app.send_response(&mut stream, &message).await?;
    drop(stream);
    check(peer, &bytes, "server").await?;

    let (stream, peer) = duplex(1024);
    let mut framed = Framed::new(stream, app.length_codec());
    counters::reset();
    app.send_response_framed(&mut framed, &message).await?;
    drop(framed);
    check(peer, &bytes, "raw").await?;

    for mutate in [false, true] {
        let (stream, peer) = duplex(1024);
        let mut builder = WireframeClient::builder().for_stream::<DuplexStream>();
        let mut expected = bytes.to_vec();
        let path = if mutate {
            builder = builder.before_send(|data: &mut Vec<u8>| data[0] ^= 1);
            expected[0] ^= 1;
            "client-edited"
        } else {
            "client"
        };
        let mut client = builder.connect_with(stream).await?;
        counters::reset();
        client.send(&message).await?;
        drop(client);
        check(peer, &expected, path).await?;
    }
    Ok(())
}
