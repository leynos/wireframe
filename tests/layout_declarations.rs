//! Independent wire examples and failure boundaries for generated layouts.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;

use proptest::prelude::*;
use rstest::{fixture, rstest};
use wireframe::{
    layout::{ChargedBytes, LayoutBudget, LayoutError, LayoutLimits, LayoutSession},
    wire_layout,
};

/// Whether the peer negotiated an extension.
struct Features {
    extended: bool,
}

fn extended(features: &Features) -> bool { features.extended }

wire_layout! {
    #[derive(Debug, PartialEq)]
    struct Request<'a> for Features {
        address: u16 => big(2),
        extension: Option<u16> => when(extended, little(2)),
        flags: u8 => padded_bits(3),
        length: u8 => big(1),
        payload: &'a [u8] => bytes(length),
    }
}

wire_layout! {
    #[derive(Debug)]
    struct Data for () {
        size: u8 => big(1),
        body: ChargedBytes => shared(size),
    }
}

wire_layout! {
    #[derive(Debug)]
    struct Reply for () {
        length: u8 => big(1),
        data: Data => nested(length),
    }
}

#[fixture]
fn limits() -> LayoutLimits {
    let bound = NonZeroUsize::new(1024).expect("positive bound");
    LayoutLimits {
        input: bound,
        output: bound,
        depth: NonZeroUsize::MIN,
        elements: bound,
        work: bound,
    }
}

#[rstest]
#[case(true, &[0x12, 0x34, 0xcd, 0xab, 0xa0, 2, 1, 2])]
#[case(false, &[0x12, 0x34, 0xa0, 2, 1, 2])]
fn request_bytes(limits: LayoutLimits, #[case] enabled: bool, #[case] bytes: &[u8]) {
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let context = Features { extended: enabled };
    let mut expected = Request {
        address: 0x1234,
        extension: enabled.then_some(0xabcd),
        flags: 5,
        length: 2,
        payload: &[1, 2],
    };
    let request: Request<'_> = session.exact(bytes, &context).expect("complete request");
    assert_eq!(request, expected);
    assert_eq!(
        request.payload.as_ptr(),
        bytes.last_chunk::<2>().expect("tail").as_ptr()
    );
    assert_eq!(
        session
            .encode(&expected, &context)
            .expect("encode")
            .as_slice(),
        bytes
    );
    let opposite = Features { extended: !enabled };
    let extension_error = session
        .encode(&expected, &opposite)
        .expect_err("wrong extension");
    assert!(matches!(extension_error.category(), LayoutError::Malformed));
    assert_field(&extension_error, &["extension"], 16);
    expected.length = 1;
    let length_error = session
        .measure(&expected, &context)
        .expect_err("wrong length");
    assert!(matches!(length_error.category(), LayoutError::Malformed));
    assert_field(&length_error, &["payload"], if enabled { 48 } else { 32 });
}

#[rstest]
#[tokio::test]
async fn nested_reply_keeps_one_backing_charge(limits: LayoutLimits) -> Result<(), LayoutError> {
    let capacity = NonZeroUsize::new(6).expect("backing bytes");
    let views = NonZeroUsize::new(3).expect("source, frame and body");
    let budget = LayoutBudget::new(capacity, views);
    let mut session = LayoutSession::new(limits, &budget);
    let source = ChargedBytes::copy_from_slice(&budget, &[99, 3, 2, 0xaa, 0xbb, 88])?;
    let frame = source.subrange(1..5)?;
    let mut reply: Reply = session.shared_exact(&frame, &())?;
    assert_eq!(reply.data.body.as_slice(), &[0xaa, 0xbb]);
    let mut output = [0; 4];
    session.encode_into(&reply, &(), &mut output)?;
    assert_eq!(output, [3, 2, 0xaa, 0xbb]);
    reply.length = 4;
    assert!(session.measure(&reply, &()).is_err());
    drop((frame, source));
    assert!(budget.reserve(1, 0).is_err());
    let retained = tokio::spawn(async move { reply.data.body })
        .await
        .expect("join");
    assert_eq!(retained.backing_len(), 6);
    assert!(budget.reserve(1, 0).is_err());
    drop(retained);
    let _reclaimed = budget.reserve(capacity.get(), views.get())?;
    Ok(())
}

#[rstest]
#[case::truncated(&[2, 42])]
#[case::complete(&[1, 42])]
fn exhausted_view_budget_is_terminal(limits: LayoutLimits, #[case] bytes: &[u8]) {
    let budget = LayoutBudget::new(limits.input, NonZeroUsize::MIN);
    let mut session = LayoutSession::new(limits, &budget);
    let frame = ChargedBytes::copy_from_slice(&budget, bytes).expect("frame permit");
    let error = session
        .shared_exact::<Data, _>(&frame, &())
        .expect_err("no view permit");
    assert!(matches!(error.category(), LayoutError::Limit));
    drop(frame);
    let _released = budget.reserve(0, 1).expect("frame released");
    assert!(matches!(
        session.exact::<Data, _>(&[], &()),
        Err(LayoutError::Limit)
    ));
}

#[rstest]
fn shared_requires_matching_owner(limits: LayoutLimits) {
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let other = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let frame = ChargedBytes::copy_from_slice(&other, &[1, 42])
        .expect("reserve the frame in the other budget");
    let error = session
        .exact::<Data, _>(frame.as_slice(), &())
        .expect_err("borrowed frame");
    assert!(matches!(error.category(), LayoutError::Unsupported));
    assert_field(&error, &["body"], 8);
    assert!(matches!(
        session.shared_exact::<Data, _>(&frame, &()),
        Err(LayoutError::Limit)
    ));
}

fn assert_field(error: &LayoutError, path: &[&str], offset: usize) {
    let diagnostic = error.diagnostic().expect("generated field location");
    assert!(diagnostic.path().eq(path.iter().copied()));
    assert_eq!(diagnostic.bit_offset(), offset);
}

#[rstest]
fn truncated_child_reports_its_field_in_the_complete_body(limits: LayoutLimits) {
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let frame = ChargedBytes::copy_from_slice(&budget, &[2, 2, 42]).expect("charged frame");
    let error = session
        .shared_exact::<Reply, _>(&frame, &())
        .expect_err("missing byte");
    assert!(matches!(error.category(), LayoutError::Malformed));
    assert_field(&error, &["data", "body"], 16);
    let _remaining = budget
        .reserve(0, limits.elements.get() - 1)
        .expect("provisional permit returned");
}

proptest! {
    #[test]
    fn exact_count_agrees_with_remaining_body(count in 0u8..32, length in 0usize..32) {
        let limits = limits();
        let budget = LayoutBudget::new(limits.input, limits.elements);
        let mut session = LayoutSession::new(limits, &budget);
        let mut bytes = vec![0x12, 0x34, 0xa0, count];
        bytes.resize(4 + length, 42);
        let result = session.exact::<Request<'_>, _>(&bytes, &Features { extended: false });
        prop_assert_eq!(result.is_ok(), length == usize::from(count));
    }
}

/// A peer extension stores the low nibble followed by its complement.
#[derive(Debug, PartialEq)]
struct CheckedNibble(u8);

impl<'i, C> wireframe::layout::Decode<'i, C> for CheckedNibble {
    fn decode(
        reader: &mut wireframe::layout::LayoutReader<'i, '_, '_>,
        _: &C,
    ) -> Result<Self, LayoutError> {
        let value = reader.bits(4)?;
        if reader.bits(4)? != (value ^ 15) {
            return Err(LayoutError::Malformed);
        }
        u8::try_from(value)
            .map(Self)
            .map_err(|_| LayoutError::Malformed)
    }
}

impl<C> wireframe::layout::Encode<C> for CheckedNibble {
    fn encode(
        &self,
        writer: &mut wireframe::layout::LayoutWriter<'_, '_>,
        _: &C,
    ) -> Result<(), LayoutError> {
        writer.bits(4, u64::from(self.0))?;
        writer.bits(4, u64::from(self.0 ^ 15))
    }
}

wire_layout! {
    #[derive(Debug, PartialEq)]
    struct Extension for () {
        size: u8 => big(1),
        code: CheckedNibble => nested(size),
        marker: u8 => big(1),
    }
}

#[rstest]
fn custom_field_cannot_consume_the_marker(limits: LayoutLimits) {
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let bytes = [1, 0x3c, 0x9a];
    let mut extension: Extension = session
        .exact(&bytes, &())
        .expect("decode the extension and marker");
    assert_eq!(extension.code, CheckedNibble(3));
    assert_eq!(extension.marker, 0x9a);
    assert_eq!(
        session
            .encode(&extension, &())
            .expect("encode the complete extension")
            .as_slice(),
        bytes
    );
    for invalid in [[0, 0x3c, 0x9a], [1, 0x3b, 0x9a], [2, 0x3c, 0x9a]] {
        assert!(session.exact::<Extension, _>(&invalid, &()).is_err());
    }
    for size in [0, 2] {
        extension.size = size;
        assert!(session.measure(&extension, &()).is_err());
    }
}

wire_layout! {
    #[derive(Debug, PartialEq)]
    struct FixedExtension for Features {
        address: u16 => big(2),
        code: Option<CheckedNibble> => when(extended, nested(1)),
    }
}

#[rstest]
#[case::absent(false, &[0, 7], None)]
#[case::present(true, &[0, 7, 0x3c], Some(CheckedNibble(3)))]
fn fixed_extension_has_no_length_byte(
    limits: LayoutLimits,
    #[case] enabled: bool,
    #[case] bytes: &[u8],
    #[case] code: Option<CheckedNibble>,
) {
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let context = Features { extended: enabled };
    let decoded: FixedExtension = session.exact(bytes, &context).expect("fixed extent");
    assert_eq!(decoded, FixedExtension { address: 7, code });
    assert_eq!(
        session
            .encode(&decoded, &context)
            .expect("fixed output")
            .as_slice(),
        bytes
    );
    assert!(
        session
            .exact::<FixedExtension, _>(&[0, 7, 1, 0x3c], &context)
            .is_err()
    );
}

wire_layout! {
    #[derive(Debug)]
    struct Registers<'a> for () {
        function: u8 => big(1),
        byte_count: u8 => big(1),
        words: wireframe::layout::BigEndianWords<'a> => big_words(byte_count),
    }
}

#[rstest]
fn counted_reply_matches_independent_modbus_pdu(mut limits: LayoutLimits) {
    // tools/deku-spike/vectors.md, modbus-read-success-maximum-transaction.
    let pdu = [3, 4, 0x12, 0x34, 0x56, 0x78];
    limits.elements = NonZeroUsize::new(2).expect("exactly two registers");
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let mut reply: Registers<'_> = session.exact(&pdu, &()).expect("two registers");
    assert_eq!(reply.function, 3);
    assert!(reply.words.values().eq([0x1234, 0x5678]));
    assert_eq!(
        reply.words.as_bytes().as_ptr(),
        pdu.as_ptr().wrapping_add(2)
    );
    assert_eq!(
        session.encode(&reply, &()).expect("valid reply").as_slice(),
        pdu
    );
    reply.byte_count = 2;
    assert!(session.measure(&reply, &()).is_err());
    for bytes in [&[3, 1, 0][..], &[3, 4, 0, 1]] {
        let error = session
            .exact::<Registers<'_>, _>(bytes, &())
            .expect_err("invalid count");
        assert!(matches!(error.category(), LayoutError::Malformed));
    }
    let error = session
        .exact::<Registers<'_>, _>(&[3, 6], &())
        .expect_err("three words exceed budget");
    assert!(matches!(error.category(), LayoutError::Limit));
}

wire_layout! {
    #[derive(Debug)]
    struct WordList<'a> for () {
        count: u16 => big(2),
        words: wireframe::layout::BigEndianWords<'a> => counted_words(count),
    }
}

#[rstest]
fn word_count_is_admitted_before_reading_the_body(mut limits: LayoutLimits) {
    limits.elements = NonZeroUsize::MIN;
    let budget = LayoutBudget::new(limits.input, limits.elements);
    let mut session = LayoutSession::new(limits, &budget);
    let bytes = [0, 1, 0x12, 0x34];
    let mut list: WordList<'_> = session.exact(&bytes, &()).expect("one word");
    assert!(list.words.values().eq([0x1234]));
    assert_eq!(
        session.encode(&list, &()).expect("write word").as_slice(),
        bytes
    );
    list.count = 2;
    assert!(session.measure(&list, &()).is_err());
    let error = session
        .exact::<WordList<'_>, _>(&[1, 0], &())
        .expect_err("256 words");
    assert!(matches!(error.category(), LayoutError::Limit));
}
