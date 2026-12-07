//! rstest-bdd behavioural tests.
//!
//! This module contains the rstest-bdd-based BDD tests that replaced the
//! former Cucumber test suite. These tests use the same `.feature` files but
//! execute under the standard `cargo test` harness with rstest fixtures.

#![cfg(not(loom))]
#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The connection pipeline's future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies. The compiler recommends a
// higher limit for this crate.

#[path = "../common/terminator.rs"]
mod terminator;

#[path = "../common/workspace_manifest_support.rs"]
mod workspace_manifest_support;

#[path = "../common/repo_access.rs"]
mod repo_access;

#[path = "../common/formal_tooling_support.rs"]
mod formal_tooling_support;

#[path = "../common/tested_examples.rs"]
mod tested_examples;

#[path = "../support.rs"]
mod support;

#[path = "../common/inactivity_support.rs"]
mod inactivity_support;

#[path = "../common/protocol_request.rs"]
mod protocol_request;

use wireframe::{app::Envelope, push::PushQueues, serializer::BincodeSerializer};

pub(crate) type TestApp = wireframe::app::WireframeApp<BincodeSerializer, (), Envelope>;

pub(crate) fn build_small_queues<T: Send + 'static>()
-> Result<(PushQueues<T>, wireframe::push::PushHandle<T>), wireframe::push::PushConfigError> {
    support::builder::<T>().unlimited().build()
}

#[path = "../fixtures/mod.rs"]
mod fixtures;

#[path = "../scenarios/mod.rs"]
mod scenarios;
