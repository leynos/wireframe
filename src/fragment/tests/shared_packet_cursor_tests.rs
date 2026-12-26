//! Cursor-boundary checks for owned and shared fragment planning.
//!
//! The owned path reuses the cursor fixture in `build_fragments_from_for_tests`
//! from `fragmenter_tests`; the shared plan is checked directly so its headers
//! and ranges stay observable even for a single planned fragment.

use std::num::NonZeroUsize;

use pretty_assertions::assert_eq;

use crate::fragment::{
    FragmentIndex,
    FragmentationError,
    Fragmenter,
    MessageId,
    fragmenter::FragmentCursor,
    plan::plan_fragments,
};

/// A final fragment at the maximum representable index succeeds on the owned
/// path.
#[test]
fn shared_packet_cursor_accepts_final_fragment_at_maximum_index() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(4).expect("non-zero fragment size"));
    let payload = [1_u8, 2, 3, 4];
    let fragments = fragmenter
        .build_fragments_from_for_tests(
            MessageId::new(9),
            &payload,
            FragmentCursor::new(0, FragmentIndex::new(u32::MAX)),
        )
        .expect("a final fragment at the maximum index must succeed");

    assert_eq!(fragments.len(), 1, "the payload must produce one fragment");
    let fragment = fragments.first().expect("one fragment");
    assert_eq!(
        fragment.header().fragment_index(),
        FragmentIndex::new(u32::MAX),
        "the fragment must keep the maximum index"
    );
    assert!(
        fragment.header().is_last_fragment(),
        "the fragment must be marked last"
    );
    assert_eq!(
        fragment.payload(),
        payload.as_slice(),
        "the fragment must carry the payload"
    );
}

/// Another pending chunk after the maximum index reports overflow on the
/// owned path.
#[test]
fn shared_packet_cursor_reports_index_overflow_with_chunk_pending() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(4).expect("non-zero fragment size"));
    let payload = [1_u8, 2, 3, 4, 5];
    let error = fragmenter
        .build_fragments_from_for_tests(
            MessageId::new(10),
            &payload,
            FragmentCursor::new(0, FragmentIndex::new(u32::MAX)),
        )
        .expect_err("a further chunk past the maximum index must fail");

    match error {
        FragmentationError::IndexOverflow { last } => {
            assert_eq!(
                last,
                FragmentIndex::new(u32::MAX),
                "the error must name the last valid index"
            );
        }
        other => panic!("expected IndexOverflow, got {other:?}"),
    }
}

/// The shared plan accepts a final fragment at the maximum index.
#[test]
fn shared_packet_plan_accepts_final_fragment_at_maximum_index() {
    let planned = plan_fragments(
        4,
        MessageId::new(3),
        8,
        FragmentCursor::new(4, FragmentIndex::new(u32::MAX)),
    )
    .expect("a final fragment at the maximum index must plan");
    let fragment = planned.first().expect("one planned fragment");
    assert_eq!(
        fragment.header().fragment_index(),
        FragmentIndex::new(u32::MAX),
        "the plan must keep the maximum index"
    );
    assert!(
        fragment.header().is_last_fragment(),
        "the planned fragment must be last"
    );
    assert_eq!(fragment.range(), 4..8, "the plan must keep the byte range");
}
