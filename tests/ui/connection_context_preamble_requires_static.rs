//! `ConnectionContext::preamble::<P>()` only reads `'static` preamble types.
//!
//! The accessor's `P: Any` bound requires `P: 'static`. A preamble is owned by
//! its connection and outlives any single hook invocation, so a borrowed view
//! could not stay valid while the connection still held it. A generic wrapper
//! must repeat that bound; without it the call is rejected.
use wireframe::hooks::ConnectionContext;

fn read_preamble<P>(context: &ConnectionContext) -> bool { context.preamble::<P>().is_some() }

fn main() {
    let context = ConnectionContext::default();
    let _ = read_preamble::<u16>(&context);
}
