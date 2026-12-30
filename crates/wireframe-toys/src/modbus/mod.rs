//! Modbus TCP toy protocol built on the native adapter boundary.
//!
//! The module separates the wire frame ([`frame`]), the bounded framing
//! ([`framing`]), the adapter contract implementation ([`adapter`]) and the
//! register-bank handler ([`handler`]); [`server`] assembles them into a
//! runnable [`WireframeServer`](wireframe::server::WireframeServer).

pub mod adapter;
pub mod frame;
pub mod framing;
pub mod handler;
pub mod server;

#[cfg(test)]
mod register_bank_tests {
    //! Unit tests for the Modbus toy's per-connection register bank.
    //!
    //! These tests exercise [`RegisterBank`] directly, without a socket, so a
    //! store to the wrong slot or a mishandled boundary is caught even when the
    //! wire reply echoes the request and would hide the defect.

    use super::handler::{ModbusException, REGISTER_COUNT, RegisterBank};

    #[test]
    fn write_then_read_returns_the_stored_value_and_leaves_neighbours_untouched() {
        let bank = RegisterBank::new();
        bank.set_register(0x000a, 0x1234)
            .expect("write inside the bank");
        assert_eq!(
            bank.read(0x000a, 2).expect("read two registers"),
            vec![0x1234, 0]
        );
        assert_eq!(bank.read(0x0009, 1).expect("read previous"), vec![0]);
    }

    #[test]
    fn last_register_is_writable_and_readable() {
        let bank = RegisterBank::new();
        let last = u16::try_from(REGISTER_COUNT - 1).expect("bank fits in u16");
        bank.set_register(last, 0xbeef)
            .expect("write last register");
        assert_eq!(
            bank.read(last, 1).expect("read last register"),
            vec![0xbeef]
        );
    }

    #[test]
    fn write_or_read_past_the_last_register_is_an_illegal_address() {
        let bank = RegisterBank::new();
        let past_end = u16::try_from(REGISTER_COUNT).expect("bank fits in u16");
        assert_eq!(
            bank.set_register(past_end, 1),
            Err(ModbusException::IllegalDataAddress)
        );
        let last = u16::try_from(REGISTER_COUNT - 1).expect("bank fits in u16");
        assert_eq!(bank.read(last, 2), Err(ModbusException::IllegalDataAddress));
        assert_eq!(
            bank.read(past_end, 1),
            Err(ModbusException::IllegalDataAddress)
        );
    }

    #[test]
    fn zero_or_oversized_read_quantity_is_an_illegal_quantity() {
        let bank = RegisterBank::new();
        assert_eq!(bank.read(0, 0), Err(ModbusException::IllegalDataQuantity));
        assert_eq!(bank.read(0, 126), Err(ModbusException::IllegalDataQuantity));
    }

    #[test]
    fn a_failed_write_leaves_the_bank_unchanged() {
        let bank = RegisterBank::new();
        bank.set_register(0x000a, 0x1234)
            .expect("write inside the bank");
        let past_end = u16::try_from(REGISTER_COUNT).expect("bank fits in u16");
        assert_eq!(
            bank.set_register(past_end, 0xffff),
            Err(ModbusException::IllegalDataAddress)
        );
        assert_eq!(
            bank.read(0x000a, 1).expect("read stored value"),
            vec![0x1234]
        );
    }
}
