//! Native frame factories and limit accessors must warn on discarded results.
#![deny(unused_must_use)]

use std::{num::NonZeroUsize, time::Duration};

use wireframe::adapter::{FrameLimits, NativeFraming, NativeLimits};
use wireframe_toys::modbus::framing::ModbusFraming;

fn main() {
    let limits = NativeLimits::default();
    limits.with_close_grace(Duration::from_secs(1));
    limits.max_actions_per_frame();
    limits.max_pending_operations();
    limits.close_grace();

    let cap = NonZeroUsize::new(256).expect("non-zero");
    FrameLimits::new(cap, cap);
    let frame = FrameLimits::default();
    frame.inbound();
    frame.outbound();

    let framing = ModbusFraming::default();
    NativeFraming::decoder(&framing);
    NativeFraming::encoder(&framing);
    NativeFraming::limits(&framing);
}
