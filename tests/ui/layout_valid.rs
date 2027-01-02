//! A generated body uses the public bounded traits.
use wireframe::layout::{Decode, Encode};

wireframe::wire_layout! {
    struct Request for () {
        address: u16 => big(2),
        count: u16 => little(2),
    }
}

fn check<T: for<'a> Decode<'a, ()> + Encode<()>>() {}

fn check_borrowed<'a, T: Decode<'a, u8> + Encode<u8>>() {}

fn main() {
    check::<Request>();
    check_borrowed::<Choice<'_>>();
}

wireframe::wire_layout! {
    #[cfg(any())]
    struct Disabled for Missing { field: Missing => big(1) }
}

wireframe::wire_choice! {
    #[cfg(any())]
    enum DisabledChoice for Missing, inline() { A(Missing) = 1, B(Missing) = 1 }
}

wireframe::wire_layout! {
    #[derive(Debug)]
    struct Borrowed<'a> for u8 {
        length: u8 => big(1),
        #[cfg(any())]
        absent: Missing => big(1),
        bytes: &'a [u8] => bytes(length),
    }
}

fn tag(value: &u8) -> u8 { *value }

wireframe::wire_choice! {
    #[derive(Debug)]
    enum Choice<'a> for u8, external(tag) {
        #[cfg(all())]
        Data(Borrowed<'a>) = 1,
        #[cfg(any())]
        Disabled(Missing) = 1,
    }
}
