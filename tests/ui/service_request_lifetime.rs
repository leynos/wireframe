//! A `Service` implementation names the borrowed `ServiceRequest` lifetime.
//!
//! The request borrows the connection view it carries, so the trait's method
//! takes `ServiceRequest<'_>`. A service can read the view before producing
//! its response.
use std::convert::Infallible;

use async_trait::async_trait;
use wireframe::middleware::{Service, ServiceRequest, ServiceResponse};

/// Service that reports the identifier its request's view carries.
struct ReportConnection;

#[async_trait]
impl Service for ReportConnection {
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let _id = request.connection().connection_id();
        Ok(ServiceResponse::default())
    }
}

fn main() {
    let _ = ReportConnection;
}