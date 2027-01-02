//! A native application hosted by `WireframeServer` sees connection identity.
//!
//! Send a request over a server connection to verify that the handler can
//! borrow setup state while inspecting the connection identity.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use tokio::net::TcpStream;
use wireframe::{adapter::NativeApp, server::WireframeServer};
use wireframe_testing::spawn_wireframe_server;

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestLent,
    TestResult,
    read_line,
    write_line,
};

#[tokio::test]
async fn hosted_native_app_receives_connection_identity_and_lent_state() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?;
    let server = WireframeServer::new(move || app.clone()).workers(1);
    let mut running = spawn_wireframe_server(server).await?;
    let addr = running.local_addr();
    let mut client = TcpStream::connect(addr).await?;
    write_line(&mut client, b"Dhello").await?;
    let reply = read_line(&mut client).await?;
    if reply != b"hello:hello" {
        return Err(format!("unexpected native reply: {reply:?}").into());
    }
    let events = recorder.snapshot();
    if !events
        .iter()
        .any(|event| event.starts_with("open:conn=Some(") && event.contains("lent=Some(\"lent\")"))
    {
        return Err(format!("adapter open did not see the connection: {events:?}").into());
    }
    if !events.iter().any(|event| {
        event.starts_with("handler:")
            && event.contains("conn=Some(")
            && event.contains("lent=Some(\"lent\")")
    }) {
        return Err(format!("handler did not see identity and state: {events:?}").into());
    }
    running.shutdown().await?;
    if drops.load(Ordering::Relaxed) != 1 {
        return Err("the completed reply context must drop once".into());
    }
    Ok(())
}
