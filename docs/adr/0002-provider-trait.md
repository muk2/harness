# ADR-0002: One neutral Provider trait over a neutral message schema

**Status:** Accepted

## Context

The harness must reach several kinds of LLM backend: the Anthropic Messages API, any
OpenAI-compatible endpoint (OpenAI, OpenRouter, Groq, Ollama), and later a delegated
official CLI (Claude Code) driven as a subprocess. Their wire formats disagree on
everything that matters — message roles, tool-call encodings (Anthropic `tool_use` blocks
vs OpenAI `tool_calls`), streaming event shapes, stop reasons, usage accounting.

Worse, this is a moving target: vendor policies and terms around API access, agent
frameworks, and automated use change without notice. A design that lets any one vendor's
format or availability leak into the runtime, the event log, or the clients would be
fragile against that churn.

## Decision

Define a single `Provider` trait in `harness-core::provider` over a **neutral message
schema** (`Message`, `Role`, `CompletionRequest`, `ProviderEvent`, `StopReason`,
`ProviderCaps`). The runtime only ever constructs and consumes the neutral schema; each
backend is solely responsible for adapting it to and from its vendor wire format. A backend
yields a stream of neutral `ProviderEvent`s ending in `Stop`; the runtime translates those
into session-log `harness_proto::Event`s.

Every backend is constructed through `provider::build(cfg)` and is **independently
disable-able** via config (`enabled = false`), which treats a provider as absent. Role
routing (`main`, `fast`) selects among enabled providers.

## Consequences

- **Vendor-policy resilience.** If one vendor changes its terms or a route becomes
  unavailable, that backend is flipped off in config; the rest of the system — runtime,
  log, TUI, iOS — is untouched because none of them ever saw the vendor format.
- **Clean testing & offline demos.** The deterministic `mock` backend implements the same
  trait, so the whole stack runs with zero credentials and the runtime tests need no
  network.
- **Capabilities are explicit.** `ProviderCaps` (tools/vision/streaming/context) lets the
  runtime and clients adapt — e.g. hide tool UI for a backend that lacks tool support.
- **New backends are additive.** OpenAI-compatible and delegated Claude Code (M3) slot in
  as new `build` arms without disturbing existing ones. Today `build` returns a
  "scaffolded for M3" error for the OpenAI-compatible kind.
- **Cost:** the neutral schema is a lowest-common-denominator boundary; genuinely
  vendor-specific features must be modeled deliberately in the neutral types rather than
  passed through, which is exactly the discipline that keeps leakage out.

See [CLAUDE.md](../../CLAUDE.md) rule 5 and [docs/DESIGN.md](../DESIGN.md) §3.
