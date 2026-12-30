//! Record the Modbus handler boundary for loopback and behavioural tests.
//!
//! The decorator captures only the request and lent connection fields available
//! to the real handler, then delegates the same request and context to it.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use wireframe::{
    adapter::{NativeHandler, NativeRequestContext},
    session::ConnectionId,
};
use wireframe_testing::TestResult;
use wireframe_toys::modbus::{
    adapter::ModbusAdapter,
    frame::{ModbusPdu, UnitId},
    handler::{ModbusCompletion, ModbusHandler, ModbusRequest, RegisterBank},
};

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

/// Clones share a log so a test can inspect the server's handler calls.
#[derive(Clone, Default)]
pub struct RecordingHandler {
    /// Observations in arrival order.
    observations: Arc<Mutex<Vec<ModbusObservation>>>,
    /// Delegate all protocol decisions to the toy.
    inner: ModbusHandler,
}

impl RecordingHandler {
    /// Snapshot the observations recorded so far.
    ///
    /// # Errors
    ///
    /// Returns an error if another thread panicked while recording.
    pub fn observations(&self) -> TestResult<Vec<ModbusObservation>> {
        let guard = self
            .observations
            .lock()
            .map_err(|_| "observation recorder poisoned")?;
        Ok(guard.clone())
    }
}

impl NativeHandler<ModbusAdapter> for RecordingHandler {
    fn handle(
        &self,
        request: ModbusRequest,
        context: NativeRequestContext<'_>,
    ) -> impl Future<Output = ModbusCompletion> + Send {
        let connection = context.connection();
        if let Ok(mut log) = self.observations.lock() {
            log.push(ModbusObservation {
                connection_id: connection.connection_id(),
                peer_addr: connection.peer_addr(),
                has_register_bank: connection.state::<RegisterBank>().is_some(),
                unit_id: request.unit_id(),
                pdu: request.pdu().clone(),
            });
        }
        self.inner.handle(request, context)
    }
}
