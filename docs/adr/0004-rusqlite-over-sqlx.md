# ADR-0004: rusqlite over sqlx for the event log

**Status:** Accepted

## Context

The session event log needs durable, ordered, per-session-sequenced storage. SQLite is the
obvious embedded choice for a single-user daemon: one file, no server, WAL journaling,
transactional appends. The remaining question is the Rust binding:

- **`sqlx`** — async-first, compile-time-checked queries, connection pooling. Built for
  talking to a networked database from an async service.
- **`rusqlite`** — a thin synchronous wrapper over the SQLite C API.

SQLite is an in-process library, not a networked server. Its calls are local function calls
that complete in microseconds; there is nothing to `await`. Wrapping them in an async
runtime and a connection pool adds machinery (and a pool of connections to a single-writer
file) without a corresponding benefit.

## Decision

Use **`rusqlite`** for the event log. The `Store` holds a single `rusqlite::Connection`
behind a `Mutex` (`Arc<Mutex<Connection>>`); it is cheap to clone and each operation holds
the lock only briefly. The storage layer is synchronous and has no async runtime of its
own; the async daemon calls into it directly (the operations are short enough that this does
not meaningfully block the executor).

## Consequences

- **Simpler storage layer.** No async runtime, no query pool, no `.await` on calls that
  never actually suspend. The code reads as straight-line SQL.
- **Single-writer is honest.** SQLite has one writer anyway; a `Mutex` around one
  connection models that directly instead of hiding it behind a pool.
- **A clear evolution path.** If lock contention ever shows up under load, the design doc's
  "dedicated writer task" (§13.3) — a single owning task that serializes writes over a
  channel — is a drop-in change. The public `Store` API is written so it would not change.
- **Cost:** async-looking call sites are actually synchronous, and the `Mutex` is a
  potential (currently immaterial) contention point. Both are accepted deliberately in
  exchange for the simplicity, with the writer-task escape hatch documented.

See [docs/DESIGN.md](../DESIGN.md) §13.3 and `harness-core::store`.
