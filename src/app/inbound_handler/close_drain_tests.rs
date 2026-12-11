//! Unit coverage for the close-drain boundary.
//!
//! The boundary samples the effective deadline on both sides of its clock
//! read, because a server drain requested between the two reads would
//! otherwise look later than the clock that judges it.

use std::time::Duration;

use tokio::time::Instant;

use super::earlier_deadline;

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
