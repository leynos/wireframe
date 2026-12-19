//! Lifecycle regression tests for [`PoolTestServer`].

use std::time::Duration;

use tokio::{
    io::AsyncReadExt,
    net::TcpStream,
    time::{sleep, timeout},
};

use super::PoolTestServer;
use crate::testkit::TestResult;

/// Yield until the server has accepted one connection, failing after a bound.
async fn wait_for_accept(server: &PoolTestServer) -> TestResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while server.connection_count() == 0 {
        if tokio::time::Instant::now() >= deadline {
            return Err("the pooled server never accepted the test connection".into());
        }
        sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// Shutdown stops the accept loop and reaps its connection tasks.
#[tokio::test]
async fn shutdown_stops_the_accept_loop_and_reaps_connections() -> TestResult {
    let mut server = PoolTestServer::start().await?;
    let addr = server.addr;
    let mut stream = TcpStream::connect(addr).await?;
    wait_for_accept(&server).await?;

    server.shutdown().await?;
    // Shutdown is idempotent.
    server.shutdown().await?;

    let mut buf = [0_u8; 1];
    let read = timeout(Duration::from_secs(2), stream.read(&mut buf)).await??;
    if read != 0 {
        return Err(format!("shutdown must close the accepted connection, read {read}").into());
    }
    if TcpStream::connect(addr).await.is_ok() {
        return Err("shutdown must close the listening socket".into());
    }
    Ok(())
}
