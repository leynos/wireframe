//! Allocation guard for the default Bincode outbound path.
//!
//! Bincode must encode a typed message into a payload-sized buffer, so the
//! migration cannot remove that allocation. What it can require is that the
//! encode allocates at most one payload-sized buffer with an allocation count
//! that does not depend on the payload class. An unsized growing writer would
//! reallocate as it fills, so its operation count would rise with the payload
//! size and this check would fail.

use wireframe_testing::codec_benchmarks::{CodecUnderTest, LARGE_PAYLOAD_BYTES, PayloadClass};

use crate::support::outbound_traffic;

/// Bincode's outbound allocation count is independent of payload class.
pub(super) fn bincode_outbound_allocation_ops_are_class_independent() {
    for codec in [CodecUnderTest::LengthDelimited, CodecUnderTest::FixedHeader] {
        let small = outbound_traffic(PayloadClass::Small, codec);
        let large = outbound_traffic(PayloadClass::Large, codec);

        assert_eq!(
            small.operations, large.operations,
            "Bincode allocated in {} operations for the small class and {} for the large class \
             with {codec:?}; a growing writer would make the count depend on payload size",
            small.operations, large.operations
        );
        assert!(
            large.bytes >= LARGE_PAYLOAD_BYTES,
            "the Bincode {codec:?} path allocated only {} bytes for a {LARGE_PAYLOAD_BYTES}-byte \
             payload; the encoded buffer was never materialized",
            large.bytes
        );
        assert!(
            large.bytes < 2 * LARGE_PAYLOAD_BYTES,
            "the Bincode {codec:?} path allocated {} bytes for a {LARGE_PAYLOAD_BYTES}-byte \
             payload; two payload-sized allocations mean an extra copy",
            large.bytes
        );
    }
}
