//! Tests for the public default fragment adapter wrapper.

use std::{num::NonZeroUsize, time::Duration};

use crate::fragment::{
    DefaultFragmentAdapter,
    FragmentAdapter,
    FragmentHeader,
    FragmentIndex,
    FragmentParts,
    Fragmentable,
    FragmentationConfig,
    MessageId,
    encode_fragment_payload,
};

/// Packet used to exercise the fragment adapter contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TestPacket {
    /// Route identifier carried on each frame.
    pub(super) id: u32,
    /// Optional correlation carried on each frame.
    pub(super) correlation_id: Option<u64>,
    /// Payload bytes carried by the packet.
    pub(super) payload: Vec<u8>,
}

impl Fragmentable for TestPacket {
    fn into_fragment_parts(self) -> FragmentParts {
        FragmentParts::new(self.id, self.correlation_id, self.payload)
    }

    fn from_fragment_parts(parts: FragmentParts) -> Self {
        Self {
            id: parts.id(),
            correlation_id: parts.correlation_id(),
            payload: parts.into_payload(),
        }
    }
}

/// Result alias for fallible fragment-adapter test helpers.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

include!("../../../tests/support/non_zero.rs");

/// Fixture payload cap; an accidental zero fails during compilation.
const FRAGMENT_PAYLOAD_CAP: NonZeroUsize = nz!(4, "fragment payload cap must be non-zero");

/// Fixture maximum message size; an accidental zero fails during compilation.
const MAX_MESSAGE_SIZE: NonZeroUsize = nz!(64, "max message size must be non-zero");

fn adapter_config() -> FragmentationConfig {
    FragmentationConfig {
        fragment_payload_cap: FRAGMENT_PAYLOAD_CAP,
        max_message_size: MAX_MESSAGE_SIZE,
        max_concurrent_partials: NonZeroUsize::new(64),
        max_buffered_bytes: NonZeroUsize::new(64),
        reassembly_timeout: Duration::from_secs(30),
    }
}

fn build_test_packet() -> TestPacket {
    TestPacket {
        id: 42,
        correlation_id: Some(777),
        payload: (0_u8..10).collect(),
    }
}

fn assert_fragment_metadata(fragments: &[TestPacket], packet: &TestPacket) {
    assert!(
        fragments.len() > 1,
        "payload beyond fragment cap should produce multiple fragments"
    );
    for fragment in fragments {
        assert_eq!(fragment.id, packet.id, "fragment.id should equal packet.id");
        assert_eq!(
            fragment.correlation_id, packet.correlation_id,
            "fragment.correlation_id should equal packet.correlation_id"
        );
    }
}

/// Dispatch `purge_expired` through the trait rather than the inherent method.
///
/// The concrete type also exposes an inherent `purge_expired`, so a generic
/// `FragmentAdapter` bound (or UFCS) is needed to select the trait
/// implementation.
fn purge_expired_through_trait<A: FragmentAdapter>(adapter: &mut A) -> Vec<MessageId> {
    adapter.purge_expired()
}

/// Feed the first fragment twice, requiring that neither completes a message.
fn feed_first_fragment_and_duplicate(
    adapter: &mut DefaultFragmentAdapter,
    first: TestPacket,
) -> TestResult<()> {
    if adapter.reassemble(first.clone())?.is_some() {
        return Err("first fragment should not complete a message".into());
    }
    if adapter.reassemble(first)?.is_some() {
        return Err("duplicate fragment should be suppressed".into());
    }
    Ok(())
}

fn reassemble_fragment_sequence(
    adapter: &mut DefaultFragmentAdapter,
    fragments: &[TestPacket],
) -> TestResult<Vec<TestPacket>> {
    let first = fragments
        .first()
        .cloned()
        .ok_or("fragment list must contain at least one fragment")?;
    feed_first_fragment_and_duplicate(adapter, first)?;

    let mut reassembled = Vec::new();
    for fragment in fragments.iter().skip(1).cloned() {
        if let Some(packet) = adapter.reassemble(fragment)? {
            reassembled.push(packet);
        }
    }
    Ok(reassembled)
}

#[test]
fn default_fragment_adapter_fragments_and_reassembles_test_packets() {
    let mut adapter = DefaultFragmentAdapter::new(adapter_config());
    let packet = build_test_packet();

    let fragments = adapter
        .fragment(packet.clone())
        .expect("fragmenting packet should succeed");
    assert_fragment_metadata(&fragments, &packet);

    let reconstructed = reassemble_fragment_sequence(&mut adapter, &fragments)
        .expect("reassemble fragment sequence");
    assert_eq!(reconstructed.len(), 1, "reconstructed.len() should equal 1");
    assert_eq!(
        reconstructed.first(),
        Some(&packet),
        "expected exactly one reconstructed packet matching input"
    );
}

#[test]
fn default_fragment_adapter_passes_through_non_fragment_payloads() {
    let mut adapter = DefaultFragmentAdapter::new(adapter_config());
    let packet = TestPacket {
        id: 12,
        correlation_id: Some(9),
        payload: b"not encoded as fragment payload".to_vec(),
    };

    let result = adapter
        .reassemble(packet.clone())
        .expect("non-fragment payload should pass through");

    assert_eq!(result, Some(packet), "result should equal Some(packet)");
}

#[test]
fn default_fragment_adapter_exposes_purge_api() {
    let mut config = adapter_config();
    config.reassembly_timeout = Duration::ZERO;
    let mut adapter = DefaultFragmentAdapter::new(config);
    let header = FragmentHeader::new(MessageId::new(81), FragmentIndex::zero(), false);
    let encoded_payload = encode_fragment_payload(header, &[1_u8, 2]).expect("encode fragment");
    let packet = TestPacket {
        id: 42,
        correlation_id: Some(7),
        payload: encoded_payload,
    };

    assert!(
        adapter
            .reassemble(packet)
            .expect("adapter should accept first fragment")
            .is_none(),
        "assertion failed: adapter .reassemble(packet) .expect(\"adapter should accept first \
         fragment\") .is_none()"
    );
    assert_eq!(
        adapter.purge_expired(),
        vec![MessageId::new(81)],
        "adapter.purge_expired() should equal vec![MessageId::new(81)]"
    );
}

#[test]
fn fragment_adapter_trait_dispatches_purge_expired() {
    let mut config = adapter_config();
    config.reassembly_timeout = Duration::ZERO;
    let mut adapter = DefaultFragmentAdapter::new(config);
    let header = FragmentHeader::new(MessageId::new(96), FragmentIndex::zero(), false);
    let encoded_payload = encode_fragment_payload(header, &[3_u8, 4]).expect("encode fragment");
    let packet = TestPacket {
        id: 43,
        correlation_id: Some(8),
        payload: encoded_payload,
    };

    assert!(
        adapter
            .reassemble(packet)
            .expect("adapter should accept the first fragment")
            .is_none(),
        "a non-final fragment must not complete a message"
    );
    assert_eq!(
        purge_expired_through_trait(&mut adapter),
        vec![MessageId::new(96)],
        "a trait-dispatched purge must evict the stale partial message"
    );
    assert!(
        purge_expired_through_trait(&mut adapter).is_empty(),
        "a second trait-dispatched purge must find nothing to evict"
    );
}
