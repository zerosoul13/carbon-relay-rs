# Changelog

All notable changes to carbon-relay-rs are recorded here. Versions match the
`carbon-relay` crate and the release tags; dates are the tag/commit dates.

## [Unreleased]

### Changed

- CI proof-stack pin (BRO-441 F2): refresh the `graphite-rs-stack` checkout used
  by the proof-freshness and VDC gates from `8eb11f2` to merged stack `main`
  `e3a175d` (graphite-rs-stack PR #210, carbon-relay-ng oracle v1.5.23).
- Oracle pin bump (BRO-437): the parity harness now builds upstream
  `carbon-relay-ng` v1.5.23 (`1ac5405`) instead of v1.5.22 (`e1c18be`).
  v1.5.23 is a dependency-only security update (`go.opentelemetry.io/otel`
  v1.44.0 -> v1.47.0; no wire protocol, routing, aggregation, or pickle
  changes). Full parity suite passes against v1.5.23 (76 passed, 0 failed).
- VDC scorecard (BRO-251, landed via BRO-435): `api.finders` (legacy
  Whisper/Carbonlink finder surfaces) and `api.render-png` (PNG image rendering)
  are recorded as **Out of scope** in `docs/adr/api/0001-api-finders-out-of-scope.md`
  and `docs/adr/api/0002-api-png-rendering-out-of-scope.md`, with weight 0.0 in
  `docs/scorecard/capabilities.json` (regenerated; 45 in-scope, 31 tested,
  4 partial, 9 gap, 15 out-of-scope; VDC 2.2%).
- VDC scorecard (BRO-236): `api.metrics-find` and `api.metrics-expand` move from
  **Partial** to **Tested (proof pending)** after graphite-api-rs re-pinned its
  oracle parity fixture to the canonical graphite-api v1.1.3 tag (`00a0e5b`,
  62/62 cases pass), removed the endpoints from contract §6 exclusions, and
  passed 16/16 golden-signal conformance (`docs/scorecard/capabilities.json`
  regenerated; 31 tested, 4 partial, 10 gap, 13 out-of-scope; Lean refinement
  proofs remain pending; VDC 2.2%).
- Instrumentation parity (BRO-214): timer and histogram statistics now follow
  go-metrics' per-report `WindowSample` window and formulas (population standard
  deviation, interpolated percentiles); parity tests check counts and deterministic
  statistic values against the Go Oracle in addition to series names.
  `PARITY_SUBJECT=oracle` is rejected, the `/proc` thread-scaling witness fails rather
  than skipping when `/proc` is unreadable, and `junk_never_panics` asserts bounded,
  non-metric decoding. Status and proof claims are unchanged.
- Local test prerequisites are documented in `README.md` (pinned Go oracle build
  and `PARITY_SUBJECT`), and parity tests now fail with actionable setup messages
  when the oracle or subject binary is missing (BRO-63).
- VDC scorecard (BRO-49): `api.render` returns from **Partial** to **Tested
  (proof pending)** after the render grid/empty-window/summarize alignment
  against both pinned oracles (`docs/scorecard/capabilities.json` regenerated;
  29 tested, 4 partial, 12 gap, 13 out-of-scope; VDC 2.2%).

### Added

- Internal instrumentation parity: counters, gauges, timers and histograms for
  carbon destinations, the spool and grafanaNet, matching the Oracle's Graphite
  series names, plus the `process.*` and `/proc`-mapped `memory.*` runtime
  series under `carbon-relay-ng.stats.<instance>.` (parity in
  `crates/parity/tests/instrumentation.rs`). Go-runtime GC and graphite
  reporter-internal series are not emitted.
- ClickHouse sink decision: ADR 0006 keeps the relay out of the ClickHouse
  write path (relay → ingest → ClickHouse) and marks relay-direct ClickHouse
  storage as a deliberate exclusion; the PR #42 migration plan is retained as
  design input only.
- Native Prometheus `/metrics` endpoint (with `/health`) enabled by the optional
  `prometheus_addr` setting. Covers accepted/rejected/unroutable points, destination
  delivery, drops, errors, queue and spool depth, connection state, flush latency,
  build info and process memory without changing upstream Graphite counters.
- Readiness endpoint `GET /readyz` on the `prometheus_addr` listener: returns `503` when
  any configured TCP destination is disconnected (connect failure, write/flush failure
  or peer close) and `200` after reconnect; `GET /health` remains liveness-only. Covered
  by `crates/relay/tests/readiness.rs`.
- Linked the stack cutover kit from the README proof wall and callouts: config
  compatibility auditor, Go spool drain/replay guide (ADR 0002), shadow/rollback
  runbook and ClickHouse retention/backfill plan (in `graphite-rs-stack`).
- Compatibility matrix and operational callouts in `README.md`, covering
  supported, parity-tested, deliberately different, out-of-scope and gap areas.
- Versioned drop-in contract (`docs/contract/drop-in.md`) and executable witness
  tests (`crates/parity/tests/drop_in_contract.rs`) for the known gaps: spool
  format refusal, missing pid/admin/HTTP, fail-closed out-of-scope config,
  connection thread scaling and outage burst intake.
- This changelog.

### Changed

- Documented steady, saturated and spooled-outage benchmark baselines against
  the Go Oracle in `README.md`, linking to the benchmark pull request.

Note: the load-test harness and result files live in benchmark PR #37 until it
is merged.

## [0.1.2] - 2026-12-16

### Fixed

- Consistent-hashing ring placement now matches Go when ring keys collide,
  including upload of Go's sort order vectors and 20,000-key parity coverage.

## [0.1.1] - 2026-12-16

### Fixed

- Timestamp conversion now matches Go (`uint32(float64)` edge cases); added
  differential fuzzing across validation settings and UDP input parity.
- Accept `addRoute grafanaNet` init commands and zero `connbuf`/sleep options
  where upstream accepts them.

## [0.1.0] - 2026-12-16

### Added

- Parity release for the ingestion and delivery paths of carbon-relay-ng
  v1.5.22: plaintext (TCP/UDP) and pickle inputs; `sendAllMatch`,
  `sendFirstMatch`, `consistentHashing`, `consistentHashing-v2`, and `grafanaNet`
  routes; carbon destinations; matchers; validation; and `[init] addRoute`
  commands.
- Disk spool with at-least-once redelivery, proven under backend outage and
  `kill -9` recovery.
- Upstream-named Graphite counters; operational CLI (`version`), container
  image, compose smoke test, dependency checks, and CPU benchmark gate.
- Parity harness running the Go Oracle and Rust relay side by side.
