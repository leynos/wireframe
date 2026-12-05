//! `ClientMultiplexWorld` fixture for multiplexed client behavioural tests.
//!
//! The world drives a real session over an in-memory duplex peer and keeps only
//! the outcomes a scenario asserts on, so every step stays synchronous. The
//! peer helpers are shared with the integration tests rather than copied.

use std::sync::Arc;

use bytes::Bytes;
use rstest::fixture;
use tokio::{sync::Notify, time::timeout};
use wireframe::{client::ClientError, codec::examples::HotlineFrame};
use wireframe_testing::TestError;
pub use wireframe_testing::TestResult;

#[path = "../client_multiplex/support.rs"]
#[expect(dead_code, reason = "one shared peer fixture serves both test crates")]
mod support;

use support::{CALL_TIMEOUT, Session, check, check_eq, read_frame, write_reply};

/// One recorded request outcome, keyed by its correlation identifier.
type Recorded = (u32, Result<HotlineFrame, ClientError>);

/// Test world for multiplexed client scenarios.
pub struct ClientMultiplexWorld {
    /// Pending bound the session under test is built with.
    pending_limit: usize,
    /// Reply or failure recorded for each issued request key.
    replies: Vec<(u32, Result<HotlineFrame, ClientError>)>,
    /// Occupancy observed after one waiter was dropped.
    pending_after_drop: Option<usize>,
    /// Error from the request that exceeded the pending limit.
    limit_error: Option<ClientError>,
    /// Outcome of the request admitted before a limit rejection.
    first_settled: Option<Result<HotlineFrame, ClientError>>,
    /// Runtime that owns every session task the world starts.
    runtime: tokio::runtime::Runtime,
}

/// Fixture for `ClientMultiplexWorld`.
#[rustfmt::skip]
#[fixture]
pub fn client_multiplex_world() -> TestResult<ClientMultiplexWorld> {
    Ok(ClientMultiplexWorld {
        pending_limit: 4,
        replies: Vec::new(),
        pending_after_drop: None,
        limit_error: None,
        first_settled: None,
        runtime: tokio::runtime::Runtime::new()
            .map_err(|error| format!("client multiplex fixture setup failed: {error}"))?,
    })
}

impl ClientMultiplexWorld {
    /// Set the pending bound used by the next session.
    pub fn set_pending_limit(&mut self, limit: usize) { self.pending_limit = limit; }

    /// Issue two requests and answer them in reverse order.
    ///
    /// # Errors
    ///
    /// Returns an error if the peer, the session, or either request fails.
    pub fn issue_reverse_order(&mut self) -> TestResult {
        let max_pending = self.pending_limit;
        let runtime = self.runtime.handle().clone();
        let replies = runtime.block_on(async move {
            let mut session = Session::new(max_pending);
            let mut peer = session.take_peer()?;
            let both_received = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let peer_both_received = Arc::clone(&both_received);
            let peer_release = Arc::clone(&release);
            let peer_task = tokio::spawn(async move {
                let _first = read_frame(&mut peer).await?;
                let _second = read_frame(&mut peer).await?;
                peer_both_received.notify_one();
                peer_release.notified().await;
                write_reply(&mut peer, 11, b"eleven").await?;
                write_reply(&mut peer, 10, b"ten").await?;
                Ok::<(), std::io::Error>(())
            });
            let first = spawn_call(session.handle.clone(), 10, b"ten?");
            let second = spawn_call(session.handle.clone(), 11, b"eleven?");

            timeout(CALL_TIMEOUT, both_received.notified()).await?;
            release.notify_one();
            let first_reply = timeout(CALL_TIMEOUT, first).await???;
            let second_reply = timeout(CALL_TIMEOUT, second).await???;
            timeout(CALL_TIMEOUT, peer_task).await???;
            session.shutdown().await?;
            Ok::<Vec<Recorded>, TestError>(vec![(10, Ok(first_reply)), (11, Ok(second_reply))])
        })?;
        self.replies = replies;
        Ok(())
    }

    /// Issue two requests, drop one waiter, and answer the other.
    ///
    /// # Errors
    ///
    /// Returns an error if the peer, the session, or the surviving request
    /// fails.
    pub fn issue_with_dropped_waiter(&mut self) -> TestResult {
        let max_pending = self.pending_limit;
        let runtime = self.runtime.handle().clone();
        let (replies, pending_after_drop) = runtime.block_on(async move {
            let mut session = Session::new(max_pending);
            let mut peer = session.take_peer()?;
            let both_received = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let late_reply = Arc::new(Notify::new());
            let peer_both_received = Arc::clone(&both_received);
            let peer_release = Arc::clone(&release);
            let peer_late_reply = Arc::clone(&late_reply);
            let peer_task = tokio::spawn(async move {
                let _first = read_frame(&mut peer).await?;
                let _second = read_frame(&mut peer).await?;
                peer_both_received.notify_one();
                peer_release.notified().await;
                write_reply(&mut peer, 11, b"survivor").await?;
                peer_late_reply.notified().await;
                write_reply(&mut peer, 10, b"abandoned").await?;
                Ok::<(), std::io::Error>(())
            });
            let doomed = spawn_call(session.handle.clone(), 10, b"a");
            let survivor = spawn_call(session.handle.clone(), 11, b"b");

            timeout(CALL_TIMEOUT, both_received.notified()).await?;
            doomed.abort();
            let cancelled = doomed.await;
            check(cancelled.is_err(), "the doomed task must be cancelled")?;
            release.notify_one();

            let survivor_reply = timeout(CALL_TIMEOUT, survivor).await???;
            let pending_after_drop = session.handle.pending_count();
            late_reply.notify_one();
            wait_for_drain(&session.handle).await?;
            timeout(CALL_TIMEOUT, peer_task).await???;
            session.shutdown().await?;
            Ok::<_, TestError>((vec![(11, Ok(survivor_reply))], pending_after_drop))
        })?;
        self.replies = replies;
        self.pending_after_drop = Some(pending_after_drop);
        Ok(())
    }

    /// Issue two requests and close the session before either reply arrives.
    ///
    /// # Errors
    ///
    /// Returns an error if the peer or the driver fails.
    pub fn issue_and_close(&mut self) -> TestResult {
        let max_pending = self.pending_limit;
        let runtime = self.runtime.handle().clone();
        let replies = runtime.block_on(async move {
            let mut session = Session::new(max_pending);
            let mut peer = session.take_peer()?;
            let first = spawn_call(session.handle.clone(), 1, b"a");
            let second = spawn_call(session.handle.clone(), 2, b"b");
            let _first = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
            let _second = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
            session.handle.close();
            let first_outcome = timeout(CALL_TIMEOUT, first).await??;
            let second_outcome = timeout(CALL_TIMEOUT, second).await??;
            session.await_driver().await?;
            Ok::<Vec<Recorded>, TestError>(vec![(1, first_outcome), (2, second_outcome)])
        })?;
        self.replies = replies;
        Ok(())
    }

    /// Issue one admitted request and attempt a second beyond the limit.
    ///
    /// # Errors
    ///
    /// Returns an error if the peer or the driver fails.
    pub fn issue_over_limit(&mut self) -> TestResult {
        let max_pending = self.pending_limit;
        let runtime = self.runtime.handle().clone();
        let (limit_error, first_settled) = runtime.block_on(async move {
            let mut session = Session::new(max_pending);
            let mut peer = session.take_peer()?;
            let first = spawn_call(session.handle.clone(), 1, b"a");
            let _request = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
            let limit_error = session
                .handle
                .call_payload(2, Bytes::from_static(b"b"))
                .await
                .err();
            session.handle.close();
            let first_settled = timeout(CALL_TIMEOUT, first).await??;
            session.await_driver().await?;
            Ok::<_, TestError>((limit_error, first_settled))
        })?;
        self.limit_error = limit_error;
        self.first_settled = Some(first_settled);
        Ok(())
    }

    /// Require each request to have received the reply carrying its own key.
    ///
    /// # Errors
    ///
    /// Returns an error if a reply is missing, failed, or has the wrong
    /// payload.
    pub fn verify_reverse_order(&self) -> TestResult {
        check(
            self.reply_for(10)?.payload == Bytes::from_static(b"ten"),
            "key 10 must receive the frame addressed to it",
        )?;
        check(
            self.reply_for(11)?.payload == Bytes::from_static(b"eleven"),
            "key 11 must receive the frame addressed to it",
        )?;
        Ok(())
    }

    /// Require the surviving request to have received its own reply.
    ///
    /// # Errors
    ///
    /// Returns an error if the survivor failed or received another reply.
    pub fn verify_survivor(&self) -> TestResult {
        check(
            self.reply_for(11)?.payload == Bytes::from_static(b"survivor"),
            "the surviving waiter must receive its own reply",
        )?;
        Ok(())
    }

    /// Require the abandoned key to have stayed reserved for its reply.
    ///
    /// # Errors
    ///
    /// Returns an error when the observed occupancy is not one.
    pub fn verify_abandoned_retained(&self) -> TestResult {
        let pending = self
            .pending_after_drop
            .ok_or("the dropped-waiter scenario did not record occupancy")?;
        check_eq(pending, 1, "the abandoned key stays reserved")?;
        Ok(())
    }

    /// Require both waiters to have been settled by the session close.
    ///
    /// # Errors
    ///
    /// Returns an error if either request succeeded or failed for another
    /// reason.
    pub fn verify_close_settled(&self) -> TestResult {
        check_eq(self.replies.len(), 2, "two waiters must be settled")?;
        for (key, outcome) in &self.replies {
            match outcome {
                Err(ClientError::SessionClosed { published: true }) => {}
                other => {
                    return Err(format!(
                        "request {key} must fail as a published session close: {other:?}"
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Require the second request to have been rejected at the pending limit.
    ///
    /// # Errors
    ///
    /// Returns an error if no rejection was recorded or it had another cause.
    pub fn verify_limit_rejected(&self) -> TestResult {
        match &self.limit_error {
            Some(ClientError::PendingLimitReached { limit }) => {
                check_eq(*limit, 1, "pending limit")?;
            }
            Some(other) => {
                return Err(format!("expected PendingLimitReached, got {other:?}").into());
            }
            None => return Err("the over-limit request was not rejected".into()),
        }
        Ok(())
    }

    /// Require the admitted request to have been settled by the close.
    ///
    /// # Errors
    ///
    /// Returns an error if it succeeded or failed for another reason.
    pub fn verify_first_settled(&self) -> TestResult {
        match &self.first_settled {
            Some(Err(ClientError::SessionClosed { published: true })) => Ok(()),
            Some(other) => {
                Err(format!("the admitted request must fail on close: {other:?}").into())
            }
            None => Err("the admitted request was not observed".into()),
        }
    }

    /// Find the recorded outcome for one request key.
    fn reply_for(&self, key: u32) -> TestResult<&HotlineFrame> {
        let result = self
            .replies
            .iter()
            .find(|(recorded, _)| *recorded == key)
            .map(|(_, result)| result)
            .ok_or_else(|| format!("missing result for key {key}"))?;
        result
            .as_ref()
            .map_err(|error| format!("request {key} failed: {error}").into())
    }
}

/// Wait until the session releases every retained key.
///
/// # Errors
///
/// Returns an error when the drain does not finish within the call timeout.
async fn wait_for_drain(handle: &support::Handle) -> TestResult {
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

/// Spawn one payload request on the world's runtime.
fn spawn_call(
    handle: support::Handle,
    key: u32,
    payload: &'static [u8],
) -> tokio::task::JoinHandle<Result<HotlineFrame, ClientError>> {
    tokio::spawn(async move { handle.call_payload(key, Bytes::from_static(payload)).await })
}
