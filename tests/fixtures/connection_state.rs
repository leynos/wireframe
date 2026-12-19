//! `ConnectionStateWorld` fixture for rstest-bdd tests.
//!
//! The world drives the same session-keeping server as the
//! `connection_view` integration tests, so the behavioural scenarios and the
//! end-to-end tests exercise one application through one harness.

use rstest::fixture;
/// `TestResult` for step definitions.
pub use wireframe_testing::TestResult;

#[path = "../connection_view/client.rs"]
mod client;
#[path = "../connection_view/support.rs"]
mod support;

use client::Client;
use support::{
    LOGIN_ROUTE,
    RunningServer,
    Session,
    UPLOAD_ROUTE,
    WHOAMI_ROUTE,
    field,
    finish,
    serve,
    wait_for_teardowns,
};

/// What one client was told about its connection.
struct Told {
    /// Name the client logged in with.
    name: &'static str,
    /// Reply from the `route_response` handler.
    whoami: String,
    /// Reply from the `streaming_route` handler.
    upload: String,
    /// Address the server should report as this connection's peer.
    local_addr: String,
}

/// Test world for per-connection state scenarios.
pub struct ConnectionStateWorld {
    /// Runtime shared by every step of one scenario.
    runtime: tokio::runtime::Runtime,
    /// Server under test, until a step stops it.
    server: Option<RunningServer>,
    /// What each client was told, in login order.
    told: Vec<Told>,
    /// Sessions teardown received once the server stopped.
    torn_down: Vec<Session>,
}

/// Fixture for `ConnectionStateWorld`.
///
/// # Errors
///
/// Returns an error if Tokio runtime initialization fails.
// rustfmt collapses simple fixtures into one line, which triggers unused_braces.
#[rustfmt::skip]
#[fixture]
pub fn connection_state_world() -> TestResult<ConnectionStateWorld> {
    Ok(ConnectionStateWorld {
        runtime: tokio::runtime::Runtime::new()
            .map_err(|error| format!("connection state fixture setup failed: {error}"))?,
        server: None,
        told: Vec::new(),
        torn_down: Vec::new(),
    })
}

impl Drop for ConnectionStateWorld {
    /// Abort and await any server a scenario left running.
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            self.runtime.block_on(server.abort());
        }
    }
}

impl ConnectionStateWorld {
    /// Return a handle for driving async steps on the scenario's runtime.
    pub fn handle(&self) -> tokio::runtime::Handle { self.runtime.handle().clone() }

    /// Start the session-keeping server.
    ///
    /// Any server a previous scenario left running is stopped and awaited
    /// before the replacement is installed.
    ///
    /// # Errors
    /// Returns an error if the previous server fails or the new one cannot be
    /// built or bound.
    pub async fn start_server(&mut self) -> TestResult {
        if let Some(mut previous) = self.server.take() {
            finish(&mut previous).await?;
        }
        self.server = Some(serve().await?);
        Ok(())
    }

    /// Borrow the running server.
    fn server(&self) -> TestResult<&RunningServer> {
        self.server
            .as_ref()
            .ok_or_else(|| "the server has not been started".into())
    }

    /// Log two clients in while both connections are open, then query each.
    ///
    /// # Errors
    /// Returns an error if any request fails or times out.
    pub async fn log_in_concurrently(
        &mut self,
        first: &'static str,
        second: &'static str,
    ) -> TestResult {
        let address = self.server()?.address;
        let mut clients = [
            (first, Client::connect(address).await?),
            (second, Client::connect(address).await?),
        ];
        // Both log in before either asks who it is, so a handler that read
        // shared state would report whichever name arrived last.
        for (name, client) in &mut clients {
            client.request(LOGIN_ROUTE, name.as_bytes()).await?;
        }
        for (name, mut client) in clients {
            let whoami = client.request(WHOAMI_ROUTE, b"").await?;
            let upload = client.request(UPLOAD_ROUTE, b"body").await?;
            let local_addr = client.local_addr.to_string();
            client.close().await?;
            self.told.push(Told {
                name,
                whoami,
                upload,
                local_addr,
            });
        }
        Ok(())
    }

    /// Run one client's whole session, then collect what teardown received.
    ///
    /// # Errors
    /// Returns an error if a request fails or teardown never runs.
    pub async fn run_one_session(&mut self, name: &'static str) -> TestResult {
        let server = self
            .server
            .take()
            .ok_or("the server has not been started")?;
        let sessions = server
            .run(async move |running| {
                let address = running.address;
                let mut client = Client::connect(address).await?;
                client.request(LOGIN_ROUTE, name.as_bytes()).await?;
                client.request(WHOAMI_ROUTE, b"").await?;
                client.close().await?;
                wait_for_teardowns(&running.torn_down, 1).await?;
                finish(running).await
            })
            .await?;
        self.torn_down = sessions;
        Ok(())
    }

    /// Check both kinds of reply named the client that asked.
    ///
    /// # Errors
    /// Returns an error naming the first reply that reported another session.
    pub fn check_own_names(&self) -> TestResult {
        for told in &self.told {
            for report in [&told.whoami, &told.upload] {
                require_field(report, "name", told.name)?;
            }
        }
        Ok(())
    }

    /// Check each reply named the asking client's own socket address.
    ///
    /// # Errors
    /// Returns an error naming the first reply that reported another peer.
    pub fn check_own_peers(&self) -> TestResult {
        for told in &self.told {
            for report in [&told.whoami, &told.upload] {
                require_field(report, "peer", &told.local_addr)?;
            }
        }
        Ok(())
    }

    /// Check the connections were given distinct identifiers.
    ///
    /// # Errors
    /// Returns an error if two connections share an identifier.
    pub fn check_distinct_identifiers(&self) -> TestResult {
        let mut identifiers: Vec<&str> = self
            .told
            .iter()
            .filter_map(|told| field(&told.whoami, "id"))
            .collect();
        let reported = identifiers.len();
        identifiers.sort_unstable();
        identifiers.dedup();
        if reported == self.told.len() && identifiers.len() == reported {
            Ok(())
        } else {
            Err(format!("expected distinct identifiers, got {identifiers:?}").into())
        }
    }

    /// Borrow the one session teardown received.
    fn only_session(&self) -> TestResult<&Session> {
        match self.torn_down.as_slice() {
            [session] => Ok(session),
            sessions => Err(format!("expected one session, got {}", sessions.len()).into()),
        }
    }

    /// Check teardown received exactly one session with `name`.
    ///
    /// # Errors
    /// Returns an error if teardown received another count or name.
    pub fn check_torn_down_name(&self, name: &str) -> TestResult {
        let actual = self.only_session()?.name();
        if actual.as_deref() == Some(name) {
            Ok(())
        } else {
            Err(format!("expected a session named {name}, got {actual:?}").into())
        }
    }

    /// Check the middleware counted `expected` requests on the session.
    ///
    /// # Errors
    /// Returns an error if the count differs.
    pub fn check_request_count(&self, expected: u32) -> TestResult {
        let actual = self.only_session()?.requests();
        if actual == expected {
            Ok(())
        } else {
            Err(format!("expected {expected} counted requests, got {actual}").into())
        }
    }

    /// Check setup saw an identifier, a peer, and its published push handle.
    ///
    /// # Errors
    /// Returns an error naming what setup did not observe.
    pub fn check_setup_identity(&self) -> TestResult {
        let session = self.only_session()?;
        if session.connection_id.is_none() {
            return Err("setup observed no connection identifier".into());
        }
        if session.peer.is_none() {
            return Err("setup observed no peer address".into());
        }
        if !session.was_published_at_setup {
            return Err("setup did not find its push handle in the registry".into());
        }
        Ok(())
    }
}

/// Require `report` to carry `expected` under `key`.
fn require_field(report: &str, key: &str, expected: &str) -> TestResult {
    match field(report, key) {
        Some(actual) if actual == expected => Ok(()),
        actual => Err(format!("expected {key}={expected} in {report:?}, found {actual:?}").into()),
    }
}
