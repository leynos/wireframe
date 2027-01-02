//! Compare bit packing and conditional little-endian fields with the generated control.

use super::{
    Failure,
    layout::{Cursor, MixedPrefix, SingleOctet},
};

#[derive(Debug, PartialEq, Eq)]
struct Mixed {
    prefix: u8,
    suffix: u8,
    word: u16,
    tail: Option<u8>,
}

impl Mixed {
    fn decode(input: &[u8], extended: bool) -> Result<Self, Failure> {
        let mut cursor = Cursor::new(input);
        let header = MixedPrefix::read(&mut cursor)?;
        let tail = extended
            .then(|| SingleOctet::read(&mut cursor))
            .transpose()?
            .map(|field| field.value);
        cursor.finish()?;
        Ok(Self {
            prefix: header.packed >> 5,
            suffix: header.packed & 31,
            word: u16::from_le_bytes([header.low, header.high]),
            tail,
        })
    }

    fn encode(&self, extended: bool) -> Result<Vec<u8>, Failure> {
        if self.tail.is_some() != extended {
            return Err(Failure::ContextMismatch);
        }
        let [low, high] = self.word.to_le_bytes();
        let mut output = Vec::new();
        MixedPrefix {
            packed: pack(self.prefix, self.suffix)?,
            low,
            high,
        }
        .write(&mut output);
        if let Some(value) = self.tail {
            SingleOctet { value }.write(&mut output);
        }
        Ok(output)
    }
}

fn pack(prefix: u8, suffix: u8) -> Result<u8, Failure> {
    if prefix > 7 || suffix > 31 {
        return Err(Failure::InvalidLength);
    }
    Ok((prefix << 5) | suffix)
}

#[test]
fn external_context_selects_the_exact_mixed_layout() {
    let short = [0xb1, 0x34, 0x12];
    let long = [0xb1, 0x34, 0x12, 0x56];
    for (wire, tail) in [(short.as_slice(), None), (long.as_slice(), Some(0x56))] {
        let expected = Mixed {
            prefix: 5,
            suffix: 17,
            word: 0x1234,
            tail,
        };
        assert_eq!(Mixed::decode(wire, tail.is_some()).as_ref(), Ok(&expected));
        assert_eq!(expected.encode(tail.is_some()).expect("valid fields"), wire);
        assert_eq!(
            expected.encode(tail.is_none()),
            Err(Failure::ContextMismatch)
        );
    }
    assert_eq!(Mixed::decode(&short, true), Err(Failure::Truncated));
    assert_eq!(Mixed::decode(&long, false), Err(Failure::TrailingBytes));
}

#[test]
fn three_bit_final_field_has_five_zero_padding_bits() {
    for value in 0..=7 {
        let mut bytes = Vec::new();
        SingleOctet {
            value: pack(value, 0).expect("three bits"),
        }
        .write(&mut bytes);
        assert_eq!(bytes, [value * 32]);
        let mut cursor = Cursor::new(&bytes);
        let packed = SingleOctet::read(&mut cursor).expect("one octet").value;
        assert_eq!(packed >> 5, value);
        assert_eq!(packed & 31, 0);
        assert_eq!(cursor.finish(), Ok(()));
    }
    assert_eq!(pack(8, 0), Err(Failure::InvalidLength));
    assert_eq!(pack(0, 32), Err(Failure::InvalidLength));
}
