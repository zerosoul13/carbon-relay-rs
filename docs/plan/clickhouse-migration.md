# Plan: ClickHouse storage sink

Repo baseline: `carbon-relay-rs` 0.1.2 at `5033086` (`origin/main`).
Status: plan only. Execution starts on the operator's explicit go.

> **Reviewed 2026-12-18 (BRO-22): not adopted.** Relay-direct ClickHouse
> writes are excluded; the stack path keeps `ingest` (go-carbon-rs) as the
> ClickHouse writer. See
> [ADR 0006](../adr/0006-relay-delegates-clickhouse-writes-to-ingest.md). PR-03's
> OpenMetrics listener was superseded by the native Prometheus endpoint (PR #45,
> `prometheus_addr`). This plan remains a design input if relay-direct storage is
> revisited.

## Goal and smallest change

Add a ClickHouse-backed storage path to the existing Rust relay so storage
routing is stateless, batching and backpressure are explicit, and 10M-scale
cost and compatibility are measured against the Go Oracle.

The smallest change that meets it is one new `type = "clickhouse"` route in the
existing `crates/relay` binary. It batches validated Points into RowBinary HTTP
inserts, round-robins across healthy shard URLs, spills to the existing Spool,
exposes OpenMetrics, and ships with parity, chaos and soak harnesses plus a
cutover runbook.

## What the repo already has

- Drop-in plaintext and pickle ingestion with parity tests against the Go
  Oracle (`crates/parity`, ADR 0001).
- `sendAllMatch`, `sendFirstMatch`, `consistentHashing`,
  `consistentHashing-v2`, `grafanaNet` routes (`crates/relay/src/table.rs`,
  `main.rs`).
- Bounded channels, disk Spool with at-least-once replay, and kill -9 recovery
  (`destination.rs`, `spool.rs`, `disk.rs`, ADR 0002, 0004, 0005).
- Graphite counters under upstream names (`stats.rs`).
- Go vs Rust benchmark baseline (`bench/results/latest.md`): Rust saturated
  throughput 2.67x Go, steady CPU 54% lower, steady peak RSS 8.3 MB.
- No ClickHouse sink, no OpenMetrics endpoint, no chaos suite, no 10M-scale
  harness, no migration runbook.

## Design decisions

| Decision | Chosen | Rejected | Reason |
| --- | --- | --- | --- |
| Code layout | New modules in `crates/relay`: `clickhouse.rs`, `metrics.rs`; reuse `spool.rs`, `disk.rs`, `config.rs`, `table.rs` | Five new crates from blueprint section 6 (`relay-core`, `protocol-graphite`, `sink-clickhouse`, `spool-wal`, `bench-harness`) | The binary already owns one pipeline. Splitting before a second binary or external consumer exists adds churn without removing branches (principle-laziness-protocol). |
| ClickHouse storage routing | Round-robin over healthy shard URLs, no series key | Series hashing; least-connections; power-of-two-choices | Blueprint asks to eliminate consistent hashing for storage placement. Round-robin is the smallest stateless policy. Other policies wait for a measured hotspot. |
| Carbon route hashing | Keep `consistentHashing` and `-v2` as is | Replace ring with stateless policy | Existing configs and parity tests depend on the ring (ADR 0001). |
| ClickHouse protocol | HTTP `INSERT INTO db.table FORMAT RowBinary` through existing `ureq` | Native TCP protocol; server `async_insert` only | Relay already depends on `ureq`; relay-side batching by size or time is required by the blueprint. No new dependency. |
| Backpressure and outage | Bounded intake per route, size/time batching, batch spills to the existing `Spool` when every shard is unavailable; replay re-batches | New WAL format; unbounded memory queue; blocking forever on ClickHouse | Reuses ADR 0004 and 0005 semantics. Delivery stays at-least-once. Disk-full and full spool intake are explicit Drop counters. |
| Parser | Keep current parser and validation | Zero-copy parser rewrite in this plan | Parser is parity-proven and already feeds 2.67x Go throughput. Optimize only a measured hotspot (principle-prove-it-works). |
| Fuzzing | Extend seeded `random_lines` differential and property tests in `crates/parity` | Add `cargo-fuzz` or `proptest` now | Existing deterministic fuzzing already covers parsers. Avoid new dependency and lockfile churn unless coverage-guided fuzzing is requested later. |
| Schema | Example `MergeTree` table `(name String, value Float64, timestamp DateTime)` ordered by `(name, timestamp)`; `GraphiteMergeTree` rollup configuration documented as a deployment option | GraphiteMergeTree in tests from PR-01 | Rollup tuning depends on query workload and belongs with the soak results. RowBinary encoding is the same for both table engines. |
| Observability | New opt-in `[prometheus] listen_addr` endpoint with named OpenMetrics counters and histograms; existing Graphite counters unchanged | Reusing Graphite names only; enabling HTTP listener always | Blueprint asks for Prometheus/OpenMetrics and histograms. ADR 0001 ignores upstream `http_addr`; a new opt-in surface gets its own ADR 0006. |

### ClickHouse route config surface

```toml
[[route]]
key = "clickhouse"
type = "clickhouse"
destinations = ["http://127.0.0.1:8123"]
database = "graphite"
table = "metrics"
flushmaxnum = 100000     # rows; default 100000
flushmaxwait = 500       # ms; default 500
timeout = 10000          # ms per insert; default 10000
sslverify = true         # default true
spool = true             # default true for clickhouse
user = ""                # sent as X-ClickHouse-User when non-empty
password = ""            # sent as X-ClickHouse-Key when non-empty
```

Route matchers (`prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex`)
work the same as on carbon routes. Shards in `destinations` have no per-shard
matchers. Existing `RouteConfig.spool` becomes `Option<bool>`; grafanaNet keeps
its current default `false`, ClickHouse defaults to `true`.

### Prometheus series (PR-03)

`carbon_relay_ingested_total`, `carbon_relay_invalid_total`,
`carbon_relay_unroutable_total`, `carbon_relay_batches_total`,
`carbon_relay_batch_rows_total`, `carbon_relay_batch_bytes_total`,
`carbon_relay_spool_depth`, `carbon_relay_drops_total{reason}`,
`carbon_relay_insert_errors_total`, and histograms
`carbon_relay_batch_flush_seconds` and `carbon_relay_insert_seconds`.

## PR order and dependency graph

Landing order: PR-01, PR-02, PR-03/PR-04, PR-05/PR-06, PR-07.

```
PR-01 (none, from trunk)
  └─ PR-02 (depends on PR-01)
       ├─ PR-03 (depends on PR-02) ── PR-06 (depends on PR-03) ─┐
       └─ PR-04 (depends on PR-02) ── PR-05 (depends on PR-04) ─┴─ PR-07 (depends on PR-03, PR-05, PR-06)
```

- Independent workstreams after PR-02: PR-03 and PR-04 touch disjoint trees
  (`crates/relay` vs `crates/parity`). PR-05 and PR-06 are also disjoint.
- Shared writes serialize through the dependencies: PR-01 and PR-02 both edit
  `crates/relay/src/clickhouse.rs`; PR-03 edits it after PR-02 lands.
- Review-gated before merge: **PR-01, PR-02, PR-03** (config surface, shard
  failover and spool interaction, new HTTP listener).

## PR-01: ClickHouse route with batched RowBinary HTTP inserts and Spool spill

- [ ] Depends on: none. Branch from trunk.
- [ ] Files: `crates/relay/src/clickhouse.rs` (new),
  `crates/relay/src/config.rs`, `crates/relay/src/main.rs`,
  `crates/relay/src/table.rs`, `docs/adr/0006-clickhouse-route.md`,
  `deploy/clickhouse/schema.sql`.
- [ ] Change built:
  - `Policy::ClickHouse(ClickHouse)` in `table.rs`; `ClickHouse::send` takes a
    normalized `Line`, `stop` drains the batch and stops the spool.
  - Route config parsing in `config.rs`: `type = "clickhouse"` fields shown
    above, validation rejects empty `database`/`table`/`destinations` and
    invalid URLs at startup.
  - Sink parses a `Line` into `Row { name, value, timestamp }` and encodes
    RowBinary: `varint len + name bytes`, little-endian `f64`, little-endian
    `u32` timestamp.
  - Batcher flushes on `flushmaxnum` rows or `flushmaxwait`; one HTTP POST per
    batch to `<shard>/` with query
    `INSERT INTO <database>.<table> FORMAT RowBinary`.
  - Failed insert retries once, then spills the batch back as `Line` records to
    the existing `Spool` (one queue per route key). Replay drains the spool and
    re-batches. Spool intake full drops with reason `slow_spool`; write failure
    drops with reason `spool_write`; no silent loss.
  - `deploy/clickhouse/schema.sql` creates the example MergeTree table.
  - ADR 0006 records route config, HTTP RowBinary choice, at-least-once
    semantics and pull-based stateless shard selection.
- [ ] Result you see: a relay with a `type = "clickhouse"` route delivers valid
  Points as rows in a ClickHouse table; an outage spools them and replays them
  when the HTTP endpoint returns.
- [ ] Verification:
  - [ ] Unit: RowBinary golden bytes for ASCII and UTF-8 names, negative and
    NaN values, timestamp boundaries; size flush and time flush; config errors
    for missing database/table/URL; `spool` default true for clickhouse and
    false for grafanaNet.
  - [ ] Live: run relay against a fake ClickHouse HTTP server, send 10,000
    mixed valid/invalid lines, decode RowBinary, assert valid rows equal the
    normalized input and invalid count matches; stop fake server, send another
    1,000 lines, assert spool depth grows and zero `spool_write` drops; restart
    server and assert all rows arrive at least once.
  - [ ] Perf: run `python3 bench/loadtest.py --runs 3 --scenarios steady,outage`
    on trunk first and record Rust steady CPU µs/line, peak RSS and outage
    missing lines. Fail if steady CPU µs/line rises more than 5% over baseline,
    peak RSS rises more than 5%, or outage missing lines is non-zero.

## PR-02: Stateless multi-shard round-robin and failover

- [ ] Depends on: PR-01.
- [ ] Files: `crates/relay/src/clickhouse.rs`,
  `crates/relay/src/config.rs` (destination URL list validation),
  `docs/adr/0006-clickhouse-route.md`.
- [ ] Change built:
  - `Shards` state over `Vec<Node { url, unhealthy_until }>` with an atomic
    round-robin cursor. A shard is skipped while unhealthy; a failed insert
    marks it unhealthy for the configured backoff (`errbackoffmin` style, reuse
    `reconnect` default 10s) and retries the batch on the next healthy shard.
  - No series key is read. Two routes or restarts need no ring state.
  - If every shard is unhealthy, the batch goes to the Spool.
- [ ] Result you see: with two ClickHouse shards and one stopped, traffic keeps
  landing on the healthy shard; after recovery both receive an even split.
- [ ] Verification:
  - [ ] Unit: round-robin order across 3 healthy shards; failed shard skipped
    until its deadline; all-down goes to spool; no hash input in the API.
  - [ ] Live: two fake ClickHouse servers, send 10,000 rows, stop one, send
    10,000 more, assert all rows on surviving server; restart stopped server,
    send 10,000 more, assert 45% to 55% split and every row present at least
    once.
  - [ ] Perf: baseline is PR-01's recorded steady CPU µs/line, peak RSS and
    outage missing lines. Fail if steady CPU µs/line rises more than 5% over
    PR-01, peak RSS rises more than 10%, or any row is missing after failover
    recovery.

## PR-03: OpenMetrics endpoint and histograms

- [ ] Depends on: PR-02.
- [ ] Files: `crates/relay/src/metrics.rs` (new),
  `crates/relay/src/config.rs`, `crates/relay/src/main.rs`,
  `crates/relay/src/table.rs`, `crates/relay/src/clickhouse.rs`,
  `crates/relay/src/stats.rs`, `crates/relay/src/spool.rs`,
  `docs/adr/0006-clickhouse-route.md`.
- [ ] Change built:
  - `[prometheus] listen_addr = ""` (disabled when empty). GET `/metrics`
    returns OpenMetrics text with the series listed above.
  - Registry in `metrics.rs` holds counters, gauges and histograms; existing
    `stats.rs` Graphite reporting and names stay untouched.
  - Ingest counters wired in `Table`; batch and insert counters plus histograms
    in `clickhouse.rs`; spool depth gauge from the spool worker.
- [ ] Result you see: `curl http://127.0.0.1:9103/metrics` shows ingest, batch,
  spool and insert latency metrics; a ClickHouse outage raises spool depth and
  an HTTP 503 raises insert errors.
- [ ] Verification:
  - [ ] Unit: registry renders names, labels and histogram buckets; endpoint
    returns 404 for other paths; empty `listen_addr` starts no listener.
  - [ ] Live: start relay with `[prometheus] listen_addr` and a fake ClickHouse
    server, send valid, invalid and unroutable lines, scrape `/metrics` and
    assert counter values and histogram observation count; stop the server,
    assert `carbon_relay_spool_depth > 0`; return 503, assert
    `carbon_relay_insert_errors_total` grows.
  - [ ] Perf: baseline is PR-02's recorded steady CPU µs/line and peak RSS. Run
    steady 50,000 lines/s for 15s while scraping `/metrics` every 100ms with
    `curl`. Fail if steady CPU µs/line rises more than 5% over PR-02, peak RSS
    rises more than 10%, or scrape p99 exceeds 100ms.

## PR-04: Differential, property and parser tests for ClickHouse rows

- [ ] Depends on: PR-02.
- [ ] Files: `crates/parity/src/clickhouse.rs` (new),
  `crates/parity/src/lib.rs`, `crates/parity/tests/clickhouse.rs` (new).
- [ ] Change built:
  - Fake ClickHouse HTTP server in `crates/parity/src/clickhouse.rs` that
    accepts `INSERT ... FORMAT RowBinary`, decodes rows, and exposes received
    rows to tests. Reusable by PR-05.
  - Differential test: feed the same `corpus` and `random_lines` seeds through
    the Go Oracle to a carbon sink and through the Rust relay to the ClickHouse
    fake; assert accepted/rejected counts match and each delivered normalized
    line equals one decoded row `(name, value, timestamp)`.
  - Property tests over deterministic seeds: healthy downstream loses zero
    valid rows; outage plus replay preserves every unique row at least once;
    malformed plaintext and pickle inputs never panic and never grow memory
    without bound (bounded channel + spool).
  - Fuzz settings run under `FUZZ_ROUNDS` like existing differential test.
- [ ] Result you see: the test suite fails if ClickHouse rows diverge from what
  the Go Oracle delivers or if any valid Point is lost.
- [ ] Verification:
  - [ ] Unit: fake server decodes RowBinary rows it received and rejects other
    content types or paths; row equality check detects a changed name, value or
    timestamp.
  - [ ] Live: `PARITY_SUBJECT=target/release/carbon-relay cargo test --locked`
    runs the new tests and the existing parity suite; new tests fail when the
    batch encoder is deliberately mutated to swap two columns.
  - [ ] Perf: record `cargo test --locked` wall time on trunk first. Fail if
    the suite exceeds 2x that baseline or the CI 30-minute job limit.

## PR-05: Fault-injection and chaos tests

- [ ] Depends on: PR-04.
- [ ] Files: `crates/parity/src/clickhouse.rs` (fault modes),
  `crates/parity/tests/chaos.rs` (new).
- [ ] Change built:
  - Fake ClickHouse fault switches: stall response past timeout, HTTP 503,
    connection reset mid-body, accept then close, slow drain.
  - Disk-full simulation through `ulimit -f` on the relay child and
    `spoolmaxbytesperfile=4096` (smallest existing config knob), asserting
    spool write failures increment drops with reason `spool_write`.
  - 5x cardinality spike scenario in the load sender.
  - Test assertions: relay RSS bounded under compose relay limit 256 MB, drops
    only under explicit reasons, full recovery after faults clear.
- [ ] Result you see: chaos suite proves no unbounded memory and no uncounted
  loss while ClickHouse stalls, errors, resets, fills the spool disk, or traffic
  spikes 5x.
- [ ] Verification:
  - [ ] Unit: fault mode server serves each injected behavior on demand; drop
    accounting parser sums delivered plus counted drops.
  - [ ] Live: run each fault mode for 10s at 10,000 lines/s, clear the fault,
    wait for drain; assert every sent line is either delivered or counted under
    one drop reason, and after recovery every spooled line arrives.
  - [ ] Perf: baseline is PR-02's peak RSS under steady 50,000 lines/s. Fail if
    peak RSS during chaos exceeds 256 MB or 3x PR-02 baseline (whichever is
    lower), or any line is unaccounted for after recovery.

## PR-06: 10M-scale soak, cost harness and ClickHouse compose service

- [ ] Depends on: PR-03.
- [ ] Files: `bench/clickhouse_loadtest.py` (new), `compose.yaml` (ClickHouse
  service under profile `clickhouse`), `deploy/clickhouse/config.xml` (or
  equivalent), `deploy/relay-clickhouse.ini`, `bench/README.md`,
  `bench/results/clickhouse-latest.md` and `.json` (generated).
- [ ] Change built:
  - Load generator options: `--active-series`, `--interval`, `--churn`,
    `--protocol plaintext|pickle|mixed`, `--rate`, `--duration`; parameterizes
    both active series and samples/min. Reports throughput lines/s and MB/s,
    relay CPU, peak RSS, open file descriptors, relay ingest latency p50/p95/p99,
    ClickHouse active parts from `system.parts`, storage bytes per sample after
    compression, and estimated monthly cost per 1M metrics with documented unit
    price inputs.
  - ClickHouse service behind compose profile so default `docker compose` smoke
    test stays unchanged; schema loaded from `deploy/clickhouse/schema.sql`.
  - `deploy/relay-clickhouse.ini` is the example ClickHouse route config.
- [ ] Result you see: one command writes
  `bench/results/clickhouse-latest.md` and `.json` with the blueprint's section
  4.4 measurements for a chosen 10M parameterization.
- [ ] Verification:
  - [ ] Unit: load generator series/churn arithmetic and cost formula tested
    with deterministic seeds; report JSON schema check.
  - [ ] Live: `docker compose --profile clickhouse up -d --wait`, run the
    harness for 5 minutes at 100k rows/s, query ClickHouse `count()` and assert
    it equals rows sent; query `system.parts` and assert the report includes
    active part count and bytes per sample.
  - [ ] Perf: run the parameterized 10M scenario for 30 minutes after measuring
    trunk `bench/loadtest.py` baseline first. Fail if any sent line is missing,
    RSS at minute 30 is more than 10% above RSS at minute 5, ClickHouse active
    parts exceed 300, or the report omits any section 4.4 metric.

## PR-07: Migration runbook and compatibility docs

- [ ] Depends on: PR-03, PR-05, PR-06.
- [ ] Files: `docs/clickhouse-migration.md` (new), `README.md`,
  `CHANGELOG.md`, `docs/adr/0006-clickhouse-route.md` (final status).
- [ ] Change built:
  - Runbook phases: Phase 1 dual-write (keep existing carbon routes, add a
    matching `clickhouse` route), Phase 2 parity checks over several days
    (ingested counts, drop and error rates, query latency), Phase 3 read
    cutover then staged primary cutover with rollback switch.
  - Document exact pipeline order for this relay: validation, optional order
    check, matcher routing, then sink; blocklists, rewriters and aggregation
    remain refused at startup (ADR 0001). Stateless ClickHouse shard selection
    is the intentional difference from consistent hashing.
  - Add ClickHouse route and Prometheus rows to the compatibility matrix and
    callouts, update CHANGELOG.
- [ ] Result you see: an operator can follow the runbook to shadow traffic into
  ClickHouse and roll back to the existing carbon path.
- [ ] Verification:
  - [ ] Unit: markdown links and referenced config keys exist in the repo;
    config snippets parse with the relay's config parser.
  - [ ] Live: on a compose stack with the ClickHouse profile and two carbon
    stand-in sinks, run the documented dual-write config, send a fixed corpus,
    assert carbon sinks and ClickHouse hold the same rows; run the documented
    rollback config, assert delivery continues to carbon sinks with ClickHouse
    route removed.
  - [ ] Perf: n/a, documentation only.

## What stays unproven in this plan

- No ClickHouse image exists locally yet (`docker image inspect
  clickhouse/clickhouse-server:latest` failed). Compose pull and schema load are
  unverified until PR-01 or PR-06 execution.
- The 10M-scale numbers are targets, not measurements. PR-06 must record the
  trunk baseline and the machine profile before setting pass/fail thresholds.
- Whether one relay instance sustains a chosen 10M active-series rate on the
  test machine is unknown; the harness parameterizes series count and sample
  interval so both interpretations from the blueprint can be measured.
- ClickHouse credentials, TLS verification against a real HTTPS endpoint, and
  rollup tuning for GraphiteMergeTree are not exercised by the fake servers.
- Coverage-guided fuzzing with cargo-fuzz is not in this plan. Seeded
  differential and property tests cover the stated invariants.
- The five-crate split from blueprint section 6 is deferred. Modules inside the
  existing binary are the chosen boundary until a second binary needs them.
