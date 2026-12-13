//! Coverage for what sizes a connection's read buffer.

use std::num::NonZeroUsize;

use super::prepare_connection_framing;
use crate::{
    app::{Envelope, MessageAssemblyConfig, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    serializer::BincodeSerializer,
    test_helpers::TestAssembler,
};

type TestApp = WireframeApp<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>;

const FRAME_LENGTH: usize = 2048;

/// Capacity of the read buffer a connection of `app` would allocate.
fn read_buffer_capacity(app: &TestApp) -> usize {
    let (stream, _peer) = tokio::io::duplex(64);
    let (_sink, reader, _codec) = prepare_connection_framing(stream, &app.codec).split();
    reader.read_buffer().capacity()
}

/// The read buffer follows the codec's frame length only, so a protocol with
/// small frames and large logical messages no longer pays for the message
/// size on every connection (issue #1019).
#[test]
fn raising_the_assembly_cap_does_not_change_the_read_buffer_capacity() {
    let baseline = TestApp::new()
        .expect("builder")
        .buffer_capacity(FRAME_LENGTH)
        .with_message_assembler(TestAssembler);
    let baseline_capacity = read_buffer_capacity(&baseline);

    let cap = NonZeroUsize::new(FRAME_LENGTH * 1024).expect("non-zero cap");
    let raised = baseline.message_assembly(MessageAssemblyConfig::new().with_max_message_size(cap));

    assert_eq!(raised.codec.max_frame_length(), FRAME_LENGTH);
    assert_eq!(read_buffer_capacity(&raised), baseline_capacity);
    assert!(
        baseline_capacity < cap.get(),
        "the read buffer ({baseline_capacity} bytes) must be sized by the frame, not the message"
    );
}
