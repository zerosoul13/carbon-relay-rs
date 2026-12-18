# Plan: Lean-verified drop-in compatibility

Tracking issue: [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)

Per-clause proof status: [`docs/proof-status.md`](../proof-status.md).
The stack-wide definition of implementation refinement, the model-to-code
approach and trusted computing base, cost estimates, and the BRO-14 decision
are in
[graphite-rs-stack ADR 0002](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/adr/0002-lean-implementation-refinement-proof-bar.md)
and the
[Lean implementation-refinement plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/plan/lean-implementation-refinement.md).
Until a machine-checked refinement proof exists for a clause, its status stays
**Tested (proof pending)** or **Partial**, never **Proven drop-in**.

## Goal

Replace the informal "drop-in replacement" claim with a versioned contract and
machine-checked Lean 4 proofs that the Rust relay refines the Go Oracle
(`carbon-relay-ng` v1.5.22, `e1c18be`) on the in-scope ingestion and delivery
path.

## Decisions

| Decision | Choice |
| --- | --- |
| Scope | In-scope subset from ADR 0001: plaintext/pickle inputs; `sendAllMatch`, `sendFirstMatch`, `consistentHashing`, `consistentHashing-v2`, `grafanaNet`; carbon destinations; spool; matching, validation, config. |
| Exclusions | Telnet admin and HTTP UI; Go-runtime GC and graphite reporter-internal series; unsupported features (aggregation, rewriters, blocklists, AMQP, Kafka/Pub/Sub/CloudWatch); Go on-disk spool format compatibility. |
| Proof target | Lean model plus an implementation link for pure functions; the trusted computing base is written down. |
| Equivalence | Refinement: same accept/reject decisions and in-contract counters; Rust delivers every Point Go delivers; duplicates and redelivery are allowed only within the documented at-least-once contract. |
| Gap strategy | Add falsification tests now, close inexpensive in-scope gaps, record deliberate differences as contract exclusions. |
| First step | Versioned drop-in contract and executable counterexample tests, before Lean modeling. |

## Current disproof evidence

These are observable differences today, not proof obligations:

1. `docs/adr/0002-new-spool-format.md` and
   `crates/relay/src/disk.rs::check_go_spool` refuse to start when undrained Go
   `*.diskqueue.meta.dat` files are present.
2. `docs/adr/0005-spool-intake-does-not-drop-bursts.md`: a 10-slot upstream
   spool intake that drops bursts versus a 10,000-Point Rust intake that never
   drops replayed Points.
3. `crates/relay/src/main.rs` warns that `admin_addr` and `http_addr` are not
   provided.
4. `crates/relay/src/stats.rs` reports upstream-named counters, gauges, timers and
   histograms; timer/histogram statistic values are Rust-native and the overflow-flush
   timer stays at zero.
5. `log_level`, `pid_file`, `max_procs` and `bad_metrics_max_age` are parsed but
   ignored in `crates/relay/src/config.rs`.
6. Aggregation, rewriters, blocklists, AMQP, and Kafka/Pub/Sub/CloudWatch routes
   are refused at startup.
7. OS thread per inbound connection and the 1,024-Point Table-to-Destination
   buffer differ from upstream goroutines and an unbuffered `dest.In`.

## Work breakdown

1. **Contract.** Write `docs/contract/drop-in.md`: observable behavior,
   equivalence relation, exclusions, assumptions and trusted computing base.
2. **Falsification suite.** Add executable tests for every current counterexample
   above; CI reports each gap until it is closed or explicitly excluded.
3. **Close cheap gaps.** Implement in-scope gaps that are inexpensive, such as
   inert config fields and missing in-scope instrumentation, where the contract
   requires them.
4. **Lean pure core.** Model and prove validation, matcher/regex byte semantics,
   consistent-hashing ring placement, pickle framing/encoding/numeric
   formatting, and config parsing/defaults/option parsing.
5. **Implementation link.** Decide and document how each pure model connects to
   the real Rust code; state the trusted computing base.
6. **Protocol and state-machine proofs.** Model Table, Route, Destination,
   Connection and Spool and prove the in-contract safety/liveness properties
   under an explicit scheduler model.
7. **CI gate.** Add `lake build` plus a `sorry`/axiom audit; keep the parity
   tests as executable cross-checks.

## Acceptance criteria

- The contract and exclusion list are reviewed and versioned against
  `e1c18be`.
- Every in-contract property has a Lean proof with an explicit TCB.
- Every known difference has either a proof of equivalence or a reproducible
  counterexample demonstrating it is out of contract.
- CI fails on `sorry` or unapproved axioms.

## Risks and open questions

- **Model-to-code gap.** A Lean proof of a model is not a proof of the binaries
  unless the implementation link and TCB are defensible.
- **Concurrency.** Full relay refinement requires an explicit model of TCP,
  disk, shutdown and scheduling; pure-core proofs alone do not cover it.
- **Refinement details.** The contract must define exactly which in-contract
  counters and drop reasons are compared, and where duplicates are permitted.
- **Tooling.** Lean is not installed in the development environment yet; the
  CI scaffold must pin a toolchain and cache it.
- **Upstream reference.** The Go Oracle is a moving source outside this
  repository; the contract is pinned to `e1c18be`.
