//! Bincode-prefix adaptation, completion mapping, and rejection accessors.

use std::{
    cell::Cell,
    convert::Infallible,
    error::Error,
    io::{self, Cursor},
};

use bincode::{BorrowDecode, error::DecodeError};
use rstest::rstest;

use super::super::{
    MAX_PREAMBLE_LEN,
    PreambleDecodeStep,
    PreambleDecoder,
    PreambleRejection,
    decode_bincode_prefix,
    read_preamble_with_decoder,
};

#[test]
fn bincode_prefix_helper_uses_fixed_width_big_endian_and_excludes_following_bytes() {
    let step = decode_bincode_prefix::<u16, Infallible>(&[0x01, 0x02, 0xff]);
    assert!(
        matches!(
            step,
            PreambleDecodeStep::Complete {
                value: 258,
                consumed: 2
            }
        ),
        "retain the existing bincode wire configuration: {step:?}"
    );
}

#[rstest]
#[case::empty(&[], 2)]
#[case::short(&[0x01], 1)]
fn bincode_prefix_helper_reports_the_estimated_shortfall(
    #[case] bytes: &[u8],
    #[case] missing: usize,
) {
    let step = decode_bincode_prefix::<u16, Infallible>(bytes);
    assert!(
        matches!(step, PreambleDecodeStep::NeedMore { additional } if additional == missing),
        "preserve bincode's shortfall estimate: {step:?}"
    );
}

#[tokio::test]
async fn bincode_prefix_helper_retains_the_original_malformed_error() {
    let mut reader = Cursor::new([2_u8]);
    let error = read_preamble_with_decoder(&mut reader, decode_bincode_prefix::<bool, Infallible>)
        .await
        .expect_err("two is not a bincode boolean encoding");
    assert!(
        matches!(error, PreambleRejection::Malformed(_)),
        "classify an invalid encoding"
    );
    assert!(
        matches!(
            error.decode_error(),
            Some(DecodeError::InvalidBooleanValue(2))
        ),
        "preserve the bincode diagnostic: {error:?}"
    );
    assert!(
        error.source().is_some(),
        "expose the bincode error in the source chain"
    );
    assert_eq!(
        reader.position(),
        1,
        "stop as soon as bincode rejects the encoding"
    );
}

#[tokio::test]
async fn bincode_accounting_limits_retain_the_original_error() {
    let mut reader = Cursor::new(crate::byte_order::write_network_u64(
        MAX_PREAMBLE_LEN as u64 + 1,
    ));
    let error =
        read_preamble_with_decoder(&mut reader, decode_bincode_prefix::<Vec<u8>, Infallible>)
            .await
            .expect_err("an oversized container must fail before reading its body");
    assert!(
        matches!(
            error,
            PreambleRejection::LimitExceeded {
                decode_error: Some(_)
            }
        ),
        "classify bincode's allocation limit separately: {error:?}"
    );
    assert!(
        matches!(error.decode_error(), Some(DecodeError::LimitExceeded)),
        "retain the bincode accounting failure"
    );
    assert!(
        error.source().is_some(),
        "expose the bincode error in the source chain"
    );
    assert_eq!(
        reader.position(),
        8,
        "the container body must remain unread"
    );
}

#[test]
fn completion_mapping_preserves_value_and_wire_boundary() {
    let calls = Cell::new(0);
    let step = PreambleDecodeStep::<_, ()>::Complete {
        value: 7_u8,
        consumed: 3,
    }
    .try_map(|value| {
        calls.set(calls.get() + 1);
        Ok(u16::from(value))
    });
    assert!(
        matches!(
            step,
            PreambleDecodeStep::Complete {
                value: 7_u16,
                consumed: 3
            }
        ),
        "mapping the value must retain its consumed wire boundary"
    );
    assert_eq!(calls.get(), 1, "map a completion exactly once");
}

#[test]
fn completion_mapping_can_return_a_typed_consumer_rejection() {
    let step = PreambleDecodeStep::Complete {
        value: 7_u8,
        consumed: 1,
    }
    .try_map(|_| Err::<(), _>(42_u16));
    assert!(
        matches!(step, PreambleDecodeStep::Rejected(42_u16)),
        "semantic validation must preserve its typed reason"
    );
}

#[test]
fn incomplete_and_failed_steps_do_not_run_completion_validation() {
    let calls = Cell::new(0);
    let steps = [
        PreambleDecodeStep::<u8, _>::NeedMore { additional: 2 },
        PreambleDecodeStep::Rejected(7),
        PreambleDecodeStep::Malformed(DecodeError::InvalidBooleanValue(2)),
    ];
    let mut mapped = steps.into_iter().map(|step| {
        step.try_map(|value| {
            calls.set(calls.get() + 1);
            Ok(u16::from(value))
        })
    });
    assert!(
        matches!(
            mapped.next(),
            Some(PreambleDecodeStep::NeedMore { additional: 2 })
        ),
        "retain the shortfall without running validation"
    );
    assert!(
        matches!(mapped.next(), Some(PreambleDecodeStep::Rejected(7))),
        "retain the existing consumer reason"
    );
    assert!(
        matches!(
            mapped.next(),
            Some(PreambleDecodeStep::Malformed(
                DecodeError::InvalidBooleanValue(2)
            ))
        ),
        "retain the original malformed-encoding error"
    );
    assert_eq!(calls.get(), 0, "validation only runs on complete values");
}

#[test]
fn closure_decoders_preserve_the_consumer_rejection_type() {
    let decoder = |bytes: &[u8]| {
        decode_bincode_prefix::<u8, u16>(bytes)
            .try_map(|version| if version == 1 { Ok(version) } else { Err(42) })
    };
    assert!(
        matches!(
            decoder.decode(&[1]),
            PreambleDecodeStep::Complete {
                value: 1,
                consumed: 1
            }
        ),
        "a closure can accept a complete value"
    );
    assert!(
        matches!(decoder.decode(&[2]), PreambleDecodeStep::Rejected(42)),
        "a closure can reject with a typed reason"
    );
}

#[test]
fn consumer_reasons_do_not_acquire_raw_bincode_diagnostics() {
    /// A reason whose diagnostic contract requires only `Debug`.
    #[derive(Debug, PartialEq)]
    enum Reason {
        /// The peer selected an unsupported version.
        UnsupportedVersion,
    }
    let rejection = PreambleRejection::Rejected(Reason::UnsupportedVersion);
    assert_eq!(
        rejection.reason(),
        Some(&Reason::UnsupportedVersion),
        "retain the typed reason"
    );
    assert!(
        rejection.decode_error().is_none(),
        "consumer failures are not bincode failures"
    );
    assert!(
        rejection.source().is_none(),
        "a Debug-only reason need not implement Error"
    );
}

#[test]
fn framework_failures_never_synthesize_raw_bincode_diagnostics() {
    let failures = [
        PreambleRejection::<()>::TimedOut,
        PreambleRejection::Io {
            error: io::ErrorKind::ConnectionReset.into(),
            additional: 3,
        },
        PreambleRejection::LimitExceeded { decode_error: None },
        PreambleRejection::InvalidDecoderOutput {
            consumed: 2,
            available: 1,
        },
    ];
    for failure in failures {
        assert!(
            failure.reason().is_none(),
            "framework failures have no consumer reason"
        );
        assert!(
            failure.decode_error().is_none(),
            "framework failures have no bincode diagnostic"
        );
    }
}

/// A decoder-level bincode I/O error is not an error from the framework reader.
struct DecoderIoPreamble;

impl<'de> BorrowDecode<'de, ()> for DecoderIoPreamble {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = ()>>(
        _decoder: &mut D,
    ) -> Result<Self, DecodeError> {
        Err(DecodeError::Io {
            inner: io::ErrorKind::TimedOut.into(),
            additional: 3,
        })
    }
}

#[tokio::test]
async fn a_bincode_io_error_stays_a_decode_failure_with_its_raw_diagnostic() {
    let mut reader = Cursor::new([7]);
    let result = read_preamble_with_decoder(
        &mut reader,
        decode_bincode_prefix::<DecoderIoPreamble, Infallible>,
    )
    .await;
    let Err(failure) = result else {
        panic!("the custom bincode decoder must reject");
    };
    assert!(
        matches!(failure, PreambleRejection::Malformed(_)),
        "decoder-originated I/O errors must not become framework transport failures"
    );
    assert!(
        matches!(
            failure.decode_error(),
            Some(DecodeError::Io { additional: 3, .. })
        ),
        "preserve the original bincode I/O error"
    );
    assert_eq!(
        reader.position(),
        0,
        "a decoder rejection must not poll the transport"
    );
}
