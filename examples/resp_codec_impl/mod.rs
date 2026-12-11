//! RESP2 subset codec implementation.
//!
//! This module provides a `FrameCodec` implementation for a restricted subset
//! of the Redis Serialization Protocol (RESP). It is not a conformant Redis
//! codec: RESP3 types are rejected and simple strings and errors must be
//! UTF-8. Decoding enforces frame, line, element and nesting limits; encoding
//! enforces frame size and nesting depth but not element count. Simple strings
//! and errors are not checked for embedded CR or LF, and a lone CR or LF is
//! treated as line content, so callers must keep those values free of CR and
//! LF.

pub mod codec;
pub mod encode;
pub mod frame;
pub mod line;
pub mod parse;
