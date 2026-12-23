//! Protocol-supplied correlation for multiplexed client sessions.
//!
//! A [`FrameCorrelation`] implementation tells a multiplexed session where its
//! protocol keeps the correlation key. The trait is deliberately independent of
//! [`Packet`](crate::app::Packet), [`Envelope`](crate::app::Envelope) and the
//! bincode serializers: a frame header, a message field, or any other native
//! location is equally valid, and the key is never cast or hashed into a
//! universal integer.

use std::{fmt::Debug, hash::Hash};

/// Locate and stamp a protocol's native correlation key in a frame.
///
/// The session calls [`reply_key`](Self::reply_key) on every inbound frame and
/// [`stamp_key`](Self::stamp_key) on every outbound request. An implementation
/// must therefore agree with the peer's protocol, not with any wireframe
/// envelope: the session never adds or rewrites payload bytes.
///
/// The session shares one adapter instance between its driver and every
/// handle, so any state the adapter keeps is observed by both stamping and
/// reply matching.
///
/// # Reply classification
///
/// [`reply_key`](Self::reply_key) returns `None` for a frame that is not a
/// reply candidate, such as a notification or a server-pushed event. The
/// session discards and counts such frames. Deciding whether an unsolicited
/// frame is a notification, an error, or a reply with a missing key remains a
/// protocol concern outside this trait; delivering unsolicited frames is
/// tracked separately by issue #1028.
///
/// # Examples
///
/// ```
/// use wireframe::client::FrameCorrelation;
///
/// #[derive(Clone, Debug)]
/// struct KeyedFrame {
///     transaction_id: u32,
///     payload: Vec<u8>,
/// }
///
/// struct HeaderKey;
///
/// impl FrameCorrelation for HeaderKey {
///     type Frame = KeyedFrame;
///     type Key = u32;
///
///     fn stamp_key(&self, frame: &mut KeyedFrame, key: &u32) { frame.transaction_id = *key; }
///
///     fn reply_key(&self, frame: &KeyedFrame) -> Option<u32> { Some(frame.transaction_id) }
/// }
///
/// let mut frame = KeyedFrame {
///     transaction_id: 0,
///     payload: vec![1, 2, 3],
/// };
/// HeaderKey.stamp_key(&mut frame, &7);
///
/// assert_eq!(HeaderKey.reply_key(&frame), Some(7));
/// assert_eq!(frame.payload, vec![1, 2, 3]);
/// ```
pub trait FrameCorrelation: Send + Sync + 'static {
    /// Frame type produced by the session's codec.
    type Frame: Send + Sync + 'static;

    /// Native correlation key.
    ///
    /// The key must be hashable so the session can index its pending table, and
    /// cloneable so it can be held by both the waiter and the table.
    type Key: Eq + Hash + Clone + Debug + Send + Sync + 'static;

    /// Write `key` into the frame's header or other native metadata.
    ///
    /// The payload must stay byte-for-byte unchanged; stamping only writes the
    /// fields the protocol reserves for correlation.
    fn stamp_key(&self, frame: &mut Self::Frame, key: &Self::Key);

    /// Return the correlation key an inbound frame replies to.
    ///
    /// Return `None` when the frame is not a correlated reply. The session
    /// discards such a frame and increments its unmatched-frame counter.
    fn reply_key(&self, frame: &Self::Frame) -> Option<Self::Key>;
}
