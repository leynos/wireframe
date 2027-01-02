//! Check nested field extents and cumulative writer allowances.
//! These tests exercise `LayoutReader` and `LayoutWriter` through
//! `LayoutSession` and catch missing checks at child boundaries.

use rstest::rstest;

use super::{
    Decode,
    Encode,
    LayoutBudget,
    LayoutError,
    LayoutLimits,
    LayoutReader,
    LayoutSession,
    LayoutWriter,
    NonZeroUsize,
    budget,
    limits,
};

/// Two individually admissible groups share one element allowance.
struct Groups;

impl Encode<usize> for Groups {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, second: &usize) -> Result<(), LayoutError> {
        writer.collection(1)?;
        writer.collection(*second)
    }
}

#[rstest]
#[case::exact((2, 4), true)]
#[case::one_over((3, 5), false)]
#[case::work_exhausted((2, 3), false)]
fn groups_share_allowances(
    limits: LayoutLimits,
    budget: LayoutBudget,
    #[case] counts: (usize, usize),
    #[case] admitted: bool,
) {
    let (second, work) = counts;
    // Starting the pass costs one unit before either group is charged.
    let policy = LayoutLimits {
        elements: NonZeroUsize::new(3).expect("positive allowance"),
        work: NonZeroUsize::new(work).expect("positive work"),
        ..limits
    };
    let result = LayoutSession::new(policy, &budget).measure(&Groups, &second);
    if admitted {
        assert!(matches!(result, Ok(0)));
    } else {
        assert!(matches!(result, Err(LayoutError::Limit)));
    }
}

/// A child whose actual bit width can differ from its declared byte.
struct Field(u64);

impl Decode<'_, u8> for Field {
    fn decode(reader: &mut LayoutReader<'_, '_, '_>, width: &u8) -> Result<Self, LayoutError> {
        reader.bits(*width).map(Self)
    }
}

/// The parent always advances a byte, even when its child stops early.
struct Unit(Field);

impl Decode<'_, u8> for Unit {
    fn decode(reader: &mut LayoutReader<'_, '_, '_>, width: &u8) -> Result<Self, LayoutError> {
        reader.nested(1, width).map(Self)
    }
}

#[rstest]
#[case(7)]
#[case(8)]
#[case(9)]
fn child_must_consume_declared_byte(limits: LayoutLimits, budget: LayoutBudget, #[case] width: u8) {
    let result = LayoutSession::new(limits, &budget).exact::<Unit, _>(&[0xa5], &width);
    match width {
        7 => assert!(matches!(result, Err(LayoutError::Trailing))),
        8 => assert!(matches!(result, Ok(Unit(Field(0xa5))))),
        _ => assert!(matches!(result, Err(LayoutError::Malformed))),
    }
}

impl Encode<u8> for Field {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, width: &u8) -> Result<(), LayoutError> {
        writer.bits(*width, self.0)
    }
}

impl Encode<u8> for Unit {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, width: &u8) -> Result<(), LayoutError> {
        writer.nested(2, &self.0, width)
    }
}

#[rstest]
fn child_overflow_does_not_exhaust_the_session(limits: LayoutLimits, budget: LayoutBudget) {
    let mut session = LayoutSession::new(limits, &budget);
    let value = Unit(Field(0x24));
    assert!(matches!(
        session.measure(&value, &24),
        Err(LayoutError::Output)
    ));
    let mut output = [0xff; 3];
    assert!(matches!(
        session.encode_into(&value, &24, &mut output),
        Err(LayoutError::Output)
    ));
    assert_eq!(output, [0xff; 3]);
    assert!(session.measure(&value, &16).is_ok());
}

#[rstest]
fn measured_output_policy_exhaustion_is_terminal(mut limits: LayoutLimits, budget: LayoutBudget) {
    limits.output = NonZeroUsize::MIN;
    let mut session = LayoutSession::new(limits, &budget);
    for width in [16, 8] {
        assert!(matches!(
            session.measure(&Field(0x24), &width),
            Err(LayoutError::Limit)
        ));
    }
}

#[rstest]
#[case(8)]
#[case(16)]
fn child_must_fill_declared_bytes(limits: LayoutLimits, budget: LayoutBudget, #[case] width: u8) {
    let mut output = [0xff; 2];
    let result =
        LayoutSession::new(limits, &budget).encode_into(&Unit(Field(0x24)), &width, &mut output);
    if width == 8 {
        assert!(matches!(result, Err(LayoutError::Output)));
    } else {
        result.expect("the complete field fits");
        assert_eq!(output, [0, 0x24]);
    }
}
