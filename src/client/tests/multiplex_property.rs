//! Property tests for the pending-table state machine.
//!
//! A bounded model applies random operation sequences and checks that the
//! table's occupancy, rejection order and settlement outcomes agree with the
//! model after every step.

use std::collections::HashMap;

use proptest::prelude::*;

use super::super::multiplex::pending::{PendingTable, PendingWaiter, RegistrationId};
use crate::client::ClientError;

/// One operation attempted against the pending table.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// Register `key`.
    Register(u32),
    /// Mark the registration for `key` as published.
    Publish(u32),
    /// Attempt publication with a stale registration for `key`.
    PublishStale(u32),
    /// Deliver a reply for `key`.
    Complete(u32),
    /// Drop the waiter for `key`.
    Abandon(u32),
    /// Fence admission.
    Fence,
    /// Settle every retained entry.
    Settle,
}

/// State the model believes an entry has.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    /// Registered, not yet published.
    Queued,
    /// Marked for writing.
    Published,
    /// Its waiter was dropped after publication.
    Abandoned,
}

/// What the model expects a registration to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Expected {
    /// Admission has closed.
    Closed,
    /// The key is already outstanding.
    Duplicate,
    /// The table is full.
    Full,
    /// The key is admitted.
    Admit,
}

/// Strategy for one operation.
fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0_u32..4).prop_map(Op::Register),
        2 => (0_u32..4).prop_map(Op::Publish),
        2 => (0_u32..4).prop_map(Op::PublishStale),
        2 => (0_u32..4).prop_map(Op::Complete),
        2 => (0_u32..4).prop_map(Op::Abandon),
        1 => Just(Op::Fence),
        1 => Just(Op::Settle),
    ]
}

/// Shadow model of one pending table.
struct Model<'a> {
    /// Table under test.
    table: &'a PendingTable<u32, u8>,
    /// Credited state for each retained key.
    states: HashMap<u32, State>,
    /// Registration identity for each retained key.
    registrations: HashMap<u32, RegistrationId>,
    /// Most recent retired registration identity for each key.
    stale_ids: HashMap<u32, RegistrationId>,
    /// Live waiters; abandoned keys have no waiter.
    waiters: HashMap<u32, PendingWaiter<'a, u32, u8>>,
    /// Admission bound.
    limit: usize,
    /// Whether admission has closed.
    closed: bool,
}

impl<'a> Model<'a> {
    /// Build an empty model around `table`.
    fn new(table: &'a PendingTable<u32, u8>, limit: usize) -> Self {
        Self {
            table,
            states: HashMap::new(),
            registrations: HashMap::new(),
            stale_ids: HashMap::new(),
            waiters: HashMap::new(),
            limit,
            closed: false,
        }
    }

    /// Apply one operation and check the model's invariants.
    fn apply(&mut self, op: Op) -> Result<(), TestCaseError> {
        match op {
            Op::Register(key) => self.register(key)?,
            Op::Publish(key) => self.publish(key)?,
            Op::PublishStale(key) => self.publish_stale(key)?,
            Op::Complete(key) => self.complete(key)?,
            Op::Abandon(key) => self.abandon(key)?,
            Op::Fence => self.fence(),
            Op::Settle => self.settle()?,
        }
        prop_assert!(self.table.pending_count() <= self.limit);
        prop_assert_eq!(self.table.pending_count(), self.states.len());
        Ok(())
    }

    /// Classify what a registration of `key` should do.
    fn expected_registration(&self, key: u32) -> Expected {
        if self.closed {
            Expected::Closed
        } else if self.states.contains_key(&key) {
            Expected::Duplicate
        } else if self.states.len() >= self.limit {
            Expected::Full
        } else {
            Expected::Admit
        }
    }

    /// Attempt a registration and compare the outcome with the model.
    fn register(&mut self, key: u32) -> Result<(), TestCaseError> {
        let expected = self.expected_registration(key);
        let result = self.table.register(key);
        match (expected, result) {
            (Expected::Closed, Err(ClientError::SessionClosed { published: false }))
            | (Expected::Duplicate, Err(ClientError::DuplicateCorrelationKey)) => Ok(()),
            (Expected::Full, Err(ClientError::PendingLimitReached { limit }))
                if limit == self.limit =>
            {
                Ok(())
            }
            (Expected::Admit, Ok(waiter)) => {
                self.registrations.insert(key, waiter.registration());
                self.waiters.insert(key, waiter);
                self.states.insert(key, State::Queued);
                Ok(())
            }
            _ => Err(TestCaseError::fail(
                "the registration outcome disagreed with the model",
            )),
        }
    }

    /// Attempt publication and compare it with the model.
    fn publish(&mut self, key: u32) -> Result<(), TestCaseError> {
        let Some(&registration) = self.registrations.get(&key) else {
            return Ok(());
        };
        let published = self.table.mark_published(&key, registration);
        prop_assert_eq!(published, !self.closed);
        if !published {
            return Ok(());
        }
        let Some(state) = self.states.get_mut(&key) else {
            return Ok(());
        };
        if *state == State::Queued {
            *state = State::Published;
        }
        Ok(())
    }

    /// Attempt publication with a retired registration for `key`.
    fn publish_stale(&mut self, key: u32) -> Result<(), TestCaseError> {
        let Some(&stale) = self.stale_ids.get(&key) else {
            return Ok(());
        };
        prop_assert!(!self.table.mark_published(&key, stale));
        Ok(())
    }

    /// Attempt a reply delivery and compare it with the model.
    fn complete(&mut self, key: u32) -> Result<(), TestCaseError> {
        let current = self.states.get(&key).copied();
        let delivered = self.table.complete(&key, 9);
        if self.closed {
            prop_assert!(!delivered);
            return Ok(());
        }
        match current {
            Some(State::Published) => self.complete_published(key, delivered)?,
            Some(State::Queued) => prop_assert!(!delivered),
            Some(State::Abandoned) => {
                prop_assert!(!delivered);
                self.retire(key);
            }
            None => prop_assert!(!delivered),
        }
        Ok(())
    }

    /// Check a delivered reply and retire the completed registration.
    fn complete_published(&mut self, key: u32, delivered: bool) -> Result<(), TestCaseError> {
        prop_assert!(delivered);
        let Some(waiter) = self.waiters.remove(&key) else {
            return Err(TestCaseError::fail("a published entry has a waiter"));
        };
        match futures::executor::block_on(waiter.wait()) {
            Ok(value) => prop_assert_eq!(value, 9),
            Err(_) => return Err(TestCaseError::fail("the reply must be delivered")),
        }
        self.retire(key);
        Ok(())
    }

    /// Retire the registration and state for `key`.
    fn retire(&mut self, key: u32) {
        if let Some(registration) = self.registrations.remove(&key) {
            self.stale_ids.insert(key, registration);
        }
        self.states.remove(&key);
    }

    /// Drop the waiter for `key` and update the model.
    fn abandon(&mut self, key: u32) -> Result<(), TestCaseError> {
        let Some(waiter) = self.waiters.remove(&key) else {
            return Ok(());
        };
        drop(waiter);
        let Some(state) = self.states.remove(&key) else {
            return Err(TestCaseError::fail("a waiter must have a tracked state"));
        };
        if state == State::Published {
            self.states.insert(key, State::Abandoned);
        } else {
            // A queued entry is removed, releasing the key.
            self.retire(key);
        }
        Ok(())
    }

    /// Fence admission.
    fn fence(&mut self) {
        self.table.fence();
        self.closed = true;
    }

    /// Settle the table and check every waiter's outcome.
    fn settle(&mut self) -> Result<(), TestCaseError> {
        self.table.settle_all();
        self.closed = true;
        for (key, waiter) in self.waiters.drain() {
            let Some(state) = self.states.remove(&key) else {
                return Err(TestCaseError::fail("a waiter must have a tracked state"));
            };
            let expected_published = state != State::Queued;
            let outcome = futures::executor::block_on(waiter.wait());
            match outcome {
                Err(ClientError::SessionClosed { published }) => {
                    prop_assert_eq!(published, expected_published);
                }
                _ => return Err(TestCaseError::fail("settlement must fail the waiter")),
            }
            self.states.remove(&key);
            if let Some(registration) = self.registrations.remove(&key) {
                self.stale_ids.insert(key, registration);
            }
        }
        self.states.clear();
        self.registrations.clear();
        Ok(())
    }
}

proptest! {
    #[test]
    fn pending_table_agrees_with_its_model(
        ops in prop::collection::vec(op_strategy(), 1..40),
        limit in 1_usize..5,
    ) {
        let table = PendingTable::<u32, u8>::new(limit);
        let mut model = Model::new(&table, limit);
        let outcome = ops.into_iter().try_for_each(|op| model.apply(op));
        // The table retains abandoned entries; drain them so the process-wide
        // gauge does not leak into other tests, even when a case fails.
        table.settle_all();
        outcome?;
    }
}
