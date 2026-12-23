//! Integration tests for the wireframe client runtime.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{future::Future, io, time::Duration};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rstest::rstest;
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    WireframeError,
    app::Envelope,
    client::{ClientCodecConfig, ClientError, ClientProtocolError, WireframeClient},
    correlation::CorrelatableFrame,
    message::Message,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};

#[path = "../examples/support/echo_login_contract.rs"]
mod echo_login_contract;

use echo_login_contract::{LOGIN_ROUTE_ID, LoginAck, LoginRequest};

#[derive(bincode::Encode, bincode::BorrowDecode, Debug, PartialEq, Eq)]
struct ClientPayload {
    data: Vec<u8>,
}

#[derive(bincode::Encode, bincode::BorrowDecode, Debug, PartialEq, Eq)]
struct Ping(u64);

#[derive(bincode::Encode, bincode::BorrowDecode, Debug, PartialEq, Eq)]
struct Metrics {
    values: Vec<u16>,
}

async fn spawn_sample_echo_server() -> io::Result<(std::net::SocketAddr, ServerTaskGuard<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let task = ServerTaskGuard::new(tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());

        while let Some(Ok(frame)) = framed.next().await {
            if framed.send(frame.freeze()).await.is_err() {
                break;
            }
        }
    }));

    Ok((addr, task))
}

/// Error type used by the guarded bodies in these tests.
type BodyError = Box<dyn std::error::Error + Send + Sync>;

/// Natural-completion bound after a finite server's client body succeeds.
const SERVER_JOIN_BOUND: Duration = Duration::from_secs(2);

/// Require natural completion while retaining guarded cleanup for body failures.
async fn run_finite_server(
    server: ServerTaskGuard<()>,
    body: impl Future<Output = Result<(), BodyError>>,
) -> Result<(), BodyError> {
    let ((), outcome) = server.run_and_join_within(SERVER_JOIN_BOUND, body).await?;
    match outcome {
        JoinOutcome::Finished(()) => Ok(()),
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::TimedOut => {
            Err(format!("finite server did not finish within {SERVER_JOIN_BOUND:?}").into())
        }
    }
}

#[tokio::test]
async fn client_round_trips_multiple_message_types_through_sample_server() {
    let (addr, server) = spawn_sample_echo_server()
        .await
        .expect("spawn sample echo server");

    // Closing the client ends the finite echo session. Connection setup and
    // every assertion run inside the guarded body, so failure still reaps the
    // server and successful work observes its natural completion.
    Box::pin(run_finite_server(server, async move {
        let mut client = WireframeClient::builder().connect(addr).await?;

        let login = LoginRequest {
            username: "guest".to_owned(),
        };
        let login_resp: LoginRequest = client.call(&login).await?;
        assert_eq!(login_resp, login, "login_resp should equal login");

        let ping = Ping(42);
        let ping_resp: Ping = client.call(&ping).await?;
        assert_eq!(ping_resp, ping, "ping_resp should equal ping");

        let metrics = Metrics {
            values: vec![1, 3, 5, 8],
        };
        let metrics_resp: Metrics = client.call(&metrics).await?;
        assert_eq!(metrics_resp, metrics, "metrics_resp should equal metrics");

        drop(client);
        Ok::<(), BodyError>(())
    }))
    .await
    .expect("the guarded sample server body must not fail");
}

#[rstest]
#[case("guest")]
#[case("operator")]
#[tokio::test]
async fn client_decodes_echoed_login_acknowledgement(#[case] username: &str) {
    let (addr, server) = spawn_sample_echo_server()
        .await
        .expect("spawn sample echo server");

    run_finite_server(server, async move {
        let mut client = WireframeClient::builder().connect(addr).await?;

        let login = LoginRequest {
            username: username.to_owned(),
        };
        let request = Envelope::new(LOGIN_ROUTE_ID, None, login.to_bytes()?);
        let response: Envelope = client.call_correlated(request).await?;
        let (ack, _) = LoginAck::from_bytes(response.payload_bytes())?;
        assert_eq!(ack.username, username, "ack.username should equal username");
        assert!(
            response.correlation_id().is_some(),
            "assertion failed: response.correlation_id().is_some()"
        );

        drop(client);
        Ok::<(), BodyError>(())
    })
    .await
    .expect("the guarded login acknowledgement body must not fail");
}

#[tokio::test]
async fn client_maps_decode_failures_to_wireframe_protocol_errors() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener
        .local_addr()
        .expect("read local address for test listener");

    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("server accepts connection");
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());
        let _request = framed.next().await;
        framed
            .send(Bytes::from_static(&[0xff, 0xff, 0xff, 0xff]))
            .await
            .expect("send invalid payload");
    }));

    // The connection and the assertion both run inside the guarded body, so a
    // failed connect or a panicking assertion still reaps the server.
    run_finite_server(server, async move {
        let mut client = WireframeClient::builder().connect(addr).await?;

        let request = Ping(7);
        let result: Result<Ping, ClientError> = client.call(&request).await;
        assert!(
            matches!(
                result,
                Err(ClientError::Wireframe(WireframeError::Protocol(
                    ClientProtocolError::Deserialize(_)
                )))
            ),
            "client should map decode failures to WireframeError::Protocol"
        );

        drop(client);
        Ok::<(), BodyError>(())
    })
    .await
    .expect("the guarded decode-failure body must not fail");
}

#[tokio::test]
async fn client_maps_transport_disconnect_to_wireframe_io_error() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener
        .local_addr()
        .expect("read local address for test listener");

    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("server accepts connection");
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());
        let _request = framed.next().await;
        // Drop without sending a response.
    }));

    run_finite_server(server, async move {
        let mut client = WireframeClient::builder().connect(addr).await?;

        let payload = Ping(9);
        let result: Result<Ping, ClientError> = client.call(&payload).await;
        assert!(
            matches!(result, Err(ClientError::Wireframe(WireframeError::Io(_)))),
            "client should map transport disconnects to WireframeError::Io"
        );

        drop(client);
        Ok::<(), BodyError>(())
    })
    .await
    .expect("the guarded disconnect body must not fail");
}

#[tokio::test]
async fn client_surfaces_oversized_frame_failures_as_wireframe_io() {
    let server_max_frame_length = 64usize;
    let client_max_frame_length = 1024usize;
    let oversized_payload_len = 128usize;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener
        .local_addr()
        .expect("read local address for test listener");

    let (asserted, mut assertion_complete) = tokio::sync::oneshot::channel();
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("server accepts connection");
        let codec = LengthDelimitedCodec::builder()
            .max_frame_length(server_max_frame_length)
            .new_codec();
        let mut framed = Framed::new(stream, codec);
        let result = framed.next().await;
        assert!(
            matches!(result, Some(Err(_))),
            "server should reject oversized frame"
        );
        let _asserted = asserted.send(());
    }));

    run_finite_server(server, async move {
        let mut client = WireframeClient::builder()
            .codec_config(ClientCodecConfig::default().max_frame_length(client_max_frame_length))
            .connect(addr)
            .await?;
        let payload = ClientPayload {
            data: vec![7_u8; oversized_payload_len],
        };

        let result: Result<ClientPayload, ClientError> = client.call(&payload).await;
        assert!(
            matches!(result, Err(ClientError::Wireframe(WireframeError::Io(_)))),
            "client should map oversize transport failures to WireframeError::Io"
        );

        drop(client);
        Ok::<(), BodyError>(())
    })
    .await
    .expect("the guarded oversized-frame body must not fail");
    assertion_complete
        .try_recv()
        .expect("the server's oversized-frame assertion must finish before the test returns");
}

#[path = "client_runtime/finite_server_tests.rs"]
mod finite_server_tests;
