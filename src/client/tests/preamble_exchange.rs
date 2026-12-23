//! Coverage for the client preamble exchange's error staging.

use std::io;

use bincode::error::EncodeError;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
};

use crate::{
    client::{
        ClientError,
        preamble_exchange::{
            PreambleConfig,
            client_error_for_exchange_error,
            client_error_for_write_error,
            perform_preamble_exchange,
        },
    },
    preamble::PreambleWriteError,
    test_helpers::ServerTaskGuard,
    testkit::{TestError, TestResult},
};

#[test]
fn encode_failure_maps_to_preamble_encode() {
    let error = client_error_for_write_error(PreambleWriteError::Encode(EncodeError::Other(
        "encode failed",
    )));

    assert!(
        matches!(error, ClientError::PreambleEncode(_)),
        "an encoding failure must stay PreambleEncode"
    );
}

#[test]
fn write_failure_maps_to_preamble_write() {
    let source = io::Error::new(io::ErrorKind::BrokenPipe, "closed");
    let error = client_error_for_write_error(PreambleWriteError::Io {
        inner: source,
        index: 0,
    });

    assert!(
        matches!(error, ClientError::PreambleWrite(_)),
        "a socket failure must be reported as PreambleWrite"
    );
}

#[test]
fn reply_io_maps_to_preamble_read() {
    let error = client_error_for_exchange_error(crate::client::PreambleExchangeError::from(
        io::Error::other("short reply"),
    ));

    assert!(
        matches!(error, ClientError::PreambleRead(_)),
        "a reply-handler I/O failure must be reported as PreambleRead"
    );
}

#[test]
fn reply_rejection_maps_to_preamble_rejected() {
    let error =
        client_error_for_exchange_error(crate::client::PreambleExchangeError::rejected("status 3"));

    assert!(
        matches!(error, ClientError::PreambleRejected(_)),
        "a reply-handler rejection must be reported as PreambleRejected"
    );
}

/// A closed write half makes the socket reject the preamble deterministically.
#[tokio::test]
async fn socket_write_failure_surfaces_as_preamble_write() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let accept = ServerTaskGuard::new(tokio::spawn(
        async move { listener.accept().await.map(|_| ()) },
    ));

    let (mut stream, accepted) = accept
        .run_and_join(async {
            let stream = TcpStream::connect(addr).await?;
            Ok::<_, TestError>(stream)
        })
        .await?;
    accepted?;
    stream.shutdown().await?;

    let Err(error) =
        perform_preamble_exchange(&mut stream, PreambleConfig::new(42_u64), None).await
    else {
        return Err("a shut-down write half must reject the preamble".into());
    };

    if !matches!(&error, ClientError::PreambleWrite(_)) {
        return Err(format!("expected PreambleWrite, got {error:?}").into());
    }
    Ok(())
}
