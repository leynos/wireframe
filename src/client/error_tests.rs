//! Coverage for client-side error mapping and connection reuse rules.

use rstest::rstest;

use super::*;

#[rstest]
#[case(io::ErrorKind::BrokenPipe)]
#[case(io::ErrorKind::UnexpectedEof)]
fn io_errors_map_to_wireframe_transport_variant(#[case] kind: io::ErrorKind) {
    let err = ClientError::from(io::Error::new(kind, "transport failure"));

    assert!(
        matches!(err, ClientError::Wireframe(ClientWireframeError::Io(_))),
        "I/O errors should map to ClientError::Wireframe(WireframeError::Io(_))"
    );
}

#[test]
fn decode_helper_maps_to_wireframe_protocol_variant() {
    let err = ClientError::decode(Box::new(io::Error::new(
        io::ErrorKind::InvalidData,
        "decode failure",
    )));

    assert!(
        matches!(
            err,
            ClientError::Wireframe(ClientWireframeError::Protocol(
                ClientProtocolError::Deserialize(_)
            ))
        ),
        "decode errors should map to ClientError::Wireframe(WireframeError::Protocol(_))"
    );
}

#[test]
fn should_recycle_connection_returns_true_for_transport_and_protocol_failures() {
    let io_error = ClientError::from(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "transport failure",
    ));
    let decode_error = ClientError::decode(Box::new(io::Error::new(
        io::ErrorKind::InvalidData,
        "decode failure",
    )));
    let correlation_error = ClientError::CorrelationMismatch {
        expected: Some(1),
        received: Some(2),
    };

    assert!(
        io_error.should_recycle_connection(),
        "assertion failed: io_error.should_recycle_connection()"
    );
    assert!(
        decode_error.should_recycle_connection(),
        "assertion failed: decode_error.should_recycle_connection()"
    );
    assert!(
        correlation_error.should_recycle_connection(),
        "assertion failed: correlation_error.should_recycle_connection()"
    );
}

#[test]
fn should_recycle_connection_returns_false_for_serialize_failures() {
    let error = ClientError::Serialize(Box::new(io::Error::other("serialize failure")));

    assert!(
        !error.should_recycle_connection(),
        "assertion failed: !error.should_recycle_connection()"
    );
}

#[rstest]
#[case(ClientError::AssemblyTimeout { fragments: 1, messages: 0 }, true)]
#[case(
    ClientError::PartialWrite {
        frames_sent: 2,
        source: Box::new(io::Error::other("encode failed")),
    },
    true
)]
#[case(ClientError::AssemblyDisabled, false)]
#[case(
    ClientError::FragmentPrepare(Box::new(io::Error::other("not an envelope"))),
    false
)]
#[case(
    ClientError::AssemblyEncode(Box::new(io::Error::other("encode failed"))),
    true
)]
#[case(
    ClientError::IncompatibleFragmentation {
        encoded_fragment: 1024,
        limit: 128,
    },
    false
)]
fn assembly_errors_have_the_expected_recycle_rule(
    #[case] error: ClientError,
    #[case] expected: bool,
) {
    assert_eq!(
        error.should_recycle_connection(),
        expected,
        "should_recycle_connection() should equal expected"
    );
}

#[rstest]
#[case(1)]
#[case(16)]
fn pool_saturation_does_not_recycle_a_connection(#[case] limit: usize) {
    let error = ClientError::PoolSaturated { limit };

    assert!(
        matches!(error, ClientError::PoolSaturated { limit: actual } if actual == limit),
        "assertion failed: matches!(error, ClientError::PoolSaturated {{ limit: actual }} if \
         actual == limit)"
    );
    assert!(
        !error.should_recycle_connection(),
        "assertion failed: !error.should_recycle_connection()"
    );
}

#[rstest]
#[case(ClientError::SessionClosed { published: true }, true)]
#[case(ClientError::SessionClosed { published: false }, true)]
#[case(ClientError::PendingLimitReached { limit: 1 }, false)]
#[case(ClientError::DuplicateCorrelationKey, false)]
fn multiplex_errors_have_the_expected_recycle_rule(
    #[case] error: ClientError,
    #[case] expected: bool,
) {
    assert_eq!(
        error.should_recycle_connection(),
        expected,
        "should_recycle_connection() should equal expected"
    );
}

#[rstest]
#[case(UnsolicitedSinkError::Full, true)]
#[case(UnsolicitedSinkError::Closed, true)]
#[case(UnsolicitedSinkError::RejectedPending, false)]
fn unsolicited_sink_recycling_follows_the_overflow_policy(
    #[case] sink_error: UnsolicitedSinkError,
    #[case] expected: bool,
) {
    let error = ClientError::unsolicited_sink(sink_error);

    assert_eq!(
        error.should_recycle_connection(),
        expected,
        "sink recycling must match the documented overflow policy"
    );
}

#[rstest]
#[case(ClientError::PoolClosed, "client pool is closed")]
#[case(ClientError::SchedulerFailed, "client pool scheduler failed")]
fn pool_lifecycle_errors_do_not_recycle_a_connection(
    #[case] error: ClientError,
    #[case] expected_message: &str,
) {
    assert_eq!(
        error.to_string(),
        expected_message,
        "error.to_string() should equal expected_message"
    );
    assert!(
        !error.should_recycle_connection(),
        "a pool lifecycle error must not discard a healthy socket"
    );
}

#[rstest]
#[case::request(FrameOrigin::Request)]
#[case::stream_chunk(FrameOrigin::StreamChunk { index: 3 })]
#[case::response(FrameOrigin::Response)]
#[case::stream_response(FrameOrigin::StreamResponse)]
fn hook_rejection_always_recycles(#[case] origin: FrameOrigin) {
    let error = ClientError::HookRejected {
        origin,
        source: ClientHookError::new("rejected"),
    };

    assert!(
        error.should_recycle_connection(),
        "a hook rejection must never leave its connection in the pool"
    );
}

#[test]
fn hook_rejection_display_names_direction_and_origin() {
    let error = ClientError::HookRejected {
        origin: FrameOrigin::StreamChunk { index: 4 },
        source: ClientHookError::new("checksum mismatch"),
    };

    assert_eq!(
        error.to_string(),
        "client hook rejected outbound stream chunk 4 frame",
        "the display message must name the direction and origin"
    );
    assert_eq!(
        std::error::Error::source(&error)
            .map(ToString::to_string)
            .as_deref(),
        Some("checksum mismatch"),
        "the hook's own error must be the source"
    );
}
