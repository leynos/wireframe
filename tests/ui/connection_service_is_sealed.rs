//! A downstream service cannot implement the sealed connection contract.

use std::io;
use futures::future::BoxFuture;
use tokio::net::TcpStream;
use wireframe::{rewind_stream::RewindStream, server::{ConnectionService, ConnectionServiceContext}};

struct ExternalService;

impl ConnectionService for ExternalService {
    fn serve(
        &self,
        _stream: RewindStream<TcpStream>,
        _context: ConnectionServiceContext,
    ) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(std::future::pending())
    }
}

fn main() {}
