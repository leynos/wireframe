//! Typed-reader limits and generated read-buffer growth checks.

use std::{
    convert::Infallible,
    io::{self, Cursor},
};

use proptest::prelude::*;
use rstest::rstest;

use super::{
    super::{
        MAX_PREAMBLE_LEN,
        PreambleDecodeStep,
        PreambleRejection,
        read_more,
        read_preamble_with_decoder,
    },
    TerminalReader,
};

#[rstest]
#[case::complete_at_ceiling(false)]
#[case::need_more_at_ceiling(true)]
#[tokio::test]
async fn the_ceiling_is_accepted_only_when_decoding_can_finish(#[case] need_more: bool) {
    let mut reader = Cursor::new(vec![7; MAX_PREAMBLE_LEN + 1]);
    let result = read_preamble_with_decoder(&mut reader, |bytes| {
        if bytes.is_empty() {
            PreambleDecodeStep::NeedMore {
                additional: MAX_PREAMBLE_LEN,
            }
        } else if need_more {
            PreambleDecodeStep::NeedMore { additional: 1 }
        } else {
            PreambleDecodeStep::<_, Infallible>::Complete {
                value: (),
                consumed: MAX_PREAMBLE_LEN,
            }
        }
    })
    .await;
    assert_eq!(
        reader.position(),
        MAX_PREAMBLE_LEN as u64,
        "never read past the ceiling"
    );
    if need_more {
        assert!(
            matches!(
                result,
                Err(PreambleRejection::LimitExceeded { decode_error: None })
            ),
            "growth from the ceiling must fail: {result:?}"
        );
    } else {
        assert_eq!(
            result.expect("an exact-ceiling preamble may complete"),
            ((), Vec::new()),
            "accept a complete value at the ceiling"
        );
    }
}

#[rstest]
#[case::one_above_ceiling(0, MAX_PREAMBLE_LEN + 1)]
#[case::native_overflow(1, usize::MAX)]
#[tokio::test]
async fn an_excessive_increment_fails_before_reading(
    #[case] prefix: usize,
    #[case] additional: usize,
) {
    let mut reader = Cursor::new([7, 8]);
    let error = read_preamble_with_decoder(&mut reader, |bytes| PreambleDecodeStep::<
        (),
        Infallible,
    >::NeedMore {
        additional: if bytes.len() < prefix {
            prefix
        } else {
            additional
        },
    })
    .await
    .expect_err("excessive or overflowing growth must reject");
    assert!(
        matches!(
            error,
            PreambleRejection::LimitExceeded { decode_error: None }
        ),
        "framework growth failures have no raw bincode error: {error:?}"
    );
    assert_eq!(
        reader.position(),
        u64::try_from(prefix).expect("small prefix length"),
        "the rejected increment must not read bytes"
    );
}

proptest! {
    #[test]
    fn buffer_growth_is_bounded_before_io(
        start in 0_usize..=MAX_PREAMBLE_LEN,
        additional in prop_oneof![0_usize..=MAX_PREAMBLE_LEN, any::<usize>()],
    ) {
        let mut buffer = vec![3; start];
        let mut reader = Cursor::new(vec![7; MAX_PREAMBLE_LEN]);
        let result = futures::executor::block_on(read_more::<_, Infallible>(
            &mut reader, &mut buffer, additional,
        ));
        if additional <= MAX_PREAMBLE_LEN - start {
            prop_assert!(result.is_ok(), "a bounded increment should be accepted");
            prop_assert_eq!(buffer.len(), start + additional);
            prop_assert_eq!(reader.position(), additional as u64);
        } else {
            prop_assert!(matches!(result, Err(PreambleRejection::LimitExceeded { decode_error: None })),
                "reject before growing or reading");
            prop_assert_eq!(buffer.len(), start);
            prop_assert_eq!(reader.position(), 0);
            prop_assert!(buffer.iter().all(|&byte| byte == 3), "retain the existing prefix");
        }
    }
}

#[rstest]
#[case::empty_buffer(0)]
#[case::at_ceiling(MAX_PREAMBLE_LEN)]
#[tokio::test]
async fn a_zero_read_increment_never_polls_the_transport(#[case] buffered: usize) {
    let mut buffer = vec![3; buffered];
    let mut reader = TerminalReader {
        fault: Some(io::ErrorKind::ConnectionReset),
    };
    read_more::<_, Infallible>(&mut reader, &mut buffer, 0)
        .await
        .expect("a zero increment must not read even at the ceiling");
    assert_eq!(
        buffer.len(),
        buffered,
        "a zero increment preserves the prefix length"
    );
    assert!(
        buffer.iter().all(|&byte| byte == 3),
        "a zero increment preserves buffered bytes"
    );
}
