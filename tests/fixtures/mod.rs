//! Fixture definitions for rstest-bdd tests.
//!
//! Each world from the former Cucumber tests is converted to an rstest fixture
//! here.

pub mod budget_cleanup;
mod budget_config_parser;
pub mod budget_enforcement;
pub mod budget_transitions;
pub mod client_fragmentation_assembly;
pub mod client_frame_codec;
mod client_frame_hooks;
pub mod client_lifecycle;
pub mod client_messaging;
pub mod client_multiplex;
pub mod client_pair_harness;
pub mod client_preamble;
pub mod client_request_hooks;
pub mod client_runtime;
pub mod client_send_streaming;
pub mod client_streaming;
pub mod client_tracing;
pub mod client_unsolicited;
pub mod codec_driver_boundary;
pub mod codec_error;
pub mod codec_error_regressions;
pub mod codec_fixtures;
pub mod codec_performance_benchmarks;
pub mod codec_property_roundtrip;
pub mod codec_stateful;
pub mod codec_test_harness;
pub mod connection_close;
pub mod connection_inactivity;
pub mod connection_state;
pub mod correlation;
pub mod derived_memory_budgets;
pub mod fallback_route;
pub mod formal_tooling;
pub mod fragment;
mod frame_processing_assembler;
pub mod interleaved_push_queues;
pub mod memory_budget_backpressure;
mod memory_budget_backpressure_tests;
pub mod memory_budget_hard_cap;
pub mod memory_budgets;
pub mod message_assembler;
pub mod message_assembly;
pub mod message_assembly_inbound;
pub mod multi_packet;
pub mod native_adapter;
pub mod panic;
pub mod partial_frame_feeding;
pub mod request_parts;
pub mod result_alias_dispatch;
#[cfg(test)]
#[path = "runtime_restore_tests.rs"]
mod runtime_restore_tests;
pub mod serializer_boundaries;
pub mod server_connector;
pub(crate) mod server_guard;
pub mod server_harness_lifecycle;
pub mod server_preamble_rejection;
pub mod server_streaming;
pub mod slow_io_backpressure;
pub mod stream_end;
pub mod streaming_dispatch;
pub mod streaming_request;
#[cfg(test)]
mod teardown_probe;
pub mod test_observability;
pub mod tested_examples;
pub mod testkit_export;
pub mod typed_protocol_error;
pub mod unified_codec;
mod unsolicited_envelope;
mod virtual_time;
pub mod workspace_manifest;
pub mod zero_copy_baseline;
