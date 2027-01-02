//! Compare mixed-endian and bit-aligned declarations with independent literals.

use bin_proto::{BigEndian, BitDecode, BitDecodeExt, BitEncode, BitEncodeExt};
use binrw::{BinRead, BinWrite, io::Cursor};
use wire_rs::{WireReader, WireWriter};

#[derive(Clone, Copy)]
struct ProbeContext {
    with_tail: bool,
}

#[binrw::binrw]
#[derive(Debug, Eq, PartialEq)]
#[br(import(with_tail: bool))]
#[bw(import(with_tail: bool))]
#[brw(big)]
struct BinrwMixed {
    /// Packed by the caller because binrw has no bitfield derive attribute.
    packed: u8,
    #[brw(little)]
    little_word: u16,
    #[br(if(with_tail))]
    #[bw(if(with_tail))]
    tail: Option<u8>,
}

impl BinrwMixed {
    /// Build the byte-oriented declaration from semantic bitfield values.
    fn new(prefix: u8, suffix: u8, little_word: u16, tail: Option<u8>) -> Self {
        Self {
            packed: (prefix << 5) | suffix,
            little_word,
            tail,
        }
    }

    /// Separate the two fields from the caller-packed octet.
    fn bit_fields(&self) -> (u8, u8) { (self.packed >> 5, self.packed & 0x1f) }
}

#[derive(BitDecode, BitEncode, Debug, Eq, PartialEq)]
#[bin_proto(ctx = ProbeContext)]
struct BinProtoMixed {
    #[bin_proto(bits = 3)]
    prefix: u8,
    #[bin_proto(bits = 5)]
    suffix: u8,
    /// Low byte is first on the wire, so the byte pair is explicit.
    little_low: u8,
    little_high: u8,
    #[bin_proto(tag = __ctx.with_tail)]
    tail: Option<u8>,
}

#[derive(BitDecode, BitEncode, Debug, Eq, PartialEq)]
#[bin_proto(pad_after = 5)]
struct BinProtoPadded(#[bin_proto(bits = 3)] u8);

/// The cases are fixed independently of any backend encoder.
const WITH_TAIL: [u8; 4] = [0xb1, 0x34, 0x12, 0x56];
const WITHOUT_TAIL: [u8; 3] = [0xb1, 0x34, 0x12];
const PADDED_THREE_BITS: [u8; 1] = [0b1010_0000];

fn assert_binrw_case(wire: &[u8], with_tail: bool) {
    let mut cursor = Cursor::new(wire);
    let decoded = BinrwMixed::read_be_args(&mut cursor, (with_tail,))
        .expect("binrw reads mixed-endian fields");
    assert_eq!(cursor.position(), wire.len() as u64, "binrw exact read");
    assert_eq!(decoded.bit_fields(), (5, 17), "binrw packed bit fields");
    assert_eq!(decoded.little_word, 0x1234, "binrw little-endian word");
    assert_eq!(
        decoded.tail,
        with_tail.then_some(0x56),
        "binrw context tail"
    );

    let value = BinrwMixed::new(5, 17, 0x1234, with_tail.then_some(0x56));
    let mut output = Cursor::new(Vec::new());
    value
        .write_be_args(&mut output, (with_tail,))
        .expect("binrw writes mixed-endian fields");
    assert_eq!(output.into_inner(), wire, "binrw exact write");
}

fn assert_bin_proto_case(wire: &[u8], with_tail: bool) {
    let mut context = ProbeContext { with_tail };
    let decoded = BinProtoMixed::decode_all_bytes_ctx::<BigEndian, _, _>(wire, &mut context, ())
        .expect("bin-proto consumes every bit");
    assert_eq!(decoded.prefix, 5, "bin-proto three-bit field");
    assert_eq!(decoded.suffix, 17, "bin-proto five-bit field");
    assert_eq!(
        u16::from_le_bytes([decoded.little_low, decoded.little_high]),
        0x1234,
        "bin-proto explicit little-endian byte pair"
    );
    assert_eq!(
        decoded.tail,
        with_tail.then_some(0x56),
        "bin-proto context tail"
    );

    let value = BinProtoMixed {
        prefix: 5,
        suffix: 17,
        little_low: 0x34,
        little_high: 0x12,
        tail: with_tail.then_some(0x56),
    };
    let encoded = value
        .encode_bytes_ctx::<BigEndian, _, _>(&mut context, ())
        .expect("bin-proto encodes mixed fields");
    assert_eq!(encoded, wire, "bin-proto exact write");
}

fn assert_wire_rs_case(wire: &[u8], with_tail: bool) {
    let mut reader = WireReader::<true>::new(wire);
    let packed: u8 = reader.read().expect("wire-rs packed byte");
    let big_endian_word: u16 = reader.read().expect("wire-rs word bytes");
    let tail: Option<u8> = if with_tail {
        Some(reader.read().expect("wire-rs conditional tail"))
    } else {
        None
    };
    reader.finalize().expect("wire-rs exact read");
    assert_eq!((packed >> 5, packed & 0x1f), (5, 17), "wire-rs bit masks");
    assert_eq!(
        big_endian_word.swap_bytes(),
        0x1234,
        "wire-rs little-endian word"
    );
    assert_eq!(tail, with_tail.then_some(0x56), "wire-rs context tail");

    let packed: u8 = (5 << 5) | 17;
    let word_bytes = 0x1234_u16.swap_bytes();
    let output_len = if with_tail { 4 } else { 3 };
    let mut output = vec![0; output_len];
    let mut writer = WireWriter::<true>::new(&mut output);
    writer.write(&packed).expect("wire-rs packed byte");
    writer
        .write(&word_bytes)
        .expect("wire-rs mixed-endian bytes");
    if let Some(tail) = tail {
        writer.write(&tail).expect("wire-rs conditional tail");
    }
    // wire-rs 0.2.1 finalize reports the original slice as remaining even
    // after a complete write, so exact output is checked against the literal.
    assert_eq!(output, wire, "wire-rs encoded bytes");
}

#[test]
fn mixed_layouts_match_literal_vectors_with_and_without_context_tail() {
    for (wire, with_tail) in [(&WITH_TAIL[..], true), (&WITHOUT_TAIL[..], false)] {
        assert_binrw_case(wire, with_tail);
        assert_bin_proto_case(wire, with_tail);
        assert_wire_rs_case(wire, with_tail);
    }
}

#[test]
fn three_bit_finalization_matches_the_literal_padded_octet() {
    let mut cursor = Cursor::new(PADDED_THREE_BITS);
    let binrw = u8::read_be(&mut cursor).expect("binrw reads padded octet");
    assert_eq!(cursor.position(), 1, "binrw consumes the padded octet");
    assert_eq!(binrw >> 5, 5, "binrw three-bit value");
    assert_eq!(binrw & 0x1f, 0, "binrw zero padding");
    let mut output = Cursor::new(Vec::new());
    ((5_u8) << 5)
        .write_be(&mut output)
        .expect("binrw padded write");
    assert_eq!(output.into_inner(), PADDED_THREE_BITS, "binrw padding");

    let decoded = BinProtoPadded::decode_all_bytes::<BigEndian>(&PADDED_THREE_BITS)
        .expect("bin-proto consumes declared padding");
    assert_eq!(decoded, BinProtoPadded(5), "bin-proto three-bit value");
    assert_eq!(
        BinProtoPadded(5)
            .encode_bytes::<BigEndian>()
            .expect("bin-proto pad"),
        PADDED_THREE_BITS,
        "bin-proto final padding"
    );

    let mut reader = WireReader::<true>::new(&PADDED_THREE_BITS);
    let packed: u8 = reader.read().expect("wire-rs padded octet");
    reader.finalize().expect("wire-rs consumes padded octet");
    assert_eq!(packed >> 5, 5, "wire-rs three-bit value");
    assert_eq!(packed & 0x1f, 0, "wire-rs zero padding");
    let mut bytes = [0_u8; 1];
    let mut writer = WireWriter::<true>::new(&mut bytes);
    writer.write(&((5_u8) << 5)).expect("wire-rs padded write");
    assert_eq!(bytes, PADDED_THREE_BITS, "wire-rs final padding");
}
