# Wireframe v0.4.0-alpha2

This prerelease lets handlers borrow connection state and the accepted
preamble. Servers can request a graceful close, flush queued output and send
ordered follow-ups. Clients can use custom frame codecs and assemble fragmented
replies.

**Breaking changes.** Upgrade `wireframe` and `wireframe_testing` together.
Adapt handler, middleware and setup signatures, review exhaustive matches and
check assembly budgets. Even empty partial messages consume capacity. Client
preambles now have a default deadline. See the
[migration guide](https://github.com/leynos/wireframe/blob/v0.4.0-alpha2/docs/v0-4-0-migration-guide.md).

Cancellation of a checked-out operation releases its protocol permit. A stream
terminator with a conflicting correlation identifier now fails. Internal
payload sharing gives no end-to-end zero-copy guarantee. Native protocol
adapters and hierarchical reservations remain future work.
