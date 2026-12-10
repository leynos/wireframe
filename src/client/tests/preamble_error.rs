//! Display, source and recycling coverage for preamble errors.

use std::{error::Error, io};

use rstest::rstest;

use crate::client::{ClientError, PreambleExchangeError};

/// Protocol-defined rejection payload used to prove the source chain.
#[derive(Debug, thiserror::Error)]
#[error("server status {0}")]
struct RejectedStatus(u8);

#[test]
fn io_exchange_error_preserves_the_io_source() {
    let error =
        PreambleExchangeError::from(io::Error::new(io::ErrorKind::UnexpectedEof, "short reply"));

    assert_eq!(
        error.to_string(),
        "failed to read preamble response: short reply",
        "the I/O display must match the pre-existing read-error wording"
    );
    assert_eq!(
        error.source().map(ToString::to_string).as_deref(),
        Some("short reply"),
        "the original I/O error must remain the source"
    );
}

#[test]
fn rejection_keeps_protocol_data_as_its_source() {
    let error = PreambleExchangeError::rejected(RejectedStatus(3));

    assert_eq!(
        error.to_string(),
        "preamble rejected: server status 3",
        "the rejection display must name the protocol data"
    );
    let source = error
        .source()
        .and_then(|source| source.downcast_ref::<RejectedStatus>());
    assert_eq!(
        source.map(|status| status.0),
        Some(3),
        "the protocol-defined error must remain the source"
    );
}

#[test]
fn client_rejection_matches_without_downcasting_an_io_error() {
    let error = ClientError::PreambleRejected(Box::new(RejectedStatus(7)));

    assert_eq!(
        error.to_string(),
        "preamble rejected: server status 7",
        "the client error must expose the rejection display"
    );
    assert!(
        error.should_recycle_connection(),
        "a rejected handshake must never leave its socket in the pool"
    );

    match error {
        ClientError::PreambleRejected(source) => {
            let status = source
                .downcast_ref::<RejectedStatus>()
                .expect("the rejection must retain its protocol payload");
            assert_eq!(status.0, 7, "the protocol payload must be unchanged");
        }
        other => panic!("expected PreambleRejected, got {other:?}"),
    }
}

#[test]
fn client_write_error_names_the_write_and_keeps_the_source() {
    let error = ClientError::PreambleWrite(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));

    assert_eq!(
        error.to_string(),
        "failed to write preamble: closed",
        "the client error must name the transport failure"
    );
    assert_eq!(
        error.source().map(ToString::to_string).as_deref(),
        Some("closed"),
        "the socket error must remain the source"
    );
}

#[rstest]
#[case(
    ClientError::PreambleEncode(bincode::error::EncodeError::Other("encode")),
    false
)]
#[case(ClientError::PreambleWrite(io::Error::other("write")), true)]
#[case(ClientError::PreambleRead(io::Error::other("read")), true)]
#[case(ClientError::PreambleRejected(Box::new(RejectedStatus(1))), true)]
#[case(ClientError::PreambleTimeout, true)]
fn preamble_errors_have_the_expected_recycle_rule(
    #[case] error: ClientError,
    #[case] expected: bool,
) {
    assert_eq!(
        error.should_recycle_connection(),
        expected,
        "should_recycle_connection() should equal expected for {error:?}"
    );
}
