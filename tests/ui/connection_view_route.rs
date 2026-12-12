//! A route handler receives the connection view alongside the request.
//!
//! The view is tied to the request's borrow, so a handler may hold it across
//! an `await` while it reads the connection's identity or lent state.
use std::sync::Arc;

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    serializer::BincodeSerializer,
};

fn main() {
    let handler: Handler<Envelope> = Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let _ = connection.connection_id();
            let _ = connection.peer_addr();
        })
    });
    let _app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("the application should build")
        .route(7, handler)
        .expect("the route should register");
}