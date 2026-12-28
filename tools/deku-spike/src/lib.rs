//! Disposable private layout adapter.

mod output;
pub use output::{EncodeFailure, encode_pattern};

mod declaration;
pub use declaration::{read_body, write_body};

mod count;
pub use count::{ReadFailure, read_words};

#[cfg(test)]
mod alternatives;
#[cfg(test)]
mod native;
#[cfg(test)]
mod vectors;
