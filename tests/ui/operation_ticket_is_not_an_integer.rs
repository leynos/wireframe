//! Verifies an operation ticket has no integer conversion.

use wireframe::adapter::OperationTicket;

fn main() {
    let _: OperationTicket = 1_u64.into();
}
