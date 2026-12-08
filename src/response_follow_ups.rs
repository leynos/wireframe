//! Follow-up composition on handler responses.
//!
//! [`Response::with_follow_ups`] attaches frames written after a reply, and the
//! crate-private splitter separates a reply from those frames and from any
//! close request for the delivery paths.

use crate::{close::CloseMode, response::Response};

impl<F, E> Response<F, E> {
    /// Append frames to be written after this response.
    ///
    /// The follow-ups are delivered in the order given, after the reply and
    /// after any protocol stream terminator the reply owes. They are encoded,
    /// fragmented and passed through the protocol `before_send` hook exactly
    /// like a reply frame, but they keep the correlation identifier each one
    /// already carries; the request identifier is not stamped onto them.
    ///
    /// Any iterator of frames is accepted, so an array, a `Vec`, or a lazily
    /// produced sequence all compose the same way. Calling this on a response
    /// that already carries follow-ups appends to that list rather than
    /// nesting a second composition, so repeated calls preserve call order.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::response::Response;
    ///
    /// # type Frame = u8;
    /// # type Error = ();
    /// let response: Response<Frame, Error> = Response::Single(1).with_follow_ups([2, 3]);
    /// // `2` and `3` are written after the reply `1`.
    /// # let _ = response;
    /// ```
    #[must_use]
    pub fn with_follow_ups(self, follow_ups: impl IntoIterator<Item = F>) -> Self {
        let frames: Vec<F> = follow_ups.into_iter().collect();
        match self {
            Self::WithFollowUps {
                reply,
                follow_ups: mut existing,
            } => {
                existing.extend(frames);
                Self::WithFollowUps {
                    reply,
                    follow_ups: existing,
                }
            }
            reply => Self::WithFollowUps {
                reply: Box::new(reply),
                follow_ups: frames,
            },
        }
    }

    /// Separate the reply from its follow-ups and any close it asks for.
    ///
    /// Nested compositions and close requests are flattened in delivery order.
    /// Follow-ups attached to an inner reply precede those attached around it,
    /// and the outermost close mode wins because the handler applied it last.
    /// The returned reply is neither a composition nor a close request.
    pub(crate) fn split_delivery(self) -> (Self, Vec<F>, Option<CloseMode>) {
        match self {
            Self::WithFollowUps {
                reply: composed,
                follow_ups,
            } => {
                let (flattened, mut inner, close) = composed.split_delivery();
                inner.extend(follow_ups);
                (flattened, inner, close)
            }
            Self::CloseAfter {
                reply: wrapped,
                mode,
            } => {
                let (flattened, follow_ups, inner_close) = wrapped.split_delivery();
                (flattened, follow_ups, Some(mode).or(inner_close))
            }
            reply => (reply, Vec::new(), None),
        }
    }
}
