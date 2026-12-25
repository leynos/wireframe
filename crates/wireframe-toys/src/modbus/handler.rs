//! Register-bank handler for the Modbus TCP toy.
//!
//! The toy implements Read Holding Registers (`0x03`) and Write Single
//! Register (`0x06`) over a per-connection bank created by the application's
//! setup hook. Exception codes are chosen here, in the handler, so the
//! adapter stays protocol-neutral.

use std::{
    fmt,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use bytes::{Buf, BufMut, BytesMut};
use wireframe::{adapter::NativeHandler, session::ConnectionId};

use super::{
    adapter::ModbusAdapter,
    frame::{ModbusPdu, UnitId},
};

/// Read Holding Registers function code.
pub const FUNCTION_READ_HOLDING_REGISTERS: u8 = 0x03;
/// Write Single Register function code.
pub const FUNCTION_WRITE_SINGLE_REGISTER: u8 = 0x06;
/// Number of registers in each connection's bank.
pub const REGISTER_COUNT: usize = 64;
/// Largest quantity a single Read Holding Registers request may ask for.
pub const MAX_READ_QUANTITY: usize = 125;

/// Modbus exception code returned in an exception response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModbusException {
    /// The function code is not supported.
    IllegalFunction,
    /// The data address is outside the bank.
    IllegalDataAddress,
    /// The quantity or data value is not legal.
    IllegalDataQuantity,
}

impl ModbusException {
    /// Return the one-byte Modbus exception code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::IllegalFunction => 0x01,
            Self::IllegalDataAddress => 0x02,
            Self::IllegalDataQuantity => 0x03,
        }
    }
}

impl fmt::Display for ModbusException {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::IllegalFunction => "illegal function",
            Self::IllegalDataAddress => "illegal data address",
            Self::IllegalDataQuantity => "illegal data quantity",
        })
    }
}

/// Per-connection bank of holding registers created by connection setup.
#[derive(Debug)]
pub struct RegisterBank {
    /// Registers indexed by address.
    registers: Mutex<[u16; REGISTER_COUNT]>,
}

impl Default for RegisterBank {
    fn default() -> Self {
        Self {
            registers: Mutex::new([0; REGISTER_COUNT]),
        }
    }
}

impl RegisterBank {
    /// Create a zeroed register bank.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Read `quantity` holding registers starting at `address`.
    ///
    /// # Errors
    ///
    /// Returns [`ModbusException::IllegalDataQuantity`] when the quantity is
    /// zero or above 125, and [`ModbusException::IllegalDataAddress`] when the
    /// range falls outside the bank.
    pub fn read(&self, address: u16, quantity: u16) -> Result<Vec<u16>, ModbusException> {
        let count = usize::from(quantity);
        if count == 0 || count > MAX_READ_QUANTITY {
            return Err(ModbusException::IllegalDataQuantity);
        }
        let start = usize::from(address);
        let end = start
            .checked_add(count)
            .ok_or(ModbusException::IllegalDataAddress)?;
        if end > REGISTER_COUNT {
            return Err(ModbusException::IllegalDataAddress);
        }
        let registers = self
            .registers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let range = registers
            .get(start..end)
            .ok_or(ModbusException::IllegalDataAddress)?;
        Ok(range.to_vec())
    }

    /// Write one holding register at `address`.
    ///
    /// # Errors
    ///
    /// Returns [`ModbusException::IllegalDataAddress`] when the address falls
    /// outside the bank.
    pub fn write(&self, address: u16, value: u16) -> Result<(), ModbusException> {
        let index = usize::from(address);
        let mut registers = self
            .registers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = registers
            .get_mut(index)
            .ok_or(ModbusException::IllegalDataAddress)?;
        *slot = value;
        Ok(())
    }
}

/// Request handed to the Modbus handler: unit identifier and PDU.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusRequest {
    /// Unit identifier addressed by the request.
    unit_id: UnitId,
    /// Protocol data unit, including the function code.
    pdu: ModbusPdu,
}

impl ModbusRequest {
    /// Build a handler request.
    #[must_use]
    pub const fn new(unit_id: UnitId, pdu: ModbusPdu) -> Self { Self { unit_id, pdu } }

    /// Return the unit identifier.
    #[must_use]
    pub const fn unit_id(&self) -> UnitId { self.unit_id }

    /// Borrow the protocol data unit.
    #[must_use]
    pub const fn pdu(&self) -> &ModbusPdu { &self.pdu }
}

/// Completion returned by the Modbus handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusCompletion {
    /// Unit identifier echoed on the wire.
    unit_id: UnitId,
    /// Response protocol data unit.
    pdu: ModbusPdu,
}

impl ModbusCompletion {
    /// Build a completion.
    #[must_use]
    pub const fn new(unit_id: UnitId, pdu: ModbusPdu) -> Self { Self { unit_id, pdu } }

    /// Return the unit identifier.
    #[must_use]
    pub const fn unit_id(&self) -> UnitId { self.unit_id }

    /// Borrow the response PDU.
    #[must_use]
    pub const fn pdu(&self) -> &ModbusPdu { &self.pdu }
}

/// Fields the handler observed for one request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusObservation {
    /// Connection identifier of the serving connection.
    pub connection_id: Option<ConnectionId>,
    /// Peer address of the serving connection.
    pub peer_addr: Option<SocketAddr>,
    /// Whether the connection's lent setup value was a register bank.
    pub has_register_bank: bool,
    /// Unit identifier the request addressed.
    pub unit_id: UnitId,
    /// Protocol data unit the handler received.
    pub pdu: ModbusPdu,
}

/// Observer called with each handler observation.
pub trait ModbusObserver: Send + Sync {
    /// Record one observation.
    fn observe(&self, observation: ModbusObservation);
}

/// Handler for the Modbus toy.
#[derive(Clone, Default)]
pub struct ModbusHandler {
    /// Optional observer for tests that assert handler-visible fields.
    observer: Option<Arc<dyn ModbusObserver>>,
}

impl ModbusHandler {
    /// Build a handler with no observer.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Build a handler that reports observations to `observer`.
    #[must_use]
    pub fn with_observer(observer: Arc<dyn ModbusObserver>) -> Self {
        Self {
            observer: Some(observer),
        }
    }

    /// Build an exception response PDU.
    fn exception(function: u8, code: ModbusException) -> ModbusPdu {
        ModbusPdu::new(vec![function | 0x80, code.code()])
    }

    /// Read two big-endian u16 values from a PDU's data section.
    fn two_u16(pdu: &ModbusPdu) -> Option<(u16, u16)> {
        let data = pdu.data();
        if data.len() != 4 {
            return None;
        }
        let mut cursor = data;
        Some((cursor.get_u16(), cursor.get_u16()))
    }

    /// Handle Read Holding Registers.
    fn read_holding(
        unit_id: UnitId,
        pdu: &ModbusPdu,
        bank: Option<&RegisterBank>,
    ) -> ModbusCompletion {
        let Some(function) = pdu.function_code() else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(0, ModbusException::IllegalFunction),
            );
        };
        let Some((address, quantity)) = Self::two_u16(pdu) else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(function, ModbusException::IllegalDataQuantity),
            );
        };
        let Some(register_bank) = bank else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(function, ModbusException::IllegalDataAddress),
            );
        };
        match register_bank.read(address, quantity) {
            Ok(registers) => {
                let mut out = BytesMut::with_capacity(2 + registers.len() * 2);
                out.put_u8(function);
                let byte_count = u8::try_from(registers.len() * 2).unwrap_or(u8::MAX);
                out.put_u8(byte_count);
                for register in registers {
                    out.put_u16(register);
                }
                ModbusCompletion::new(unit_id, ModbusPdu::new(out.to_vec()))
            }
            Err(exception) => ModbusCompletion::new(unit_id, Self::exception(function, exception)),
        }
    }

    /// Handle Write Single Register.
    fn write_single(
        unit_id: UnitId,
        pdu: &ModbusPdu,
        bank: Option<&RegisterBank>,
    ) -> ModbusCompletion {
        let Some(function) = pdu.function_code() else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(0, ModbusException::IllegalFunction),
            );
        };
        let Some((address, value)) = Self::two_u16(pdu) else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(function, ModbusException::IllegalDataQuantity),
            );
        };
        let Some(register_bank) = bank else {
            return ModbusCompletion::new(
                unit_id,
                Self::exception(function, ModbusException::IllegalDataAddress),
            );
        };
        match register_bank.write(address, value) {
            Ok(()) => ModbusCompletion::new(unit_id, pdu.clone()),
            Err(exception) => ModbusCompletion::new(unit_id, Self::exception(function, exception)),
        }
    }
}

impl NativeHandler<ModbusAdapter> for ModbusHandler {
    fn handle(
        &self,
        request: ModbusRequest,
        context: wireframe::adapter::NativeRequestContext<'_>,
    ) -> impl std::future::Future<Output = ModbusCompletion> + Send {
        let maybe_observer = self.observer.clone();
        let connection = context.connection();
        let bank = connection.state::<RegisterBank>();
        let observation = ModbusObservation {
            connection_id: connection.connection_id(),
            peer_addr: connection.peer_addr(),
            has_register_bank: bank.is_some(),
            unit_id: request.unit_id(),
            pdu: request.pdu().clone(),
        };
        if let Some(observer) = maybe_observer {
            observer.observe(observation);
        }
        let completion = match request.pdu().function_code() {
            Some(FUNCTION_READ_HOLDING_REGISTERS) => {
                Self::read_holding(request.unit_id(), request.pdu(), bank)
            }
            Some(FUNCTION_WRITE_SINGLE_REGISTER) => {
                Self::write_single(request.unit_id(), request.pdu(), bank)
            }
            Some(other) => ModbusCompletion::new(
                request.unit_id(),
                Self::exception(other, ModbusException::IllegalFunction),
            ),
            None => ModbusCompletion::new(
                request.unit_id(),
                Self::exception(0, ModbusException::IllegalFunction),
            ),
        };
        async move { completion }
    }
}
