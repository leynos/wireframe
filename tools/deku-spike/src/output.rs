//! Test whether a forward-only Deku layout can fill the final allocation.

use std::io::{self, Seek, SeekFrom, Write};

use bytes::{Bytes, BytesMut};
use deku::prelude::{DekuWrite, DekuWriter, Writer};

#[derive(DekuWrite)]
struct Sample {
    reading: u8,
}

struct Sink {
    storage: BytesMut,
    limit: usize,
}

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.limit - self.storage.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.storage.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl Seek for Sink {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match position {
            SeekFrom::Current(0) => Ok(self.storage.len() as u64),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

/// A terminal refusal or an unsupported backend operation.
#[derive(Debug, PartialEq, Eq)]
pub enum EncodeFailure {
    /// The output would exceed the admitted byte count.
    Limit,
    /// The backend failed, or wrote a different number of bytes.
    Layout,
}

/// Encode a known number of one-byte readings with no sizing pass.
///
/// ```
/// assert_eq!(
///     layout_spike::encode_pattern(2, 2).as_deref(),
///     Ok(&[0, 1][..])
/// );
/// ```
pub fn encode_pattern(len: usize, budget: usize) -> Result<Bytes, EncodeFailure> {
    if len > budget.min(65_536) {
        return Err(EncodeFailure::Limit);
    }
    let mut sink = Sink {
        storage: BytesMut::with_capacity(len),
        limit: len,
    };
    let mut writer = Writer::new(&mut sink);
    for reading in (0..=u8::MAX).cycle().take(len) {
        Sample { reading }
            .to_writer(&mut writer, ())
            .map_err(|_| EncodeFailure::Layout)?;
    }
    writer.finalize().map_err(|_| EncodeFailure::Layout)?;
    if sink.storage.len() != len {
        return Err(EncodeFailure::Layout);
    }
    Ok(sink.storage.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrun_and_backpatch_leave_prefix_intact() -> io::Result<()> {
        let mut sink = Sink {
            storage: BytesMut::with_capacity(2),
            limit: 2,
        };
        sink.write_all(&[5])?;
        assert_eq!(sink.stream_position()?, 1);
        assert!(sink.write_all(&[6, 7]).is_err());
        assert!(sink.rewind().is_err());
        assert_eq!(&sink.storage[..], &[5]);
        Ok(())
    }
}
