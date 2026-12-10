//! Tests for shared example codecs.

#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "example_codecs/fixed_header.rs"]
mod fixed_header;
#[path = "example_codecs/mysql.rs"]
mod mysql;
#[path = "example_codecs/properties.rs"]
mod properties;
