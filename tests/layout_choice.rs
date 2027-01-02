//! Round-trip witnesses for context-selected and in-band tagged layouts.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;

use rstest::rstest;
use wireframe::{
    layout::{
        Decode,
        Encode,
        LayoutBudget,
        LayoutError,
        LayoutLimits,
        LayoutReader,
        LayoutSession,
        LayoutWriter,
    },
    wire_choice,
};

#[derive(Debug, PartialEq)]
struct Octet(u8);

impl<'input, Context> Decode<'input, Context> for Octet {
    fn decode(reader: &mut LayoutReader<'input, '_, '_>, _: &Context) -> Result<Self, LayoutError> {
        let value = <u8 as core::convert::TryFrom<u64>>::try_from(reader.bits(8)?)
            .map_err(|_| LayoutError::Malformed)?;
        Ok(Self(value))
    }
}

impl<Context> Encode<Context> for Octet {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, _: &Context) -> Result<(), LayoutError> {
        writer.bits(8, u64::from(self.0))
    }
}

wire_choice! {
    #[derive(Debug, PartialEq)]
    enum InlineChoice for (),
    inline() {
        #[doc = "A request payload."]
        Request(Octet) = 3,
        #[doc = "A response payload."]
        Response(Octet) = 7,
    }
}

struct Header {
    operation: u8,
}

fn external_tag(header: &Header) -> u8 { header.operation }

wire_choice! {
    #[derive(Debug, PartialEq)]
    enum ExternalChoice for Header,
    external(external_tag) {
        #[doc = "A request payload."]
        Request(Octet) = 3,
        #[doc = "A response payload."]
        Response(Octet) = 7,
    }
}

fn limits() -> LayoutLimits {
    let bound = NonZeroUsize::new(256).expect("positive limit");
    LayoutLimits {
        input: bound,
        output: bound,
        elements: bound,
        depth: bound,
        work: bound,
    }
}

fn budget() -> LayoutBudget { LayoutBudget::new(NonZeroUsize::MAX, NonZeroUsize::MAX) }

#[rstest]
#[case(InlineChoice::Request(Octet(0x2a)), &[3, 0x2a])]
#[case(InlineChoice::Response(Octet(0x54)), &[7, 0x54])]
fn inline_choice_round_trips_each_declared_tag(
    #[case] value: InlineChoice,
    #[case] expected_wire: &[u8],
) {
    let budget = budget();
    let mut session = LayoutSession::new(limits(), &budget);
    let size = session.measure(&value, &()).expect("measure inline choice");
    assert_eq!(size, expected_wire.len());

    let mut encoded = vec![0; size];
    session
        .encode_into(&value, &(), &mut encoded)
        .expect("encode inline choice");
    assert_eq!(encoded, expected_wire);

    let decoded = session
        .exact::<InlineChoice, _>(&encoded, &())
        .expect("decode inline choice");
    assert_eq!(decoded, value);
}

#[test]
fn inline_choice_rejects_an_unknown_tag() {
    let budget = budget();
    let mut session = LayoutSession::new(limits(), &budget);

    assert!(matches!(
        session.exact::<InlineChoice, _>(&[0xff], &()),
        Err(LayoutError::Unsupported)
    ));
}

#[rstest]
#[case(ExternalChoice::Request(Octet(0x2a)), 3, &[0x2a])]
#[case(ExternalChoice::Response(Octet(0x54)), 7, &[0x54])]
fn external_choice_round_trips_without_serializing_its_selector(
    #[case] value: ExternalChoice,
    #[case] selector: u8,
    #[case] expected_body: &[u8],
) {
    let budget = budget();
    let context = Header {
        operation: selector,
    };
    let mut session = LayoutSession::new(limits(), &budget);
    let size = session
        .measure(&value, &context)
        .expect("measure external choice");
    assert_eq!(size, expected_body.len());

    let mut encoded = vec![0; size];
    session
        .encode_into(&value, &context, &mut encoded)
        .expect("encode external choice");
    assert_eq!(encoded, expected_body);

    let decoded = session
        .exact::<ExternalChoice, _>(&encoded, &context)
        .expect("decode external choice");
    assert_eq!(decoded, value);
}

#[test]
fn external_choice_rejects_an_unknown_context_tag() {
    let budget = budget();
    let mut session = LayoutSession::new(limits(), &budget);

    assert!(matches!(
        session.exact::<ExternalChoice, _>(&[0x2a], &Header { operation: 0xff }),
        Err(LayoutError::Unsupported)
    ));
}

#[test]
fn external_choice_rejects_a_variant_that_disagrees_with_context() {
    let budget = budget();
    let mut session = LayoutSession::new(limits(), &budget);
    let value = ExternalChoice::Request(Octet(0x2a));

    assert!(matches!(
        session.measure(&value, &Header { operation: 7 }),
        Err(LayoutError::Malformed)
    ));
}

wireframe::wire_layout! {
    #[derive(Debug)]
    struct Payload<'a> for Header {
        length: u8 => big(1),
        #[cfg(any())]
        absent: Missing => big(1),
        bytes: &'a [u8] => bytes(length),
    }
}

wire_choice! {
    #[derive(Debug)]
    enum BorrowingChoice<'a> for Header, external(external_tag) {
        #[cfg(any())]
        Disabled(Missing) = 3,
        Data(Payload<'a>) = 3,
    }
}

#[test]
fn external_choice_borrows_without_a_wire_tag() {
    let budget = budget();
    let mut session = LayoutSession::new(limits(), &budget);
    let header = Header { operation: 3 };
    let input = [2, 42, 43];
    let choice: BorrowingChoice<'_> = session.exact(&input, &header).expect("enabled variant");
    let BorrowingChoice::Data(payload) = &choice;
    assert_eq!(payload.bytes.as_ptr(), input.as_ptr().wrapping_add(1));
    assert_eq!(
        session
            .encode(&choice, &header)
            .expect("body only")
            .as_slice(),
        input
    );
}
