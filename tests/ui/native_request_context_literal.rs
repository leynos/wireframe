//! Downstream callers cannot construct a non-exhaustive request context.
//!
//! Keep E0639 separate from the pattern test because the compiler can
//! report errors from independent functions in either order.
use wireframe::adapter::NativeRequestContext;

fn literal<'a>() -> NativeRequestContext<'a> { NativeRequestContext {} }

fn main() { let _ = literal; }
