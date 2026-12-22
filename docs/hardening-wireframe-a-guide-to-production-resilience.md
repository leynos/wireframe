# Hardening `wireframe`: A Guide to Production Resilience

## 1. Introduction: The Philosophy of Resilience

For a low-level networking library like `wireframe`, resilience is not an
optional extra; it is a core, non-functional requirement. A library that is
functionally correct but brittle under load, susceptible to resource
exhaustion, or unable to terminate cleanly is not fit for production. This
guide details the comprehensive strategy for hardening `wireframe`,
transforming it into a framework that is robust by default.

This document is targeted at implementers. It moves beyond theoretical
discussion to provide concrete, actionable patterns and code for building a
resilient system. The philosophy is simple: anticipate failure, manage
resources meticulously, and provide clear mechanisms for control and recovery.
This guide covers three critical domains: coordinated shutdown, leak-proof
resource management, and denial-of-service mitigation.

## 2. Coordinated, Graceful Shutdown

A network service that cannot shut down cleanly leaks resources, corrupts
state, and provides a poor experience for clients. `wireframe` will implement a
canonical, proactive shutdown pattern, ensuring that termination is an orderly
and reliable process.

### 2.1 The `CancellationToken` and `TaskTracker` Pattern

The core mechanism relies on two primitives from the `tokio` ecosystem:
`tokio_util::sync::CancellationToken` for signalling and
`tokio_util::task::TaskTracker` for synchronization.

- `CancellationToken`: A single root token is created at server startup.
  This token is cloned and distributed to every spawned task, including
  connection actors and any user-defined background workers. When the server
  needs to shut down (e.g., on receipt of `SIGINT`), it calls `.cancel()` on
  the root token, a signal that is immediately visible to all clones.

- `TaskTracker`: The server uses a `TaskTracker` to `spawn` all tasks. After
  triggering cancellation, the main server task calls `tracker.close()` and then
  `tracker.wait().await`. This call will only resolve once every single
  tracked task has completed, guaranteeing that no tasks are orphaned.

### 2.2 Implementation in the Connection Actor

Every long-running loop within `wireframe` must be made cancellation-aware.
This is achieved by adding a high-priority branch to every `select!` macro.

#### Example: The Main Connection Actor Loop

This actor sketch stays `rust,ignore` because `socket`,
`read_frame_from_socket` and the surrounding connection state are supplied by
the connection actor.

<!-- tested-example: res-001 -->
```rust,ignore
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub async fn run_connection(
    mut socket: impl AsyncRead + AsyncWrite,
    shutdown_token: CancellationToken,
    // ... other state
) {
    loop {
        tokio::select! {
            // Biased polling ensures the shutdown signal is always checked first.
            biased;

            _ = shutdown_token.cancelled() => {
                tracing::info!("Shutdown signal received, closing connection.");
                // Optionally send a final protocol-specific shutdown message.
                // e.g., socket.write_all(b"GOODBYE").await;
                break;
            },

            // The main work of the actor, e.g., reading the next frame.
            result = read_frame_from_socket(&mut socket) => {
                match result {
                    Ok(Some(frame)) => { /* process frame */ },
                    Ok(None) => {
                        tracing::info!("Client closed connection cleanly.");
                        break;
                    },
                    Err(e) => {
                        tracing::warn!(error = ?e, "Error reading from socket.");
                        break;
                    }
                }
            }
        }
    }
    tracing::debug!("Connection actor terminated.");
}

```

This pattern ensures that whether a connection ends due to a client disconnect,
an error, or a server-wide shutdown, the task terminates cleanly and reliably.

#### Sequence Diagram

<!-- tested-example: res-002 -->
```mermaid
sequenceDiagram
    participant MainServer
    participant TaskTracker
    participant CancellationToken
    participant WorkerTask

    MainServer->>TaskTracker: spawn(worker_task(..., token, tracker))
    loop For each worker
        TaskTracker->>WorkerTask: Start worker_task
    end
    MainServer->>CancellationToken: Wait for shutdown signal
    CancellationToken-->>WorkerTask: Signal cancellation
    WorkerTask-->>TaskTracker: Complete and notify
    MainServer->>TaskTracker: tracker.wait()
    TaskTracker-->>MainServer: All tasks complete
    MainServer->>CancellationToken: cancel()
    MainServer->>TaskTracker: close()
    MainServer->>TaskTracker: tracker.wait().await
    TaskTracker-->>MainServer: Confirm shutdown complete
```

#### Class Diagram

<!-- tested-example: res-003 -->
```mermaid
classDiagram
    class Server {
        +listener
        +factory
        +on_preamble_success
        +on_preamble_failure
        +workers
        +run(shutdown)
    }
    class TaskTracker {
        +spawn(task)
        +wait()
        +close()
    }
    class CancellationToken {
        +cancel()
        +cancelled()
    }
    class WorkerTask {
        +worker_task(listener, factory, on_success, on_failure, shutdown, tracker)
    }
    Server --> TaskTracker : uses
    Server --> CancellationToken : uses
    TaskTracker --> WorkerTask : spawns
    WorkerTask --> CancellationToken : checks
    WorkerTask --> TaskTracker : notifies
```

## 3. Meticulous Resource Management

Long-running servers are exquisitely sensitive to resource leaks. `wireframe`
will enforce strict resource management patterns to guarantee stability over
time.

### 3.1 RAII and Explicit `Drop` Semantics

Rust's ownership model and the `Drop` trait are the foundation of resource
safety. All handles within `wireframe` that manage a resource (e.g.,
`PushHandle`, stream producers) must have well-defined `Drop` implementations.
This ensures that resources are cleaned up correctly even in the case of panics
or early returns from user code, relying on the RAII (Resource Acquisition Is
Initialization) pattern for safety.

Connection tasks are wrapped with `catch_unwind` to log and discard panics.
Each panicking connection is isolated so it cannot terminate the entire server.

Each occurrence also increments the `wireframe_connection_panics_total`
counter, enabling alerts on unexpected spikes. The counter intentionally omits
peer address labels to limit cardinality and protect personally identifiable
information. Operators can chart `rate(wireframe_connection_panics_total[5m])`
in Prometheus and create Grafana panels to visualize instability. To emit this
metric, enable the `metrics` Cargo feature and install a recorder such as
`metrics_exporter_prometheus`, which exposes an HTTP endpoint for scraping.

### 3.2 Leak-Proof Registries with `Weak`/`Arc`

A global `SessionRegistry` that stores `PushHandle`s to active connections is a
classic source of memory leaks. If the registry holds a strong `Arc` to the
connection's channel, the channel's resources can never be deallocated, even
after the connection actor has terminated.

The solution is to store non-owning `Weak` pointers in the registry.

**Implementation:**

Each of the three examples below is a self-contained fence, so the declarations
a step needs are repeated rather than shared between steps.

1. **Define** `PushHandle` **around an** `Arc`**:**

   <!-- tested-example: res-004 -->
   ```rust
   use std::sync::Arc;

   use tokio::sync::mpsc;

   // The internal state shared by handles.
   struct PushHandleInner<F> {
       tx: mpsc::Sender<F>,
       // Other shared state can go here.
   }

   // The public, cloneable handle.
   #[derive(Clone)]
   pub struct PushHandle<F>(Arc<PushHandleInner<F>>);

   impl<F> PushHandle<F> {
       /// Wrap an already-upgraded strong reference in the public handle.
       pub fn from_arc(inner: Arc<PushHandleInner<F>>) -> Self { Self(inner) }
   }
   ```

2. **Store** `Weak` **pointers in the** `SessionRegistry`**:**

   <!-- tested-example: res-005 -->
   ```rust
   use std::sync::{Arc, Weak};

   use dashmap::DashMap;
   use tokio::sync::mpsc;

   /// Opaque connection identifier used as the registry key. The registry is a
   /// map, so the key must be hashable and comparable.
   #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
   pub struct ConnectionId(u64);

   /// The internal state a handle shares.
   struct PushHandleInner<F> {
       tx: mpsc::Sender<F>,
   }

   // The registry holds non-owning weak pointers.
   pub struct SessionRegistry<F>(DashMap<ConnectionId, Weak<PushHandleInner<F>>>);
   ```

3. **Access via** `upgrade()`**:** To use a handle, a task must "upgrade" the
   `Weak` pointer to a strong `Arc`. If the upgrade fails, it means the
   connection is gone, and the registry can perform just-in-time cleanup.

   <!-- tested-example: res-006 -->
   ```rust
   use std::sync::{Arc, Weak};

   use dashmap::DashMap;
   use tokio::sync::mpsc;

   /// Opaque connection identifier used as the registry key.
   #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
   pub struct ConnectionId(u64);

   struct PushHandleInner<F> {
       tx: mpsc::Sender<F>,
   }

   #[derive(Clone)]
   pub struct PushHandle<F>(Arc<PushHandleInner<F>>);

   impl<F> PushHandle<F> {
       pub fn from_arc(inner: Arc<PushHandleInner<F>>) -> Self { Self(inner) }
   }

   pub struct SessionRegistry<F>(DashMap<ConnectionId, Weak<PushHandleInner<F>>>);

   impl<F> SessionRegistry<F> {
       pub fn get(&self, id: &ConnectionId) -> Option<PushHandle<F>> {
           self.0.get(id)
                .and_then(|weak_ref| weak_ref.upgrade()) // Attempt to get a strong reference.
                .map(PushHandle::from_arc) // If successful, wrap it in our public type.
        }

       // Optional: A method to periodically sweep for dead entries.
       pub fn prune(&self) {
           self.0.retain(|_id, weak_ref| weak_ref.strong_count() > 0);
       }
   }
   ```

This pattern entirely prevents the registry from causing memory leaks.

### 3.3 Guarding the preamble phase

Connections that never deliver a preamble can tie up sockets and worker tasks.
`DEFAULT_PREAMBLE_TIMEOUT` (10 seconds) wraps `read_preamble` by default; use
`preamble_timeout` for a different deadline or `disable_preamble_timeout` when
a peer legitimately needs unbounded waiting. The opt-out does not by itself
make the server speak first: a non-empty preamble is read before the server
writes, so such a server-first protocol needs its greeting from an outer layer.
A preamble that encodes to no bytes, such as a unit `()`, reads nothing and
lets application code greet the peer. Expiry routes through the failure
callback. Because the failure handler is asynchronous and receives the
`TcpStream`, it can emit a protocol-specific error before the socket closes.
The deadline therefore bounds the read alone, not the failure callback that
follows it: the socket-holding read cannot outlast the configured interval,
while custom handshake responses stay possible. The callback itself is not
bounded by that interval, so each handshake step is also raced against the
server's stop token: a stop releases the socket, the task and its guard without
waiting for a callback that never finishes.

## 4. Denial-of-Service (DoS) Mitigation

As a library exposed to the network, `wireframe` must be hardened against
resource exhaustion attacks.

### 4.1 Throttling with Per-Connection Rate Limiting

A malicious or buggy client could trigger pushed messages at an extremely high
rate, saturating the CPU of the connection actor. To prevent this, `wireframe`
will provide a configurable, per-connection rate limiter. An asynchronous
token-bucket algorithm is ideal.

**Implementation Sketch:**

<!-- tested-example: res-007 -->
```rust
use wireframe::push::{MAX_PUSH_RATE, PushQueues};

// Configure a connection to allow at most MAX_PUSH_RATE pushes per second.
let (_queues, _handle) = PushQueues::<Vec<u8>>::builder()
    .high_capacity(8)
    .low_capacity(8)
    .rate(Some(MAX_PUSH_RATE))
    .build()
    .expect("rate within supported bounds");

// Calling `unlimited` disables rate limiting entirely:
let (_unlimited, _handle) = PushQueues::<Vec<u8>>::builder()
    .high_capacity(8)
    .low_capacity(8)
    .unlimited()
    .build()
    .expect("failed to build unlimited queues");

/// The shape of the send path once a limiter is configured.
///
/// Capacity is reserved before a permit is drawn, in that order and not the
/// reverse: a token spent on a frame the queue then refuses would charge the
/// budget with nothing queued. A full queue makes the producer wait for a slot
/// before it waits for a token, so a resumed burst cannot enqueue together.
/// `leaky_bucket` is the crate `wireframe` itself uses for this counter.
async fn push_when_permitted<T>(
    limiter: Option<&leaky_bucket::RateLimiter>,
    queue: tokio::sync::mpsc::Sender<T>,
    frame: T,
) -> Result<(), tokio::sync::mpsc::error::SendError<T>> {
    // `reserve` reports the closed channel without a frame, so the frame is
    // handed back only on that path; the success path needs it still owned.
    let permit = match queue.reserve().await {
        Ok(permit) => permit,
        Err(_) => return Err(tokio::sync::mpsc::error::SendError(frame)),
    };
    if let Some(limiter) = limiter {
        limiter.acquire_one().await;
    }
    permit.send(frame);
    Ok(())
}
```

This throttles misbehaving producers gracefully without blocking the entire
runtime.

### 4.2 Memory Caps and Timeouts

To defend against attacks using large frames or slow data transmission, the
fragmentation layer must be hardened.

- **Strict Memory Cap (**`max_message_size`**):** The `FragmentAdapter` will
  enforce a non-optional, configurable limit on the total size of a logical
  message it is willing to reassemble. Any fragment that would cause the
  partial message buffer to exceed this limit will result in an immediate error
  and connection termination.

- **Reassembly Timeout:** A long-running connection could be attacked by a
  client that sends the first fragment of many different large messages but
  never sends the final fragments, slowly filling the reassembly buffer. The
  `FragmentAdapter` must therefore include a **non-optional, configurable
  timeout** for partial messages. A `tokio-util`-based timer or a simple
  `dashmap` of `(MessageId, Instant)` can be used to track the age of partial
  assemblies, which are purged if they are not completed within the time limit
  (e.g., 30 seconds).

`WireframeApp` keeps fragmentation disabled by default. Applications opt in via
`enable_fragmentation()` (codec-derived defaults) or `fragmentation(Some(cfg))`
(explicit values). Defaults derive `fragment_payload_cap` from
`buffer_capacity`, set `max_message_size` to 16× `buffer_capacity`, and use a
30-second timeout. Purge scheduling is caller-owned through
`FragmentAdapter::purge_expired()`; `WireframeApp` invokes it on read-timeout
ticks, while custom runtimes can drive eviction explicitly.

## 5. Advanced Resilience Patterns

For applications requiring the highest levels of reliability, `wireframe` will
provide optional, advanced patterns for error handling and recovery.

### 5.1 Typed Errors for Intelligent Recovery

A simple `io::Error` is insufficient to describe all failure modes. `wireframe`
distinguishes unrecoverable transport errors from potentially recoverable
protocol errors with the generic `WireframeError<E>` enum, whose `Protocol`
variant carries the application's protocol-error type.

<!-- tested-example: res-008 -->
```rust
/// The application's protocol error type; `WireframeError` is generic over it.
#[derive(Debug)]
struct SqlError {
    code: u32,
}

/// Reports whether the protocol can answer before the logical stream closes.
fn is_recoverable(error: wireframe::WireframeError<SqlError>) -> bool {
    match error {
        // A fatal I/O error occurred; the connection should be terminated.
        wireframe::WireframeError::Io(_) => false,
        // A protocol-specific logical error; the framework can format a reply
        // before closing the logical stream.
        wireframe::WireframeError::Protocol(SqlError { .. }) => true,
        // A codec or configuration fault is not recoverable at this layer.
        wireframe::WireframeError::Codec(_) | wireframe::WireframeError::DuplicateRoute(_) => false,
    }
}
```

When the connection actor receives a `WireframeError::Protocol(e)` from a
response stream, it can pass this typed error to a protocol-specific callback.
This allows the protocol implementation to serialize a proper error frame
(e.g., an SQL error code) to send to the client before terminating the current
operation, rather than just abruptly closing the connection.

When a stream concludes successfully, the connection actor calls the
`stream_end_frame` hook to produce a terminator frame with no payload. This
explicit marker lets clients recognize that the logical stream has ended and
helps avoid lingering resources or stalled state machines. The terminator is
only appended if the protocol supplies one (that is, the hook returns
`Some(frame)`), and the frame passes through the `before_send` hook like any
other, allowing final mutation or metadata to be applied consistently.

### 5.2 Dead Letter Queues (DLQ) for Guaranteed Pushing

In some systems (e.g., financial transactions, critical audit logs), dropping a
message is not an option. For these use cases, the push mechanism will support
an optional Dead Letter Queue.

Implementation:

The WireframeApp builder will allow the user to provide a mpsc::Sender for a
DLQ. The PushHandle's internal logic for handling a full queue will be modified:

This fragment stays `rust,ignore` because `self.tx`, `self.dlq_tx` and `mpsc`
come from the surrounding `PushHandle` implementation.

<!-- tested-example: res-009 -->
```rust,ignore
// Inside PushHandle, when try_send fails with a full queue
match self.tx.try_send(frame) {
    Ok(_) => Ok(()),
    Err(mpsc::error::TrySendError::Full(failed_frame)) => {
        if let Some(dlq_tx) = &self.dlq_tx {
            // Attempt to route the failed frame to the DLQ.
            if dlq_tx.try_send(failed_frame).is_err() {
                tracing::warn!("Push queue and DLQ are both full. Frame lost.");
            }
        } else {
            // Default behaviour: drop the frame.
            tracing::warn!("Push queue full, dropping frame.");
        }
        Ok(())
    },
    //... handle closed error
}

```

By default the library logs each DLQ drop to maximize visibility during
development and testing. Applications can tune verbosity using the push queue
builder's `dlq_log_every_n` and `dlq_log_interval` settings to throttle
warnings per handle in production. The warning records bounded metadata only —
dead-letter state, priority, policy and frame type — and never the frame
itself, whose payload may be sensitive.

A separate part of the application is then responsible for consuming from the
DLQ's receiver to inspect, log, and re-process these failed messages. The
hand-off is best-effort: a successful `try_send` confirms only that the frame
was accepted into the in-memory queue, not that it was delivered, and buffered
frames are discarded if the receiver is dropped before reading them. A frame
refused because the queue was full or closed is lost immediately, so the
receiver never sees it. Guaranteed delivery therefore requires
application-managed draining combined with persistence or another durable sink.

## 5. Metrics and Observability

Operational visibility is critical in production. `wireframe` updates counters
and gauges through the optional `metrics` feature. See the documentation for
`wireframe::metrics` for a Prometheus recorder example. The exposed metrics
include processed frame counts, error totals and the active connection gauge.

By systematically implementing these hardening strategies, `wireframe` will
provide the guarantees of stability, security, and reliability expected of a
foundational piece of network infrastructure.
