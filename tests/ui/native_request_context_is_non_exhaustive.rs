//! `NativeRequestContext` cannot be destructured or built downstream.
//!
//! The context has private fields and is `#[non_exhaustive]`, so the server can
//! add request-visible fields without a breaking change. Both the empty
//! pattern and an empty struct literal must be rejected with the
//! non-exhaustive diagnostics (`E0638` and `E0639`). The companion "pattern
//! requires `..` due to inaccessible fields" error would also appear for a
//! private-field struct without the attribute, so the non-exhaustive codes are
//! what this fixture pins.
use wireframe::adapter::NativeRequestContext;

fn destructure<'a>(ctx: NativeRequestContext<'a>) {
    let NativeRequestContext {} = ctx;
    let _ = ctx;
}

fn literal<'a>() -> NativeRequestContext<'a> { NativeRequestContext {} }

fn main() { let _ = (destructure, literal); }
