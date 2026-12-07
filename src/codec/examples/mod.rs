//! Shared example codecs for tests and example binaries.
//!
//! [`FixedHeaderFrameCodec`] illustrates a custom 20-byte fixed header. It is
//! not the Hotline protocol: field order, field meaning and the definition of
//! the size words all differ, so the two formats are not interoperable and
//! Hotline bytes can be misinterpreted.
//! [`MysqlFrameCodec`] implements only the `MySQL` classic packet header for
//! the documented subset.
//!
//! Both implementations are intentionally minimal and illustrate custom
//! framing rather than providing conformant protocol codecs. The module is
//! compiled unconditionally so tests and example binaries share one
//! implementation.

mod fixed_header;
mod framing;
mod mysql;

pub use fixed_header::{FixedHeaderAdapter, FixedHeaderFrame, FixedHeaderFrameCodec};
pub use mysql::{MysqlAdapter, MysqlFrame, MysqlFrameCodec};

/// Deprecated alias for [`FixedHeaderFrame`].
#[deprecated(
    since = "0.4.0",
    note = "Use `FixedHeaderFrame` instead; this alias will be removed in a later breaking release"
)]
pub type HotlineFrame = FixedHeaderFrame;

/// Deprecated alias for [`FixedHeaderFrameCodec`].
#[deprecated(
    since = "0.4.0",
    note = "Use `FixedHeaderFrameCodec` instead; this alias will be removed in a later breaking \
            release"
)]
pub type HotlineFrameCodec = FixedHeaderFrameCodec;

/// Deprecated alias for [`FixedHeaderAdapter`].
#[deprecated(
    since = "0.4.0",
    note = "Use `FixedHeaderAdapter` instead; this alias will be removed in a later breaking \
            release"
)]
#[doc(hidden)]
pub type HotlineAdapter = FixedHeaderAdapter;
