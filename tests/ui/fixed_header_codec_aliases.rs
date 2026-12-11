//! The deprecated Hotline names remain aliases of the fixed-header types.
//!
//! This pass case proves that the migration keeps source compatibility for
//! braced struct literals, `const` construction and the codec's associated
//! types.

#![expect(
    deprecated,
    reason = "the pass case proves the deprecated aliases still compile and keep type identity"
)]

use bytes::Bytes;
use wireframe::codec::{
    FrameCodec,
    examples::{
        FixedHeaderAdapter,
        FixedHeaderFrame,
        FixedHeaderFrameCodec,
        HotlineAdapter,
        HotlineFrame,
        HotlineFrameCodec,
    },
};

/// The canonical parameter type accepts the deprecated alias.
fn accepts_fixed_header(_: FixedHeaderFrame) {}

/// A legacy frame is the canonical frame in both directions.
fn legacy_to_canonical(frame: HotlineFrame) -> FixedHeaderFrame { frame }

/// The reverse conversion also holds only while the names share one type.
fn canonical_to_legacy(frame: FixedHeaderFrame) -> HotlineFrame { frame }

fn main() {
    let legacy = HotlineFrame {
        transaction_id: 7,
        payload: Bytes::from_static(b"legacy"),
    };
    accepts_fixed_header(legacy.clone());
    let _ = canonical_to_legacy(legacy_to_canonical(legacy));

    let codec: HotlineFrameCodec = FixedHeaderFrameCodec::new(1024);

    let _: <HotlineFrameCodec as FrameCodec>::Frame = FixedHeaderFrame {
        transaction_id: 1,
        payload: Bytes::new(),
    };
    let decoder: HotlineAdapter = codec.decoder();
    let encoder: HotlineAdapter = codec.encoder();
    let _: <HotlineFrameCodec as FrameCodec>::Decoder = decoder;
    let _: <HotlineFrameCodec as FrameCodec>::Encoder = encoder;

    let decoder: <FixedHeaderFrameCodec as FrameCodec>::Decoder = codec.decoder();
    let encoder: <FixedHeaderFrameCodec as FrameCodec>::Encoder = codec.encoder();
    let _: (FixedHeaderAdapter, FixedHeaderAdapter) = (decoder, encoder);
}