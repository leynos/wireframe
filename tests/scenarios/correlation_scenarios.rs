//! Scenario tests for `correlation` feature.

use rstest_bdd_macros::scenario;

use crate::fixtures::correlation::*;

#[scenario(
    path = "tests/features/correlation.feature",
    name = "Streamed frames reuse the request correlation id"
)]
fn streamed_frames_correlation(correlation_world: CorrelationWorld) { let _ = correlation_world; }

#[scenario(
    path = "tests/features/correlation.feature",
    name = "Multi-packet responses reuse the request correlation id"
)]
fn multi_packet_correlation(correlation_world: CorrelationWorld) { let _ = correlation_world; }

#[scenario(
    path = "tests/features/correlation.feature",
    name = "Multi-packet responses keep their own correlation ids without a request id"
)]
fn no_correlation(correlation_world: CorrelationWorld) { let _ = correlation_world; }

#[scenario(
    path = "tests/features/correlation.feature",
    name = "Follow-ups keep their own correlation ids after the reply"
)]
fn follow_up_correlation(correlation_world: CorrelationWorld) { let _ = correlation_world; }
