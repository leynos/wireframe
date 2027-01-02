//! A bounded negative control for allocation before checking available input.

use layouts::{ReadFailure, read_words};
use stats_alloc::Region;

pub(super) fn exercise() {
    for budget in [None, Some(255), Some(256)] {
        let window = Region::new(super::ALLOC);
        let result = read_words(&[1, 0], budget);
        let stats = window.change();
        let wanted = match budget {
            None => {
                assert!(stats.bytes_allocated >= 512);
                ReadFailure::Incomplete
            }
            Some(255) => ReadFailure::Limit,
            Some(_) => ReadFailure::Incomplete,
        };
        assert_eq!(result, Err(wanted));
        if budget.is_some() {
            assert_eq!(stats.allocations, 0);
        }
        println!(
            "words budget={budget:?} allocs={} bytes={}",
            stats.allocations, stats.bytes_allocated
        );
    }
    for count in 0..=256u16 {
        let mut input = count.to_be_bytes().to_vec();
        input.resize(2 + 2 * usize::from(count), 0);
        assert_eq!(
            read_words(&input, Some(256)),
            Ok(vec![0; usize::from(count)])
        );
        input.push(1);
        assert_eq!(read_words(&input, Some(256)), Err(ReadFailure::Layout));
    }
}
