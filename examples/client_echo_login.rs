//! Client example that logs in against the `echo` server.
//!
//! Start `examples/echo.rs` first, then run this example. The client sends a
//! typed login request inside an [`wireframe::app::Envelope`], receives the
//! echoed envelope, and decodes the acknowledgement payload.
//!
//! The example validates the echoed username before it logs the accepted
//! acknowledgement, so a rejected reply never produces a success record.

#![forbid(unsafe_code)]

use std::net::SocketAddr;

use tokio::net::TcpStream;
use tracing::{error, info};
use wireframe::{
    app::Envelope,
    client::WireframeClient,
    correlation::CorrelatableFrame,
    message::Message,
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
};

#[path = "support/echo_login_contract.rs"]
mod echo_login_contract;

use echo_login_contract::{LOGIN_ROUTE_ID, LoginAck, LoginRequest};

/// Fallible result used by the example's setup and protocol steps.
type ExampleResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Client configuration for a TCP stream that can replay bytes consumed while
/// negotiating the connection preamble.
type Client = WireframeClient<BincodeSerializer, RewindStream<TcpStream>, ()>;

/// Installs the default formatter once, leaving embedding applications free to
/// provide their own subscriber when this example is reused.
fn init_tracing() {
    // A host embedding this example may already own the global subscriber.
    let _subscriber_result = tracing_subscriber::fmt::try_init();
}

/// Returns the address used by the companion echo server.
fn server_addr() -> ExampleResult<SocketAddr> { Ok("127.0.0.1:7878".parse()?) }

/// Supplies the deterministic guest credentials used in the runnable example.
fn default_login() -> LoginRequest {
    LoginRequest {
        username: "guest".to_owned(),
    }
}

/// Logs the acknowledgement and its correlation token so request/response
/// pairing remains visible when several calls share a connection.
///
/// The username is formatted with `Debug` because it is server-controlled:
/// escaping control characters keeps a hostile payload from forging extra log
/// records.
fn log_acknowledgement(response: &Envelope, ack: &LoginAck) {
    info!(
        username = ?ack.username,
        correlation_id = ?response.correlation_id(),
        "decoded login acknowledgement",
    );
}

/// Rejects an acknowledgement whose echoed identity does not match the request.
/// This check keeps a successful transport exchange from being mistaken for a
/// successful application-level login.
///
/// Both usernames are escaped in the event and the returned error so a hostile
/// value cannot inject log lines or distort the failure message.
fn validate_acknowledgement(login: &LoginRequest, ack: &LoginAck) -> ExampleResult<()> {
    if ack.username != login.username {
        error!(
            sent = ?login.username,
            received = ?ack.username,
            "login acknowledgement mismatch",
        );
        let error = std::io::Error::other(format!(
            "login acknowledgement mismatch: sent {:?}, received {:?}",
            login.username, ack.username
        ));
        return Err(error.into());
    }

    Ok(())
}

/// Validates the acknowledgement before reporting it as accepted, so a rejected
/// reply never produces the success event.
fn accept_acknowledgement(
    response: &Envelope,
    login: &LoginRequest,
    ack: &LoginAck,
) -> ExampleResult<()> {
    validate_acknowledgement(login, ack)?;
    log_acknowledgement(response, ack);
    Ok(())
}

/// Encodes a login request, performs one correlated call, and decodes its reply.
/// The returned envelope is retained so callers can inspect the correlation ID.
async fn request_acknowledgement(
    client: &mut Client,
    login: &LoginRequest,
) -> ExampleResult<(Envelope, LoginAck)> {
    let payload = login.to_bytes()?;
    let request = Envelope::new(LOGIN_ROUTE_ID, None, payload);
    let response: Envelope = client.call_correlated(request).await?;
    let (ack, _) = LoginAck::from_bytes(response.payload_bytes())?;
    Ok((response, ack))
}

/// Runs the complete login handshake and reports protocol or transport errors.
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    init_tracing();

    let addr = server_addr()?;
    let mut client: Client = WireframeClient::builder().connect(addr).await?;
    let login = default_login();
    let (response, ack) = request_acknowledgement(&mut client, &login).await?;
    accept_acknowledgement(&response, &login, &ack)?;
    info!("client echo-login example completed successfully");
    Ok(())
}

fn main() -> ExampleResult<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

#[cfg(test)]
mod tests {
    //! Regression tests for acknowledgement escaping and validation order.

    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

    use rstest::rstest;
    use tracing_subscriber::fmt::MakeWriter;
    use wireframe::app::Envelope;

    use super::{
        accept_acknowledgement,
        echo_login_contract::{LoginAck, LoginRequest},
    };

    /// Writer that appends formatted tracing output to a shared buffer.
    #[derive(Clone, Debug)]
    struct CaptureWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl CaptureWriter {
        /// Creates a writer that appends to `buffer`.
        fn new(buffer: Arc<Mutex<Vec<u8>>>) -> Self { Self { buffer } }
    }

    impl Write for CaptureWriter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.buffer
                .lock()
                .map_err(|error| std::io::Error::other(error.to_string()))?
                .extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    impl<'writer> MakeWriter<'writer> for CaptureWriter {
        type Writer = Self;

        fn make_writer(&'writer self) -> Self::Writer { self.clone() }
    }

    /// Runs `action` under a subscriber that captures formatted output.
    fn capture_output<R>(action: impl FnOnce() -> R) -> (R, String) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(CaptureWriter::new(Arc::clone(&buffer)))
            .finish();
        let outcome = tracing::subscriber::with_default(subscriber, action);
        let captured = buffer.lock().expect("captured tracing buffer");
        (outcome, String::from_utf8_lossy(&captured).into_owned())
    }

    /// Returns the only captured line containing `needle`.
    fn single_line<'output>(output: &'output str, needle: &str) -> &'output str {
        let mut matching = output.lines().filter(|line| line.contains(needle));
        let first = matching
            .next()
            .unwrap_or_else(|| panic!("expected a line containing {needle:?}\n{output}"));
        assert!(
            matching.next().is_none(),
            "expected exactly one line containing {needle:?}\n{output}"
        );
        first
    }

    /// Asserts that a single-event capture cannot forge extra lines.
    fn assert_single_event_line(output: &str) {
        assert!(
            !output.contains('\r'),
            "the output must not contain a raw carriage return\n{output}"
        );
        assert_eq!(
            output.matches('\n').count(),
            1,
            "one event must occupy exactly one line\n{output}"
        );
    }

    /// A matching acknowledgement is accepted and logged exactly once.
    #[test]
    fn matching_acknowledgement_is_accepted_and_logged() {
        let response = Envelope::new(1, Some(42), Vec::new());
        let login = LoginRequest {
            username: "guest".to_owned(),
        };
        let ack = LoginAck {
            username: "guest".to_owned(),
        };

        let (outcome, output) = capture_output(|| accept_acknowledgement(&response, &login, &ack));

        assert!(
            outcome.is_ok(),
            "a matching acknowledgement must be accepted: {outcome:?}"
        );
        let acceptance = single_line(&output, "decoded login acknowledgement");
        assert!(
            acceptance.contains("username=\"guest\""),
            "the username must be Debug-formatted\n{output}"
        );
        assert!(
            acceptance.contains("correlation_id=Some(42)"),
            "the correlation ID must be logged\n{output}"
        );
        assert!(
            !output.contains("login acknowledgement mismatch"),
            "a matching acknowledgement must not log a mismatch\n{output}"
        );
        assert_single_event_line(&output);
    }

    /// A matching username carrying control characters stays escaped.
    #[test]
    fn matching_acknowledgement_escapes_control_characters() {
        let response = Envelope::new(1, Some(42), Vec::new());
        let login = LoginRequest {
            username: "a\r\n\"\\b".to_owned(),
        };
        let ack = LoginAck {
            username: "a\r\n\"\\b".to_owned(),
        };

        let (outcome, output) = capture_output(|| accept_acknowledgement(&response, &login, &ack));

        assert!(
            outcome.is_ok(),
            "a matching hostile username must still be accepted: {outcome:?}"
        );
        let acceptance = single_line(&output, "decoded login acknowledgement");
        assert!(
            acceptance.contains(r#"username="a\r\n\"\\b""#),
            "the acceptance event must contain the escaped username\n{output}"
        );
        assert!(
            acceptance.contains(r"\r\n"),
            "CR and LF must appear as escape sequences\n{output}"
        );
        assert!(
            acceptance.contains(r#"\""#),
            "double quotes must be escaped\n{output}"
        );
        assert!(
            acceptance.contains(r"\\"),
            "backslashes must be escaped\n{output}"
        );
        assert_single_event_line(&output);
    }

    /// A rejected acknowledgement is escaped and never logged as accepted.
    #[rstest]
    #[case::embedded_quote_and_backslash("a\r\n\"\\b", "x\r\n\"\\y")]
    #[case::line_breaks_with_quoting("evil\r\n\"\\admin", "evil\r\n\"\\root")]
    fn mismatched_acknowledgement_is_rejected_before_logging(
        #[case] sent_username: &str,
        #[case] received_username: &str,
    ) {
        let response = Envelope::new(1, Some(42), Vec::new());
        let login = LoginRequest {
            username: sent_username.to_owned(),
        };
        let ack = LoginAck {
            username: received_username.to_owned(),
        };

        let (outcome, output) = capture_output(|| accept_acknowledgement(&response, &login, &ack));

        let error = outcome.expect_err("a mismatched acknowledgement must be rejected");
        let expected = format!(
            concat!(
                "login acknowledgement mismatch: sent {:?}, ",
                "received {:?}"
            ),
            sent_username, received_username
        );
        assert_eq!(
            error.to_string(),
            expected,
            "both usernames must be escaped in the returned error"
        );
        let mismatch = single_line(&output, "login acknowledgement mismatch");
        assert!(
            mismatch.contains(&format!("sent={sent_username:?}")),
            "the rejected request username must be Debug-formatted\n{output}"
        );
        assert!(
            mismatch.contains(&format!("received={received_username:?}")),
            "the rejected acknowledgement username must be Debug-formatted\n{output}"
        );
        assert!(
            !output.contains("decoded login acknowledgement"),
            "a rejected acknowledgement must not log acceptance\n{output}"
        );
        assert!(
            output.contains(r"\r\n"),
            "CR and LF must appear as escape sequences\n{output}"
        );
        assert!(
            output.contains(r#"\""#),
            "double quotes must be escaped\n{output}"
        );
        assert!(
            output.contains(r"\\"),
            "backslashes must be escaped\n{output}"
        );
        assert_single_event_line(&output);
    }

    /// The exact mismatch message for CR, LF, quote and backslash payloads.
    #[test]
    fn mismatch_error_uses_debug_escaping() {
        let login = LoginRequest {
            username: "a\r\n\"\\b".to_owned(),
        };
        let ack = LoginAck {
            username: "x\r\n\"\\y".to_owned(),
        };

        let error = super::validate_acknowledgement(&login, &ack)
            .expect_err("a mismatched acknowledgement must be rejected");

        assert_eq!(
            error.to_string(),
            concat!(
                "login acknowledgement mismatch: sent \"a\\r\\n\\\"\\\\b\", ",
                "received \"x\\r\\n\\\"\\\\y\""
            ),
            "the error must escape both usernames"
        );
    }
}
