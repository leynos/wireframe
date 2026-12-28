//! Real-socket scenarios for native adapters, Modbus and Hotline toys.
//!
//! Bind cases in `tests/features/native_adapter.feature` to the shared world
//! so each scenario exercises its own server and peer connection.

use rstest_bdd_macros::scenario;

use crate::fixtures::native_adapter::{NativeAdapterWorld, native_adapter_world};

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "A Modbus read reply copies the transaction and unit identifiers"
)]
#[tokio::test(flavor = "current_thread")]
async fn modbus_read_reply(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "A Modbus handler sets an exception status that differs from the request"
)]
#[tokio::test(flavor = "current_thread")]
async fn modbus_handler_exception(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "Boundary transaction identifiers are present tokens"
)]
#[tokio::test(flavor = "current_thread")]
async fn modbus_boundary_transactions(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "A Hotline reply and a server notification share a numeric identifier"
)]
#[tokio::test(flavor = "current_thread")]
async fn hotline_reply_and_notification(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "An unmatched Hotline reply is consumed without output or warning"
)]
#[tokio::test(flavor = "current_thread")]
async fn hotline_unmatched_reply(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "A malformed Modbus header closes the connection without a reply"
)]
#[tokio::test(flavor = "current_thread")]
async fn modbus_malformed_header(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}

#[scenario(
    path = "tests/features/native_adapter.feature",
    name = "A handler sees the documented connection and request fields"
)]
#[tokio::test(flavor = "current_thread")]
async fn modbus_handler_fields(native_adapter_world: NativeAdapterWorld) {
    let _ = native_adapter_world;
}
