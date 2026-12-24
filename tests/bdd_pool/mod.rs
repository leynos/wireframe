//! rstest-bdd pooled-client behavioural tests.
//!
//! This separate target keeps the optional `pool` feature isolated from the
//! main BDD harness while still exercising `client_pool.feature`.

#![cfg(all(not(loom), feature = "pool"))]
#![forbid(unsafe_code)]

mod fixtures;

#[path = "../fixtures/pool_scenario_guard.rs"]
mod pool_scenario_guard;
mod scenarios;
