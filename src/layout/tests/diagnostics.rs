//! Check stable layout error categories, field paths and bit offsets.
//! The tests exercise diagnostics returned through `LayoutReader` and
//! `LayoutWriter` without relying on private backend error text.

use std::error::Error;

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
    budget,
    limits,
};

/// A header byte followed by a one-byte subrange.
#[derive(Debug)]
struct Packet;

/// Flags followed by a field that cannot fit.
#[derive(Debug)]
struct Inner;

impl Decode<'_, ()> for Packet {
    fn decode(reader: &mut LayoutReader<'_, '_, '_>, (): &()) -> Result<Self, LayoutError> {
        reader.take(1)?;
        reader.field("payload", |input| input.nested::<Inner, _>(1, &()))?;
        Ok(Self)
    }
}

impl Decode<'_, ()> for Inner {
    fn decode(reader: &mut LayoutReader<'_, '_, '_>, (): &()) -> Result<Self, LayoutError> {
        reader.bits(3)?;
        reader.field("code", |input| input.bits(6))?;
        Ok(Self)
    }
}

impl Encode<()> for Packet {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, (): &()) -> Result<(), LayoutError> {
        writer.bytes(&[0])?;
        writer.field("payload", |output| output.nested(1, &Inner, &()))
    }
}

impl Encode<()> for Inner {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, (): &()) -> Result<(), LayoutError> {
        writer.bits(3, 0)?;
        writer.field("code", |output| output.bits(5, 32))
    }
}

#[rstest]
fn field_offsets_are_body_relative(limits: LayoutLimits, budget: LayoutBudget) {
    let mut session = LayoutSession::new(limits, &budget);
    let read = session
        .exact::<Packet, _>(&[0, 0], &())
        .expect_err("nested truncation");
    let write = session.measure(&Packet, &()).expect_err("value too large");
    assert!(matches!(read.category(), LayoutError::Malformed));
    assert!(matches!(write.category(), LayoutError::Output));
    for error in [read, write] {
        let detail = error.diagnostic().expect("named failure");
        assert_eq!(detail.bit_offset(), 11);
        assert!(detail.path().eq(["payload", "code"]));
    }
}

#[rstest]
fn prefix_can_retry_but_exact_cannot(limits: LayoutLimits, budget: LayoutBudget) {
    let mut session = LayoutSession::new(limits, &budget);
    let prefix = session
        .prefix::<Inner, _>(&[0], &())
        .expect_err("one bit short");
    assert!(matches!(
        prefix.category(),
        LayoutError::Incomplete { bits: 1 }
    ));
    let exact = session
        .exact::<Inner, _>(&[0], &())
        .expect_err("complete frame");
    assert!(matches!(exact.category(), LayoutError::Malformed));
    assert_eq!(exact.diagnostic().expect("code").bit_offset(), 3);
}

#[rstest]
fn backend_source_survives_bounded_context() {
    let mut error = LayoutError::read_failure(deku::DekuError::IdVariantNotFound);
    for name in ["value", "row", "data", "payload", "body"] {
        error = error.at(name, 0);
    }
    assert!(matches!(error.category(), LayoutError::Unsupported));
    assert!(
        error
            .diagnostic()
            .expect("location")
            .path()
            .eq(["data", "row", "value", "integer"])
    );
    assert!(error.source().is_some());
    let write = LayoutError::write_failure(deku::DekuError::IdVariantNotFound);
    assert!(matches!(write.category(), LayoutError::Output));
    assert!(write.source().is_some());
}

#[rstest]
fn located_denial_poisoning_survives_context(mut limits: LayoutLimits, budget: LayoutBudget) {
    limits.work = std::num::NonZeroUsize::new(4).expect("only flags fit");
    let mut session = LayoutSession::new(limits, &budget);
    let refusal = session.prefix::<Inner, _>(&[0, 0], &()).expect_err("work");
    assert!(matches!(refusal.category(), LayoutError::Limit));
    assert_eq!(refusal.diagnostic().expect("code").bit_offset(), 3);
    assert!(matches!(
        session.prefix::<Packet, _>(&[], &()),
        Err(LayoutError::Limit)
    ));
}
