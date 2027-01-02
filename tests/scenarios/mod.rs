//! Scenario test functions for rstest-bdd.
//!
//! Each scenario from the `.feature` files has a corresponding `#[scenario]`
//! test function here.

// Load step definitions first so compile-time validation can see them.
#[path = "../steps/mod.rs"]
pub(crate) mod steps;

mod budget_cleanup_scenarios;
mod budget_enforcement_scenarios;
mod budget_transitions_scenarios;
mod client_fragmentation_assembly_scenarios;
mod client_frame_codec_scenarios;
mod client_lifecycle_scenarios;
mod client_messaging_scenarios;
mod client_multiplex_scenarios;
mod client_pair_harness_scenarios;
mod client_preamble_scenarios;
mod client_request_hooks_scenarios;
mod client_runtime_scenarios;
mod client_send_streaming_scenarios;
mod client_streaming_scenarios;
mod client_tracing_scenarios;
mod client_unsolicited_scenarios;
mod codec_driver_boundary_scenarios;
mod codec_error_regressions_scenarios;
mod codec_error_scenarios;
mod codec_fixtures_scenarios;
mod codec_performance_benchmarks_scenarios;
mod codec_property_roundtrip_scenarios;
mod codec_stateful_scenarios;
mod codec_test_harness_scenarios;
mod connection_close_scenarios;
mod connection_inactivity_scenarios;
mod connection_state_scenarios;
mod correlation_scenarios;
mod derived_memory_budgets_scenarios;
mod fallback_route_scenarios;
mod formal_tooling_scenarios;
mod fragment_scenarios;
mod interleaved_push_queues_scenarios;
mod memory_budget_backpressure_scenarios;
mod memory_budget_hard_cap_scenarios;
mod memory_budgets_scenarios;
mod message_assembler_scenarios;
mod message_assembly_inbound_scenarios;
mod message_assembly_scenarios;
mod multi_packet_scenarios;
mod native_adapter_scenarios;
mod panic_scenarios;
mod partial_frame_feeding_scenarios;
mod request_parts_scenarios;
mod result_alias_dispatch_scenarios;
mod serializer_boundaries_scenarios;
mod server_connector_scenarios;
mod server_harness_lifecycle_scenarios;
mod server_preamble_rejection_scenarios;
mod server_streaming_scenarios;
mod slow_io_backpressure_scenarios;
mod stream_end_scenarios;
mod streaming_dispatch_scenarios;
mod streaming_request_scenarios;
mod test_observability_scenarios;
mod tested_examples_scenarios;
mod testkit_export_scenarios;
mod typed_protocol_error_scenarios;
mod unified_codec_scenarios;
mod workspace_manifest_scenarios;
mod zero_copy_baseline_scenarios;
