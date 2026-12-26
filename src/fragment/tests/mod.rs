//! Unit tests for the fragmentation and reassembly subsystem.
//!
//! Tests are split into focused submodules to keep each file short and easy
//! to navigate.

mod adapter_tests;
mod budget_enforcement_tests;
mod expiry_index_tests;
mod expiry_model_tests;
mod expiry_semantics_tests;
mod expiry_test_support;
mod fragmenter_property_tests;
mod fragmenter_tests;
mod header_series_tests;
mod reassembler_property_tests;
mod reassembler_tests;
mod shared_packet_cursor_tests;
mod shared_packet_property_tests;
mod shared_packet_tests;
mod shared_packet_view_tests;
