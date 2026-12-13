//! Verifies that a supplied stream connects through `connect_with`, and that
//! the consuming transport operations apply to it.

use tokio::io::{DuplexStream, duplex};
use wireframe::client::{ClientError, WireframeClient};

async fn connect_and_hand_over() -> Result<(), ClientError> {
    let (stream, _peer) = duplex(64);
    let client = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .connect_with(stream)
        .await?;
    let _ = client.into_transport().await?;
    Ok(())
}

async fn connect_and_close() -> Result<(), ClientError> {
    let (stream, _peer) = duplex(64);
    let client = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .connect_with(stream)
        .await?;
    client.close().await;
    Ok(())
}

fn main() {
    let _ = (connect_and_hand_over, connect_and_close);
}