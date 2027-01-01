//! Check that prefix decoding observes admission failures before allocation.
//! These tests exercise `LayoutReader` and `LayoutBudget` through
//! `LayoutSession`, including retries after incomplete input.

use std::cell::Cell;

use rstest::rstest;

use super::{
    Big,
    Decode,
    LayoutBudget,
    LayoutError,
    LayoutLimits,
    LayoutReader,
    LayoutSession,
    NonZeroUsize,
    budget,
    limits,
};

/// Record entry into the allocating branch separately from the result.
struct Request {
    /// Declared number of big-endian words.
    count: usize,
    /// Number of times storage was requested.
    allocations: Cell<usize>,
}

/// Decode and immediately discard the temporary collection.
struct Words;

impl Decode<'_, Request> for Words {
    fn decode(
        reader: &mut LayoutReader<'_, '_, '_>,
        request: &Request,
    ) -> Result<Self, LayoutError> {
        let _permit = reader.collection(request.count, 16, 2)?;
        request.allocations.set(request.allocations.get() + 1);
        let mut words = Vec::with_capacity(request.count);
        for _ in 0..request.count {
            words.push(u16::try_from(reader.integer(2, Big)?).map_err(|_| LayoutError::Malformed)?);
        }
        Ok(Self)
    }
}

#[rstest]
#[case(4, 1)]
#[case(3, 2)]
fn shortage_is_terminal_even_for_empty_input(
    limits: LayoutLimits,
    #[case] bytes: usize,
    #[case] items: usize,
) {
    let budget = LayoutBudget::new(
        NonZeroUsize::new(bytes).expect("positive"),
        NonZeroUsize::new(items).expect("positive"),
    );
    let request = Request {
        count: 2,
        allocations: Cell::new(0),
    };
    let mut session = LayoutSession::new(limits, &budget);
    assert!(matches!(
        session.prefix::<Words, _>(&[], &request),
        Err(LayoutError::Limit)
    ));
    let retry = Request {
        count: 1,
        allocations: Cell::new(0),
    };
    assert!(matches!(
        session.exact::<Words, _>(&[0, 0], &retry),
        Err(LayoutError::Limit)
    ));
    let mut fresh = LayoutSession::new(limits, &budget);
    assert!(matches!(
        fresh.exact::<Words, _>(&[], &request),
        Err(LayoutError::Limit)
    ));
    assert_eq!(request.allocations.get() + retry.allocations.get(), 0);
    assert!(budget.reserve(bytes, items).is_ok());
}

#[rstest]
fn truncated_words_release_admission_before_allocation(
    mut limits: LayoutLimits,
    budget: LayoutBudget,
) {
    limits.input = NonZeroUsize::new(512).expect("full words");
    limits.work = NonZeroUsize::new(8192).expect("both attempts");
    let request = Request {
        count: 256,
        allocations: Cell::new(0),
    };
    let mut session = LayoutSession::new(limits, &budget);
    assert!(matches!(
        session.prefix::<Words, _>(&[0; 511], &request),
        Err(LayoutError::Incomplete { bits: 8 })
    ));
    assert_eq!(request.allocations.get(), 0);
    assert!(budget.reserve(512, 512).is_ok());
    assert!(session.exact::<Words, _>(&[0; 512], &request).is_ok());
    assert_eq!(request.allocations.get(), 1);
    assert!(budget.reserve(512, 512).is_ok());
}
