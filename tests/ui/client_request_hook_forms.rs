//! Verifies legacy and contextual client request hooks compile together.

use std::cell::Cell;

use wireframe::client::{
    ClientError,
    ClientHookError,
    FrameDirection,
    FrameOrigin,
    WireframeClientBuilder,
};

fn main() {
    let builder = WireframeClientBuilder::new()
        .before_send(|_bytes: &mut Vec<u8>| {})
        .after_receive(|_bytes: &mut bytes::BytesMut| {})
        .on_connection_setup(|| async { Cell::new(0_u32) })
        .try_before_send(|ctx| {
            let count = ctx.state().map(Cell::get).unwrap_or(0);
            assert_eq!(ctx.direction(), FrameDirection::Outbound);
            assert_eq!(ctx.origin(), FrameOrigin::Request);
            let _ = ctx.correlation_id();
            let _ = ctx.payload();
            ctx.payload_vec_mut().push(count as u8);
            Ok(())
        })
        .try_after_receive(|ctx| {
            assert_eq!(ctx.direction(), FrameDirection::Inbound);
            assert_eq!(ctx.origin(), FrameOrigin::Response);
            let _ = ctx.state_mut();
            ctx.payload_mut().clear();
            Err(ClientHookError::new("reject the response"))
        });
    let _ = builder;

    let error = ClientError::HookRejected {
        origin: FrameOrigin::StreamChunk { index: 2 },
        connection_reusable: false,
        source: ClientHookError::new("rejected"),
    };
    if let ClientError::HookRejected {
        origin,
        connection_reusable,
        source,
    } = error
    {
        let _ = connection_reusable;
        assert_eq!(origin.direction(), FrameDirection::Outbound);
        let _ = source.to_string();
    }
}