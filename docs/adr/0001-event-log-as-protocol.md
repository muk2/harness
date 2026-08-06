# ADR-0001: The session event log is the protocol

**Status:** Accepted

## Context

A harness session is a long-lived, multi-actor thing: an agent streams text and thinking,
requests tools, waits on approvals, and a user may watch or steer from more than one device
at once (the TUI on a laptop, the iOS app on a phone) and reconnect after the network drops.
The naive design — a request/response API plus an ad-hoc "live updates" socket — forces us
to separately solve replay, resume-after-disconnect, multi-client consistency, and an audit
trail, and to keep the "history" and the "live" representations from drifting.

## Decision

Every session **is** an append-only, per-session-sequenced log of `Event`s persisted in
SQLite (`harness-core::store`). Each entry is an `EventEnvelope { seq, session, ts, event }`.
The WebSocket stream *is that log*: a client sends `Subscribe { session, from_seq }`, the
daemon replays every persisted event with `seq > from_seq` and then, without any seam,
tails newly-broadcast events for the same session. Replay and live delivery use the
identical envelope type. The runtime is **persist-then-broadcast**: an event is written to
the log first and only then sent on the in-process broadcast bus, so the log is always
authoritative and the broadcast is a best-effort optimization.

There is no separate "get history" shape and "live update" shape. There is one log, read
from an offset.

## Consequences

- **Multi-client attach for free.** Any number of clients subscribe to the same session;
  each gets the same envelopes filtered by session id.
- **Resume for free.** A reconnecting client passes the last `seq` it saw as `from_seq` and
  is made whole — including a client that lagged the broadcast buffer, which simply
  re-subscribes from its cursor to catch up from durable storage.
- **Audit trail for free.** The complete, ordered history of everything an agent did —
  every tool request, approval, and result — is the primary data structure, not a bolt-on.
- **Debugging for free.** A session can be replayed exactly; `--script` mode and the tests
  assert on the event sequence directly.
- **Cost:** every client-visible state change must be modeled as an `Event` (no
  out-of-band mutation), and events are effectively immutable once written. This is a
  feature — it's what makes the guarantees above hold.
- Secrets never enter the log: it stores references (`provider: anthropic`), never values.

See also the root [README](../../README.md) "Architecture at a glance" and
[docs/DESIGN.md](../DESIGN.md) §5.2.
