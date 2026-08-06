# ADR-0003: Hand-written Swift Codable mirror, validated by golden fixtures

**Status:** Accepted

## Context

The wire protocol is defined once in Rust (`harness-proto`). The iOS client needs the same
types in Swift. There are two ways to keep them in sync:

1. **Codegen** — run a tool such as `typeshare` to generate the Swift types from the Rust
   source, making the Rust definitions the literal source of the Swift ones.
2. **Hand-written mirror + a shared contract test** — write the Swift `Codable` types by
   hand and prove they agree with Rust by round-tripping a shared set of golden JSON
   fixtures on both sides.

Codegen removes hand-maintenance but adds a build-time dependency and toolchain to both the
Rust and the Xcode builds, constrains the Rust types to what the generator supports
(custom `serde` attributes, tagged enums, forward-compat `#[serde(other)]` fallbacks), and
couples two otherwise-independent build systems.

## Decision

For v1, **hand-write the Swift `Codable` mirror** and guard it with **shared golden
fixtures**. `proto-fixtures/` holds canonical JSON for every type in both directions; the
Rust contract test (`crates/harness-proto/tests/fixtures.rs`) and the Swift contract test
(`ios/HarnessAppTests/FixtureTests.swift`) each round-trip the *same* files. The fixtures,
not a code generator, are the single source of truth that both implementations must satisfy.

Revisit this past roughly ~30 protocol types, where the hand-maintenance cost begins to
dominate — tracked as an open question in the design doc (§13.4).

## Consequences

- **The fixture contract test is the drift guard.** A protocol change that doesn't update a
  fixture fails loudly; a fixture change that either side doesn't match fails that side's
  suite. Drift becomes a red test, not a silent runtime bug.
- **No cross-toolchain coupling.** The Rust and Xcode builds stay independent; there's no
  generator step wedged into either.
- **Full expressive freedom in Rust.** Internally-tagged enums, `#[serde(rename)]` dotted
  tags, and `#[serde(other)]` forward-compat variants are used freely without checking what
  a generator supports.
- **Cost:** adding an event type is a five-step manual change (Rust variant, `type_tag()`
  arm, fixture, Swift mirror, TUI handling — see [CLAUDE.md](../../CLAUDE.md)). This is
  acceptable at the current type count and is the reason for the ~30-type revisit trigger.

See [docs/DESIGN.md](../DESIGN.md) §13.4.
