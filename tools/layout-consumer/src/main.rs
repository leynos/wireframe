//! Exercise declarations with only a renamed Wireframe dependency.
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;

use protocol::layout::{LayoutBudget, LayoutError, LayoutLimits, LayoutSession};

protocol::wire_layout! {
    #[derive(Debug, PartialEq)]
    pub struct Request for u8 {
        pub address: u16 => big(2),
        pub count: u16 => big(2),
    }
}

protocol::wire_layout! {
    #[derive(Debug, PartialEq)]
    pub struct Reply<'a> for u8 {
        pub length: u8 => big(1),
        pub bytes: &'a [u8] => bytes(length),
    }
}

fn operation(code: &u8) -> u8 { *code }

protocol::wire_choice! {
    #[derive(Debug, PartialEq)]
    pub enum Command for u8, external(operation) {
        Read(Request) = 3,
    }
}

fn main() -> Result<(), LayoutError> {
    let cap = NonZeroUsize::new(256).expect("positive budget");
    let budget = LayoutBudget::new(cap, cap);
    let limits = LayoutLimits {
        input: cap,
        output: cap,
        elements: cap,
        depth: cap,
        work: cap,
    };
    let mut session = LayoutSession::new(limits, &budget);
    let request = [0, 0x6b, 0, 1];
    let command = Command::Read(Request {
        address: 107,
        count: 1,
    });
    assert_eq!(session.exact::<Command, _>(&request, &3)?, command);
    assert_eq!(session.encode(&command, &3)?.as_slice(), request);

    let response = [2, 0x02, 0x2b];
    let reply: Reply<'_> = session.exact(&response, &3)?;
    assert_eq!(reply.bytes, &[0x02, 0x2b]);
    assert_eq!(reply.bytes.as_ptr(), response[1..].as_ptr());
    assert_eq!(session.encode(&reply, &3)?.as_slice(), response);
    Ok(())
}
