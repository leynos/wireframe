//! Unit coverage for the close-drain boundary.
//!
//! The boundary reads the effective deadline twice and samples its clock
//! after the final read, because a server drain requested between the two
//! reads would otherwise look later than the clock that judges it. A
//! zero-duration drain recorded in that window must compare as expired, or a
//! ready sink could take the frame after the deadline.

use std::time::Duration;

use tokio::time::Instant;

use super::{earlier_deadline, is_expired};

/// A zero-duration drain recorded between the reads is expired at the
/// boundary sampled after them.
///
/// The first read sees no server drain; the second sees the deadline the
/// drain recorded, which is later than the first clock sample. The boundary
/// is sampled after both reads, so it meets that deadline and the frame is
/// refused rather than handed to a ready sink.
#[test]
fn a_drain_recorded_between_the_reads_is_expired() {
    let first_sample = Instant::now();
    let drain_deadline = first_sample + Duration::from_nanos(1);
    let boundary = drain_deadline + Duration::from_nanos(1);

    assert!(
        is_expired(Some(drain_deadline), boundary),
        "a drain recorded after the first read must be expired at the boundary"
    );
    assert!(
        !is_expired(Some(boundary + Duration::from_secs(1)), boundary),
        "a deadline later than the boundary must still allow the frame"
    );
    assert!(
        !is_expired(None, boundary),
        "a frame with no deadline never expires"
    );
}

/// A deadline that appears between the reads still bounds the frame.
#[test]
fn a_deadline_appearing_between_the_reads_bounds_the_frame() {
    let later = Instant::now();
    let earlier = later - Duration::from_secs(1);

    assert_eq!(
        earlier_deadline(None, Some(later)),
        Some(later),
        "a drain requested after the first read must still be seen"
    );
    assert_eq!(
        earlier_deadline(Some(later), Some(earlier)),
        Some(earlier),
        "the earlier deadline wins when both reads see one"
    );
    assert_eq!(earlier_deadline(Some(later), None), Some(later));
    assert_eq!(earlier_deadline(None, None), None);
}
