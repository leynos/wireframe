//! Verifies `InboundClass` stays non-exhaustive outside its crate.

use wireframe::client::InboundClass;

fn describe(class: InboundClass) -> &'static str {
    match class {
        InboundClass::Reply => "reply",
        InboundClass::Unsolicited => "unsolicited",
        InboundClass::Ignore => "ignore",
    }
}

fn main() {
    let _ = describe;
}