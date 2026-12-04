//! Inbound coverage for the concurrent-assembly cap (issue #830).

use std::{num::NonZeroUsize, sync::Arc};

use rstest::rstest;

use super::{
    inbound_envelope,
    load_message_assembly_state,
    message_assembler,
    message_assembly_state,
    ok,
    process_assembly_frame,
};
use crate::{
    app::{MessageAssemblyConfig, builder_defaults::DEFAULT_MAX_CONCURRENT_ASSEMBLIES},
    message_assembler::{
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        MessageAssemblyError,
        MessageAssemblyState,
        MessageKey,
    },
    test_helpers,
};

/// Submit an empty, non-final first frame for `key`.
fn submit_empty(
    state: &mut MessageAssemblyState,
    key: u64,
) -> Result<Option<crate::message_assembler::AssembledMessage>, MessageAssemblyError> {
    let header = FirstFrameHeader {
        message_key: MessageKey(key),
        metadata_len: 0,
        body_len: 0,
        total_body_len: None,
        is_last: false,
    };
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
        .expect("valid first-frame input");
    state.accept_first_frame(input)
}

/// The inbound state builder forwards an explicitly configured cap.
#[rstest]
fn new_message_assembly_state_forwards_the_configured_cap() {
    let cap = NonZeroUsize::new(2).expect("the cap is non-zero");
    let mut state = super::super::assembly::new_message_assembly_state(
        None,
        1024,
        None,
        MessageAssemblyConfig::new().with_max_concurrent_assemblies(cap),
    );
    submit_empty(&mut state, 1).expect("first admitted");
    submit_empty(&mut state, 2).expect("second admitted");
    let err = submit_empty(&mut state, 3).expect_err("third exceeds the configured cap");
    assert_eq!(
        err,
        MessageAssemblyError::TooManyConcurrentAssemblies {
            key: MessageKey(3),
            attempted: 3,
            limit: cap,
        },
        "the configured cap must be forwarded, not replaced by the default"
    );
}

/// The inbound state builder applies the documented default when uncapped.
#[rstest]
fn new_message_assembly_state_defaults_to_the_documented_cap() {
    let mut state = super::super::assembly::new_message_assembly_state(
        None,
        1024,
        None,
        MessageAssemblyConfig::new(),
    );
    for key in 1..=DEFAULT_MAX_CONCURRENT_ASSEMBLIES as u64 {
        submit_empty(&mut state, key).expect("default cap admits every documented slot");
    }
    let over_cap = DEFAULT_MAX_CONCURRENT_ASSEMBLIES as u64 + 1;
    let err = submit_empty(&mut state, over_cap).expect_err("the default cap rejects the next key");
    assert_eq!(
        err,
        MessageAssemblyError::TooManyConcurrentAssemblies {
            key: MessageKey(over_cap),
            attempted: DEFAULT_MAX_CONCURRENT_ASSEMBLIES + 1,
            limit: NonZeroUsize::new(DEFAULT_MAX_CONCURRENT_ASSEMBLIES)
                .expect("the default cap is non-zero"),
        },
        "the default cap of {DEFAULT_MAX_CONCURRENT_ASSEMBLIES} must apply on the server path"
    );
}

/// A first frame beyond the concurrent-assembly cap is recorded against the
/// deserialization-failure budget without disturbing admitted assemblies.
#[rstest]
fn inbound_assembly_rejects_frames_beyond_the_concurrency_cap(
    message_assembler: Arc<dyn crate::message_assembler::MessageAssembler>,
    message_assembly_state: Result<MessageAssemblyState, &'static str>,
) {
    let cap = NonZeroUsize::new(2).expect("the cap is non-zero");
    let state = load_message_assembly_state(message_assembly_state)
        .with_max_concurrent_assemblies(Some(cap));
    let mut assembly_state = Some(state);
    let mut deser_failures = 0_u32;

    for key in 1_u64..=2 {
        let envelope = inbound_envelope(
            9,
            ok(
                test_helpers::first_frame_payload(MessageKey::from(key), b"", false, None),
                "valid test payload",
            ),
        );
        assert!(
            ok(
                process_assembly_frame(
                    &message_assembler,
                    &mut assembly_state,
                    &mut deser_failures,
                    envelope,
                ),
                "admitted first frame should process",
            )
            .is_none(),
            "admitted first frames do not complete"
        );
    }
    assert_eq!(deser_failures, 0, "admitted frames report no failure");

    let over_cap = inbound_envelope(
        9,
        ok(
            test_helpers::first_frame_payload(MessageKey::from(3), b"", false, None),
            "valid test payload",
        ),
    );
    assert!(
        ok(
            process_assembly_frame(
                &message_assembler,
                &mut assembly_state,
                &mut deser_failures,
                over_cap,
            ),
            "cap rejection is handled as a deserialization failure",
        )
        .is_none(),
        "a rejected first frame does not dispatch"
    );
    assert_eq!(
        deser_failures, 1,
        "the cap rejection counts as one deserialization failure"
    );
    assert_eq!(
        assembly_state
            .as_ref()
            .expect("assembly state should exist")
            .buffered_count(),
        2,
        "both admitted assemblies survive the rejection"
    );
}
