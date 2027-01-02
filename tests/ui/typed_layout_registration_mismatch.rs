//! The READ operation requires its declared reply type.
#![forbid(unsafe_code)]

include!("../common/typed_layout_model.inc");

use model::{Operation, READ};

fn main() {
    let _invalid = Operation {
        handler: |request| request,
        ..READ
    };
}
