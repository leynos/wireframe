//! Cursor and macro-generated fixed-width big-endian layouts.

use super::Failure;

pub(super) trait BigEndianInteger: Sized {
    const WIDTH: usize;

    fn read_be(bytes: &[u8]) -> Result<Self, Failure>;

    fn write_be(self, output: &mut Vec<u8>);
}

impl BigEndianInteger for u8 {
    const WIDTH: usize = 1;

    fn read_be(bytes: &[u8]) -> Result<Self, Failure> {
        bytes.first().copied().ok_or(Failure::Truncated)
    }

    fn write_be(self, output: &mut Vec<u8>) { output.push(self); }
}

impl BigEndianInteger for u16 {
    const WIDTH: usize = 2;

    fn read_be(bytes: &[u8]) -> Result<Self, Failure> {
        let pair: [u8; 2] = bytes.try_into().map_err(|_| Failure::Truncated)?;
        Ok(Self::from_be_bytes(pair))
    }

    fn write_be(self, output: &mut Vec<u8>) { output.extend_from_slice(&self.to_be_bytes()); }
}

impl BigEndianInteger for u32 {
    const WIDTH: usize = 4;

    fn read_be(bytes: &[u8]) -> Result<Self, Failure> {
        let word: [u8; 4] = bytes.try_into().map_err(|_| Failure::Truncated)?;
        Ok(Self::from_be_bytes(word))
    }

    fn write_be(self, output: &mut Vec<u8>) { output.extend_from_slice(&self.to_be_bytes()); }
}

pub(super) struct Cursor<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(input: &'a [u8]) -> Self { Self { input, position: 0 } }

    pub(super) fn read<T: BigEndianInteger>(&mut self) -> Result<T, Failure> {
        let bytes = self.take(T::WIDTH)?;
        T::read_be(bytes)
    }

    pub(super) fn take(&mut self, length: usize) -> Result<&'a [u8], Failure> {
        let end = self
            .position
            .checked_add(length)
            .ok_or(Failure::InvalidLength)?;
        let bytes = self
            .input
            .get(self.position..end)
            .ok_or(Failure::Truncated)?;
        self.position = end;
        Ok(bytes)
    }

    pub(super) fn remaining(&self) -> usize { self.input.len().saturating_sub(self.position) }

    pub(super) fn finish(self) -> Result<(), Failure> {
        (self.position == self.input.len())
            .then_some(())
            .ok_or(Failure::TrailingBytes)
    }
}

macro_rules! layout {
    ($name:ident { $($field:ident: $field_type:ty),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(super) struct $name { $(pub(super) $field: $field_type),+ }

        impl $name {
            pub(super) fn read(cursor: &mut Cursor<'_>) -> Result<Self, Failure> {
                Ok(Self { $($field: cursor.read::<$field_type>()?),+ })
            }

            pub(super) fn write(self, output: &mut Vec<u8>) {
                $(self.$field.write_be(output);)+
            }
        }
    };
}

layout!(HotlineHeaderLayout {
    flags: u8,
    reply_marker: u8,
    transaction_type: u16,
    transaction_id: u32,
    error_code: u32,
    total_size: u32,
    data_size: u32,
});

layout!(MbapHeaderLayout {
    transaction_id: u16,
    protocol_id: u16,
    length: u16,
    unit_id: u8,
});

layout!(ModbusReadRequestLayout {
    function: u8,
    start_address: u16,
    quantity: u16,
});

layout!(ModbusExceptionLayout {
    function: u8,
    exception_code: u8,
});

// Keep the control generator byte-oriented. The adapter supplies the bit
// packing and conditional presence rules which Deku expresses as attributes.
layout!(MixedPrefix {
    packed: u8,
    low: u8,
    high: u8,
});

layout!(SingleOctet { value: u8 });
