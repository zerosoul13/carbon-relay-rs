# Drop-in replacement, proven against the Go Oracle

> **Status note (BRO-14, 2026-12-17):** "Proven" in this historical title means
> parity testing against the Go oracle under ADR 0001's decision criterion; no Lean
> implementation-refinement proof exists yet. The README Proof Wall banner status is
> **Partial slice** (parity-tested rows are **Tested (proof pending)**), and no
> compatibility row is **Proven drop-in**. See the README compatibility matrix,
> `docs/plan/lean-drop-in-proofs.md`, and `docs/contract/drop-in.md`.

The Relay replaces upstream carbon-relay-ng v1.5.22 (`e1c18be`) for ingestion and delivery:
plaintext (TCP, UDP) and pickle Inputs, `sendAllMatch`, `sendFirstMatch`,
`consistentHashing`, `consistentHashing-v2` and `grafanaNet` Routes, carbon Destinations,
the Spool, and internal instrumentation. Operators keep their config, ports and Ring
placement. Upstream has few tests (about 3.6k lines for 17.8k of code), so correctness is
defined as Parity, measured by running both binaries side by side.

A config using anything out of scope (aggregation, rewriting, blocklists, AMQP, Kafka,
Pub/Sub, CloudWatch) stops the Relay at startup with a named error. Ignoring it would
silently change what reaches storage. `admin_addr` and `http_addr` do not affect what
reaches storage, and upstream's own example config sets them, so they are ignored with a
warning.

## Consequences

Upstream quirks that affect what reaches storage are reproduced. Upstream defects are not;
each deliberate difference gets its own ADR.
