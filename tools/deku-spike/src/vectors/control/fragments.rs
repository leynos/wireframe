//! Check that Hotline fragments carry one consistent header and body.

use super::{Failure, MAX_PARAMETER_BYTES, envelope::read_hotline_header};
use crate::vectors::{Context, HotlineHeader, Vector};

pub(super) fn verify_fragments(vector: &Vector, body: &[u8]) -> Result<(), Failure> {
    let Some(frames) = vector.fragment_frames else {
        return Ok(());
    };
    let Context::Hotline(context) = vector.context else {
        return Err(Failure::UnsupportedLayout);
    };
    let expected_total = usize::try_from(context.total_size).map_err(|_| Failure::InvalidLength)?;
    let assembled = assemble_fragments(frames, context, expected_total)?;
    if assembled.as_slice() != body || assembled.len() != expected_total {
        return Err(Failure::FragmentMismatch);
    }
    Ok(())
}

fn assemble_fragments(
    frames: &[&[u8]],
    context: HotlineHeader,
    expected_total: usize,
) -> Result<Vec<u8>, Failure> {
    let mut assembled = Vec::new();
    for frame in frames {
        let data = read_fragment_data(frame, context)?;
        append_fragment(&mut assembled, data, expected_total)?;
    }
    Ok(assembled)
}

fn read_fragment_data(frame: &[u8], context: HotlineHeader) -> Result<&[u8], Failure> {
    let header_bytes = frame.get(..20).ok_or(Failure::Truncated)?;
    let header = read_hotline_header(header_bytes)?;
    let data = frame.get(20..).ok_or(Failure::Truncated)?;
    validate_fragment_header(header, context, data.len())?;
    Ok(data)
}

fn validate_fragment_header(
    header: HotlineHeader,
    context: HotlineHeader,
    data_len: usize,
) -> Result<(), Failure> {
    let header_context = (
        header.flags,
        header.is_reply,
        header.transaction_type,
        header.transaction_id,
        header.error_code,
        header.total_size,
    );
    let expected_context = (
        context.flags,
        context.is_reply,
        context.transaction_type,
        context.transaction_id,
        context.error_code,
        context.total_size,
    );
    if header_context != expected_context {
        return Err(Failure::FragmentMismatch);
    }
    let declared_size = usize::try_from(header.data_size).map_err(|_| Failure::InvalidLength)?;
    if declared_size != data_len {
        return Err(Failure::FragmentMismatch);
    }
    Ok(())
}

fn append_fragment(
    assembled: &mut Vec<u8>,
    data: &[u8],
    expected_total: usize,
) -> Result<(), Failure> {
    let next_length = assembled
        .len()
        .checked_add(data.len())
        .ok_or(Failure::InvalidLength)?;
    if next_length > MAX_PARAMETER_BYTES || next_length > expected_total {
        return Err(Failure::InvalidLength);
    }
    assembled.extend_from_slice(data);
    Ok(())
}
