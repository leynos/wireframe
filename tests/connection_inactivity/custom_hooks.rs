//! Expiry dispatch through independently registered callbacks.
//!
//! [`CustomProtocolHooks`] is the alternative to installing a whole protocol.
//! Its expiry slot must run the registered callback and hand back its decision,
//! and an empty slot must close, exactly as a connection with no hooks does.

use std::time::Duration;

use rstest::rstest;
use wireframe::{
    hooks::{ConnectionContext, CustomProtocolHooks, ProtocolHooks},
    inactivity::{InactivityDecision, InactivityExpiry},
};

/// Idle time the expiry under test reports.
const IDLE_FOR: Duration = Duration::from_secs(60);

/// Build hooks whose expiry callback queues the idle time and re-arms.
fn probing_hooks() -> ProtocolHooks<u64, ()> {
    CustomProtocolHooks {
        on_inactivity_expired: Some(Box::new(
            |expiry: &mut InactivityExpiry<u64>, _ctx: &mut ConnectionContext| {
                expiry.push_frame(expiry.idle_for().as_secs());
                InactivityDecision::Rearm
            },
        )),
        ..CustomProtocolHooks::default()
    }
    .into()
}

/// Build hooks with no expiry callback registered.
fn silent_hooks() -> ProtocolHooks<u64, ()> { CustomProtocolHooks::default().into() }

#[rstest]
#[case::a_registered_callback_decides(probing_hooks(), InactivityDecision::Rearm, vec![60])]
#[case::an_empty_slot_closes(silent_hooks(), InactivityDecision::Close, Vec::new())]
fn custom_hooks_dispatch_the_inactivity_expiry(
    #[case] mut hooks: ProtocolHooks<u64, ()>,
    #[case] decision: InactivityDecision,
    #[case] frames: Vec<u64>,
) {
    let mut expiry = InactivityExpiry::new(IDLE_FOR);

    let decided = hooks.on_inactivity_expired(&mut expiry, &mut ConnectionContext::default());

    assert_eq!(decided, decision);
    assert_eq!(expiry.into_frames(), frames);
}
