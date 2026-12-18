# Drop-in compatibility contract (v1)

Status: draft, tracked by issue [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40).
Reference: `carbon-relay-ng` v1.5.22 (`e1c18be`). Subject: `carbon-relay-rs` 0.1.2.

> **Proof-status note (BRO-14, 2026-12-17):** No clause below has a Lean
> implementation-refinement proof yet. Parity-tested clauses are **Tested (proof
> pending)**; clauses with named gaps are **Partial** or **Gap**; exclusions are
> **Out of scope**. No clause is **Proven drop-in**. See the README compatibility
> matrix for the row-level statuses and `docs/plan/lean-drop-in-proofs.md` for the
> proof plan.

This contract bounds what "drop-in replacement" means. A claim that the Rust relay
is a drop-in replacement is true only for the clauses below, subject to the
exclusions and the trusted computing base in this document.

## 1. In-scope behaviour

The ingestion and delivery path from ADR 0001:

- Plaintext (TCP and UDP) and pickle Inputs.
- The Table and metric validation, including validation levels and
  `validate_order`.
- Matchers and Routes: `sendAllMatch`, `sendFirstMatch`, `consistentHashing`,
  `consistentHashing-v2`, and `grafanaNet`.
- Carbon Destinations: plain and pickle wire formats, flush, reconnect,
  peer-close detection, drop accounting and shutdown.
- The Spool: outage buffering, disk replay, at-least-once delivery and crash
  recovery.
- In-scope TOML configuration and `[init] addRoute` commands.
- Counters, gauges, timers and histograms reported to Graphite under
  upstream's names, plus the process and memory series a Rust process can
  report under `carbon-relay-ng.stats.<instance>.`.

## 2. Exclusions

These are outside the drop-in claim. A configuration or deployment that relies on
one of them is not covered and must be listed in the cutover plan:

- Telnet admin interface and HTTP UI (`admin_addr`, `http_addr` are ignored with
  a warning).
- Go-runtime telemetry a Rust process has no equivalent for: the Go GC and
  allocator series (`memory.total_bytes_allocated`, `memory.total_gc_cycles`,
  `memory.gc.*`) and the Go graphite reporter's own internals
  (`stats.graphite.*`, `stats.generate_message.duration`, `stats.message_size`).
  The `process.*` series and the two `/proc`-mapped memory gauges
  (`memory.bytes.obtained_from_sys`, `memory.bytes.allocated_in_heap`) are
  reported.
- Aggregation, rewriters, blocklists, AMQP, and Kafka, Pub/Sub and CloudWatch
  Routes. Configurations using them stop at startup with a named error.
- Relay-direct ClickHouse storage sinks (`type = "clickhouse"` routes). The
  stack path is relay → ingest → ClickHouse: `ingest` (go-carbon-rs) owns the
  ClickHouse writer, schema, batching, retention and deduplication
  ([ADR 0006](adr/0006-relay-delegates-clickhouse-writes-to-ingest.md)).
- Go on-disk spool format compatibility (`nsqd.DiskQueue`). The Rust relay uses
  its own segment format, so the Go spool must be drained before cutover. The
  Rust relay refuses to start when it finds an undrained Go spool.
- Upstream profiling flags and pprof endpoints.
- Performance numbers; these are measured separately in `bench/`.

Deliberate semantic differences documented as ADRs are exclusions:
`docs/adr/0002-new-spool-format.md`, `docs/adr/0004-threads-and-bounded-channels.md`,
`docs/adr/0005-spool-intake-does-not-drop-bursts.md`.

## 3. Equivalence relation: refinement

For an in-contract input, configuration and schedule:

1. **Accept/reject decisions match.** Both relays accept and reject the same
   Points, normalize whitespace identically, apply the same validation rules and
   select the same Routes and Ring owner.
2. **Delivery refinement.** Every Point the Go Oracle delivers to a Destination
   in the in-scope contract is delivered by the Rust relay. The Rust relay may
   deliver additional copies only where the documented at-least-once Spool
   contract permits duplicates.
3. **Drop refinement.** The Rust relay may drop fewer Points than the Oracle
   where a documented deliberate difference allows it (for example, the Spool
   intake difference in ADR 0005). It must not drop a Point the Oracle would
   deliver except under the same in-contract reason.
4. **Counters.** Counter names match. For a deterministic scenario, counter
   values match. Under concurrency, the set of drop reasons and the conservation
   rule (delivered plus dropped equals accepted) must match; exact counts may
   differ where the schedule differs.
5. **Lifecycle.** Startup errors, graceful shutdown drain and exit behavior match
   for in-scope configurations, except for the spool migration refusal above.

## 4. Clauses

| Clause | Obligation |
| --- | --- |
| C1 Inputs | Plaintext wire framing, 64 KiB line limit, pickle framing, numeric formatting and read timeouts match. |
| C2 Validation | Legacy and M20 validation levels, whitespace normalization and `validate_order` match. |
| C3 Matchers | Byte-level prefix/sub/regex semantics and `regexToPrefix` behavior match. |
| C4 Routes and Ring | Route selection and `md5` ring placement, including collisions, match. |
| C5 Destinations | Wire framing, pickle encoding, flush, reconnect, drop reasons and reconciliation of replayed Points match. |
| C6 Spool | In-scope spool behavior is at-least-once, survives outages and kill -9, and refuses undrained Go spool files. The on-disk format is excluded. |
| C7 Shutdown | Inputs drain and Destinations flush before exit. |
| C8 Config | In-scope TOML parsing, defaults, variable expansion and init commands match. Inert fields are a known gap below until closed or excluded. |
| C9 Instrumentation | Counter, gauge, timer and histogram series names match the Oracle for in-scope features; counter values follow clause 3.4. |

## 5. Known gaps and exclusions with executable witnesses

The current binary pair is **not** a complete drop-in replacement. Each
difference has a reproducible witness in
`crates/parity/tests/drop_in_contract.rs`:

| Witness | Difference | Status |
| --- | --- | --- |
| `witness_undrained_go_spool_is_refused_by_rust` | Go starts with an undrained Go spool; Rust refuses startup. | Exclusion, ADR 0002 |
| `witness_pid_file_and_admin_http_are_missing_in_rust` | Go creates `pid_file` and listens on admin/HTTP; Rust does neither. | Exclusion for admin/HTTP; `pid_file` is an open gap |
| `witness_out_of_scope_config_fails_closed_in_rust` | Go starts with blocklist/rewriter/aggregation/AMQP config; Rust refuses startup. | Exclusion, ADR 0001 |
| `witness_connection_thread_scaling_differs` | Go keeps a fixed OS-thread count across inbound connections; Rust adds an OS thread per connection. | Deliberate difference, ADR 0004 |
| `witness_outage_burst_intake_differs` | During a backend outage burst, Go drops Points at its 10-slot intake; Rust buffers and delivers them. | Deliberate difference, ADR 0005 |

Still-open in-contract gaps that are not deliberate differences: `log_level`,
`pid_file`, `max_procs` and `bad_metrics_max_age` are parsed but ignored. They
must be closed or added to the exclusion list before the drop-in claim is
formalized.

## 6. Proof obligations and trusted computing base

Once the contract is accepted:

- Pure functions (validation, matcher, ring placement, pickle framing/encoding,
  config parsing) are modeled in Lean and linked to the Rust implementation.
- State-machine properties for Table, Route, Destination, Connection and Spool
  are proved under an explicit scheduler/network model.
- The trusted computing base is written down: Rust standard library and
  dependencies (`crossbeam-channel`, `serde`/`toml`, `regex`, `md-5`, `snap`,
  `ureq`), the OS, TCP, the filesystem, and the pinned Go Oracle as the reference
  semantics.

## 7. Change control

This contract is versioned with the pinned Oracle commit. A change to an
in-scope clause, an exclusion, or a witness requires an update to this file and
the corresponding test in `crates/parity/tests/drop_in_contract.rs`.
