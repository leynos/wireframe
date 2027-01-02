//! Downstream callers must allow for new layout failure categories.

use wireframe::layout::LayoutError;

fn classify(error: LayoutError) {
    match error {
        LayoutError::Incomplete { .. }
        | LayoutError::Malformed
        | LayoutError::Unsupported
        | LayoutError::Trailing
        | LayoutError::Limit
        | LayoutError::Output
        | LayoutError::Located(_) => {}
    }
}

fn main() { classify(LayoutError::Malformed); }
