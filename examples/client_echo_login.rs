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
/// value cannot inject log lines or distort the failure message. The rejection
/// keeps the correlation token emitted by the pre-PR acceptance record, so a
/// rejected reply remains paired with its request.
fn validate_acknowledgement(
    response: &Envelope,
    login: &LoginRequest,
    ack: &LoginAck,
) -> ExampleResult<()> {
    if ack.username != login.username {
        error!(
            sent = ?login.username,
            received = ?ack.username,
            correlation_id = ?response.correlation_id(),
            "login acknowledgement mismatch",
        );
        let error = std::io::Error::other(format!(
            "login acknowledgement mismatch: sent {:?}, received {:?}, correlation_id {:?}",
            login.username,
            ack.username,
            response.correlation_id()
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
    validate_acknowledgement(response, login, ack)?;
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
#[path = "support/client_echo_login_tests.rs"]
mod tests;
