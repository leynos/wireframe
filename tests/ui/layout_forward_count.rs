//! Reading a field before its length has been decoded is invalid.
wireframe::wire_layout! {
    struct WrongOrder<'a> for () {
        data: &'a [u8] => bytes(length),
        length: u8 => big(1),
    }
}

fn main() {}
