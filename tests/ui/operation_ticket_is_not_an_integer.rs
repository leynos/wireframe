//! Downstream code cannot forge a ticket or duplicate a pending operation.

use wireframe::adapter::{Operation, OperationTicket};

fn main() {
    let _: OperationTicket = 1_u64.into();
}

// Even a cloneable context must not permit two settlement callbacks.
fn duplicate(operation: Operation<()>) -> Operation<()> {
    operation.clone()
}
