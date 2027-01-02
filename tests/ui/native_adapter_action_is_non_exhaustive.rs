//! `Action` requires a wildcard arm downstream.
//!
//! `Action` is `#[non_exhaustive]` so a later action can be added without a
//! breaking change. A downstream match over today's variants must therefore be
//! rejected.
use wireframe::adapter::Action;
use wireframe_toys::modbus::adapter::ModbusAdapter;

fn describe_action(action: Action<ModbusAdapter>) -> &'static str {
    match action {
        Action::Dispatch { .. } => "dispatch",
        Action::SendControl(_) => "control",
        Action::Close(_) => "close",
    }
}

fn main() {
    let _ = describe_action;
}
