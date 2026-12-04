//! Middleware pass-through measurement for the zero-copy benchmark matrix.
//!
//! The chain is built from the library's own [`Transform`] and [`Service`]
//! traits and terminated by a service that returns the request frame unchanged,
//! so the timed region is real middleware machinery: one `transform` at setup
//! time, then per-request policy application, continuation construction, and
//! terminal dispatch. The frame vector is recycled through `std::mem::take` and
//! the response, so no iteration allocates a payload and the number reflects
//! chain traversal alone. That holds for the read-only and mutating policies;
//! the [`AccessMode::Copying`] seeded fault allocates on purpose.
//!
//! The chain is not built with [`wireframe::middleware::from_fn`] because that
//! adapter requires a single future type for every continuation lifetime
//! (`F: for<'a> Fn(ServiceRequest, Next<'a, S>) -> Fut`). A middleware that
//! forwards to `next.call` produces a future borrowing `Next`, so its type
//! varies with the lifetime and cannot satisfy that bound. This module therefore
//! mirrors the shape of the library's `FnService` instead: the same trait
//! objects, the same `Send + Sync` bounds, and the same `Next::new(&self.inner)`
//! dispatch, with only the callback erased behind `Policy`.

use std::{convert::Infallible, hint::black_box, time::Instant};

use async_trait::async_trait;
use wireframe::middleware::{Next, Service, ServiceRequest, ServiceResponse, Transform};

use super::{
    codec_benchmark_support::{BenchmarkWorkload, Measurement, PayloadClass, payload_for_class},
    pipeline_benchmark_support::{AccessMode, StageOutcome, empty_measurement},
};

/// Terminal service that returns the request frame unchanged.
struct EchoService;

#[async_trait]
impl Service for EchoService {
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let _ = black_box(request.frame().len());
        let correlation_id = request.correlation_id();
        Ok(ServiceResponse::new(request.into_inner(), correlation_id))
    }
}

/// Middleware policy a measured chain applies before calling the next service.
trait Policy: Clone + Send + Sync + 'static {
    /// Applies the policy to one request.
    fn apply(&self, request: &mut ServiceRequest);
}

/// Pass-through policy: reads the frame and leaves it untouched.
#[derive(Clone, Copy)]
struct PassthroughPolicy;

impl Policy for PassthroughPolicy {
    fn apply(&self, request: &mut ServiceRequest) { let _ = black_box(request.frame().len()); }
}

/// Mutating policy: rewrites the first frame byte.
#[derive(Clone, Copy)]
struct MutatingPolicy;

impl Policy for MutatingPolicy {
    fn apply(&self, request: &mut ServiceRequest) {
        if let Some(first) = request.frame_mut().first_mut() {
            *first = first.wrapping_add(1);
        }
    }
}

/// Seeded fault: replaces the frame with a copy of itself.
///
/// No captured row uses it. It exists so the read-only invariant can be shown
/// to reject a copying middleware rather than merely never having met one.
#[derive(Clone, Copy)]
struct CopyingPolicy;

impl Policy for CopyingPolicy {
    fn apply(&self, request: &mut ServiceRequest) {
        let copy = request.frame().to_vec();
        *request.frame_mut() = copy;
    }
}

/// Middleware that wraps a service with one [`Policy`].
struct PolicyMiddleware<P> {
    /// Policy applied to each request before continuation.
    policy: P,
}

/// Service produced by [`PolicyMiddleware::transform`].
struct PolicyService<S, P> {
    /// Wrapped service invoked by the continuation.
    inner: S,
    /// Policy applied to each request before continuation.
    policy: P,
}

#[async_trait]
impl<S, P> Transform<S> for PolicyMiddleware<P>
where
    S: Service + 'static,
    P: Policy,
{
    type Output = PolicyService<S, P>;

    async fn transform(&self, service: S) -> Self::Output {
        PolicyService {
            inner: service,
            policy: self.policy.clone(),
        }
    }
}

#[async_trait]
impl<S, P> Service for PolicyService<S, P>
where
    S: Service + 'static,
    P: Policy,
{
    type Error = S::Error;

    async fn call(&self, mut request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        self.policy.apply(&mut request);
        Next::new(&self.inner).call(request).await
    }
}

/// Runs a measured middleware chain with one policy.
///
/// The frame vector is taken out of `buffer` and returned by the response, so
/// no iteration allocates a payload. Only the chain traversal and the
/// middleware's frame borrow are timed.
async fn run_middleware_iterations<P: Policy>(
    policy: P,
    payload_len: u64,
    mut buffer: Vec<u8>,
    iterations: u64,
) -> Measurement {
    let service = PolicyMiddleware { policy }.transform(EchoService).await;
    let started = Instant::now();
    for _ in 0..iterations {
        let request = ServiceRequest::new(std::mem::take(&mut buffer), Some(1));
        // The terminal service cannot fail: its error type is `Infallible`.
        let response = match service.call(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        buffer = response.into_inner();
    }
    Measurement {
        operations: iterations,
        payload_bytes: iterations.saturating_mul(payload_len),
        elapsed: started.elapsed(),
    }
}

/// Measures middleware chain traversal for one workload and access mode.
///
/// # Examples
///
/// ```ignore
/// let measurement = measure_middleware_passthrough(workload, AccessMode::ReadOnly, 16).await;
/// assert_eq!(measurement.operations, 16);
/// ```
#[must_use]
pub async fn measure_middleware_passthrough(
    workload: BenchmarkWorkload,
    mode: AccessMode,
    iterations: u64,
) -> Measurement {
    if iterations == 0 {
        return empty_measurement();
    }
    let buffer = payload_for_class(workload.payload_class).to_vec();
    measure_middleware_passthrough_buffer(mode, buffer, iterations).await
}

/// Measures middleware chain traversal over a buffer the caller already built.
///
/// The allocation invariants need the measurement window to exclude the
/// payload buffer's own allocation, so this entry point takes the buffer rather
/// than building it. It exists for that assertion: a payload-sized allocation
/// inside the window would be indistinguishable from the stage making a copy.
/// Throughput is reported from the buffer's actual length, so a caller-supplied
/// buffer of any size reports the bytes it processed rather than the size its
/// payload class names.
#[must_use]
pub async fn measure_middleware_passthrough_buffer(
    mode: AccessMode,
    buffer: Vec<u8>,
    iterations: u64,
) -> Measurement {
    if iterations == 0 {
        return empty_measurement();
    }
    let payload_len = buffer.len() as u64;
    match mode {
        AccessMode::ReadOnly => {
            run_middleware_iterations(PassthroughPolicy, payload_len, buffer, iterations).await
        }
        AccessMode::Mutating => {
            run_middleware_iterations(MutatingPolicy, payload_len, buffer, iterations).await
        }
        AccessMode::Copying => {
            run_middleware_iterations(CopyingPolicy, payload_len, buffer, iterations).await
        }
    }
}

/// Runs one pass through a chain with `policy`, reporting the buffer handoff.
async fn run_stage_once<P: Policy>(policy: P, payload_class: PayloadClass) -> StageOutcome {
    let service = PolicyMiddleware { policy }.transform(EchoService).await;
    let request_buffer = payload_for_class(payload_class).to_vec();
    let arrival_address = request_buffer.as_ptr() as usize;
    let response = match service
        .call(ServiceRequest::new(request_buffer, Some(1)))
        .await
    {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let payload = response.into_inner();
    StageOutcome {
        arrival_address,
        departure_address: payload.as_ptr() as usize,
        payload,
    }
}

/// Reports what one pass through the middleware chain did to the payload
/// buffer.
///
/// Moving the frame keeps its address; copying it does not, because the
/// original is still live when the copy is made. A read-only invariant asserts
/// the preservation, and the [`AccessMode::Copying`] policy gives it a case
/// that must fail.
///
/// # Examples
///
/// ```ignore
/// let outcome = middleware_payload_handoff(workload, AccessMode::ReadOnly).await;
/// assert!(outcome.is_payload_preserved());
/// ```
#[must_use]
pub async fn middleware_payload_handoff(
    workload: BenchmarkWorkload,
    mode: AccessMode,
) -> StageOutcome {
    match mode {
        AccessMode::ReadOnly => run_stage_once(PassthroughPolicy, workload.payload_class).await,
        AccessMode::Mutating => run_stage_once(MutatingPolicy, workload.payload_class).await,
        AccessMode::Copying => run_stage_once(CopyingPolicy, workload.payload_class).await,
    }
}

#[cfg(test)]
mod tests {
    //! Tests for the middleware pass-through helper.

    use rstest::{fixture, rstest};

    use super::*;
    use crate::codec_benchmarks::{CodecUnderTest, PayloadClass, SMALL_PAYLOAD_BYTES};

    /// Small length-delimited workload used by the helper tests.
    fn small_workload() -> BenchmarkWorkload {
        BenchmarkWorkload {
            codec: CodecUnderTest::LengthDelimited,
            payload_class: PayloadClass::Small,
        }
    }

    /// Current-thread runtime every helper test drives its future on.
    #[fixture]
    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime")
    }

    #[rstest]
    fn middleware_batch_reports_its_operations_and_payload(runtime: tokio::runtime::Runtime) {
        let measurement = runtime.block_on(measure_middleware_passthrough(
            small_workload(),
            AccessMode::Mutating,
            4,
        ));
        assert_eq!(
            measurement.operations, 4,
            "measurement.operations should equal 4"
        );
        assert_eq!(
            measurement.payload_bytes,
            4 * SMALL_PAYLOAD_BYTES as u64,
            "measurement.payload_bytes should equal 4 * SMALL_PAYLOAD_BYTES as u64"
        );
    }

    /// A read-only policy hands back the buffer it was given, and a copying
    /// policy must not.
    ///
    /// The batch measurement cannot see the difference: recycling through
    /// `std::mem::take` looks the same whether the policy copied the frame or
    /// not, so only the address distinguishes the two. The copying case is what
    /// proves the read-only assertion rejects something.
    #[rstest]
    #[case::read_only(AccessMode::ReadOnly, true)]
    #[case::copying(AccessMode::Copying, false)]
    fn middleware_buffer_outcome_matches_the_policy(
        runtime: tokio::runtime::Runtime,
        #[case] mode: AccessMode,
        #[case] is_preserved: bool,
    ) {
        let outcome = runtime.block_on(middleware_payload_handoff(small_workload(), mode));

        assert_eq!(
            outcome.is_payload_preserved(),
            is_preserved,
            "a {mode:?} policy must {} the frame buffer: {} -> {}",
            if is_preserved { "keep" } else { "relocate" },
            outcome.arrival_address,
            outcome.departure_address
        );
        assert_eq!(
            outcome.payload.as_slice(),
            payload_for_class(PayloadClass::Small),
            "the {mode:?} policy must carry the same payload"
        );
    }

    #[rstest]
    fn middleware_passthrough_reports_no_work_for_an_empty_batch(runtime: tokio::runtime::Runtime) {
        let measurement = runtime.block_on(measure_middleware_passthrough(
            small_workload(),
            AccessMode::ReadOnly,
            0,
        ));
        assert_eq!(
            measurement.operations, 0,
            "measurement.operations should equal 0"
        );
    }

    /// A caller-supplied buffer reports the bytes it actually holds.
    #[rstest]
    fn supplied_buffer_length_sets_the_reported_payload(runtime: tokio::runtime::Runtime) {
        let buffer = vec![0_u8; 32];
        let measurement = runtime.block_on(measure_middleware_passthrough_buffer(
            AccessMode::ReadOnly,
            buffer,
            4,
        ));
        assert_eq!(
            measurement.payload_bytes, 128,
            "four iterations over 32 bytes must report 128 payload bytes, not the class size"
        );
    }
}
