//! A generated body uses the public bounded traits.
use wireframe::layout::{Decode, Encode};

wireframe::wire_layout! {
    struct Request for () {
        address: u16 => big(2),
        count: u16 => little(2),
    }
}

fn check<T: for<'a> Decode<'a, ()> + Encode<()>>() {}

fn main() { check::<Request>(); }
