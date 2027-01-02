//! A downstream application cannot opt into the sealed hosting contract.

use std::sync::Arc;
use futures::future::BoxFuture;
use wireframe::{app::PrepareError, server::{ConnectionService, ServerApplication}};

struct ExternalApp;

impl ServerApplication for ExternalApp {
    fn prepare(self) -> BoxFuture<'static, Result<Arc<dyn ConnectionService>, PrepareError>> {
        Box::pin(std::future::pending())
    }
}

fn main() {}
