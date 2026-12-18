//! Abort-and-join ownership for server tasks spawned by async test harnesses.
//!
//! A test helper that spawns a server before building a client has three ways
//! to leave: it can succeed, it can return an error before the client ever
//! connects, or its body can panic. Awaiting a bare [`JoinHandle`] covers only
//! the first. On the other two the server may be parked in `accept` with no
//! client to serve, so a natural join never finishes: the test hangs or leaks
//! the task, and the server's own failure is never observed.
//!
//! [`ServerTaskGuard`] owns the handle across every await and reaps the task on
//! all three paths. [`ServerTaskGuard::run_and_join`] waits for a server whose
//! loop ends with the client, and [`ServerTaskGuard::run_and_abort`] stops a
//! long-lived one. Both abort and await the task before propagating a body
//! error or resuming a body panic, so the body outcome wins while the server is
//! still stopped and observed.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, resume_unwind},
    time::Duration,
};

use futures::FutureExt as _;
use tokio::{
    task::{JoinError, JoinHandle},
    time::timeout,
};

/// How a bounded join ended.
///
/// The three outcomes are distinct because they call for different test
/// failures: a finished server may still have failed, a panicked server must
/// never pass, and an expired bound names a cleanup regression rather than a
/// server fault. Discarding one silently would hide exactly those failures, so
/// a bare `guard.join_within(bound).await;` is a warning; `let _ = ...` stays
/// available as the explicit choice to ignore it.
#[derive(Debug)]
#[must_use = "a discarded outcome hides a failed or timed-out server"]
pub enum JoinOutcome<T> {
    /// The server finished; the caller decides whether its value is a success.
    Finished(T),
    /// The server panicked or was aborted before it finished.
    Failed(JoinError),
    /// The bound elapsed and the task was aborted and awaited.
    TimedOut,
}

/// Panic payload recovered by [`futures::FutureExt::catch_unwind`].
///
/// Naming it keeps the runners readable and makes it obvious that they forward
/// the payload untouched rather than inspecting it.
type PanicPayload = Box<dyn std::any::Any + Send>;

/// Owns a spawned server task and reaps it on every exit path.
///
/// The guard is single-use: each consuming method awaits the handle exactly
/// once. Dropping a guard that was never reaped aborts the task, which is the
/// fallback for a cleanup future that is itself cancelled — cancellation cannot
/// await, so the task stops but its outcome is discarded.
#[must_use = "a dropped guard aborts the server without observing its outcome"]
pub struct ServerTaskGuard<T> {
    /// The owned task handle; it is awaited at most once.
    handle: JoinHandle<T>,
    /// Whether dropping without reaping should abort the task.
    ///
    /// Cleared as soon as the handle has been awaited, because polling a
    /// completed [`JoinHandle`] again panics.
    should_abort_on_drop: bool,
}

impl<T> ServerTaskGuard<T> {
    /// Take ownership of a spawned server task.
    pub const fn new(handle: JoinHandle<T>) -> Self {
        Self {
            handle,
            should_abort_on_drop: true,
        }
    }

    /// Report whether the owned task has not yet completed.
    ///
    /// A test that asserts the server is *still* serving uses this instead of
    /// awaiting: awaiting would block until the task ends, which is exactly
    /// what such an assertion must rule out.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// # #[tokio::main]
    /// # async fn main() {
    /// use wireframe::test_helpers::ServerTaskGuard;
    ///
    /// let server = tokio::spawn(async { std::future::pending::<()>().await });
    /// let guard = ServerTaskGuard::new(server);
    /// assert!(guard.is_running());
    /// # }
    /// ```
    #[must_use]
    pub fn is_running(&self) -> bool { !self.handle.is_finished() }

    /// Wait for the server to finish and return its value.
    ///
    /// Use this for a server whose loop ends once the test client disconnects,
    /// such as an echo server driven to a natural close. Awaiting while the
    /// client is still connected blocks, so release the client first.
    ///
    /// # Errors
    ///
    /// Returns the task's [`JoinError`] when it panicked or was aborted.
    pub async fn join(mut self) -> Result<T, JoinError> {
        let outcome = (&mut self.handle).await;
        self.should_abort_on_drop = false;
        outcome
    }

    /// Wait for the server, but stop waiting after `bound` and abort it.
    ///
    /// This is [`Self::join`] with an upper bound. A test that reads a
    /// response frame by frame cannot know how long the serve loop needs to
    /// finish, but it must still fail rather than hang if the loop stalls in
    /// cleanup. Wrapping a consuming [`Self::join`] in
    /// [`tokio::time::timeout`] would drop the only handle to the task, so the
    /// bound lives on the guard instead: the elapsed path aborts and awaits the
    /// task, exactly as [`Self::abort_and_join`] does.
    ///
    /// The three outcomes are distinguished so the caller can report the right
    /// failure: [`JoinOutcome::Failed`] carries the task's [`JoinError`] when
    /// it panicked, [`JoinOutcome::TimedOut`] reports an elapsed bound after
    /// the task has been aborted and awaited, and [`JoinOutcome::Finished`]
    /// carries the server's value for the caller to judge.
    pub async fn join_within(mut self, bound: Duration) -> JoinOutcome<T> {
        match timeout(bound, &mut self.handle).await {
            Ok(Ok(value)) => {
                self.should_abort_on_drop = false;
                JoinOutcome::Finished(value)
            }
            Ok(Err(error)) => {
                self.should_abort_on_drop = false;
                JoinOutcome::Failed(error)
            }
            // The borrow of the handle ended with the expired wait, so the task
            // can still be stopped and reaped by the guard itself.
            Err(_elapsed) => {
                let _cleanup = self.abort_and_join().await;
                JoinOutcome::TimedOut
            }
        }
    }

    /// Abort the server, wait for it to stop, and report what it produced.
    ///
    /// A task that had already finished yields its value; a task stopped by
    /// this abort yields `None`. Both outcomes are clean, so only a panic is
    /// reported as an error.
    ///
    /// # Errors
    ///
    /// Returns the task's [`JoinError`] when it panicked before the abort took
    /// effect.
    pub async fn abort_and_join(mut self) -> Result<Option<T>, JoinError> {
        self.handle.abort();
        let outcome = (&mut self.handle).await;
        self.should_abort_on_drop = false;
        match outcome {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.is_cancelled() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Run `body`, then wait for the server and return both outcomes.
    ///
    /// Connection setup, the test's assertions, and the client's last use all
    /// belong inside `body`: that is what puts their errors and panics under
    /// the guard. The body must release the client before it returns, or the
    /// natural join has no disconnect to end the serve loop.
    ///
    /// On success the server is joined and its outcome returned, so a
    /// server-side failure is never reported as a clean pass. A body error or
    /// panic takes precedence over the cleanup outcome: the task is aborted and
    /// awaited first, then the original error is returned or the original panic
    /// payload is resumed.
    ///
    /// # Errors
    ///
    /// Returns `body`'s own error unchanged, or the [`JoinError`] produced when
    /// the server panicked after a successful body.
    ///
    /// # Panics
    ///
    /// Resumes the payload when `body` panics, after the server task has been
    /// aborted and awaited.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// # use std::error::Error;
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    /// use wireframe::test_helpers::ServerTaskGuard;
    ///
    /// let server = tokio::spawn(async { 7_u32 });
    /// let (body_value, server_value) = ServerTaskGuard::new(server)
    ///     .run_and_join(async { Ok::<_, Box<dyn Error + Send + Sync>>(5_u32) })
    ///     .await?;
    /// assert_eq!((body_value, server_value), (5, 7));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn run_and_join<R, E, Fut>(self, body: Fut) -> Result<(R, T), E>
    where
        Fut: Future<Output = Result<R, E>>,
        E: From<JoinError>,
    {
        let (value, outcome) = self.run_guarded(body, Self::join).await?;
        outcome.map_err(E::from).map(|server| (value, server))
    }

    /// Run `body`, then wait for the server up to `bound` before giving up.
    ///
    /// This is [`Self::run_and_join`] with a cleanup bound, for a server whose
    /// loop ends with the client but may stall while draining. The expired path
    /// aborts and awaits the task, exactly as [`Self::join_within`] does, so
    /// the caller can report the timeout knowing nothing is still running. A
    /// body error or panic aborts and awaits the server before being propagated,
    /// so the body outcome still takes precedence over cleanup.
    ///
    /// # Errors
    ///
    /// Returns `body`'s own error unchanged.
    ///
    /// # Panics
    ///
    /// Resumes the payload when `body` panics, after the server task has been
    /// aborted and awaited.
    pub async fn run_and_join_within<R, E, Fut>(
        self,
        bound: Duration,
        body: Fut,
    ) -> Result<(R, JoinOutcome<T>), E>
    where
        Fut: Future<Output = Result<R, E>>,
    {
        self.run_guarded(body, |guard| guard.join_within(bound))
            .await
    }

    /// Run `body`, then abort the server and return both outcomes.
    ///
    /// Use this for a server that would otherwise outlive the test, such as a
    /// sample server looping on requests the body no longer sends. As with
    /// [`Self::run_and_join`], the body owns the client work and its errors and
    /// panics take precedence over the cleanup outcome.
    ///
    /// # Errors
    ///
    /// Returns `body`'s own error unchanged, or the [`JoinError`] produced when
    /// the server panicked before the abort took effect.
    ///
    /// # Panics
    ///
    /// Resumes the payload when `body` panics, after the server task has been
    /// aborted and awaited.
    pub async fn run_and_abort<R, E, Fut>(self, body: Fut) -> Result<(R, Option<T>), E>
    where
        Fut: Future<Output = Result<R, E>>,
        E: From<JoinError>,
    {
        let (value, outcome) = self.run_guarded(body, Self::abort_and_join).await?;
        outcome.map_err(E::from).map(|server| (value, server))
    }

    /// Drive `body` under the guard, reaping the server with `reap` on success.
    ///
    /// The public runners differ only in how they treat a successful body, so
    /// that choice is the parameter and everything else is shared. `reap` owns
    /// the guard only on the success path; a returned error or a resumed panic
    /// stops and awaits the server first, so no path leaves it running.
    async fn run_guarded<R, E, Fut, S, F, G>(self, body: Fut, reap: F) -> Result<(R, S), E>
    where
        Fut: Future<Output = Result<R, E>>,
        F: FnOnce(Self) -> G,
        G: Future<Output = S>,
    {
        match AssertUnwindSafe(body).catch_unwind().await {
            Ok(Ok(value)) => {
                let server = reap(self).await;
                Ok((value, server))
            }
            Ok(Err(error)) => {
                let _cleanup = self.abort_and_join().await;
                Err(error)
            }
            // `stop_and_resume` diverges; the `Err` arm only satisfies the
            // return type.
            Err(payload) => Err(stop_and_resume(self, payload).await),
        }
    }
}

/// Abort and await the server, then resume the body's panic.
///
/// Cleanup happens before the panic continues, so a failing body never leaves
/// the server running. The return type names the body's error only so a caller
/// can place the call in an `Err` arm; it always diverges.
async fn stop_and_resume<T, E>(guard: ServerTaskGuard<T>, payload: PanicPayload) -> E {
    let _cleanup = guard.abort_and_join().await;
    resume_unwind(payload)
}

impl<T> std::fmt::Debug for ServerTaskGuard<T> {
    /// Report the guard's armed state without requiring `T: Debug`.
    ///
    /// A fixture that derives `Debug` holds the guard, and the task's value is
    /// never inspectable before it is awaited, so showing it would say nothing.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerTaskGuard")
            .field("should_abort_on_drop", &self.should_abort_on_drop)
            .finish_non_exhaustive()
    }
}

impl<T> Drop for ServerTaskGuard<T> {
    /// Abort the task when the guard is dropped without reaping it.
    ///
    /// This is the cancellation fallback for a guard that never reaches a
    /// consuming method, such as one held by a future that is itself dropped.
    /// It needs no runtime, because `abort` only marks the task; the outcome is
    /// necessarily discarded.
    fn drop(&mut self) {
        if self.should_abort_on_drop {
            self.handle.abort();
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
