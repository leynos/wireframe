//! Length-delimited client for the connection-view integration tests.
//!
//! Each client frames requests the way the server's runtime does, so a test
//! observes the same network path a deployed peer takes.

use std::net::SocketAddr;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::Envelope,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

use super::support::bounded;

/// Client side of one connection, framed with the runtime's length prefix.
pub(crate) struct Client {
    /// Framed socket the requests travel over.
    framed: Framed<TcpStream, LengthDelimitedCodec>,
    /// Local address of the socket, which the server sees as the peer.
    pub(crate) local_addr: SocketAddr,
}

impl Client {
    /// Connect a length-delimited client to `address`.
    pub(crate) async fn connect(address: SocketAddr) -> TestResult<Self> {
        let stream = bounded("connecting to the server", TcpStream::connect(address)).await??;
        let local_addr = stream.local_addr()?;
        Ok(Self {
            framed: Framed::new(stream, LengthDelimitedCodec::new()),
            local_addr,
        })
    }

    /// Send `payload` to `route` and return the reply payload as text.
    pub(crate) async fn request(&mut self, route: u32, payload: &[u8]) -> TestResult<String> {
        self.send(route, payload).await?;
        self.reply().await
    }

    /// Send `payload` to `route` without waiting for its reply.
    pub(crate) async fn send(&mut self, route: u32, payload: &[u8]) -> TestResult {
        let envelope = Envelope::new(route, Some(1), payload.to_vec());
        let encoded = BincodeSerializer.serialize(&envelope)?;
        bounded(
            "sending a request frame",
            self.framed.send(Bytes::from(encoded)),
        )
        .await??;
        Ok(())
    }

    /// Read one reply payload as text.
    pub(crate) async fn reply(&mut self) -> TestResult<String> {
        let Some(frame) = bounded("waiting for the reply frame", self.framed.next()).await? else {
            return Err("the reply frame is missing".into());
        };
        let (reply, _): (Envelope, usize) = BincodeSerializer.deserialize(&frame?)?;
        Ok(String::from_utf8(reply.payload_bytes().to_vec())?)
    }

    /// Close the connection and wait for the server to finish with it.
    pub(crate) async fn close(mut self) -> TestResult {
        bounded(
            "closing the client's sending half",
            SinkExt::<Bytes>::close(&mut self.framed),
        )
        .await??;
        // The server closes its half once teardown is underway, so reading to
        // the end is what orders this call before the caller's assertions.
        // A frame error ends the stream too, so it is propagated: a
        // truncated frame after a valid reply must fail the test.
        while let Some(frame) = bounded("draining the connection", self.framed.next()).await? {
            frame?;
        }
        Ok(())
    }
}
