//! A downstream exhaustive match over `Response` must gain the follow-up arm.

use wireframe::response::Response;

fn match_known_variants<F, E>(response: Response<F, E>) {
    match response {
        Response::Single(_) => {}
        Response::Vec(_) => {}
        Response::Stream(_) => {}
        Response::MultiPacket(_) => {}
        Response::Empty => {}
        Response::CloseAfter { .. } => {}
    }
}

fn main() {
    let _ = match_known_variants::<u8, ()> as fn(Response<u8, ()>);
}