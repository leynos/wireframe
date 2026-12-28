//! A downstream pattern must account for future request context fields.
//!
//! Private fields also cause a separate error. E0638 pins the additional
//! guarantee supplied by the non-exhaustive attribute.
use wireframe::adapter::NativeRequestContext;

fn destructure<'a>(ctx: NativeRequestContext<'a>) {
    let NativeRequestContext {} = ctx;
    let _ = ctx;
}

fn main() { let _ = destructure; }
