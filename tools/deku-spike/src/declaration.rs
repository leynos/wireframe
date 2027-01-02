//! A deliberately small declaration vocabulary for the external compile probe.

use deku::prelude::{DekuContainerRead, DekuContainerWrite, DekuRead, DekuWrite};

#[derive(DekuRead, DekuWrite)]
#[deku(endian = "big")]
struct ReadBody {
    start: u16,
    count: u16,
}

/// Read a register request body after dispatch has consumed function 03.
///
/// ```
/// assert_eq!(layout_spike::read_body(&[0, 1, 0, 2]), Some((1, 2)));
/// ```
pub fn read_body(bytes: &[u8]) -> Option<(u16, u16)> {
    let ((rest, offset), body) = ReadBody::from_bytes((bytes, 0)).ok()?;
    (rest.is_empty() && offset == 0).then_some((body.start, body.count))
}

/// Encode only the two fields selected by the function code.
///
/// ```
/// assert_eq!(layout_spike::write_body(1, 2), Some(vec![0, 1, 0, 2]));
/// ```
pub fn write_body(start: u16, count: u16) -> Option<Vec<u8>> {
    ReadBody { start, count }.to_bytes().ok()
}

/// Declare a two-word request with a handler returning a register value.
///
/// ```
/// layout_spike::register_request!(Request);
/// let request = Request::decode(&[0, 1, 0, 2]).expect("two words");
/// assert_eq!(request.dispatch(|r| r.start), 1);
/// ```
#[macro_export]
macro_rules! register_request {
    ($name:ident) => {
        #[derive(Debug, PartialEq, Eq)]
        pub struct $name {
            pub start: u16,
            pub count: u16,
        }

        impl $name {
            pub fn decode(bytes: &[u8]) -> Option<Self> {
                let (start, count) = $crate::read_body(bytes)?;
                Some(Self { start, count })
            }

            pub fn encode(&self) -> Option<Vec<u8>> { $crate::write_body(self.start, self.count) }

            pub fn dispatch(self, handler: fn(Self) -> u16) -> u16 { handler(self) }
        }
    };
}
