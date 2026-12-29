//! A manual Deku field keeps peer-selected lengths inside an admitted subrange.

use deku::{
    DekuError,
    ctx::{ByteSize, Endian, ReadExact},
    no_std_io::{ErrorKind, Read, Seek, Write},
    prelude::{DekuReader, DekuWriter, Reader, Writer},
};

use super::{
    layout::{Report, append, read},
    limits::{BoundedSink, Budgets, NativeError, Resource, check, preflight_field},
};

/// One Hotline-style tagged field with an explicitly bounded byte string.
#[derive(Debug, Eq, PartialEq)]
struct CustomField {
    tag: u16,
    value: Vec<u8>,
}

impl<'input> DekuReader<'input, Budgets> for CustomField {
    fn from_reader_with_ctx<R: Read + Seek>(
        reader: &mut Reader<R>,
        budgets: Budgets,
    ) -> Result<Self, DekuError> {
        let tag = u16::from_reader_with_ctx(reader, (Endian::Big, ByteSize(2)))?;
        let length = usize::from(u16::from_reader_with_ctx(
            reader,
            (Endian::Big, ByteSize(2)),
        )?);
        let total = custom_field_size(length)?;
        check_custom_read_budget(length, total, budgets)?;

        // Deku's ReadExact implementation checks the remaining cursor range
        // before it allocates the requested vector.
        let value = Vec::<u8>::from_reader_with_ctx(reader, ReadExact(length))?;
        Ok(Self { tag, value })
    }
}

impl DekuWriter<Budgets> for CustomField {
    fn to_writer<W: Write + Seek>(
        &self,
        writer: &mut Writer<W>,
        budgets: Budgets,
    ) -> Result<(), DekuError> {
        let total = custom_field_size(self.value.len())?;
        check_custom_write_budget(self.value.len(), total, budgets)?;

        self.tag.to_writer(writer, (Endian::Big, ByteSize(2)))?;
        let length = u16::try_from(self.value.len())
            .map_err(|_| invalid_field("custom field length exceeds its wire width"))?;
        length.to_writer(writer, (Endian::Big, ByteSize(2)))?;
        writer.write_bytes(&self.value)
    }
}

/// Decode exactly the declared field, preserving bytes after its boundary.
fn decode_custom_field(
    input: &[u8],
    budgets: Budgets,
) -> Result<(Report<'_, CustomField>, &[u8]), NativeError> {
    let field_size = preflight_field(input, budgets)?;
    let bounded = input.get(..field_size).ok_or(NativeError::InvalidRange)?;
    let report = read::<CustomField, Budgets>(bounded, budgets, budgets.max_input_bytes)?;
    let expected_bits = field_size.checked_mul(8).ok_or(NativeError::InvalidRange)?;
    let actual = (
        report.consumed_bits,
        report.remaining.len(),
        report.remaining_bits.len(),
    );
    if actual != (expected_bits, 0, 0) {
        return Err(NativeError::Malformed(
            "custom field did not consume its subrange",
        ));
    }
    let trailing = input.get(field_size..).ok_or(NativeError::InvalidRange)?;
    Ok((report, trailing))
}

/// Encode after admitting the whole field, so refusal leaves the sink empty.
fn encode_custom_field(field: &CustomField, budgets: Budgets) -> Result<Vec<u8>, NativeError> {
    let total = checked_custom_field_size(field.value.len(), budgets)?;
    check(Resource::OutputBytes, total, budgets.max_output_bytes)?;

    let mut sink = BoundedSink::new(budgets.max_output_bytes);
    append(&mut sink, field, budgets)?;
    let bytes = sink.into_bytes();
    if bytes.len() != total {
        return Err(NativeError::Malformed("custom field writer size mismatch"));
    }
    Ok(bytes)
}

fn checked_custom_field_size(length: usize, budgets: Budgets) -> Result<usize, NativeError> {
    check(Resource::FieldBytes, length, budgets.max_field_bytes)?;
    u16::try_from(length).map_err(|_| NativeError::Limit {
        resource: Resource::FieldBytes,
        requested: length,
        limit: usize::from(u16::MAX),
    })?;
    4usize.checked_add(length).ok_or(NativeError::InvalidRange)
}

fn check_custom_read_budget(
    length: usize,
    total: usize,
    budgets: Budgets,
) -> Result<(), DekuError> {
    if length > budgets.max_field_bytes || total > budgets.max_input_bytes {
        return Err(invalid_field("custom field exceeds its read budget"));
    }
    Ok(())
}

fn check_custom_write_budget(
    length: usize,
    total: usize,
    budgets: Budgets,
) -> Result<(), DekuError> {
    if length > budgets.max_field_bytes || length > usize::from(u16::MAX) {
        return Err(invalid_field("custom field exceeds its field budget"));
    }
    if total > budgets.max_output_bytes {
        return Err(DekuError::Io(ErrorKind::WriteZero));
    }
    Ok(())
}

fn custom_field_size(length: usize) -> Result<usize, DekuError> {
    length
        .checked_add(4)
        .ok_or_else(|| invalid_field("custom field size overflow"))
}

fn invalid_field(message: &'static str) -> DekuError {
    deku::deku_error!(DekuError::InvalidParam, message)
}

#[cfg(test)]
mod tests {
    //! Check bounded fields, borrowed suffixes and refusal before writing.

    use super::*;

    const BUDGETS: Budgets = Budgets {
        max_input_bytes: 32,
        max_output_bytes: 32,
        max_fields: 4,
        max_field_bytes: 8,
        max_total_bytes: 32,
        max_registers: 8,
    };

    const FIELD: [u8; 8] = [0x12, 0x34, 0, 4, b't', b'e', b's', b't'];

    proptest::proptest! {
        #[test]
        fn arbitrary_bounded_fields_preserve_the_suffix(
            tag in proptest::prelude::any::<u16>(),
            value in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..=8),
            suffix in proptest::collection::vec(proptest::prelude::any::<u8>(), 1..=8),
        ) {
            let field = CustomField { tag, value };
            let size = 4 + field.value.len();
            let budgets = Budgets { max_output_bytes: size, ..BUDGETS };
            let mut input = encode_custom_field(&field, budgets).expect("admitted field");
            input.extend_from_slice(&suffix);
            let (decoded, trailing) = decode_custom_field(&input, budgets).expect("one field");
            proptest::prop_assert_eq!(decoded.consumed_bits, size * 8);
            proptest::prop_assert_eq!(decoded.value, field);
            proptest::prop_assert_eq!(trailing, suffix.as_slice());
            proptest::prop_assert_eq!(trailing.as_ptr(), input[size..].as_ptr());
        }
    }

    #[test]
    fn custom_reader_and_writer_round_trip_one_exact_field_subrange() {
        let mut input = FIELD.to_vec();
        input.push(0xff);

        let (report, trailing) =
            decode_custom_field(&input, BUDGETS).expect("custom reader accepts the admitted field");
        assert_eq!(report.value.tag, 0x1234, "big-endian tag");
        assert_eq!(report.value.value, b"test", "field payload");
        assert_eq!(report.consumed_bits, 64, "exact custom field length");
        assert!(report.remaining.is_empty(), "bounded slice is exact");
        assert_eq!(trailing, [0xff], "the next field remains untouched");

        assert_eq!(
            encode_custom_field(&report.value, BUDGETS).expect("custom writer fits"),
            FIELD,
            "custom writer emits the field only",
        );
    }

    #[test]
    fn custom_reader_reports_incomplete_body_before_allocating() {
        let truncated = [0x12, 0x34, 0, 4, b't', b'e'];
        assert_eq!(
            decode_custom_field(&truncated, BUDGETS).err(),
            Some(NativeError::Incomplete),
            "declared bytes are checked before the custom reader allocates",
        );
    }

    #[test]
    fn custom_reader_refuses_field_and_input_budgets_before_allocating() {
        let oversized = [0x12, 0x34, 0, 9, b't', b'e', b's', b't', b'!', b'!'];
        let field_budget = Budgets {
            max_field_bytes: 8,
            ..BUDGETS
        };
        assert_eq!(
            decode_custom_field(&oversized, field_budget).err(),
            Some(NativeError::Limit {
                resource: Resource::FieldBytes,
                requested: 9,
                limit: 8,
            }),
            "field limit is terminal before a count-driven allocation",
        );
        assert!(
            matches!(
                read::<CustomField, Budgets>(&oversized, field_budget, 32),
                Err(NativeError::Backend(DekuError::InvalidParam(_)))
            ),
            "the custom Deku reader also rejects the field before allocating",
        );

        let input_budget = Budgets {
            max_input_bytes: 7,
            ..BUDGETS
        };
        assert_eq!(
            decode_custom_field(&FIELD, input_budget).err(),
            Some(NativeError::Limit {
                resource: Resource::InputBytes,
                requested: 8,
                limit: 7,
            }),
            "input limit is terminal before entering the custom reader",
        );
    }

    #[test]
    fn custom_writer_refuses_output_before_writing_any_field_bytes() {
        let field = CustomField {
            tag: 0x1234,
            value: b"test".to_vec(),
        };
        let budgets = Budgets {
            max_output_bytes: 7,
            ..BUDGETS
        };
        assert_eq!(
            encode_custom_field(&field, budgets).err(),
            Some(NativeError::Limit {
                resource: Resource::OutputBytes,
                requested: 8,
                limit: 7,
            }),
            "output refusal happens before the custom writer touches a sink",
        );

        let mut sink = BoundedSink::new(budgets.max_output_bytes);
        assert_eq!(
            append(&mut sink, &field, budgets),
            Err(NativeError::Limit {
                resource: Resource::OutputBytes,
                requested: 8,
                limit: 7,
            }),
            "the Deku writer refuses the whole field before writing its tag",
        );
        assert!(sink.into_bytes().is_empty(), "refusal writes no prefix");
    }
}
