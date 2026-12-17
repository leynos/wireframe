//! Preamble sending and legacy success-handler coverage.

use std::{io, time::Duration};

use futures::FutureExt;
use rstest::rstest;
use tokio::{net::TcpListener, time::timeout};
use wireframe::{
    client::WireframeClient,
    preamble::{read_preamble, write_preamble},
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

use crate::support::{ServerAck, TestPreamble, channel_holder, check_eq, take_sender};

#[rstest]
#[tokio::test]
async fn client_sends_preamble_to_server() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    // Server task: accept connection and read preamble.
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let (preamble, _leftover) = read_preamble::<_, TestPreamble>(&mut stream)
            .await
            .expect("read preamble");
        assert!(preamble.is_valid(), "preamble magic should be valid");
        assert_eq!(preamble.version, 42, "preamble.version should equal 42");
        // Send acknowledgement.
        write_preamble(&mut stream, &ServerAck { accepted: true })
            .await
            .expect("write ack");
    });

    // Client: connect with preamble. The client and its callback run inside
    // the guarded body, so a failed connection or callback still reaps the
    // server; on success the server is joined and its result propagated.
    let _ = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let _client = WireframeClient::builder()
                .with_preamble(TestPreamble::new(42))
                .on_preamble_success(|_preamble, stream| {
                    async move {
                        // Read server acknowledgement.
                        let (ack, leftover) =
                            read_preamble::<_, ServerAck>(stream).await.map_err(|e| {
                                io::Error::new(io::ErrorKind::InvalidData, e.to_string())
                            })?;
                        if !ack.accepted {
                            return Err(io::Error::other("server should accept preamble"));
                        }
                        Ok(leftover)
                    }
                    .boxed()
                })
                .connect(addr)
                .await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn client_success_callback_receives_preamble() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (preamble_holder, preamble_rx) = channel_holder::<TestPreamble>();

    // Server task: accept and read preamble, then close.
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let (_preamble, _) = read_preamble::<_, TestPreamble>(&mut stream)
            .await
            .expect("read preamble");
        drop(stream);
    });

    let _ = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let _client = WireframeClient::builder()
                .with_preamble(TestPreamble::new(123))
                .on_preamble_success({
                    let holder = preamble_holder.clone();
                    move |preamble, _stream| {
                        let signal_holder = holder.clone();
                        let clone = preamble.clone();
                        async move {
                            if let Some(tx) = take_sender(&signal_holder) {
                                drop(tx.send(clone));
                            }
                            Ok(Vec::new())
                        }
                        .boxed()
                    }
                })
                .connect(addr)
                .await?;

            let received = timeout(Duration::from_secs(1), preamble_rx).await??;
            check_eq(&received.version, &123, "received.version should equal 123")?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn client_without_preamble_connects_normally() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let server = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.expect("accept");
        // Just accept and hold connection briefly.
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    // Connect without preamble. The guard reaps the server on every path.
    let _ = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let _client = WireframeClient::builder().connect(addr).await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn client_preamble_write_only_no_response() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (success_holder, success_rx) = channel_holder::<()>();

    // Server task: accept and read preamble.
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let (preamble, _) = read_preamble::<_, TestPreamble>(&mut stream)
            .await
            .expect("read preamble");
        assert!(preamble.is_valid(), "assertion failed: preamble.is_valid()");
        // Don't send any response - just hold connection.
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    // Client: connect with preamble but no success callback (no response
    // expected). The guard reaps the server on every path.
    let _ = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let _client = WireframeClient::builder()
                .with_preamble(TestPreamble::new(99))
                .on_preamble_success({
                    let holder = success_holder.clone();
                    move |_preamble, _stream| {
                        let signal_holder = holder.clone();
                        async move {
                            // Don't read anything, just signal success.
                            if let Some(tx) = take_sender(&signal_holder) {
                                let _signal_sent = tx.send(());
                            }
                            Ok(Vec::new())
                        }
                        .boxed()
                    }
                })
                .connect(addr)
                .await?;

            timeout(Duration::from_secs(1), success_rx).await??;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    Ok(())
}
