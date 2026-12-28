//! Unit tables for the Hotline transaction codec.

#![forbid(unsafe_code)]

use bytes::BytesMut;
use rstest::rstest;
use wireframe::adapter::{Decoded, NativeDecoder, NativeEncoder};
use wireframe_toys::hotline::{
    frame::{
        HotlineFrameError,
        HotlinePayload,
        HotlineResponseFrame,
        MAX_TRANSACTION_PAYLOAD,
        ReplyStatus,
        TransactionId,
        TransactionType,
        encode_parameters,
    },
    framing::{HotlineDecoder, HotlineEncoder},
};

/// Build a twenty-byte Hotline header with type `0x6b` and error zero.
#[expect(clippy::big_endian_bytes, reason = "Hotline uses network byte order")]
fn header(is_reply: u8, id: u32, total: u32, data: u32) -> Vec<u8> {
    let ty = 0x6b_u16;
    let error = 0_u32;
    let mut bytes = vec![0, is_reply];
    bytes.extend_from_slice(&ty.to_be_bytes());
    bytes.extend_from_slice(&id.to_be_bytes());
    bytes.extend_from_slice(&error.to_be_bytes());
    bytes.extend_from_slice(&total.to_be_bytes());
    bytes.extend_from_slice(&data.to_be_bytes());
    bytes
}

/// Decode one inbound frame from `bytes`.
fn decode(
    bytes: &[u8],
) -> Result<Decoded<wireframe_toys::hotline::frame::HotlineRequestFrame>, HotlineFrameError> {
    let mut buf = BytesMut::from(bytes);
    HotlineDecoder.decode(&mut buf)
}

#[test]
fn decodes_a_login_transaction() {
    let mut bytes = header(0, 0x0000_0127, 21, 21);
    bytes.extend_from_slice(&[
        0, 3, 0, 0x69, 0, 5, 0x9e, 0x9b, 0x92, 0x96, 0x91, 0, 0x6a, 0, 0, 0, 0xa0, 0, 2, 0, 0xbe,
    ]);
    assert_eq!(bytes.len(), 41);
    let Decoded::Frame(frame) = decode(&bytes).expect("valid login decodes") else {
        panic!("expected a complete frame");
    };
    assert_eq!(frame.header().transaction_id(), TransactionId::new(0x127));
    assert_eq!(
        frame.header().transaction_type(),
        TransactionType::new(0x6b)
    );
    assert!(!frame.header().is_reply());
    assert_eq!(frame.payload().as_bytes().len(), 21);
}

#[test]
fn incomplete_header_or_payload_needs_more_bytes() {
    assert!(matches!(decode(&[0; 19]), Ok(Decoded::NeedMoreBytes)));
    let partial = header(0, 1, 2, 2);
    assert!(matches!(decode(&partial), Ok(Decoded::NeedMoreBytes)));
    let mut complete = header(0, 1, 2, 2);
    complete.extend_from_slice(&[0, 0]);
    assert!(matches!(decode(&complete), Ok(Decoded::Frame(_))));
}

#[rstest]
#[case::zero_sizes(header(0, 1, 0, 0), HotlineFrameError::ZeroSize)]
#[case::fragmented(header(0, 1, 4, 2), HotlineFrameError::FragmentationUnsupported)]
#[case::bad_marker(header(2, 1, 2, 2), HotlineFrameError::InvalidReplyMarker(2))]
#[case::too_small(header(0, 1, 1, 1), HotlineFrameError::PayloadTooSmall)]
#[case::oversized(
    header(0, 1, 65_537, 65_537),
    HotlineFrameError::PayloadTooLarge(65_537)
)]
fn invalid_headers_are_rejected(#[case] mut bytes: Vec<u8>, #[case] expected: HotlineFrameError) {
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    assert_eq!(decode(&bytes), Err(expected));
}

/// Build the direct reply frame used by the encoding table.
fn direct_reply_frame(payload: HotlinePayload) -> Result<HotlineResponseFrame, HotlineFrameError> {
    HotlineResponseFrame::direct_reply(TransactionId::new(0x127), ReplyStatus::SUCCESS, payload)
}

/// Build the notification frame used by the encoding table.
fn notification_frame(payload: HotlinePayload) -> Result<HotlineResponseFrame, HotlineFrameError> {
    HotlineResponseFrame::notification(TransactionType::new(108), TransactionId::new(1), payload)
}

#[rstest]
#[case::direct_reply(direct_reply_frame(HotlinePayload::empty()), &[
    0, 1, 0, 0, 0, 0, 1, 0x27, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0
])]
#[case::notification(notification_frame(HotlinePayload::empty()), &[
    0, 0, 0, 0x6c, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0
])]
fn encodes_outbound_frames(
    #[case] built: Result<HotlineResponseFrame, HotlineFrameError>,
    #[case] expected: &[u8],
) {
    let frame = built.expect("empty payload frame builds");
    let mut out = BytesMut::new();
    HotlineEncoder
        .encode(frame, &mut out)
        .expect("encode succeeds");
    assert_eq!(out.as_ref(), expected);
}

#[rstest]
#[case::direct_reply(direct_reply_frame)]
#[case::notification(notification_frame)]
fn incomplete_field_count_leaves_output_untouched(
    #[case] build: fn(HotlinePayload) -> Result<HotlineResponseFrame, HotlineFrameError>,
    #[values(0, 1)] len: usize,
) {
    let frame = build(HotlinePayload::new(vec![0; len])).expect("short length fits the header");
    let mut out = BytesMut::from(&b"prior frame"[..]);
    assert_eq!(
        HotlineEncoder.encode(frame, &mut out),
        Err(HotlineFrameError::PayloadTooSmall)
    );
    assert_eq!(out.as_ref(), b"prior frame");
}

#[test]
fn encodes_error_text_field_one_hundred() {
    let payload = encode_parameters(&[(100, b"unsupported transaction type".to_vec())])
        .expect("field encodes");
    assert_eq!(
        payload.as_bytes(),
        &[
            0, 1, 0, 100, 0, 28, b'u', b'n', b's', b'u', b'p', b'p', b'o', b'r', b't', b'e', b'd',
            b' ', b't', b'r', b'a', b'n', b's', b'a', b'c', b't', b'i', b'o', b'n', b' ', b't',
            b'y', b'p', b'e'
        ]
    );
}

/// Two count bytes and four field header bytes count towards the payload limit.
#[rstest]
#[case::aggregate_limit(65_531, 65_537)]
#[case::field_width(65_536, 65_536)]
fn rejects_oversized_parameters(#[case] value_len: usize, #[case] reported: usize) {
    let fields = [(100, vec![0; value_len])];
    assert_eq!(
        encode_parameters(&fields),
        Err(HotlineFrameError::PayloadTooLarge(reported))
    );
}

#[test]
fn maximum_payload_round_trips_at_the_inclusive_limit() {
    let payload =
        encode_parameters(&[(100, vec![0; 65_530])]).expect("one field fills the payload");
    assert_eq!(payload.as_bytes().len(), MAX_TRANSACTION_PAYLOAD);
    let frame = direct_reply_frame(payload.clone()).expect("size fits the header");
    let mut out = BytesMut::new();
    HotlineEncoder
        .encode(frame, &mut out)
        .expect("limit is inclusive");
    let Decoded::Frame(decoded) = decode(&out).expect("maximum frame decodes") else {
        panic!("maximum frame should be complete");
    };
    assert_eq!(decoded.payload(), &payload);
}

#[rstest]
#[case::direct_reply(direct_reply_frame)]
#[case::notification(notification_frame)]
fn oversized_response_leaves_output_untouched(
    #[case] build: fn(HotlinePayload) -> Result<HotlineResponseFrame, HotlineFrameError>,
) {
    let payload = HotlinePayload::new(vec![0; 65_537]);
    let frame = build(payload).expect("size fits the header");
    let mut out = BytesMut::from(&b"prior frame"[..]);
    assert_eq!(
        HotlineEncoder.encode(frame, &mut out),
        Err(HotlineFrameError::PayloadTooLarge(65_537))
    );
    assert_eq!(out.as_ref(), b"prior frame");
}
