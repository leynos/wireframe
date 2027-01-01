//! Looking up the field offset has no effect unless the caller uses it.
#![deny(unused_must_use)]

use wireframe::layout::LayoutDiagnostic;

fn inspect(detail: &LayoutDiagnostic) {
    detail.bit_offset();
}

fn main() { let _ = inspect; }
