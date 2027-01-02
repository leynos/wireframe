//! Evidence that both toys use one native adapter API.
//!
//! [`collect_reply`] is generic over any [`NativeAdapter`] and starts the
//! server through the same [`NativeApp`] and [`WireframeServer`] path. Modbus
//! and Hotline pass only their own adapter, framing and handler types.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use support::{assert_bytes_equal, connect, fixture, read_exact, send};
use wireframe::{
    adapter::{NativeAdapter, NativeApp, NativeFraming, NativeHandler},
    server::WireframeServer,
};
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::{
    hotline::{adapter::HotlineAdapter, framing::HotlineFraming, handler::HotlineHandler},
    modbus::{
        adapter::ModbusAdapter,
        framing::ModbusFraming,
        handler::{ModbusHandler, RegisterBank},
    },
};

/// Start one native application, send `request` and collect `reply_len` bytes.
async fn collect_reply<A, Fr, H, C>(
    app: NativeApp<A, Fr, H, C>,
    request: &[u8],
    reply_len: usize,
) -> TestResult<Vec<u8>>
where
    A: NativeAdapter + Send + Sync + 'static,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound> + Send + Sync + 'static,
    H: NativeHandler<A> + Send + Sync + 'static,
    C: Send + Sync + 'static,
{
    let server = WireframeServer::new(move || app.clone()).workers(1);
    let mut running = spawn_wireframe_server(server).await?;
    let mut stream = connect(running.local_addr()).await?;
    send(&mut stream, request).await?;
    let reply = read_exact(&mut stream, reply_len).await?;
    running.shutdown().await?;
    Ok(reply)
}

#[tokio::test]
async fn modbus_runs_through_the_shared_native_path() -> TestResult {
    let app = NativeApp::new(
        ModbusAdapter::new(),
        ModbusFraming::default(),
        ModbusHandler::new(),
    )
    .on_connection_setup(|| async { RegisterBank::new() })
    .map_err(|error| error.to_string())?;
    let expected = fixture("modbus/fx_mb_01_reply.hex")?;
    let request = fixture("modbus/fx_mb_01_request.hex")?;
    let actual = collect_reply(app, &request, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)
}

#[tokio::test]
async fn hotline_runs_through_the_shared_native_path() -> TestResult {
    let app = NativeApp::new(
        HotlineAdapter::new(),
        HotlineFraming::default(),
        HotlineHandler::new(),
    );
    let expected = fixture("hotline/fx_hl_02_reply.hex")?;
    let request = fixture("hotline/fx_hl_02_login.hex")?;
    let actual = collect_reply(app, &request, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)
}
