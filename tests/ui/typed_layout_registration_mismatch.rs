//! The proposed registration model requires the declared completion type.
#![forbid(unsafe_code)]

struct Request;
struct Reply;

fn register(_: fn(Request) -> Reply) {}

fn main() { register(|request| request); }
