//! Fixture server that answers the login handshake with a hostile username.
//!
//! The server binds the documented login port, accepts one connection, reads
//! the login envelope, and replies on the same route with an acknowledgement
//! whose username carries CR, LF, a double quote and a backslash. The
//! documentation test suite re-runs the current test binary with `--ignored`
//! to start this fixture, so the real `client_echo_login` executable can be
//! observed against a malicious or faulty peer.

use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
};

use bytes::BytesMut;
use wireframe::{
    app::Envelope,
    correlation::CorrelatableFrame,
    frame::LengthFormat,
    message::Message,
    serializer::{BincodeSerializer, Serializer},
};

#[path = "../../examples/support/echo_login_contract.rs"]
mod echo_login_contract;

use echo_login_contract::{LOGIN_ROUTE_ID, LoginAck, LoginRequest};

/// Port the client example connects to.
const LOGIN_PORT: u16 = 7878;

/// Length prefix the client's default codec uses: 4-byte big-endian.
const FRAME_FORMAT: LengthFormat = LengthFormat::u32_be();

/// Username the fixture reports back to the client.
pub(crate) const HOSTILE_USERNAME: &str = "a\r\n\"\\b";

/// Byte prefix announcing that the fixture is listening.
pub(crate) const HOSTILE_SERVER_READY: &[u8] = b"hostile login server started\n";

/// Encodes one envelope in the transport's frame format.
fn framed(envelope: &Envelope) -> io::Result<Vec<u8>> {
    let body = BincodeSerializer
        .serialize(envelope)
        .map_err(io::Error::other)?;
    let mut frame = BytesMut::with_capacity(FRAME_FORMAT.bytes() + body.len());
    FRAME_FORMAT.write_len(body.len(), &mut frame)?;
    frame.extend_from_slice(&body);
    Ok(frame.to_vec())
}

/// Reads one length-prefixed envelope from `stream`.
fn read_request(stream: &mut TcpStream) -> io::Result<Envelope> {
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length)?;
    let width = FRAME_FORMAT.read_len(&length)?;
    let mut body = vec![0_u8; width];
    stream.read_exact(&mut body)?;
    let (envelope, _) = BincodeSerializer
        .deserialize(&body)
        .map_err(io::Error::other)?;
    Ok(envelope)
}

/// Serves one login exchange, then exits.
fn serve_once() -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", LOGIN_PORT))?;
    io::stderr().lock().write_all(HOSTILE_SERVER_READY)?;
    let (mut stream, _) = listener.accept()?;
    let request = read_request(&mut stream)?;
    // Decode the request so the fixture proves it received a real login, and
    // keep its route on the acknowledgement.
    let (login, _) = LoginRequest::from_bytes(request.payload_bytes()).map_err(io::Error::other)?;
    debug_assert_eq!(login.username, "guest", "the example sends guest");
    let payload = LoginAck {
        username: HOSTILE_USERNAME.to_owned(),
    }
    .to_bytes()
    .map_err(io::Error::other)?;
    let response = Envelope::new(LOGIN_ROUTE_ID, request.correlation_id(), payload);
    stream.write_all(&framed(&response)?)?;
    stream.flush()
}

/// Subprocess entry point for the hostile fixture.
#[test]
#[ignore = "subprocess fixture for the hostile-login end-to-end test"]
fn fixture_server() -> io::Result<()> { serve_once() }
