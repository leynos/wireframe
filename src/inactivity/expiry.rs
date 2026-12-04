//! The expiry event a protocol answers when a deadline passes.
//!
//! [`InactivityExpiry`] is what the connection hands to
//! [`WireframeProtocol::on_inactivity_expired`](crate::hooks::WireframeProtocol::on_inactivity_expired),
//! and [`InactivityDecision`] is the answer. Keeping the frames on the event
//! rather than behind a push handle means the connection task writes them
//! itself, as part of acting on the decision, so a closing frame cannot race
//! the close it announces.

use std::time::Duration;

/// What the connection does after its inactivity deadline expired.
///
/// # Examples
///
/// ```
/// use wireframe::inactivity::InactivityDecision;
///
/// assert_eq!(InactivityDecision::default(), InactivityDecision::Close);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum InactivityDecision {
    /// Write the queued frames, then close the connection.
    ///
    /// Frames the connection's push queues had already accepted are written
    /// first, so the frames queued on the expiry are the last the peer reads.
    /// A peer that has stopped reading cannot hold the close: each write is
    /// abandoned after the connection's idle grace. The connection ends as a
    /// normal completion, so its teardown callback runs once and no error is
    /// reported.
    #[default]
    Close,
    /// Start another full period, then write the queued frames.
    ///
    /// The deadline expires again after another period without activity, which
    /// suits a protocol that probes an idle peer before giving up on it. The
    /// new period starts when the callback returns, before the frames are
    /// written, so time spent writing to a slow peer counts towards it.
    Rearm,
    /// Disarm the deadline, then write the queued frames.
    ///
    /// The deadline stays silent until activity arms it again, which suits a
    /// protocol whose expiry only changes status.
    Disarm,
}

impl InactivityDecision {
    /// Return the stable label this decision is logged and counted under.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Rearm => "rearm",
            Self::Disarm => "disarm",
        }
    }
}

/// One expiry of a connection's inactivity deadline.
///
/// The connection passes the event to the protocol's expiry callback. The
/// returned [`InactivityDecision`] is applied to the deadline as soon as the
/// callback returns, and the frames queued here are then written to that
/// connection, in order. A re-armed period therefore starts before the write,
/// and a slow write counts towards it. A closing connection ends only after
/// the frames it owes have been written.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::inactivity::InactivityExpiry;
///
/// let mut expiry = InactivityExpiry::<Vec<u8>>::new(Duration::from_secs(90));
/// expiry.push_frame(b"idle".to_vec());
///
/// assert_eq!(expiry.idle_for(), Duration::from_secs(90));
/// assert_eq!(expiry.into_frames(), vec![b"idle".to_vec()]);
/// ```
#[derive(Debug)]
pub struct InactivityExpiry<F> {
    /// Time since the deadline was last armed.
    idle_for: Duration,
    /// Frames to write once the decision has been applied to the deadline.
    frames: Vec<F>,
}

impl<F> InactivityExpiry<F> {
    /// Describe an expiry after `idle_for` without activity.
    ///
    /// The connection builds the event itself; the constructor is public so a
    /// protocol's expiry callback can be unit-tested without a connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityExpiry;
    ///
    /// let expiry = InactivityExpiry::<Vec<u8>>::new(Duration::from_secs(1));
    ///
    /// assert!(expiry.into_frames().is_empty());
    /// ```
    #[must_use]
    pub const fn new(idle_for: Duration) -> Self {
        Self {
            idle_for,
            frames: Vec::new(),
        }
    }

    /// Return how long the connection has gone without activity.
    ///
    /// The value is at least the configured period. It is longer when the
    /// connection task was busy — running a handler or writing to a slow peer
    /// — when the deadline passed.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityExpiry;
    ///
    /// let expiry = InactivityExpiry::<Vec<u8>>::new(Duration::from_secs(3));
    ///
    /// assert_eq!(expiry.idle_for(), Duration::from_secs(3));
    /// ```
    #[must_use]
    pub const fn idle_for(&self) -> Duration { self.idle_for }

    /// Queue a frame to write to this connection.
    ///
    /// Frames are written in the order they were queued, after passing through
    /// the `before_send` hook like any other pushed frame.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityExpiry;
    ///
    /// let mut expiry = InactivityExpiry::new(Duration::from_secs(1));
    /// expiry.push_frame(1_u8);
    /// expiry.push_frame(2_u8);
    ///
    /// assert_eq!(expiry.into_frames(), vec![1, 2]);
    /// ```
    pub fn push_frame(&mut self, frame: F) { self.frames.push(frame); }

    /// Take the queued frames in the order they were queued.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityExpiry;
    ///
    /// let mut expiry = InactivityExpiry::new(Duration::from_secs(1));
    /// expiry.push_frame("bye");
    ///
    /// assert_eq!(expiry.into_frames(), vec!["bye"]);
    /// ```
    #[must_use]
    pub fn into_frames(self) -> Vec<F> { self.frames }
}
