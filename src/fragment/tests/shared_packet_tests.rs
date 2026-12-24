//! Validation-order evidence for shared packet fragmentation.
//!
//! A plan that fails validation must return before the packet path rebuilds
//! any frame. The counting packet below records every reconstruction callback
//! so the test can assert zero callbacks on the late index and bounds errors.

use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
};

use googletest::prelude::*;
use pretty_assertions::assert_eq;

use crate::fragment::{
    FragmentIndex,
    FragmentParts,
    Fragmentable,
    FragmentationError,
    Fragmenter,
    packet::fragment_packet_at_for_tests,
    plan::FragmentCursor,
};

/// Route identifier used by the counting packet.
const ROUTE: u32 = 7;

/// Counts packet reconstruction callbacks for late-validation checks.
static RECONSTRUCTIONS: AtomicUsize = AtomicUsize::new(0);

/// Packet whose reconstruction increments a shared counter.
#[derive(Debug)]
struct CountingPacket {
    /// Payload bytes carried through fragmentation.
    payload: Vec<u8>,
}

impl Fragmentable for CountingPacket {
    fn into_fragment_parts(self) -> FragmentParts { FragmentParts::new(ROUTE, None, self.payload) }

    fn from_fragment_parts(parts: FragmentParts) -> Self {
        RECONSTRUCTIONS.fetch_add(1, Ordering::SeqCst);
        Self {
            payload: parts.into_payload(),
        }
    }
}

/// Late validation failures return before any packet reconstruction.
#[test]
fn shared_packet_validation_failure_skips_reconstruction() {
    RECONSTRUCTIONS.store(0, Ordering::SeqCst);
    let fragmenter = Fragmenter::new(NonZeroUsize::new(4).expect("cap is non-zero"));

    let success = fragment_packet_at_for_tests(
        &fragmenter,
        CountingPacket {
            payload: vec![1; 5],
        },
        FragmentCursor::new(0, FragmentIndex::zero()),
    )
    .expect("a payload past the cap must split");
    assert_eq!(success.len(), 2, "control split must produce two frames");
    assert_eq!(
        RECONSTRUCTIONS.load(Ordering::SeqCst),
        2,
        "control split must reconstruct each frame"
    );

    RECONSTRUCTIONS.store(0, Ordering::SeqCst);
    let overflow = fragment_packet_at_for_tests(
        &fragmenter,
        CountingPacket {
            payload: vec![1; 5],
        },
        FragmentCursor::new(0, FragmentIndex::new(u32::MAX)),
    )
    .expect_err("a further chunk past the maximum index must fail");
    assert_that!(
        overflow,
        pat!(FragmentationError::IndexOverflow {
            last: eq(&FragmentIndex::new(u32::MAX)),
        })
    );
    assert_eq!(
        RECONSTRUCTIONS.load(Ordering::SeqCst),
        0,
        "index overflow must not reconstruct packets"
    );

    let bounds = fragment_packet_at_for_tests(
        &fragmenter,
        CountingPacket {
            payload: vec![1; 4],
        },
        FragmentCursor::new(5, FragmentIndex::zero()),
    )
    .expect_err("a cursor past the payload must fail");
    assert_that!(
        bounds,
        pat!(FragmentationError::SliceBounds {
            offset: eq(&5usize),
            end: eq(&5usize),
            total: eq(&4usize),
        })
    );
    assert_eq!(
        RECONSTRUCTIONS.load(Ordering::SeqCst),
        0,
        "bounds failure must not reconstruct packets"
    );
}
