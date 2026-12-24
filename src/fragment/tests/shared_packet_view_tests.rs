//! Shared-view address evidence for outbound packet fragmentation.
//!
//! These checks observe the pre-encode views the server packet boundary hands
//! to the encoder. A view into a packet owner's allocation must keep the
//! owner's base address plus the fragment's byte offset; a copied chunk
//! cannot.

use std::num::NonZeroUsize;

use pretty_assertions::assert_eq;
use rstest::rstest;

use super::adapter_tests::TestPacket;
use crate::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    fragment::{
        FragmentHeader,
        FragmentIndex,
        Fragmentable,
        Fragmenter,
        MessageId,
        encode_fragment_payload,
        packet::fragment_packet_observing,
        shared::{SharedFragment, SharedPacket},
    },
};

/// Route identifier used by the shared-storage test packets.
const ROUTE: u32 = 7;

/// Packet types exercised at the shared boundary.
trait ObservedPacket: Fragmentable {
    /// Build a packet carrying `payload` with `route` and `correlation`.
    fn build(route: u32, correlation: Option<u64>, payload: Vec<u8>) -> Self;
    /// Return the frame's route identifier.
    fn route(&self) -> u32;
    /// Return the frame's correlation identifier.
    fn correlation_id(&self) -> Option<u64>;
    /// Borrow the frame payload bytes.
    fn payload_bytes(&self) -> &[u8];
}

impl ObservedPacket for TestPacket {
    fn build(route: u32, correlation: Option<u64>, payload: Vec<u8>) -> Self {
        Self {
            id: route,
            correlation_id: correlation,
            payload,
        }
    }

    fn route(&self) -> u32 { self.id }

    fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    fn payload_bytes(&self) -> &[u8] { &self.payload }
}

impl ObservedPacket for Envelope {
    fn build(route: u32, correlation: Option<u64>, payload: Vec<u8>) -> Self {
        Self::new(route, correlation, payload)
    }

    fn route(&self) -> u32 { Packet::id(self) }

    fn correlation_id(&self) -> Option<u64> { CorrelatableFrame::correlation_id(self) }

    fn payload_bytes(&self) -> &[u8] { Self::payload_bytes(self) }
}

/// Deterministic inputs for one shared-storage case.
#[derive(Clone, Copy)]
struct ViewCase {
    /// Fragment payload cap.
    cap: usize,
    /// Payload length.
    length: usize,
    /// Whether the payload repeats one byte instead of varying.
    repeated: bool,
    /// Optional correlation stamped on the packet.
    correlation: Option<u64>,
}

/// Values shared by the owner, view and frame checks of one case.
struct FragmentCheck<'a> {
    /// Expected payload bytes.
    expected_payload: &'a [u8],
    /// Fragment payload cap.
    cap: usize,
    /// Correlation expected on every frame.
    correlation: Option<u64>,
    /// Address of the input vector retained before moving it.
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

/// Check every boundary payload kind for one packet type at `cap`.
fn check_packet_views<P: ObservedPacket>(cap: usize) {
    for length in boundary_lengths(cap) {
        for repeated in [false, true] {
            for correlation in [None, Some(0), Some(u64::MAX)] {
                check_one_packet_case::<P>(ViewCase {
                    cap,
                    length,
                    repeated,
                    correlation,
                });
            }
        }
    }
}

/// Verify the shared owner's metadata and adopted payload address.
fn verify_owner(owner: &SharedPacket, check: &FragmentCheck<'_>) {
    let owner_bytes: &[u8] = owner.payload().as_ref();
    assert_eq!(owner.route(), ROUTE, "owner route must be preserved");
    assert_eq!(
        owner.correlation_id(),
        check.correlation,
        "owner correlation must be preserved"
    );
    assert_eq!(
        owner_bytes, check.expected_payload,
        "owner payload must be preserved"
    );
    if !check.expected_payload.is_empty() {
        assert_eq!(
            owner_bytes.as_ptr().addr(),
            check.input_address.addr(),
            "adopting a non-empty vector must keep its address"
        );
    }
}

/// Check fragmented views against the slice oracle and collect clones.
fn observe_views(
    views: &[SharedFragment],
    check: &FragmentCheck<'_>,
    owner_base: *const u8,
    observed_views: &mut Vec<SharedFragment>,
) {
    let chunks: Vec<&[u8]> = check.expected_payload.chunks(check.cap).collect();
    assert_eq!(
        views.len(),
        chunks.len(),
        "view count must match the slice oracle"
    );
    let mut offset = 0usize;
    for (position, (view, chunk)) in views.iter().zip(chunks.iter()).enumerate() {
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
        let cloned = view.clone();
        assert_eq!(
            cloned.payload_bytes().as_ptr().addr(),
            view_address.addr(),
            "a cloned view must share the same address"
        );
        observed_views.push(cloned);
        offset += chunk.len();
    }
}

/// Check the singleton pass-through frame and sole-vector recovery.
fn verify_singleton_frame<P: ObservedPacket>(frames: &[P], check: &FragmentCheck<'_>) {
    assert_eq!(frames.len(), 1, "a singleton must produce one frame");
    let frame = frames.first().expect("singleton frame");
    assert_eq!(frame.route(), ROUTE, "singleton frame must keep the route");
    assert_eq!(
        frame.correlation_id(),
        check.correlation,
        "singleton frame must keep the correlation"
    );
    assert_eq!(
        frame.payload_bytes(),
        check.expected_payload,
        "singleton payload must stay raw"
    );
    if !check.expected_payload.is_empty() {
        assert_eq!(
            frame.payload_bytes().as_ptr().addr(),
            check.input_address.addr(),
            "singleton pass-through must recover the sole vector"
        );
    }
}

/// Check rebuilt frames for one case and surviving view clones.
fn verify_frames<P: ObservedPacket>(
    frames: &[P],
    check: &FragmentCheck<'_>,
    observed_views: &[SharedFragment],
) {
    if check.expected_payload.len() <= check.cap {
        verify_singleton_frame(frames, check);
        return;
    }
    let chunks: Vec<&[u8]> = check.expected_payload.chunks(check.cap).collect();
    assert_eq!(
        frames.len(),
        chunks.len(),
        "fragmented frame count must match the oracle"
    );
    let rebuilt: Vec<u8> = observed_views
        .iter()
        .flat_map(|view| view.payload_bytes().iter().copied())
        .collect();
    assert_eq!(
        rebuilt.as_slice(),
        check.expected_payload,
        "cloned views must outlive the owner"
    );
    for (position, (frame, chunk)) in frames.iter().zip(chunks.iter()).enumerate() {
        assert_eq!(frame.route(), ROUTE, "fragment frame must keep the route");
        assert_eq!(
            frame.correlation_id(),
            check.correlation,
            "fragment frame must keep the correlation"
        );
        let header = FragmentHeader::new(
            MessageId::new(0),
            FragmentIndex::new(u32::try_from(position).expect("position fits in u32")),
            position + 1 == chunks.len(),
        );
        let expected_wire = encode_fragment_payload(header, chunk).expect("fragment encodes");
        assert_eq!(
            frame.payload_bytes(),
            expected_wire.as_slice(),
            "frame payload must match the oracle wire bytes"
        );
    }
}

/// Check pre-encode views and rebuilt frames for one deterministic case.
fn check_one_packet_case<P: ObservedPacket>(case: ViewCase) {
    let ViewCase {
        cap,
        length,
        repeated,
        correlation,
    } = case;
    let fragmenter = Fragmenter::new(NonZeroUsize::new(cap).expect("cap is non-zero"));
    let payload = payload_for(length, repeated);
    let expected_payload = payload.clone();
    let check = FragmentCheck {
        expected_payload: &expected_payload,
        cap,
        correlation,
        input_address: payload.as_ptr(),
    };
    let packet = P::build(ROUTE, correlation, payload);
    let mut observed_views: Vec<SharedFragment> = Vec::new();
    let frames = fragment_packet_observing(&fragmenter, packet, |owner, views| {
        verify_owner(owner, &check);
        if check.expected_payload.len() <= check.cap {
            assert!(views.is_empty(), "a singleton payload must create no views");
            return;
        }
        observe_views(views, &check, owner.payload().as_ptr(), &mut observed_views);
    })
    .expect("bounded packet fragments");
    verify_frames(&frames, &check, &observed_views);
}

/// Adapter test packets keep every pre-encode view in the owner's allocation.
#[rstest]
#[case(1)]
#[case(20)]
fn shared_packet_adapter_views_keep_owner_offsets(#[case] cap: usize) {
    check_packet_views::<TestPacket>(cap);
}

/// Envelopes keep every pre-encode view in the owner's allocation.
#[rstest]
#[case(1)]
#[case(20)]
fn shared_packet_envelope_views_keep_owner_offsets(#[case] cap: usize) {
    check_packet_views::<Envelope>(cap);
}
