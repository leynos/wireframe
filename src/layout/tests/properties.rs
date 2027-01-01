//! Check generated layout inputs across bodies, retries and resource limits.
//! These properties exercise `LayoutSession`, `LayoutReader` and the shared
//! `LayoutBudget` under input and operation sequences.

use bytes::BufMut;
use proptest::prelude::*;

use super::{
    Body,
    LayoutError,
    LayoutLimits,
    LayoutSession,
    NonZeroUsize,
    Operation,
    View,
    budget,
    limits,
};
use crate::layout::ChargedBytes;

proptest! {
    #[test]
    fn every_prefix_restarts_at_the_body_boundary(
        address in any::<u16>(),
        extension in proptest::option::of(any::<u16>()),
        flags in 0u8..8,
    ) {
        let mut wire = Vec::with_capacity(5);
        wire.put_u16(address);
        let operation = extension.map_or(Operation::Plain, |word| {
            wire.put_u16_le(word);
            Operation::Extended
        });
        wire.push(flags << 5);
        let budget = budget();
        let mut session = LayoutSession::new(limits(), &budget);
        for cut in 0..wire.len() {
            let prefix = wire.get(..cut).expect("proper prefix");
            let result = session.prefix::<Body, _>(prefix, &operation);
            prop_assert!(matches!(result, Err(LayoutError::Incomplete { .. })), "cut at {cut}");
        }
        let decoded = session.prefix::<Body, _>(&wire, &operation).expect("complete body");
        prop_assert_eq!(decoded.value.address, u64::from(address));
        prop_assert_eq!(decoded.value.extension, extension.map(u64::from));
        prop_assert_eq!(decoded.value.flags, u64::from(flags));
        let output = LayoutSession::new(limits(), &budget)
            .encode(&decoded.value, &operation)
            .expect("admitted output");
        prop_assert_eq!(decoded.consumed_bits, output.len() * 8);
        prop_assert_eq!(output.as_slice(), wire.as_slice());
    }

    #[test]
    fn count_refusal_precedes_short_input_and_retention(limit in 1usize..256, excess in 1usize..256) {
        let budget = budget();
        let policy = LayoutLimits {
            elements: NonZeroUsize::new(limit).expect("positive limit"),
            ..limits()
        };
        let mut session = LayoutSession::new(policy, &budget);
        let refused = session.prefix::<View<'_>, _>(&[], &(limit + excess));
        prop_assert!(matches!(refused, Err(LayoutError::Limit)));
        prop_assert!(budget.reserve(512, 512).is_ok());
    }

    #[test]
    fn last_view_releases_the_full_backing(length in 1usize..=128, drop_parent_first in any::<bool>()) {
        let capacity = NonZeroUsize::new(length).expect("positive capacity");
        let budget = crate::layout::LayoutBudget::new(capacity, NonZeroUsize::MAX);
        let parent = ChargedBytes::copy_from_slice(&budget, &vec![0; length]).expect("full budget");
        let child = parent.subrange(0..1).expect("one byte");
        let (first, last) = if drop_parent_first { (parent, child) } else { (child, parent) };
        drop(first);
        prop_assert!(budget.reserve(1, 0).is_err());
        drop(last);
        prop_assert!(budget.reserve(length, 1).is_ok());
    }
}
