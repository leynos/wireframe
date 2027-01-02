pub mod model {
    //! Executable READ contract shared by the guide and downstream type checks.

    use bytes::Buf;

    /// Operation metadata outside the body.
    #[derive(Clone, Copy)]
    pub struct Header {
        /// External operation tag.
        pub operation: u8,
        /// Negotiated field presence.
        pub has_digit: bool,
    }

    /// Decoder failure categories.
    #[derive(Debug, PartialEq)]
    pub enum Fault {
        /// Unknown operation.
        Unsupported,
        /// Missing or invalid data.
        Malformed,
        /// Unconsumed body bytes.
        Trailing,
        /// Insufficient allowance.
        Limit,
    }

    /// Typed input to the handler.
    #[derive(Debug, PartialEq)]
    pub struct Request {
        /// Big-endian address.
        pub address: u16,
        /// Optional decimal digit.
        pub digit: Option<u8>,
    }

    /// Whether the address matches.
    #[derive(Debug, PartialEq)]
    pub struct Reply(pub bool);

    /// Read a single decimal digit.
    ///
    /// # Errors
    /// Reject excess length before checking the value.
    pub fn digit(field: &[u8], allowance: usize) -> Result<u8, Fault> {
        if field.len() > allowance {
            return Err(Fault::Limit);
        }
        match field {
            [value @ 0..=9] => Ok(*value),
            _ => Err(Fault::Malformed),
        }
    }

    /// Binding of the header, decoder and completion.
    pub struct Operation {
        /// Operation tag.
        pub code: u8,
        /// Presence condition.
        pub present: fn(Header) -> bool,
        /// Bounded field decoder.
        pub field: fn(&[u8], usize) -> Result<u8, Fault>,
        /// Typed completion function.
        pub handler: fn(Request) -> Reply,
    }

    /// The operation exercised in the guide.
    pub const READ: Operation = Operation {
        code: 3,
        present: |header| header.has_digit,
        field: digit,
        handler: |request| Reply(request.address == 7),
    };

    impl Operation {
        /// Decode exactly one selected request.
        ///
        /// # Errors
        /// Reject unknown operations, invalid lengths and field failures.
        pub fn decode(
            &self,
            header: Header,
            body: &[u8],
            allowance: usize,
        ) -> Result<Request, Fault> {
            if header.operation != self.code {
                return Err(Fault::Unsupported);
            }
            let mut rest = body;
            let address = rest.try_get_u16().map_err(|_| Fault::Malformed)?;
            let digit = match ((self.present)(header), rest) {
                (true, [_]) => Some((self.field)(rest, allowance)?),
                (true, []) => return Err(Fault::Malformed),
                (false, []) => None,
                _ => return Err(Fault::Trailing),
            };
            Ok(Request { address, digit })
        }
    }
}
