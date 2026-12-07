//! Scenario tests for the unknown-identifier fallback route.
//!
//! Each function binds one scenario from `tests/features/fallback_route.feature`
//! to the [`FallbackWorld`] fixture, whose step definitions drive the app over
//! an in-process connection.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::fallback_route::*;

#[scenario(
    path = "tests/features/fallback_route.feature",
    name = "An unregistered identifier reaches the fallback and is answered"
)]
fn unregistered_identifier_reaches_the_fallback(
    fallback_world: Result<FallbackWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/fallback_route.feature",
    name = "Without a fallback an unregistered identifier is logged and dropped"
)]
fn without_a_fallback_the_unregistered_identifier_is_logged_and_dropped(
    fallback_world: Result<FallbackWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/fallback_route.feature",
    name = "An empty fallback reply writes nothing and the connection continues"
)]
fn an_empty_fallback_reply_writes_nothing(
    fallback_world: Result<FallbackWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
