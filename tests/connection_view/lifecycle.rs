//! Proof that setup observes identity and teardown receives each value once.
//!
//! Two clients run through a real `WireframeServer`. Setup must see the same
//! identifier and peer its handlers later report and must find its own push
//! handle in the registry, and teardown must receive each connection's mutated
//! value by value, exactly once. `isolation.rs` covers the dispatch surfaces;
//! `setup_push.rs` and `setup_close.rs` cover what happens while setup runs.

use std::net::SocketAddr;

use wireframe_testing::TestResult;

use super::{
    client::Client,
    support::{
        LOGIN_ROUTE,
        RunningServer,
        Session,
        WHOAMI_ROUTE,
        field,
        finish,
        serve,
        wait_for_teardowns,
    },
};

/// Setup sees the identifier and peer address its handlers later report.
#[tokio::test]
async fn setup_observes_the_identity_handlers_report() -> TestResult {
    let server = serve().await?;
    server
        .run(async move |running| {
            let mut client = Client::connect(running.address).await?;
            let local_addr = client.local_addr;

            let whoami = client.request(WHOAMI_ROUTE, b"").await?;
            client.close().await?;
            wait_for_teardowns(&running.torn_down, 1).await?;
            let sessions = finish(running).await?;

            let [session] = sessions.as_slice() else {
                return Err(
                    format!("expected one torn-down session, got {}", sessions.len()).into(),
                );
            };
            if session.peer != Some(local_addr) {
                return Err(format!(
                    "setup should observe the client's address {local_addr}, got {:?}",
                    session.peer
                )
                .into());
            }
            let reported_id = field(&whoami, "id").ok_or("the reply names no connection")?;
            let setup_id = session
                .connection_id
                .ok_or("setup observed no connection identifier")?;
            if reported_id != setup_id.as_u64().to_string() {
                return Err(format!(
                    "setup observed {setup_id}, but the handler reported {reported_id}"
                )
                .into());
            }
            if !session.was_published_at_setup {
                return Err("setup should find its own push handle in the registry".into());
            }
            Ok(())
        })
        .await
}

/// Teardown receives each connection's mutated value, once per connection.
#[tokio::test]
async fn teardown_receives_each_mutated_session_exactly_once() -> TestResult {
    let server = serve().await?;
    server
        .run(async move |running| {
            let sessions = finish_two_sessions(running).await?;
            assert_two_session_teardowns(&sessions)
        })
        .await
}

/// Connect two clients to the same server address.
async fn connect_two_clients(address: SocketAddr) -> TestResult<(Client, Client)> {
    let first = Client::connect(address).await?;
    let second = Client::connect(address).await?;
    Ok((first, second))
}

/// Log each client in and make one additional request on the second.
async fn exchange_login_requests(first: &mut Client, second: &mut Client) -> TestResult<()> {
    first.request(LOGIN_ROUTE, b"carol").await?;
    second.request(LOGIN_ROUTE, b"dave").await?;
    second.request(WHOAMI_ROUTE, b"").await?;
    Ok(())
}

/// Close both clients.
async fn close_two_clients(first: Client, second: Client) -> TestResult<()> {
    first.close().await?;
    second.close().await?;
    Ok(())
}

/// Drive two clients through login, whoami, close, and server finish.
async fn finish_two_sessions(running: &mut RunningServer) -> TestResult<Vec<Session>> {
    let (mut first, mut second) = connect_two_clients(running.address).await?;
    exchange_login_requests(&mut first, &mut second).await?;
    close_two_clients(first, second).await?;
    wait_for_teardowns(&running.torn_down, 2).await?;
    finish(running).await
}

/// Assert teardown received each client's name and request count once.
fn assert_two_session_teardowns(sessions: &[Session]) -> TestResult<()> {
    let mut seen: Vec<(Option<String>, u32)> = sessions
        .iter()
        .map(|session| (session.name(), session.requests()))
        .collect();
    seen.sort();
    let expected = vec![
        (Some(String::from("carol")), 1),
        (Some(String::from("dave")), 2),
    ];
    if seen != expected {
        return Err(format!("teardown should receive {expected:?} once each, got {seen:?}").into());
    }
    Ok(())
}
