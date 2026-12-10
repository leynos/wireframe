//! Generated operation sequences against the close-control phase model.
//!
//! The model mirrors the control's phases independently of the implementation,
//! so a generated order of attachment, requests, and completion checks the
//! transition rules rather than restating them.

use proptest::prelude::*;

use super::{
    super::{CloseControl, CloseError, CloseMode, CloseRequest},
    LONG,
};

/// One operation applied to a control in a generated sequence.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// The connection task starts observing the control.
    Attach,
    /// A graceful close is requested.
    Graceful,
    /// An immediate close is requested.
    Immediate,
    /// The connection task ends.
    Finish,
}

/// Mirror of the control's phase, used as the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Model {
    /// No connection task observes the control.
    Unattached,
    /// The connection is serving its peer.
    Open,
    /// A graceful close is draining.
    Draining,
    /// An immediate close was requested.
    Aborting,
    /// The connection task has ended.
    Closed,
}

impl Model {
    /// Apply a request, returning what the control must report.
    fn request(&mut self, is_immediate: bool) -> Result<CloseRequest, CloseError> {
        match (*self, is_immediate) {
            (Self::Unattached, _) => Err(CloseError::Unattached),
            (Self::Closed, _) => Ok(CloseRequest::AlreadyClosed),
            (Self::Open, false) => {
                *self = Self::Draining;
                Ok(CloseRequest::Accepted)
            }
            (Self::Open | Self::Draining, true) => {
                *self = Self::Aborting;
                Ok(CloseRequest::Accepted)
            }
            (Self::Draining, false) | (Self::Aborting, _) => Ok(CloseRequest::AlreadyClosing),
        }
    }

    /// Record that a connection task attached.
    fn attach(&mut self) {
        if *self == Self::Unattached {
            *self = Self::Open;
        }
    }
}

/// Generate close-control operations in arbitrary order.
fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Attach),
        Just(Op::Graceful),
        Just(Op::Immediate),
        Just(Op::Finish),
    ]
}

proptest! {
    /// Every request is answered as the phase model predicts, whatever order
    /// attachment, requests, and the connection's ending arrive in, and the
    /// control never leaves `Closed` once it has entered it.
    #[test]
    fn requests_follow_the_phase_model(ops in proptest::collection::vec(op(), 0..24)) {
        let control = CloseControl::new();
        let mut model = Model::Unattached;
        for step in ops {
            match step {
                Op::Attach => {
                    control.attach();
                    model.attach();
                }
                Op::Graceful => prop_assert_eq!(
                    control.request(CloseMode::graceful(LONG)),
                    model.request(false)
                ),
                Op::Immediate => prop_assert_eq!(
                    control.request(CloseMode::Immediate),
                    model.request(true)
                ),
                Op::Finish => {
                    control.finish();
                    model = Model::Closed;
                }
            }
            prop_assert_eq!(
                control.is_closing(),
                matches!(model, Model::Draining | Model::Aborting)
            );
            prop_assert_eq!(control.drain_deadline().is_some(), model == Model::Draining);
        }
    }
}
