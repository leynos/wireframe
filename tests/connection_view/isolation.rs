//! Proof that concurrent connections observe their own state and identity.
//!
//! Every dispatch surface that receives a `ConnectionView` is exercised:
//! `route`, `route_response`, `streaming_route`, the fallback handler, and the
//! counting middleware. The login route and the middleware assert their own
//! identity accessors, and the response and streaming handlers mutate the
//! session so later surfaces observe the change.

use wireframe_testing::TestResult;

use super::{
    client::Client,
    support::{LOGIN_ROUTE, UPLOAD_ROUTE, WHOAMI_ROUTE, field, finish, serve},
};

/// Identifier no route registers, so the fallback handler answers it.
const FALLBACK_ROUTE: u32 = 4;

/// What one client learned about its connection from each dispatch surface.
struct Observed {
    /// Reply from the `route_response` handler.
    whoami: String,
    /// Reply from the `streaming_route` handler.
    upload: String,
    /// Reply from the fallback handler for an unregistered identifier.
    fallback: String,
    /// Address the server should have reported as this connection's peer.
    local_addr: String,
}

/// Log in as `name`, then ask each kind of route what it sees.
///
/// The client waits at `both_logged_in` before it asks anything, so the two
/// sessions are live at the same time for the whole exchange.
async fn converse(
    address: std::net::SocketAddr,
    name: &str,
    both_logged_in: &tokio::sync::Barrier,
) -> TestResult<Observed> {
    let mut client = Client::connect(address).await?;
    let echoed = client.request(LOGIN_ROUTE, name.as_bytes()).await?;
    if echoed != name {
        return Err(format!("the login route should echo its payload, got {echoed:?}").into());
    }
    // Neither client asks who it is until both have logged in, so a handler
    // that read shared state would report the other connection's name.
    both_logged_in.wait().await;
    let whoami = client.request(WHOAMI_ROUTE, b"").await?;
    let fallback = client.request(FALLBACK_ROUTE, b"").await?;
    let upload = client.request(UPLOAD_ROUTE, b"12345").await?;
    let local_addr = client.local_addr.to_string();
    client.close().await?;
    Ok(Observed {
        whoami,
        upload,
        fallback,
        local_addr,
    })
}

/// Require `report` to carry `expected` under `key`.
fn expect_field(report: &str, key: &str, expected: &str) -> TestResult {
    match field(report, key) {
        Some(actual) if actual == expected => Ok(()),
        actual => Err(format!("expected {key}={expected} in {report:?}, found {actual:?}").into()),
    }
}

/// Check every surface reported this client's own session.
fn expect_own_session(observed: &Observed, name: &str) -> TestResult {
    for report in [&observed.whoami, &observed.upload, &observed.fallback] {
        expect_field(report, "name", name)?;
        expect_field(report, "peer", &observed.local_addr)?;
        expect_field(report, "route_id_ok", "1")?;
        expect_field(report, "mw_id_ok", "1")?;
    }
    // Each reporting handler mutates the session after it reads it, so the
    // next surface observes one more report than the one before.
    expect_field(&observed.whoami, "reports", "0")?;
    expect_field(&observed.fallback, "reports", "1")?;
    expect_field(&observed.upload, "reports", "2")?;
    // The middleware counted the login before the handler ran, then the
    // whoami request itself; the streaming route and the fallback bypass the
    // chain, so the count they report is unchanged.
    expect_field(&observed.whoami, "requests", "2")?;
    expect_field(&observed.upload, "requests", "2")?;
    expect_field(&observed.fallback, "requests", "2")?;
    expect_field(&observed.upload, "body", "5")
}

/// Return whether both identifiers are present and differ.
///
/// The session report renders an absent identifier as `0`, which the registry
/// never allocates.
fn are_distinct_published_ids(first: &str, second: &str) -> bool {
    first != second && [first, second].iter().all(|id| *id != "0")
}

/// Two concurrent connections see different state in the same handlers.
#[tokio::test]
async fn concurrent_connections_observe_their_own_state_in_every_handler() -> TestResult {
    let server = serve().await?;
    server
        .run(async move |running| {
            let both_logged_in = tokio::sync::Barrier::new(2);

            // `try_join!` drops the other conversation when one fails, so a
            // failed login reports its error instead of leaving its peer at
            // the barrier.
            let (alice, bob) = tokio::try_join!(
                converse(running.address, "alice", &both_logged_in),
                converse(running.address, "bob", &both_logged_in),
            )?;

            expect_own_session(&alice, "alice")?;
            expect_own_session(&bob, "bob")?;
            let alice_id = field(&alice.whoami, "id").ok_or("alice's reply names no connection")?;
            let bob_id = field(&bob.whoami, "id").ok_or("bob's reply names no connection")?;
            if !are_distinct_published_ids(alice_id, bob_id) {
                return Err(format!(
                    "each connection needs its own identifier, got {alice_id} and {bob_id}"
                )
                .into());
            }
            expect_field(&alice.upload, "id", alice_id)?;
            expect_field(&bob.upload, "id", bob_id)?;
            expect_field(&alice.fallback, "id", alice_id)?;
            expect_field(&bob.fallback, "id", bob_id)?;

            finish(running).await?;
            Ok(())
        })
        .await
}
