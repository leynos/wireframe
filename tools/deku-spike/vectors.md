# Native fixture vectors

`src/vectors.rs` is the shared input for the Deku adapter and the generated
reader control in `src/vectors/control.rs`. Each `wire` slice contains
canonical peer bytes. Full-message cases include the native envelope, and the
header case contains exactly its 20-byte structure. `body_range` identifies the
bytes presented to the declared layout, while `context` supplies native
metadata separately. The layout decoder must consume the selected bytes
exactly. The layout encoder must reproduce `wire[body_range]`. Envelope fields
outside that range are checked independently against the same wire literal and
context.

## Hotline

The Hotline cases use the pinned Hotline Server Protocol 1.9 documentation at
commit `44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d`. Its binary message rules are
referenced by the project RFC in
`docs/rfcs/rfc-0003-native-message-adapter-boundary.md`. The header and
parameter integers are big endian.

- `hotline-20-byte-header` decodes a header-only value. It expects flags 0,
  reply marker 1, type 0, transaction `0x01020304`, error 1, total size 22 and
  frame data size 22.
- `hotline-tagged-error-field` decodes one field, tag `0x1234`, containing the
  16 bytes `rejected request`. Its layout range starts after the parameter
  count and includes the tag, two-byte value length and bytes. The independent
  full frame retains the count and native header.
- `hotline-assembled-parameters` is a synthetic two-field parameter stream. It
  expects tag `0x0001` with one byte and tag `0x00a0` with three bytes. This
  covers different field lengths in one counted parameter stream.
- `hotline-fragmented-assembled-parameters` is a byte-authored vector from the
  same framing and parameter rules. The two frame payloads split the length
  word and value of one `0x0020` field. Their ordered payload concatenation is
  the ten-byte body in the canonical one-frame `wire` value. Each fragment
  carries the same type, transaction, error and total-size metadata. Its
  `data_size` is five for each frame.

The Hotline header and parameter shapes were cross-checked against fixture
examples in Wireframe commit `625fed025a030e98a26726d91491c1697f0469bf`, under
`crates/wireframe-toys/tests/data/hotline`. The specific values here are
synthetic and authored independently from the pinned protocol rules. The
Hotline documentation repository states it has no licence file or stated
licence for its documents or scripts. This corpus copies no parser code or
documentation prose. The split fixture is not a captured peer exchange.

## Modbus TCP

Modbus cases follow the MODBUS Messaging on TCP/IP Implementation Guide V1.0b
and MODBUS Application Protocol Specification V1.1b3. Both are published in the
Modbus Organization archive at
`https://www.modbus.org/file/secure/messagingimplementationguide.pdf` and
`https://www.modbus.org/file/secure/modbusprotocolspecification.pdf`. MBAP and
PDU integer fields are big endian.

- `modbus-read-request-zero-transaction` is a function 03 request for two
  holding registers from address zero. Its transaction id is zero and its unit
  id is `0x11`.
- `modbus-read-success-maximum-transaction` returns registers `0x1234` and
  `0x5678` with transaction id `0xffff` and unit id `0x12`. The non-symmetric
  values make byte-order mistakes visible.
- `modbus-read-exception` returns function `0x83` with exception code `0x02`,
  transaction id 3 and unit id `0x13`.

The request, successful values and identifier combinations are authored from
the specification's field rules. The request uses the standard function 03
shape. The cases vary transaction and unit ids independently. The layout
decoder and encoder see only the PDU, while the complete MBAP bytes remain
available for separate envelope checks. No parser code or specification prose
is copied. No explicit reuse licence was identified in the extracted guide text.
