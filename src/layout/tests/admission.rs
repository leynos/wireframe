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
#[derive(Default)]
struct Request {
    /// Declared number of big-endian words.
    count: usize,
    /// Number of times storage was requested.
    allocations: Cell<usize>,
    /// Simulate an allocator reporting more slots than requested.
    extra_slots: usize,
    /// Count writes so refusal after partial population is observable.
    writes: Cell<usize>,
}

/// Decode and immediately discard the temporary collection.
struct Words;

impl Decode<'_, Request> for Words {
    fn decode(
        reader: &mut LayoutReader<'_, '_, '_>,
        request: &Request,
    ) -> Result<Self, LayoutError> {
        let permit = reader.collection(request.count, 16, size_of::<u16>())?;
        request.allocations.set(request.allocations.get() + 1);
        let slots = request
            .count
            .checked_add(request.extra_slots)
            .ok_or(LayoutError::Limit)?;
        let mut words = Vec::<u16>::with_capacity(slots);
        let bytes = words
            .capacity()
            .checked_mul(size_of::<u16>())
            .ok_or(LayoutError::Limit)?;
        if bytes > permit.bytes() {
            return Err(LayoutError::Limit);
        }
        for _ in 0..request.count {
            request.writes.set(request.writes.get() + 1);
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
        ..Request::default()
    };
    let mut session = LayoutSession::new(limits, &budget);
    assert!(matches!(
        session.prefix::<Words, _>(&[], &request),
        Err(LayoutError::Limit)
    ));
    let retry = Request {
        count: 1,
        ..Request::default()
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
        ..Request::default()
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
    assert_eq!(request.writes.get(), request.count);
    assert!(budget.reserve(512, 512).is_ok());
}

#[rstest]
fn excess_capacity_releases_the_permit_before_population(
    limits: LayoutLimits,
    budget: LayoutBudget,
) {
    let request = Request {
        count: 2,
        extra_slots: 1,
        ..Request::default()
    };
    let mut session = LayoutSession::new(limits, &budget);
    assert!(matches!(
        session.exact::<Words, _>(&[0; 4], &request),
        Err(LayoutError::Limit)
    ));
    assert_eq!(request.allocations.get(), 1);
    assert_eq!(request.writes.get(), 0);
    assert!(budget.reserve(512, 512).is_ok());
}
