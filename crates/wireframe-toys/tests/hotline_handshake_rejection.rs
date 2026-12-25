//! Loopback tests for the Hotline handshake rejection path.
//!
//! A peer that announces the wrong magic, an unsupported version or an
//! unsupported sub-version gets the exact eight-byte rejected status reply and
//! no session bytes, and the server warns with the decoder's reason. These
//! cases guard `HotlineHandshake::validate` and the paired rejection handler.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use rstest::rstest;
use support::{assert_bytes_equal, connect, read_exact, read_to_end, send};
use tracing_test::traced_test;
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::hotline::server::hotline_toy;

/// The eight wire bytes a rejected handshake must return, independent of the
/// production constant so a changed constant cannot silently pass the test.
const EXPECTED_REJECTED_REPLY: [u8; 8] = *b"TRTP\x00\x00\x00\x01";

/// A client preamble that the Hotline toy must reject.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RejectionCase {
    /// The magic is not `TRTPHOTL`.
    BadMagic,
    /// The magic is valid but the protocol version is not 1.
    UnsupportedVersion,
    /// The magic and version are valid but the sub-version is not 2.
    UnsupportedSubVersion,
}

impl RejectionCase {
    /// Return the twelve-byte client preamble for this case.
    const fn preamble(self) -> [u8; 12] {
        match self {
            Self::BadMagic => *b"TRTPBAD!\x00\x01\x00\x02",
            Self::UnsupportedVersion => *b"TRTPHOTL\x00\x02\x00\x02",
            Self::UnsupportedSubVersion => *b"TRTPHOTL\x00\x01\x00\x09",
        }
    }

    /// Return the decoder reason the server warning must name.
    const fn reason(self) -> &'static str {
        match self {
            Self::BadMagic => "unsupported hotline handshake magic",
            Self::UnsupportedVersion => "unsupported hotline protocol version",
            Self::UnsupportedSubVersion => "unsupported hotline session sub-version",
        }
    }
}

/// Send `preamble`, assert the exact rejected reply and that the server closes
/// without writing session bytes.
async fn assert_rejection_reply(preamble: [u8; 12]) -> TestResult {
    let mut server = spawn_wireframe_server(hotline_toy()).await?;
    let mut stream = connect(server.local_addr()).await?;
    send(&mut stream, &preamble).await?;
    let reply = read_exact(&mut stream, EXPECTED_REJECTED_REPLY.len()).await?;
    assert_bytes_equal(&reply, &EXPECTED_REJECTED_REPLY)?;
    let trailing = read_to_end(&mut stream).await?;
    if !trailing.is_empty() {
        return Err(format!("rejection wrote {} trailing bytes", trailing.len()).into());
    }
    server.shutdown().await?;
    Ok(())
}

/// Whether `line` is the rejection warning naming `reason`.
fn warns_with_reason(line: &str, reason: &str) -> bool {
    line.contains(" WARN ")
        && line.contains("preamble rejected")
        && line.contains("rejection_category=\"decoder_rejection\"")
        && line.contains(reason)
}

/// Assert the server warned with the case's rejection reason.
fn assert_warning_names_reason(lines: &[&str], reason: &str) -> Result<(), String> {
    if lines.iter().any(|line| warns_with_reason(line, reason)) {
        Ok(())
    } else {
        Err(format!("no rejection warning named {reason:?}: {lines:?}"))
    }
}

/// Each invalid handshake receives the exact eight-byte rejected reply, no
/// session bytes, and a warning naming the decoder's reason.
#[traced_test]
#[rstest]
#[case::bad_magic(RejectionCase::BadMagic)]
#[case::unsupported_version(RejectionCase::UnsupportedVersion)]
#[case::unsupported_sub_version(RejectionCase::UnsupportedSubVersion)]
#[tokio::test]
async fn fx_hl_08_handshake_rejection_replies_status_one_and_warns(
    #[case] case: RejectionCase,
) -> TestResult {
    assert_rejection_reply(case.preamble()).await?;
    let reason = case.reason();
    logs_assert(|lines: &[&str]| assert_warning_names_reason(lines, reason));
    Ok(())
}
