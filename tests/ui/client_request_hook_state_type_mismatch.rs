//! A contextual hook typed on a superseded connection state must not compile.

use wireframe::client::{OutboundFrameContext, WireframeClientBuilder};

fn main() {
    let builder = WireframeClientBuilder::new()
        .on_connection_setup(|| async { 1_u32 })
        .on_connection_setup(|| async { String::new() });

    let _builder = builder.try_before_send(|ctx: &mut OutboundFrameContext<'_, u32>| {
        let _ = ctx.state();
        Ok(())
    });
}