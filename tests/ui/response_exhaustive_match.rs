//! Matching `Response` exhaustively must account for `CloseAfter`.

#![forbid(unsafe_code)]

use wireframe::{app::Envelope, response::Response};

fn label(response: &Response<Envelope>) -> &'static str {
    match response {
        Response::Single(_) => "single",
        Response::Vec(_) => "vec",
        Response::Stream(_) => "stream",
        Response::MultiPacket(_) => "multi",
        Response::Empty => "empty",
        Response::WithFollowUps { .. } => "follow-ups",
    }
}

fn main() {
    let _ = label(&Response::Empty);
}
