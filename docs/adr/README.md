# Architecture Decision Records

Short, dated records of the load-bearing decisions in the harness — the ones worth being
able to point at later. Each follows the standard format (Context, Decision, Consequences).
The full design lives in [docs/DESIGN.md](../DESIGN.md); these capture *why* specific forks
were taken.

| ADR | Title | Summary |
|---|---|---|
| [0001](0001-event-log-as-protocol.md) | The session event log is the protocol | Every session is an append-only SQLite event log and the WebSocket stream *is* that log (subscribe with `from_seq` → replay + live tail), giving multi-client attach, resume, audit, and debugging for free. |
| [0002](0002-provider-trait.md) | One neutral Provider trait | All LLM backends sit behind a single trait over a neutral message schema, each independently disable-able — resilience to vendor-policy churn. |
| [0003](0003-swift-codable-vs-codegen.md) | Hand-written Swift Codable, not codegen | The Swift protocol mirror is hand-written and validated by shared golden fixtures (not `typeshare`) for v1; the fixture contract test is the drift guard. Revisit past ~30 types. |
| [0004](0004-rusqlite-over-sqlx.md) | rusqlite over sqlx | Synchronous `rusqlite` behind a `Mutex` (future: a dedicated writer task) for the event log — no async runtime in the storage layer. |

All ADRs here are **Accepted**.
