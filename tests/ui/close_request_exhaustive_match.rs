//! Exhaustive downstream matches are rejected for non-exhaustive close requests.

use wireframe::close::CloseRequest;

fn describe(request: CloseRequest) -> &'static str {
    match request {
        CloseRequest::Accepted => "accepted",
    }
}

fn main() {
    let _ = describe(CloseRequest::Accepted);
}