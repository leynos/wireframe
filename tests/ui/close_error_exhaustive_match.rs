//! Exhaustive downstream matches are rejected for non-exhaustive close errors.

use wireframe::close::CloseError;

fn describe(error: CloseError) -> &'static str {
    match error {
        CloseError::Unattached => "unattached",
    }
}

fn main() {
    let _ = describe(CloseError::Unattached);
}
