//! Organize behavioural tests for the public bounded layout operations.
//! Child modules exercise `LayoutSession`, `LayoutReader` and `LayoutWriter`
//! across admission, diagnostics, field boundaries and generated properties.

mod admission;
mod boundaries;
mod diagnostics;
mod properties;

use std::num::NonZeroUsize;

use rstest::{fixture, rstest};

use super::{
    Decode,
    Encode,
    LayoutBudget,
    LayoutError,
    LayoutLimits,
    LayoutReader,
    LayoutSession,
    LayoutWriter,
};
use crate::frame::Endianness::{Big, Little};

/// A finite test policy suitable for the fixed-width examples.
#[fixture]
fn limits() -> LayoutLimits {
    let bound = NonZeroUsize::new(256).expect("positive bound");
    LayoutLimits {
        input: bound,
        output: bound,
        depth: NonZeroUsize::MIN,
        elements: bound,
        work: bound,
    }
}

/// A backing ledger shared across attempts.
#[fixture]
fn budget() -> LayoutBudget {
    let capacity = NonZeroUsize::new(512).expect("positive capacity");
    LayoutBudget::new(capacity, capacity)
}

/// Header-selected operation. The selector never appears in the body.
#[derive(Clone, Copy)]
enum Operation {
    /// Include a little-endian extension.
    Extended,
    /// Omit the extension entirely.
    Plain,
}

/// The flags occupy three bits followed by five zero bits.
#[derive(Debug, PartialEq)]
struct Body {
    /// Big-endian address.
    address: u64,
    /// Context-selected word.
    extension: Option<u64>,
    /// Final bit field.
    flags: u64,
}

impl<'i> Decode<'i, Operation> for Body {
    fn decode(
        reader: &mut LayoutReader<'i, '_, '_>,
        operation: &Operation,
    ) -> Result<Self, LayoutError> {
        let address = reader.integer(2, Big)?;
        let extension = match operation {
            Operation::Extended => Some(reader.integer(2, Little)?),
            Operation::Plain => None,
        };
        let flags = reader.bits(3)?;
        reader.padding()?;
        Ok(Self {
            address,
            extension,
            flags,
        })
    }
}

impl Encode<Operation> for Body {
    fn encode(
        &self,
        writer: &mut LayoutWriter<'_, '_>,
        operation: &Operation,
    ) -> Result<(), LayoutError> {
        writer.integer(2, Big, self.address)?;
        match (operation, self.extension) {
            (Operation::Extended, Some(value)) => writer.integer(2, Little, value)?,
            (Operation::Plain, None) => {}
            _ => return Err(LayoutError::Malformed),
        }
        writer.bits(3, self.flags)?;
        writer.padding()
    }
}

#[rstest]
#[case(Operation::Plain, &[0x12, 0x34, 0xa0])]
#[case(Operation::Extended, &[0x12, 0x34, 0x78, 0x56, 0xa0])]
fn independent_vectors(
    limits: LayoutLimits,
    budget: LayoutBudget,
    #[case] operation: Operation,
    #[case] wire: &[u8],
) {
    let mut session = LayoutSession::new(limits, &budget);
    let expected = Body {
        address: 0x1234,
        extension: matches!(operation, Operation::Extended).then_some(0x5678),
        flags: 5,
    };
    assert_eq!(
        session
            .exact::<Body, _>(wire, &operation)
            .expect("decode native vector"),
        expected,
        "external context selects the layout"
    );
    let length = session
        .measure(&expected, &operation)
        .expect("measure native vector");
    let mut output = vec![0xff; length];
    session
        .encode_into(&expected, &operation, &mut output)
        .expect("write native vector");
    assert_eq!(
        output, wire,
        "emission must overwrite padding as well as payload"
    );
}

#[rstest]
fn prefix_preserves_coalesced_input(limits: LayoutLimits, budget: LayoutBudget) {
    let mut session = LayoutSession::new(limits, &budget);
    let op = Operation::Plain;
    let input = [0x12, 0x34, 0xa0, 0xff];
    for length in 0..3 {
        let prefix = input.get(..length).expect("in bounds");
        assert!(
            matches!(
                session.prefix::<Body, _>(prefix, &op),
                Err(LayoutError::Incomplete { .. })
            ),
            "short prefix"
        );
        assert!(
            matches!(
                session.exact::<Body, _>(prefix, &op),
                Err(LayoutError::Malformed)
            ),
            "short complete unit"
        );
    }
    let decoded = session
        .prefix::<Body, _>(&input, &op)
        .expect("valid prefix");
    assert_eq!(
        decoded.consumed_bits, 24,
        "padding counts towards consumption"
    );
    assert_eq!(
        input.get(decoded.consumed_bits >> 3..),
        Some([0xff].as_slice()),
        "next frame is untouched"
    );
    assert!(
        matches!(
            session.exact::<Body, _>(&input, &op),
            Err(LayoutError::Trailing)
        ),
        "exact rejects tail"
    );
    assert!(
        matches!(
            session.exact::<Body, _>(&[0, 0, 1], &op),
            Err(LayoutError::Malformed)
        ),
        "non-zero padding"
    );
}

/// Borrow a counted field only after validating the declared count.
#[derive(Debug)]
struct View<'i>(&'i [u8]);

impl<'i> Decode<'i, usize> for View<'i> {
    fn decode(reader: &mut LayoutReader<'i, '_, '_>, count: &usize) -> Result<Self, LayoutError> {
        let _admission = reader.collection(*count, 8, 0)?;
        Ok(Self(reader.take(*count)?))
    }
}

#[rstest]
#[case(2)]
#[case(3)]
#[case(4)]
fn count_boundary(limits: LayoutLimits, budget: LayoutBudget, #[case] count: usize) {
    let policy = LayoutLimits {
        elements: NonZeroUsize::new(3).expect("positive"),
        ..limits
    };
    let mut session = LayoutSession::new(policy, &budget);
    let input = [1, 2, 3];
    let result = session.prefix::<View<'_>, _>(&input, &count);
    if count > 3 {
        assert!(
            matches!(result, Err(LayoutError::Limit)),
            "count denial precedes shortfall"
        );
        assert!(
            matches!(
                session.prefix::<View<'_>, _>(&input, &1),
                Err(LayoutError::Limit)
            ),
            "terminal even for a smaller retry"
        );
    } else {
        let view = result.expect("admitted count");
        assert_eq!(
            view.value.0.as_ptr(),
            input.as_ptr(),
            "borrow preserves backing storage"
        );
        assert_eq!(
            view.consumed_bits,
            count * 8,
            "consume the declared field only"
        );
    }
}

#[rstest]
#[case(2)]
#[case(4)]
fn output_must_match_size(limits: LayoutLimits, budget: LayoutBudget, #[case] length: usize) {
    let mut session = LayoutSession::new(limits, &budget);
    let body = Body {
        address: 1,
        extension: None,
        flags: 1,
    };
    let mut output = vec![0; length];
    assert!(
        matches!(
            session.encode_into(&body, &Operation::Plain, &mut output),
            Err(LayoutError::Output)
        ),
        "wrong output size"
    );
}

/// Enter another exact field until the supplied descent count reaches zero.
struct Nested;

impl<'i> Decode<'i, usize> for Nested {
    fn decode(reader: &mut LayoutReader<'i, '_, '_>, depth: &usize) -> Result<Self, LayoutError> {
        match depth.checked_sub(1) {
            Some(left) => reader.nested(1, &left),
            None => reader.take(1).map(|_| Self),
        }
    }
}

impl Encode<usize> for Nested {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, depth: &usize) -> Result<(), LayoutError> {
        match depth.checked_sub(1) {
            Some(left) => writer.nested(1, self, &left),
            None => writer.bytes(&[42]),
        }
    }
}

#[rstest]
#[case(0)]
#[case(1)]
#[case(2)]
fn nesting_is_bounded_on_both_paths(
    limits: LayoutLimits,
    budget: LayoutBudget,
    #[case] depth: usize,
) {
    let decoded = LayoutSession::new(limits, &budget).exact::<Nested, _>(&[42], &depth);
    let encoded = LayoutSession::new(limits, &budget).encode(&Nested, &depth);
    if depth > 1 {
        assert!(
            matches!(decoded, Err(LayoutError::Limit)),
            "reader depth exhausted"
        );
        assert!(
            matches!(encoded, Err(LayoutError::Limit)),
            "writer depth exhausted"
        );
    } else {
        assert!(decoded.is_ok(), "child fits reader depth");
        assert_eq!(
            encoded.expect("child fits writer depth").as_slice(),
            &[42],
            "one output byte"
        );
    }
}

#[rstest]
fn prefix_retries_consume_work(limits: LayoutLimits, budget: LayoutBudget) {
    let policy = LayoutLimits {
        work: NonZeroUsize::new(17).expect("positive"),
        ..limits
    };
    let mut session = LayoutSession::new(policy, &budget);
    let attempt = session.prefix::<Body, _>(&[], &Operation::Plain);
    assert!(
        matches!(attempt, Err(LayoutError::Incomplete { bits: 16 })),
        "one short word"
    );
    let retry = session.prefix::<Body, _>(&[0, 0, 0], &Operation::Plain);
    assert!(
        matches!(retry, Err(LayoutError::Limit)),
        "no fresh budget for the retry"
    );
}

/// Three useful bits with no implicit alignment.
struct Flags(u64);

impl<'i> Decode<'i, ()> for Flags {
    fn decode(reader: &mut LayoutReader<'i, '_, '_>, (): &()) -> Result<Self, LayoutError> {
        reader.bits(3).map(Self)
    }
}

#[rstest]
fn prefix_does_not_consume_undeclared_padding(limits: LayoutLimits, budget: LayoutBudget) {
    let mut session = LayoutSession::new(limits, &budget);
    let input = [0xa0];
    let report = session
        .prefix::<Flags, _>(&input, &())
        .expect("three flags");
    assert_eq!(report.value.0, 5, "high bits");
    assert_eq!(report.consumed_bits, 3, "no implicit alignment");
    assert!(
        matches!(
            session.exact::<Flags, _>(&input, &()),
            Err(LayoutError::Trailing)
        ),
        "undeclared zero bits are still trailing data"
    );
}

#[rstest]
#[case(2)]
#[case(3)]
#[case(4)]
fn direct_output_respects_byte_limit(
    limits: LayoutLimits,
    budget: LayoutBudget,
    #[case] capacity: usize,
) {
    let policy = LayoutLimits {
        output: NonZeroUsize::new(capacity).expect("positive"),
        ..limits
    };
    let mut session = LayoutSession::new(policy, &budget);
    let body = Body {
        address: 1,
        extension: None,
        flags: 1,
    };
    let result = session.encode(&body, &Operation::Plain);
    if capacity < 3 {
        assert!(matches!(result, Err(LayoutError::Limit)), "oversized unit");
    } else {
        assert_eq!(
            result.expect("output fits").as_slice(),
            &[0, 1, 0x20],
            "exact shared output"
        );
    }
}
