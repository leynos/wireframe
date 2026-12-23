//! Bounded pending-reply table for multiplexed client sessions.
//!
//! The table owns the correlation keys of every outstanding request. Its
//! lifecycle is deliberately explicit:
//!
//! 1. [`register`](PendingTable::register) admits a key and returns a waiter.
//! 2. [`mark_published`](PendingTable::mark_published) records, under the same lock the driver uses
//!    before a write, that the request may now reach the peer.
//! 3. [`complete`](PendingTable::complete) hands an inbound frame to its waiter.
//! 4. [`settle_all`](PendingTable::settle_all) drains whatever remains when the session ends, once,
//!    regardless of how many times it is called.
//!
//! A waiter that stops listening releases a queued key immediately, because
//! the frame will never be written. A waiter that stops listening after
//! publication marks the key abandoned instead: the request may be on the wire,
//! so the key is retained until its reply arrives or the session closes. Every
//! retained key counts against the configured limit, which keeps the bound
//! honest even when callers abandon work.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Mutex, MutexGuard, PoisonError},
};

use tokio::sync::{Notify, futures::Notified, oneshot};
use tracing::trace;

use crate::{
    client::ClientError,
    metrics::client_multiplex::{
        inc_rejection,
        inc_settlement,
        inc_unmatched_frame,
        pending_added,
        pending_removed,
    },
};

/// Lifecycle of one outstanding request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntryState {
    /// Registered but not yet marked for writing.
    Queued,
    /// Marked for writing; the request may reach the peer.
    Published,
    /// Its waiter stopped listening after publication.
    Abandoned,
}

impl EntryState {
    /// Whether a request in this state may have reached the peer.
    const fn was_published(self) -> bool { matches!(self, Self::Published | Self::Abandoned) }

    /// State to retain after the waiter goes away, or `None` to drop the key.
    const fn after_abandon(self) -> Option<Self> {
        match self {
            Self::Queued => None,
            Self::Published | Self::Abandoned => Some(Self::Abandoned),
        }
    }
}

/// Identity of one registration, distinct from any later reuse of its key.
///
/// A queued command can outlive the registration that created it: the waiter
/// is dropped while the request is still queued, its key is released, and a new
/// request claims the same key. The stale command must not publish the new
/// entry, so each registration carries an identity that the driver checks when
/// it consumes the command and the waiter checks when it abandons the entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RegistrationId(u64);

/// One outstanding request and the channel that settles it.
struct Entry<F> {
    /// Registration that created this entry.
    registration: RegistrationId,
    /// Current lifecycle state.
    state: EntryState,
    /// Settles the waiter exactly once.
    reply: oneshot::Sender<Result<F, ClientError>>,
}

/// Mutable state protected by the table's lock.
struct TableState<K, F> {
    /// Set when admission closes, before entries are drained.
    closed: bool,
    /// Set once settlement has drained the table.
    settled: bool,
    /// Outstanding requests, including abandoned keys.
    entries: HashMap<K, Entry<F>>,
    /// Frames that matched no deliverable waiter.
    unmatched_frames: usize,
    /// Next registration identity to hand out.
    next_registration: u64,
}

/// Shared pending-reply table.
pub(crate) struct PendingTable<K, F> {
    /// Admission bound for outstanding requests.
    max_pending: usize,
    /// All mutable state.
    inner: Mutex<TableState<K, F>>,
    /// Signalled whenever the last retained entry is removed.
    drained: Notify,
}

impl<K, F> PendingTable<K, F>
where
    K: Eq + Hash + Clone,
{
    /// Create an empty table with the given admission bound.
    pub(crate) fn new(max_pending: usize) -> Self {
        Self {
            max_pending,
            inner: Mutex::new(TableState {
                closed: false,
                settled: false,
                entries: HashMap::new(),
                unmatched_frames: 0,
                next_registration: 0,
            }),
            drained: Notify::new(),
        }
    }

    /// Return the outstanding-request bound.
    pub(crate) const fn limit(&self) -> usize { self.max_pending }

    /// Admit a request under `key`.
    ///
    /// Checks run in a fixed order: a closed session first, a duplicate key
    /// second, and the capacity bound third. A duplicate key is reported even
    /// when the table is full, so a caller learns that its key is already in
    /// use rather than retrying with another one.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::SessionClosed`] once admission has closed,
    /// [`ClientError::DuplicateCorrelationKey`] when `key` is outstanding, or
    /// [`ClientError::PendingLimitReached`] when the table is full.
    pub(crate) fn register(&self, key: K) -> Result<PendingWaiter<'_, K, F>, ClientError> {
        let mut state = self.lock();
        if state.closed {
            inc_rejection("closed");
            return Err(ClientError::session_closed(false));
        }
        if state.entries.contains_key(&key) {
            inc_rejection("duplicate");
            return Err(ClientError::duplicate_correlation_key());
        }
        if state.entries.len() >= self.max_pending {
            inc_rejection("limit");
            return Err(ClientError::pending_limit_reached(self.max_pending));
        }
        let registration = RegistrationId(state.next_registration);
        state.next_registration = state.next_registration.wrapping_add(1);
        let (reply, receiver) = oneshot::channel();
        state.entries.insert(
            key.clone(),
            Entry {
                registration,
                state: EntryState::Queued,
                reply,
            },
        );
        pending_added();
        Ok(PendingWaiter {
            table: self,
            key,
            registration,
            receiver: Some(receiver),
            armed: true,
        })
    }

    /// Mark the registration's queued key as published, under the table lock.
    ///
    /// Returns `false` when no entry belongs to `registration`, which tells the
    /// driver to skip the write. The entry may be gone because the waiter
    /// dropped before the request was due to be sent, or because the key was
    /// released and re-registered by a different request; the stale command
    /// must not publish that replacement. A closed table returns `false` so a
    /// queued request cannot pass the close fence and is settled instead.
    /// Published and abandoned registrations return `true`; an abandoned
    /// request is still owed to the peer.
    pub(crate) fn mark_published(&self, key: &K, registration: RegistrationId) -> bool {
        let mut state = self.lock();
        if state.closed {
            return false;
        }
        match state.entries.get_mut(key) {
            Some(entry) if entry.registration == registration => {
                if entry.state == EntryState::Queued {
                    entry.state = EntryState::Published;
                }
                true
            }
            Some(_) | None => false,
        }
    }

    /// Deliver `frame` to the waiter for `key`.
    ///
    /// Returns `true` only when the reply reached a waiter. A queued key is
    /// not deliverable: its request has not been marked for writing, so the
    /// frame cannot be that request's reply. A reply for an abandoned key is
    /// consumed to release the key, but it reached no waiter, so it is
    /// reported as unmatched. A closed table does not deliver either: the
    /// entry is preserved for settlement, so the close fence wins a race with
    /// a ready reply.
    pub(crate) fn complete(&self, key: &K, frame: F) -> bool {
        let mut state = self.lock();
        if state.closed {
            return false;
        }
        let is_deliverable = state
            .entries
            .get(key)
            .is_some_and(|entry| entry.state != EntryState::Queued);
        if !is_deliverable {
            return false;
        }
        let Some(entry) = state.entries.remove(key) else {
            return false;
        };
        let was_last = state.entries.is_empty();
        pending_removed(1);
        if was_last {
            self.drained.notify_waiters();
        }
        let delivered = entry.reply.send(Ok(frame)).is_ok();
        if !delivered {
            trace!("multiplex dropped a reply for an abandoned waiter");
        }
        delivered
    }

    /// Record that the waiter for `key` stopped listening.
    ///
    /// A queued entry is removed because its frame will never be written. A
    /// published entry is retained as abandoned until its reply arrives or the
    /// session closes. An entry created by a later registration of the same key
    /// is left alone: the dropping waiter no longer owns it.
    pub(crate) fn abandon(&self, key: &K, registration: RegistrationId) {
        let mut state = self.lock();
        let Some(current) = state
            .entries
            .get(key)
            .filter(|entry| entry.registration == registration)
            .map(|entry| entry.state)
        else {
            return;
        };
        let Some(next) = current.after_abandon() else {
            state.entries.remove(key);
            pending_removed(1);
            if state.entries.is_empty() {
                self.drained.notify_waiters();
            }
            return;
        };
        if let Some(entry) = state.entries.get_mut(key) {
            entry.state = next;
        }
    }

    /// Close admission so later registrations are rejected.
    ///
    /// Settlement stays the driver's job, so a requested close reports
    /// `SessionClosed { published }` with each waiter's true state rather than
    /// a blanket outcome.
    pub(crate) fn fence(&self) { self.lock().closed = true; }

    /// Drain every entry, settling each waiter exactly once.
    ///
    /// A queued entry reports `published: false`; a published or abandoned
    /// entry reports `published: true` because its frame may have reached the
    /// peer. Repeated calls do nothing after the first.
    pub(crate) fn settle_all(&self) {
        let mut state = self.lock();
        if state.settled {
            return;
        }
        state.settled = true;
        state.closed = true;
        let settled_count = state.entries.len();
        for (_, entry) in state.entries.drain() {
            let published = entry.state.was_published();
            inc_settlement(published);
            if entry
                .reply
                .send(Err(ClientError::session_closed(published)))
                .is_err()
            {
                trace!("multiplex dropped a settlement for an abandoned waiter");
            }
        }
        pending_removed(settled_count);
    }

    /// Return whether admission has closed.
    pub(crate) fn is_closed(&self) -> bool { self.lock().closed }

    /// Return a future that resolves after the last retained entry is removed.
    pub(crate) fn drained(&self) -> Notified<'_> { self.drained.notified() }

    /// Return the number of retained entries, abandoned keys included.
    pub(crate) fn pending_count(&self) -> usize { self.lock().entries.len() }

    /// Record one inbound frame that matched no waiter.
    pub(crate) fn record_unmatched(&self) {
        self.lock().unmatched_frames += 1;
        inc_unmatched_frame();
    }

    /// Return how many inbound frames have matched no waiter.
    pub(crate) fn unmatched_frames(&self) -> usize { self.lock().unmatched_frames }

    /// Lock the table, recovering a guard poisoned by another thread's panic.
    fn lock(&self) -> MutexGuard<'_, TableState<K, F>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Registration handle that also guards against an abandoned waiter.
///
/// Dropping the waiter before it observes a reply releases a queued entry or
/// marks a published one abandoned. The guard is disarmed when a settlement
/// arrives, so dropping the completed handle cannot affect a later request that
/// reuses the key.
pub(crate) struct PendingWaiter<'a, K, F>
where
    K: Eq + Hash + Clone,
{
    /// Table that owns the entry.
    table: &'a PendingTable<K, F>,
    /// Key of the entry this waiter owns.
    key: K,
    /// Registration that created the entry.
    registration: RegistrationId,
    /// Reply channel, taken when the waiter starts waiting.
    receiver: Option<oneshot::Receiver<Result<F, ClientError>>>,
    /// Whether dropping this waiter should reconcile the entry.
    armed: bool,
}

impl<K, F> PendingWaiter<'_, K, F>
where
    K: Eq + Hash + Clone,
{
    /// Return the identity of the registration this waiter owns.
    pub(crate) const fn registration(&self) -> RegistrationId { self.registration }

    /// Wait for the request's settlement.
    ///
    /// A channel that closes without a settlement means the driver vanished
    /// without draining the table, which is reported as an unpublished session
    /// close.
    ///
    /// # Errors
    ///
    /// Returns the error the driver or session recorded for the request.
    pub(crate) async fn wait(mut self) -> Result<F, ClientError> {
        let Some(receiver) = self.receiver.take() else {
            self.armed = false;
            return Err(ClientError::session_closed(false));
        };
        let outcome = receiver.await;
        self.armed = false;
        outcome.unwrap_or_else(|_| Err(ClientError::session_closed(false)))
    }
}

impl<K, F> Drop for PendingWaiter<'_, K, F>
where
    K: Eq + Hash + Clone,
{
    fn drop(&mut self) {
        if self.armed {
            self.table.abandon(&self.key, self.registration);
        }
    }
}
