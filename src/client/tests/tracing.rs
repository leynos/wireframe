//! Unit tests for client tracing spans and per-command timing.
//!
//! The `tracing-test` subscriber captures formatted event output; span names
//! appear as context prefixes. Tests enable per-command timing so an event is
//! emitted within each span, making the span name visible in captured output.

use std::panic::AssertUnwindSafe;

use futures::{FutureExt as _, StreamExt};
use rstest::rstest;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tracing_test::traced_test;
use wireframe_testing::ServerMode;

use super::helpers::{bind_loopback, spawn_frame_server};
use crate::{
    app::Envelope,
    client::{ClientError, TracingConfig, WireframeClient},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::ServerTaskGuard,
    testkit::{TestError, TestResult},
};

/// Concrete client type returned by `builder().connect()` in tests.
type TestClient = WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>;

/// Spawn an echo server, connect a client with the given tracing config,
/// run an async closure against it, then tear down the server.
///
/// The closure takes ownership of the client so that operations such as
/// `close()` (which consumes `self`) work without lifetime gymnastics.
///
/// Client construction lives inside the guarded body, so a failed connection
/// or a panicking closure still aborts and reaps the server. On success the
/// server is joined before the body's values are used, and both the join
/// failure and the server's own I/O error reach the caller.
async fn with_echo_client<F, Fut>(config: TracingConfig, f: F) -> TestResult
where
    F: FnOnce(TestClient, std::net::SocketAddr) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (addr, server) = spawn_frame_server(ServerMode::Echo).await?;

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let client = WireframeClient::builder()
                .tracing_config(config)
                .connect(addr)
                .await?;
            f(client, addr).await;
            Ok::<(), TestError>(())
        })
        .await?;

    server_result?;
    Ok(())
}

/// A panicking body must leave no echo server task behind.
///
/// The body leaks the client, so its socket stays open and the serve loop
/// cannot end on EOF: only the guard's abort can stop it. If the helper
/// returned while the task were still alive, the live-task count would not
/// return to the baseline taken before the call.
#[tokio::test]
async fn with_echo_client_reaps_the_server_when_the_body_panics() {
    let runtime = tokio::runtime::Handle::current();
    let baseline = runtime.metrics().num_alive_tasks();

    let harness = with_echo_client(TracingConfig::default(), |client, _addr| async move {
        // Deliberately leak the client so the serve loop cannot finish.
        std::mem::forget(client);
        panic!("body panicked");
    });

    let outcome = AssertUnwindSafe(harness).catch_unwind().await;

    assert!(outcome.is_err(), "the body panic must be resumed");
    assert_eq!(
        runtime.metrics().num_alive_tasks(),
        baseline,
        "the echo server must be reaped before the helper returns"
    );
}

/// Return a closure that asserts at least one log line contains
/// `span_name` and every string in `required_fields`. Pass the
/// returned closure to `logs_assert`.
pub(super) fn span_assertion(
    span_name: &str,
    required_fields: &[&str],
) -> impl Fn(&[&str]) -> Result<(), String> + 'static {
    let span = span_name.to_owned();
    let fields: Vec<String> = required_fields.iter().map(|s| (*s).to_owned()).collect();
    move |lines: &[&str]| {
        lines
            .iter()
            .find(|line| line.contains(&span) && fields.iter().all(|f| line.contains(f.as_str())))
            .map(|_| ())
            .ok_or_else(|| format!("{span} not found in:\n{}", lines.join("\n")))
    }
}

/// Run a test operation against an echo client and assert the expected
/// span appears in logs with the given required fields.
///
/// This is a macro rather than a function because `logs_assert` is a
/// scope-bound local injected by `#[traced_test]` into each test body.
macro_rules! test_span_emission {
    ($config:expr, $span_name:expr, $required_fields:expr, $operation:expr $(,)?) => {
        with_echo_client($config, $operation)
            .await
            .expect("run echo client");
        logs_assert(span_assertion($span_name, $required_fields));
    };
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn connect_emits_span_with_peer_address() {
    let captured_addr = std::sync::OnceLock::new();
    with_echo_client(
        TracingConfig::default().with_connect_timing(true),
        |_client, addr| {
            captured_addr.set(addr.to_string()).expect("set addr");
            async {}
        },
    )
    .await
    .expect("run echo client");

    // The peer address is dynamic, so we capture it from the closure.
    let addr_str = captured_addr.get().expect("addr captured");
    logs_assert(span_assertion("client.connect", &[addr_str]));
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn send_emits_span_with_frame_bytes() {
    test_span_emission!(
        TracingConfig::default().with_send_timing(true),
        "client.send",
        &["frame.bytes"],
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            client.send(&envelope).await.expect("send");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn receive_emits_span_with_result() {
    test_span_emission!(
        TracingConfig::default().with_receive_timing(true),
        "client.receive",
        &["result=\"ok\"", "elapsed_us"],
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            client.send(&envelope).await.expect("send");
            let _response: Envelope = client.receive().await.expect("receive");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn call_emits_wrapping_span() {
    test_span_emission!(
        TracingConfig::default().with_call_timing(true),
        "client.call",
        &[],
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            let _response: Envelope = client.call(&envelope).await.expect("call");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn call_correlated_emits_span_with_correlation_id() {
    test_span_emission!(
        TracingConfig::default().with_call_timing(true),
        "client.call_correlated",
        &["correlation_id"],
        |mut client, _addr| async move {
            let request = Envelope::new(1, None, vec![1, 2, 3]);
            let _response: Envelope = client
                .call_correlated(request)
                .await
                .expect("call_correlated");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn send_envelope_emits_span_with_correlation_id_and_frame_bytes() {
    test_span_emission!(
        TracingConfig::default().with_send_timing(true),
        "client.send_envelope",
        &["correlation_id", "frame.bytes"],
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            let _cid = client.send_envelope(envelope).await.expect("send_envelope");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn close_emits_span() {
    with_echo_client(
        TracingConfig::default().with_close_timing(true),
        |client, _addr| async move {
            client.close().await;
        },
    )
    .await
    .expect("run echo client");

    logs_assert(span_assertion("client.close", &["elapsed_us"]));
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn call_correlated_error_records_result_err_and_emits_timing() {
    let (listener, addr) = bind_loopback().await.expect("bind listener");

    // Accept one frame then drop the connection so that the correlated
    // receive fails with a disconnect error.
    let accept = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());
        let _frame = framed.next().await;
        drop(framed);
    });

    // The connect and the failed call both run inside the guarded body, so a
    // failed connection or a panicking assertion still reaps the accept task.
    let ((), _accepted) = ServerTaskGuard::new(accept)
        .run_and_join(async move {
            let mut client = WireframeClient::builder()
                .tracing_config(TracingConfig::default().with_call_timing(true))
                .connect(addr)
                .await?;

            let request = Envelope::new(1, None, vec![1, 2, 3]);
            let result: Result<Envelope, ClientError> = client.call_correlated(request).await;
            assert!(
                result.is_err(),
                "call_correlated should fail after disconnect"
            );

            drop(client);
            Ok::<(), TestError>(())
        })
        .await
        .expect("the guarded call_correlated body must not fail");

    // The span must appear with result="err" and timing must be emitted.
    logs_assert(span_assertion(
        "client.call_correlated",
        &["result=\"err\"", "elapsed_us"],
    ));
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn receive_error_records_result_err() {
    let (listener, addr) = bind_loopback().await.expect("bind listener");

    let accept = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        drop(stream);
    });

    let ((), _accepted) = ServerTaskGuard::new(accept)
        .run_and_join(async move {
            let mut client = WireframeClient::builder()
                .tracing_config(TracingConfig::default().with_receive_timing(true))
                .connect(addr)
                .await?;

            let result: Result<Envelope, ClientError> = client.receive().await;
            assert!(result.is_err(), "receive should fail after disconnect");

            drop(client);
            Ok::<(), TestError>(())
        })
        .await
        .expect("the guarded receive body must not fail");

    logs_assert(span_assertion("client.receive", &["result=\"err\""]));
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn timing_disabled_by_default() {
    with_echo_client(TracingConfig::default(), |mut client, _addr| async move {
        let envelope = Envelope::new(1, None, vec![1, 2, 3]);
        let _response: Envelope = client.call(&envelope).await.expect("call");
    })
    .await
    .expect("run echo client");

    assert!(
        !logs_contain("elapsed_us"),
        "elapsed_us should not appear when timing is disabled"
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn timing_enabled_emits_elapsed_us_for_send() {
    test_span_emission!(
        TracingConfig::default().with_send_timing(true),
        "elapsed_us",
        &[],
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            client.send(&envelope).await.expect("send");
        },
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn timing_enabled_for_connect() {
    test_span_emission!(
        TracingConfig::default().with_connect_timing(true),
        "elapsed_us",
        &[],
        |_client, _addr| async {},
    );
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn all_timing_convenience_enables_all_operations() {
    with_echo_client(
        TracingConfig::default().with_all_timing(true),
        |mut client, _addr| async move {
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            let _response: Envelope = client.call(&envelope).await.expect("call");
        },
    )
    .await
    .expect("run echo client");

    // At minimum: connect + send + receive + call = 4 timing events.
    logs_assert(|lines: &[&str]| {
        let count = lines.iter().filter(|l| l.contains("elapsed_us")).count();
        if count >= 4 {
            Ok(())
        } else {
            Err(format!("expected >=4 elapsed_us events, found {count}"))
        }
    });
}

#[rstest]
#[traced_test]
#[tokio::test]
async fn default_config_is_backwards_compatible() {
    // No tracing_config() call — uses the default. Verifies no panic
    // occurs and basic operations succeed with default configuration.
    let (addr, server) = spawn_frame_server(ServerMode::Echo)
        .await
        .expect("spawn echo server");
    // The echo server is joined after the guarded body succeeds, so its own
    // error stays visible; a failed connect or panicking assertion reaps it.
    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let mut client = WireframeClient::builder().connect(addr).await?;
            let envelope = Envelope::new(1, None, vec![1, 2, 3]);
            let _response: Envelope = client.call(&envelope).await?;
            drop(client);
            Ok::<(), TestError>(())
        })
        .await
        .expect("the guarded default-config body must not fail");

    server_result.expect("server ran without error");
}
