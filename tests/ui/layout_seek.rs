//! The adapter does not support seeking or patching earlier output.
wireframe::wire_layout! {
    struct Backpatch for () {
        field: u8 => seek(1),
    }
}

fn main() {}
