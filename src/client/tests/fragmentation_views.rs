//! Client-side shared-view evidence for outbound fragmentation.
//!
//! These checks decode a serialized envelope and move its payload into the
//! crate-private owner. Every pre-encode fragment view must keep the decoded
//! payload allocation; a copied chunk cannot satisfy the pointer offset check.

use std::{num::NonZeroUsize, time::Duration};

use pretty_assertions::assert_eq;
use rstest::rstest;

use crate::{
    app::Envelope,
    client::assembly::{ClientAssembly, EnvelopeOps},
    fragment::{
        FragmentIndex,
        Fragmentable,
        FragmentationConfig,
        MessageId,
        shared::{SharedFragment, SharedPacket},
    },
    serializer::{BincodeSerializer, Serializer},
};

/// Route identifier used by the client shared-storage packets.
const ROUTE: u32 = 7;

/// Values shared by one client shared-view case.
struct ViewCase {
    /// Fragment payload cap.
    cap: usize,
    /// Payload length.
    length: usize,
    /// Whether the payload repeats one byte instead of varying.
    repeated: bool,
    /// Optional correlation stamped on the envelope.
    correlation: Option<u64>,
}

/// Expected bytes and metadata for one client shared-view case.
struct ExpectedView<'a> {
    /// Payload bytes recovered from the decoded envelope.
    payload: &'a [u8],
    /// Fragment payload cap.
    cap: usize,
    /// Correlation expected on the owner.
    correlation: Option<u64>,
    /// Address of the decoded payload before moving it into the owner.
    input_address: *const u8,
}

/// Build a payload with either varying or repeated bytes.
fn payload_for(length: usize, repeated: bool) -> Vec<u8> {
    if repeated {
        vec![0xa5; length]
    } else {
        (0..length)
            .map(|offset| u8::try_from(offset).expect("payload offset fits in u8"))
            .collect()
    }
}

/// Return the distinct boundary lengths for a fragment cap.
fn boundary_lengths(cap: usize) -> Vec<usize> {
    let mut lengths = vec![
        0,
        1,
        cap.saturating_sub(1),
        cap,
        cap + 1,
        cap.saturating_mul(2),
        cap.saturating_mul(2).saturating_add(1),
    ];
    lengths.sort_unstable();
    lengths.dedup();
    lengths
}

/// Build a client assembly whose fragmenter uses exactly `cap`.
fn fragmenting_assembly(cap: usize) -> ClientAssembly<BincodeSerializer> {
    let config = FragmentationConfig {
        fragment_payload_cap: NonZeroUsize::new(cap).expect("cap is non-zero"),
        max_message_size: NonZeroUsize::new(4096).expect("message cap is non-zero"),
        max_concurrent_partials: None,
        max_buffered_bytes: None,
        reassembly_timeout: Duration::from_secs(30),
    };
    ClientAssembly::new(Some(EnvelopeOps::new()), Some(config), None, 1024)
}

/// Serialize one envelope exactly as the client sends it.
fn encode(envelope: &Envelope) -> Vec<u8> {
    BincodeSerializer
        .serialize(envelope)
        .expect("envelope serialization succeeds")
}

/// Verify the owner adopted the decoded payload and kept its metadata.
fn verify_owner(owner: &SharedPacket, expected: &ExpectedView<'_>) {
    assert_eq!(owner.route(), ROUTE, "owner route must be preserved");
    assert_eq!(
        owner.correlation_id(),
        expected.correlation,
        "owner correlation must be preserved"
    );
    let owner_bytes: &[u8] = owner.payload().as_ref();
    assert_eq!(
        owner_bytes, expected.payload,
        "owner payload must be preserved"
    );
    if !expected.payload.is_empty() {
        assert_eq!(
            owner.payload().as_ptr().addr(),
            expected.input_address.addr(),
            "owner must adopt the decoded payload without copying"
        );
    }
}

/// Check live views against the owner and return their clones.
fn clone_views(
    owner: &SharedPacket,
    fragments: &[SharedFragment],
    expected: &ExpectedView<'_>,
) -> Vec<SharedFragment> {
    let chunks: Vec<&[u8]> = expected.payload.chunks(expected.cap).collect();
    assert_eq!(
        fragments.len(),
        chunks.len(),
        "view count must match the slice oracle"
    );
    let owner_base = owner.payload().as_ptr();
    let mut offset = 0usize;
    let mut clones = Vec::with_capacity(fragments.len());
    for (position, (view, chunk)) in fragments.iter().zip(chunks.iter()).enumerate() {
        assert_eq!(
            view.header().message_id(),
            MessageId::new(0),
            "the first allocation must be id zero"
        );
        assert_eq!(
            view.header().fragment_index(),
            FragmentIndex::new(u32::try_from(position).expect("position fits in u32")),
            "fragment indices must ascend from zero"
        );
        assert_eq!(
            view.header().is_last_fragment(),
            position + 1 == chunks.len(),
            "only the final fragment must carry the last marker"
        );
        assert_eq!(
            view.payload_bytes(),
            *chunk,
            "view bytes must match the oracle chunk"
        );
        let view_address = view.payload_bytes().as_ptr();
        assert_eq!(
            view_address.addr(),
            owner_base.addr() + offset,
            "a shared view must sit at the owner base plus its fragment offset"
        );
        let survivor = view.clone();
        assert_eq!(
            survivor.payload_bytes().as_ptr().addr(),
            view_address.addr(),
            "a cloned view must share the same address"
        );
        clones.push(survivor);
        offset += chunk.len();
    }
    clones
}

/// Reconstruct bytes from clones after the owner has been dropped.
fn verify_surviving_clones(clones: &[SharedFragment], expected_payload: &[u8]) {
    let recovered: Vec<u8> = clones
        .iter()
        .flat_map(|view| view.payload_bytes().iter().copied())
        .collect();
    assert_eq!(
        recovered.as_slice(),
        expected_payload,
        "cloned views must outlive the owner"
    );
}

/// Check one decoded envelope's fragment views against its allocation.
fn check_one_case(case: &ViewCase) {
    let ViewCase {
        cap,
        length,
        repeated,
        correlation,
    } = *case;
    let assembly = fragmenting_assembly(cap);
    let serialized = encode(&Envelope::new(
        ROUTE,
        correlation,
        payload_for(length, repeated),
    ));
    let (envelope, _consumed) = EnvelopeOps::<BincodeSerializer>::new()
        .decode(&BincodeSerializer, &serialized)
        .expect("the serialized frame must decode");
    let expected_payload = envelope.payload_bytes().to_vec();
    let input_address = envelope.payload_bytes().as_ptr();
    if !expected_payload.is_empty() {
        assert_ne!(
            input_address.addr(),
            serialized.as_ptr().addr(),
            "the decoded envelope payload must have separate storage from the serialized frame"
        );
    }
    let expected = ExpectedView {
        payload: &expected_payload,
        cap,
        correlation,
        input_address,
    };
    let owner = SharedPacket::from_parts(envelope.into_fragment_parts());
    verify_owner(&owner, &expected);
    let prepared = assembly
        .fragment_outbound(&owner)
        .expect("fragment preparation must succeed");
    if expected_payload.len() <= cap {
        assert!(
            prepared.is_none(),
            "a singleton payload must not create fragment views"
        );
        return;
    }
    let fragments = prepared.expect("a payload past the cap must fragment");
    let clones = clone_views(&owner, &fragments, &expected);
    drop(fragments);
    drop(owner);
    verify_surviving_clones(&clones, &expected_payload);
}

/// Client fragment views keep every view inside the decoded payload allocation.
#[rstest]
#[case(1)]
#[case(20)]
fn shared_packet_client_views_keep_owner_offsets(#[case] cap: usize) {
    for length in boundary_lengths(cap) {
        for repeated in [false, true] {
            for correlation in [None, Some(0), Some(u64::MAX)] {
                check_one_case(&ViewCase {
                    cap,
                    length,
                    repeated,
                    correlation,
                });
            }
        }
    }
}
