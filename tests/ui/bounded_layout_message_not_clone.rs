//! A second retained message requires the fallible item admission in `try_clone`.
use wireframe::message_assembler::AssembledMessage;

fn assert_clone<T: Clone>() {}

fn main() {
    assert_clone::<AssembledMessage>();
}
