//! Step definitions consumed by the scenario modules for rstest-bdd tests.
//!
//! Step functions are synchronous and use a scenario world's shared Tokio
//! runtime or handle when performing asynchronous world operations.

mod budget_cleanup_steps;
mod budget_enforcement_steps;
mod budget_transitions_steps;
mod client_frame_codec_steps;
mod client_lifecycle_steps;
mod client_messaging_steps;
mod client_pair_harness_steps;
mod client_preamble_steps;
mod client_request_hooks_steps;
mod client_runtime_steps;
mod client_send_streaming_steps;
mod client_streaming_steps;
mod client_tracing_steps;
mod codec_error_regressions_steps;
mod codec_error_steps;
mod codec_fixtures_steps;
mod codec_performance_benchmarks_steps;
mod codec_property_roundtrip_steps;
mod codec_stateful_steps;
mod codec_test_harness_steps;
mod correlation_steps;
mod derived_memory_budgets_steps;
mod fallback_route_steps;
mod formal_tooling_steps;
mod fragment_steps;
mod interleaved_push_queues_steps;
mod memory_budget_backpressure_steps;
mod memory_budget_hard_cap_steps;
mod memory_budgets_steps;
mod message_assembler_steps;
mod message_assembly_inbound_steps;
mod message_assembly_params;
mod message_assembly_steps;
mod multi_packet_steps;
mod panic_steps;
mod partial_frame_feeding_steps;
mod request_parts_steps;
mod result_alias_dispatch_steps;
mod serializer_boundaries_steps;
mod server_harness_lifecycle_steps;
mod server_preamble_rejection_steps;
mod server_streaming_steps;
mod slow_io_backpressure_steps;
mod stream_end_steps;
mod streaming_dispatch_steps;
mod streaming_request_steps;
mod test_observability_steps;
mod tested_examples_steps;
mod testkit_export_steps;
mod typed_protocol_error_steps;
mod unified_codec_steps;
mod workspace_manifest_steps;
mod zero_copy_baseline_steps;
