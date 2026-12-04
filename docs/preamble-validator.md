# Connection Preamble Validation

`wireframe` supports an optional connection preamble that is read as soon as a
client connects. The server decodes the preamble with
[`read_preamble`](../src/preamble/mod.rs) and can invoke user-supplied
callbacks on success or failure. The helper uses `bincode` to decode any type
implementing `bincode::BorrowDecode` and reads exactly the number of bytes
required. Decoding is bounded by `MAX_PREAMBLE_LEN` (1 KiB), including
bincode's accounted allocation for declared container lengths. The existing
read-growth guard enforces the same ceiling. Any bytes read beyond the decoded
value are returned as leftovers for normal frame processing.

The limit protects owned containers such as `Vec<u8>` and follows bincode's
resource accounting. Protocols must validate any additional resource bounds for
their chosen preamble type; see the
[allocation-limit caveat](users-guide.md#packets-payloads-and-serialization).

For screen readers: The peer provides preamble bytes to the server, which calls
the preamble reader. The reader first reads one byte. Whenever bincode reports
`UnexpectedEnd { additional }`, it reads exactly that many more bytes and
retries, within the `MAX_PREAMBLE_LEN` limit. It returns either a decode error
or the decoded value and leftover bytes to the server.

```mermaid
sequenceDiagram
    participant Peer
    participant Server
    participant Preamble
    participant Bincode

    Peer->>Server: provide preamble bytes
    Server->>Preamble: read_preamble(reader)
    Preamble->>Preamble: read_more(reader, buffer, 1)
    loop while bincode requests additional bytes
        Preamble->>Bincode: borrow_decode_from_slice(buffer, bounded config)
        alt declared container exceeds MAX_PREAMBLE_LEN
            Bincode-->>Preamble: DecodeError::LimitExceeded
            Preamble-->>Server: decoding error
        else value decodes successfully
            Bincode-->>Preamble: value and consumed length
            Preamble-->>Server: decoded value and leftover bytes
        else input is incomplete
            Bincode-->>Preamble: UnexpectedEnd { additional }
            Preamble->>Preamble: read_more(reader, buffer, additional)
        end
    end
```

The flow is summarized below:

```mermaid
sequenceDiagram
    participant Client
    participant Server
    participant PreambleDecoder
    participant SuccessCallback
    participant FailureCallback
    participant WireframeApp

    Client->>Server: Connects and sends preamble bytes
    Server->>PreambleDecoder: Reads and decodes preamble
    alt Decode success
        PreambleDecoder-->>Server: Decoded preamble (T)
        Server->>SuccessCallback: Invoke with preamble data
        SuccessCallback-->>Client: Optional response
        alt Callback returned an error
            Server-->>Client: Close connection
        else Callback succeeded
            Server->>WireframeApp: Hand over the connection and its preamble
        end
    else Decode failure
        PreambleDecoder-->>Server: DecodeError
        Server->>FailureCallback: Invoke with error
        Server-->>Client: Close connection
    end
```

The success callback receives the decoded preamble and a mutable `TcpStream`.
It may write a handshake response before the connection is passed to
`WireframeApp`. A success callback that returns an error fails closed: the
error is logged and the connection is closed without application dispatch, so
the callback can enforce pre-application access controls. Write any rejection
response before returning the error. The failure callback is also asynchronous
and receives the mutable stream so it can emit an error reply before the
connection closes. Servers apply `DEFAULT_PREAMBLE_TIMEOUT` (10 seconds) to the
read by default; call `preamble_timeout` for a different deadline or
`disable_preamble_timeout` to opt out. The timeout follows the failure callback
path and covers only the read, not the callbacks or application handling. In
the tests, a `HotlinePreamble` struct illustrates the pattern, but any preamble
type may be used. Register callbacks via `on_preamble_decode_success` and
`on_preamble_decode_failure` on `WireframeServer`.

Once the success callback accepts a preamble, the server moves the decoded
value into the connection instead of dropping it. Protocol hooks read it with
`ConnectionContext::preamble::<T>()` for as long as the connection lasts; see
[Using the preamble after the handshake](users-guide.md#using-the-preamble-after-the-handshake).
A preamble that fails to decode, or that the success callback rejects, is
dropped before the connection closes.

## Call Order

`WireframeServer::with_preamble::<T>()` must be called **before** registering
callbacks with `on_preamble_decode_success` or `on_preamble_decode_failure`.
The method converts the server to use a custom preamble type, dropping any
callbacks configured on the default `()` preamble. Registering callbacks after
calling `with_preamble::<T>()` ensures they are retained.

## Preamble processing flow with timeout handling

Sequence diagram showing how the accept loop, connection task, preamble
decoding, timeout handling, and callbacks coordinate before handing the
connection to the application:

```mermaid
sequenceDiagram
    actor Client
    participant WireframeServer
    participant AcceptLoop
    participant ConnectionTask
    participant ProcessStream
    participant ReadPreamble
    participant PreambleFailureHandler
    participant WireframeApp

    Client->>WireframeServer: connect
    WireframeServer->>AcceptLoop: start accept_loop
    AcceptLoop->>AcceptLoop: listener.accept()
    AcceptLoop->>ConnectionTask: spawn_connection_task(stream, factory, hooks)

    ConnectionTask->>ProcessStream: process_stream(stream, peer_addr, factory, on_success, on_failure, preamble_timeout)

    alt preamble_timeout is Some (default)
        ProcessStream->>ProcessStream: timeout(preamble_timeout, read_preamble)
        ProcessStream->>ReadPreamble: read_preamble(stream)
        alt preamble read completes in time
            ReadPreamble-->>ProcessStream: Ok(preamble, leftover)
        else preamble read times out
            ProcessStream-->>ProcessStream: Err(timeout_error)
        end
    else preamble_timeout is None (explicit opt-out)
        ProcessStream->>ReadPreamble: read_preamble(stream)
        ReadPreamble-->>ProcessStream: Result(preamble or error)
    end

    alt preamble_result is Ok
        opt on_success is Some
            ProcessStream->>WireframeApp: on_preamble_success(preamble, stream)
            WireframeApp-->>ProcessStream: io::Result
        end
        alt success callback returned an error
            ProcessStream->>Client: close connection without app dispatch
        else success callback succeeded or is absent
            ProcessStream->>WireframeApp: hand off stream and leftover bytes
        end
    else preamble_result is Err (decode failure or timeout)
        alt on_failure is Some
            ProcessStream->>PreambleFailureHandler: on_preamble_failure(error, stream)
            PreambleFailureHandler-->>ProcessStream: io::Result
            ProcessStream->>Client: optional protocol error reply via stream
            ProcessStream->>Client: close connection
        else on_failure is None
            ProcessStream->>ProcessStream: log error with peer_addr
            ProcessStream->>Client: close connection
        end
    end
```
