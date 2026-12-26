//! Test-only observation of the shared payload owner inside a fragmented send.
//!
//! The client send pipeline decodes a serialized outbound message into one
//! shared `Bytes` payload and gives the fragmenter batch-local views into it.
//! Cancellation evidence must observe that owner while the send is pending and
//! after it is dropped, so this module supplies a per-thread callback that the
//! pipeline notifies once per fragmented send. The callback receives a clone of
//! the owner's handle, so `Bytes::is_unique` reports whether any view or
//! connection state still holds the allocation.
//!
//! A guard restores the previous observer on drop, so a panicking test cannot
//! leave a stale callback for the next test on the same thread.

use std::{cell::RefCell, rc::Rc};

use bytes::Bytes;

/// Callback invoked with the shared payload owner of a fragmented send.
type PayloadObserver = Rc<dyn Fn(&Bytes)>;

thread_local! {
    /// Observer registered on this thread, if any.
    static OBSERVER: RefCell<Option<PayloadObserver>> = const { RefCell::new(None) };
}

/// Guard that restores the thread's previous payload observer on drop.
#[must_use = "the observer stays active only while the guard is held"]
pub(crate) struct ObserverGuard {
    /// Observer installed before this guard, restored when it drops.
    previous: Option<PayloadObserver>,
}

/// Register `observer` on the current thread, returning a guard that restores
/// the previous observer when dropped.
pub(crate) fn observe_fragmented_payload<F>(observer: F) -> ObserverGuard
where
    F: Fn(&Bytes) + 'static,
{
    let incoming: PayloadObserver = Rc::new(observer);
    let previous = OBSERVER.with(|slot| slot.borrow_mut().replace(incoming));
    ObserverGuard { previous }
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        OBSERVER.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// Invoke the current thread's observer with the shared payload owner.
///
/// Called once per fragmented send, after the envelope has been decoded into
/// its shared owner and before any fragment views are created.
pub(crate) fn notify(payload: &Bytes) {
    let registered = OBSERVER.with(|slot| slot.borrow().clone());
    if let Some(callback) = registered {
        callback(payload);
    }
}
