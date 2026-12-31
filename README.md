# carbon-relay-rs

> **Status: `Partial slice`** — Oracle: `carbon-relay-ng` v`1.5.22` (`e1c18be`). Proof last verified `2026-12-31`. Parity-tested ingestion and delivery slice; Lean implementation-refinement proofs are not started, so no capability is Proven drop-in and remaining surfaces are Partial, Gap, or Out of scope.

A Rust port of the ingestion and delivery paths of
[grafana/carbon-relay-ng](https://github.com/grafana/carbon-relay-ng), pinned at
v1.5.22 (`e1c18be`), for the Brownfield Graphite stack. Behaviour is compared with
the pinned Go oracle by parity tests in CI, but the Lean 4 implementation-refinement
proofs required for **Proven drop-in** are planned and not yet written
(`docs/plan/lean-drop-in-proofs.md`, issue #40), and named gaps remain listed below.
Not yet run against real Grafana Cloud or production traffic, so shadow your Go relay
before cutting over. Timer, histogram and gauge series names match the Go Oracle, and
timer/histogram per-report statistics follow go-metrics' `WindowSample` window and
formulas (timer moving-average rates remain Rust-native); the Go-runtime GC series are
not emitted. Native Prometheus metrics are available when `prometheus_addr` is set.

### Proof status vocabulary

Shared across the Brownfield component READMEs (README Proof Wall standard, BRO-10):

| Status | Meaning |
| --- | --- |
| **Proven drop-in** | Behaves as the pinned oracle does, backed by parity/conformance evidence **and** a Lean 4 implementation-refinement proof linking the Rust code to the contract model. |
| **Tested (proof pending)** | Parity/conformance evidence shows behaviour matches the pinned oracle; the Lean implementation-refinement proof is absent or partial. Model-only Lean is noted "model scope only". |
| **Partial** | Only part of the capability is implemented or matches, or evidence covers only a subset; open, tracked for closure. |
| **Gap** | In-contract capability that is missing or mismatched; open, tracked for closure. |
| **Out of scope** | Deliberately excluded from the drop-in claim, documented in an ADR or the drop-in contract §2. |

No row in this repository is currently **Proven drop-in**.

## Run

```sh
docker compose up -d --wait   # relay plus two stand-in carbon backends
./deploy/smoke.sh             # outage and kill -9 end to end, then tears down
```

The image takes an upstream `carbon-relay-ng.ini`: `carbon-relay /etc/carbon-relay-ng.ini`.

## Testing

The full suite includes black-box parity tests (`crates/parity`) that run the pinned
Go relay (`carbon-relay-ng` v1.5.22, `e1c18be`) side by side with the Rust relay.
Local prerequisites match CI:

- Rust 1.95.0 via `rustup` (selected automatically by `rust-toolchain.toml`).
- Go 1.26.12 or newer on `PATH` (CI sets up Go 1.26; the pinned upstream `go.mod`
  requires `go 1.26.12`). The first oracle build also needs `git` and network access
  to clone `grafana/carbon-relay-ng`.
- `PARITY_SUBJECT`, the path to the Rust relay binary under test. Use an absolute
  path: tests run with their working directory at `crates/parity`, so a `target/...`
  path relative to the repository root will not resolve.

From the repository root:

```sh
./scripts/build-oracle.sh
cargo build --locked --release -p carbon-relay
PARITY_SUBJECT="$PWD/target/release/carbon-relay" cargo test --workspace --locked
```

`./scripts/build-oracle.sh` clones upstream into `upstream/` and builds
`target/oracle/carbon-relay-ng`; it reuses an existing `upstream/` checkout and
checks out commit `e1c18be` before building. CI runs the same prerequisites:
`./scripts/build-oracle.sh`, `cargo build --locked --release -p carbon-relay`, then
`cargo test --locked` with `PARITY_SUBJECT` set to the absolute path of the release
binary. `cargo test --locked` and `cargo test --workspace --locked` are equivalent
because the workspace members are `parity` and `relay`.

`PARITY_SUBJECT=oracle` is rejected with a failure: the subject must be the Rust relay
binary, because comparing the Go oracle with itself cannot test parity.

Unit and relay-endpoint tests that do not use the oracle can run without either
prerequisite:

```sh
cargo test --locked -p carbon-relay
```

The full suite fails fast with an actionable message rather than skipping when
`target/oracle/carbon-relay-ng` or `PARITY_SUBJECT` is missing; a missing prerequisite
is never reported as a passing parity test.

## Monitoring

Set `prometheus_addr = "0.0.0.0:9110"` in the relay config to serve native Prometheus
metrics at `GET /metrics`, a liveness check at `GET /health` (`/healthz` is an alias), and
a readiness probe at `GET /readyz`. The address is optional; leaving it empty keeps the
previous behaviour. Metric names, labels and buckets follow the shared
[metrics contract](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/metrics-contract.md).

```sh
curl -s http://127.0.0.1:9110/metrics
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9110/health
curl -s -w ' HTTP%{http_code}\n' http://127.0.0.1:9110/readyz
```

### Liveness (`/health`) vs readiness (`/readyz`)

- **`GET /health` and `/healthz` are liveness only.** They return `200 ok` while the
  process is serving, even when every destination is down. Use them for restart
  decisions, not to detect delivery outages.
- **`GET /readyz` is readiness.** It returns `200 ok` only when every configured TCP
  destination currently has an open connection
  (`carbon_relay_destination_connected == 1`). If any destination is disconnected —
  initial dial pending or failed (a `connect` error), a write or flush failure, or a peer
  close — it returns `503 Service Unavailable` with a body listing each failing
  destination and reason (`not ready: <destination>: destination disconnected`). It
  returns `200` again once a reconnect succeeds.
- **Spool does not mask an outage.** Points accepted while a destination is down are
  spooled and replayed after reconnect, but `/readyz` stays `503` until the connection is
  back. Spool depth is reported by `carbon_relay_spool_live_depth`; `/readyz` does not
  apply a spool threshold and does not inspect GrafanaNet routes yet. A relay with no
  TCP destinations reports ready while the process serves.
- Compose healthchecks and the stack readiness gate should probe `/readyz` with a
  `start_period` long enough for the first dial, so startup does not flap.

The endpoint reports received, accepted, rejected, unroutable and delivered points,
per-destination drops and errors, destination queue/connection state, spool intake depth,
destination flush latency, build information and process memory. The Graphite
counters, timers, histograms and gauges continue to use upstream names; the Prometheus
endpoint is additive.

## Benchmark

```sh
cargo build --locked --release -p carbon-relay
python3 bench/loadtest.py --runs 3
```

Runs fixed-rate latency, saturated throughput, and spooled-outage scenarios with both
relays under the same CPU budget, then writes `bench/results/latest.md` and `.json`.
See [bench/README.md](bench/README.md) for the methodology.

Before replacing a Go relay, let it drain its disk spool; this one refuses to start on an
undrained one. Out of scope, and refused at startup: aggregations, rewriters, blocklists,
AMQP, and Kafka, Pub/Sub and CloudWatch routes. The admin and HTTP interfaces are ignored.
Use the [cutover kit](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/README.md)
to audit the existing config, drain/replay the Go spool, shadow traffic and plan rollback.

## Verified Drop-in Coverage

The north star for the modernization is **Verified Drop-in Coverage (VDC)**: the
weighted share of catalogued, in-scope capabilities that are Proven drop-in.
**Current (2026-12-20): 2.2%** — 1 proven of 45 in-scope capabilities across the
relay, cache and API replacements (31 tested, 4 partial, 9 gap; 15 out-of-scope
excluded). BRO-47 added `cache.config.write-strategy-rejection` as **Proven
drop-in** with the `go-carbon-rs` `DROP-CFG-02` implementation-refinement proof
(`refines_DROP_CFG_02`, tied to Rust source hashes in
`graphite-rs-stack/proofs/lean/refinement-manifest.json`) and `config-invalid`
conformance. BRO-30 moved `cache.storage.aggregation` from Gap to **Tested
(proof pending)** with the [go-carbon-rs evidence](https://github.com/zerosoul13/go-carbon-rs/blob/main/README.md#compatibility-matrix-contract-v020).
BRO-48 downgraded `api.render` and `cache.ingest.plaintext` to **Partial** after
adversarial divergences tracked in BRO-49/BRO-51; BRO-49 aligned the render
grid, empty-window, and summarize-span behavior with both pinned oracles under
contract v0.3.0, returning `api.render` to **Tested (proof pending)** while
BRO-51 keeps `cache.ingest.plaintext` **Partial**. BRO-236 re-pinned the
graphite-api-rs parity fixture to the canonical `graphite-api` v1.1.3 commit
`00a0e5b` (62/62 cases pass) and contract §6 no longer excludes the
metrics/find APIs, so `api.metrics-find` and `api.metrics-expand` are now
**Tested (proof pending)**; Lean refinement proofs remain pending. BRO-251
recorded two API surfaces as **Out of scope**: `api.finders`
(Whisper/Carbonlink, [graphite-api-rs ADR 0001](docs/adr/api/0001-api-finders-out-of-scope.md))
moved from Gap because graphite-api-rs reads ClickHouse directly through its own
storage finder, and `api.render-png` (PNG image rendering,
[graphite-api-rs ADR 0002](docs/adr/api/0002-api-png-rendering-out-of-scope.md))
was catalogued out of scope because graphite-api-rs serves JSON only.
Oracle citations are derived from `graphite-rs-stack/oracles/pins.json`; CI runs
`python3 docs/scorecard/vdc.py --check --pins .proof-stack/oracles/pins.json` to
fail on scorecard or pin drift.

See [docs/scorecard/scorecard.md](docs/scorecard/scorecard.md) for the full
scorecard, definition and movement rules. Regenerate with
`python3 docs/scorecard/vdc.py` (weekly, or on merge).

## Compatibility matrix

Compared with upstream `carbon-relay-ng` v1.5.22 (`e1c18be`). This matrix lists
capability rows; the per-clause proof-status table for the relay contract clauses
([`docs/contract/drop-in.md`](docs/contract/drop-in.md)) is
[`docs/proof-status.md`](docs/proof-status.md), checked by CI. “Parity tested” means
`crates/parity` runs both binaries side by side and compares the bytes delivered; parity
is test evidence, not a Lean proof. No clause currently has a Lean implementation-refinement
proof, so no row is **Proven drop-in**.

| Capability | Oracle (pinned version) | Rust | Evidence | Status |
| --- | --- | --- | --- | --- |
| Input: Plaintext over TCP and UDP | Yes | Implemented | Parity tests [`routing`](crates/parity/tests/routing.rs), [`criteria`](crates/parity/tests/criteria.rs), [`differential`](crates/parity/tests/differential.rs) | **Tested (proof pending)** |
| Input: Pickle input framing and decoding | Yes | Implemented | Parity test [`pickle`](crates/parity/tests/pickle.rs) | **Tested (proof pending)** |
| Input: 64 KiB plaintext line limit; oversized line closes the connection | Yes | Implemented | Parity test [`criteria::input_framing_matches`](crates/parity/tests/criteria.rs) | **Tested (proof pending)** |
| Input: Read timeouts (2 min defaults) | Yes | Implemented | Not separately parity-gated; tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40) | **Partial** |
| Routing: `sendAllMatch`, `sendFirstMatch` | Yes | Implemented | Parity test [`routing`](crates/parity/tests/routing.rs) | **Tested (proof pending)** |
| Routing: `consistentHashing`, `consistentHashing-v2` | Yes | Implemented | Parity tests [`routing`](crates/parity/tests/routing.rs), [`criteria`](crates/parity/tests/criteria.rs) including collisions | **Tested (proof pending)** |
| Routing: `grafanaNet` route (msgpack/snappy batches, config uploads, sharding, backoff) | Yes | Implemented | Parity test [`grafananet`](crates/parity/tests/grafananet.rs) | **Tested (proof pending)** |
| Matchers: `prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex` | Yes | Implemented | Parity test [`criteria`](crates/parity/tests/criteria.rs), including RE2 and non-UTF-8 | **Tested (proof pending)** |
| Validation: Legacy `strict`/`medium`/`none`, M20 `medium`/`none`, `validate_order` | Yes | Implemented | Parity test [`differential`](crates/parity/tests/differential.rs) with differential fuzzing | **Tested (proof pending)** |
| Config: TOML keys are case-insensitive | Yes | Implemented | Parity test [`routing`](crates/parity/tests/routing.rs) | **Tested (proof pending)** |
| Config: Variable expansion (`$HOST`, `$GRAFANA_NET_*`; unknown variables stay literal) | Yes | Implemented | Unit test [`config::only_known_variables_expand`](crates/relay/src/config.rs); not parity-gated | **Tested (proof pending)** |
| Config: `[init]` `addRoute` commands for supported route types | Yes | Implemented | Parity tests [`routing`](crates/parity/tests/routing.rs), [`grafananet`](crates/parity/tests/grafananet.rs) | **Tested (proof pending)** |
| Config: Destination options (`flush`, `reconn`, `connbuf`, `iobuf`, `pickle`, `spool*`, `unspoolsleep`, `spoolsleep`) | Yes | Implemented | Parity gates for flush/reconnect/spool ([`outage`](crates/parity/tests/outage.rs), [`pickle`](crates/parity/tests/pickle.rs)); `spoolsleep` accepted and ignored ([ADR 0005](docs/adr/0005-spool-intake-does-not-drop-bursts.md)); BRO-48 adversarial corpus confirms startup accept/reject parity, including rejecting empty destination matcher values (`prefix=`) and accepting zero numeric options where upstream does | **Tested (proof pending)** |
| Config: `admin_addr`, `http_addr` | Yes | Ignored with a warning | Not provided ([ADR 0001](docs/adr/0001-drop-in-replacement-proven-against-the-oracle.md), [contract §2](docs/contract/drop-in.md#2-exclusions)) | **Out of scope** |
| Config: `log_level`, `pid_file`, `max_procs`, `bad_metrics_max_age` | Yes | Accepted and ignored | Parsed without effect; open gap tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40) | **Gap** |
| Destination: Pickle destination encoding | Yes | Implemented | Parity test [`pickle`](crates/parity/tests/pickle.rs) | **Tested (proof pending)** |
| Delivery: Reconnect after a backend outage and replay spooled Points | Yes | Implemented | Parity test [`outage`](crates/parity/tests/outage.rs) | **Tested (proof pending)** |
| Delivery: Concurrent peer-close detection and write/flush error accounting | Yes | Implemented | Not separately parity-gated; tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40) | **Partial** |
| Delivery: Graceful shutdown drains inputs and flushes destinations | Yes | Implemented | Parity test [`outage::termination_right_after_a_burst_loses_nothing`](crates/parity/tests/outage.rs) | **Tested (proof pending)** |
| Spool: Disk-backed outage replay, at-least-once delivery, kill -9 recovery | Yes | Implemented | Parity tests [`outage::sink_outage_loses_nothing`](crates/parity/tests/outage.rs), [`outage::relay_kill_during_an_outage_loses_nothing`](crates/parity/tests/outage.rs) | **Tested (proof pending)** |
| Spool: On-disk spool format and cross-version migration | `nsqd.DiskQueue` format | Own segment format | Deliberately incompatible ([ADR 0002](docs/adr/0002-new-spool-format.md), [contract §2](docs/contract/drop-in.md#2-exclusions)); drain the Go spool before cutover | **Out of scope** |
| Spool: Burst intake during an outage | 10-slot intake; drops on burst | 10,000-point intake by default; replay never dropped | Deliberate difference ([ADR 0005](docs/adr/0005-spool-intake-does-not-drop-bursts.md), [contract §2](docs/contract/drop-in.md#2-exclusions)) | **Out of scope** |
| Instrumentation: Counters reported to Graphite under upstream names | Yes | Implemented | Parity test [`instrumentation`](crates/parity/tests/instrumentation.rs) | **Tested (proof pending)** |
| Instrumentation: Timers, histograms, meters and other gauges | Yes | Implemented | Parity tests [`instrumentation::metric_series_names_match`](crates/parity/tests/instrumentation.rs) and [`instrumentation::timer_histogram_values_match`](crates/parity/tests/instrumentation.rs) compare the full series-name set plus timer/histogram counts and statistic values against the Go Oracle: per-report `WindowSample` windows, population std, interpolated percentiles; deterministic byte-size histogram statistics are exact and wall-clock timer statistics are checked structurally/by invariants. Timer moving-average rates remain Rust-native (invariant/unit checked), percentiles use a 1028-sample per-window reservoir, and the overflow-flush timer stays at zero | **Tested (proof pending)** |
| Instrumentation: Go runtime GC and graphite reporter-internal series | Yes | Not reported | No Go runtime; `process.*` and `/proc`-mapped `memory.*` series are reported instead (`instrumentation::runtime_series_match`); excluded by [contract §2](docs/contract/drop-in.md#2-exclusions) | **Out of scope** |
| Observability: Native Prometheus `/metrics`, `/health` and `/readyz` endpoints | No | Implemented when `prometheus_addr` is set | Additive — not oracle parity; shared metrics contract; tests [`metrics_endpoint_reports_pipeline_counters`](crates/relay/tests/prometheus.rs), [`readyz_fails_while_destination_is_down_and_recovers_on_reconnect`](crates/relay/tests/readiness.rs) | **Tested (proof pending)** |
| Interfaces: Telnet admin interface and HTTP UI | Yes | Not provided | [ADR 0001](docs/adr/0001-drop-in-replacement-proven-against-the-oracle.md), [contract §2](docs/contract/drop-in.md#2-exclusions) | **Out of scope** |
| Interfaces: Bad-metric retention and inspection | Yes | Not stored (`bad_metrics_max_age` ignored) | Open gap tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40); witness [`witness_pid_file_and_admin_http_are_missing_in_rust`](crates/parity/tests/drop_in_contract.rs) | **Gap** |
| CLI: Config path argument and `version` subcommand | Yes | Implemented | Not separately parity-gated; tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40) | **Partial** |
| CLI: CPU/memory profiling flags and pprof endpoints | Yes | Not provided | Excluded by [contract §2](docs/contract/drop-in.md#2-exclusions) | **Out of scope** |
| Features: Aggregation, rewriters, blocklists | Yes | Refused at startup | Out of scope by design ([ADR 0001](docs/adr/0001-drop-in-replacement-proven-against-the-oracle.md), [contract §2](docs/contract/drop-in.md#2-exclusions)) | **Out of scope** |
| Features: AMQP input; Kafka, Pub/Sub, CloudWatch routes | Yes | Refused at startup | Out of scope by design ([ADR 0001](docs/adr/0001-drop-in-replacement-proven-against-the-oracle.md), [contract §2](docs/contract/drop-in.md#2-exclusions)) | **Out of scope** |
| Features: GrafanaNet `spool=true` | Accepted and ignored | Accepted and ignored | Same as upstream; no dedicated parity/test evidence cited; tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40) | **Partial** |
| Features: Relay-direct ClickHouse storage sink | No (not upstream) | Not provided | Deliberate exclusion ([ADR 0006](docs/adr/0006-relay-delegates-clickhouse-writes-to-ingest.md), [contract §2](docs/contract/drop-in.md#2-exclusions)); the stack path is relay → ingest (go-carbon-rs) → ClickHouse | **Out of scope** |
| Runtime: Inbound connection concurrency | Goroutine per connection | OS thread per connection | Deliberate difference ([ADR 0004](docs/adr/0004-threads-and-bounded-channels.md), [contract §2](docs/contract/drop-in.md#2-exclusions)); witness [`witness_connection_thread_scaling_differs`](crates/parity/tests/drop_in_contract.rs) | **Out of scope** |
| Performance: Steady-load, saturated-throughput and spooled-outage baseline | Reference numbers | Comparison numbers | Measured separately in [`bench/`](bench/README.md) and excluded by [contract §2](docs/contract/drop-in.md#2-exclusions); saturated throughput 2.67x; CPU per line 54% lower steady, 61% lower saturated, 32% lower outage; peak RSS 95% lower steady, 98% lower saturated, 75% lower outage ([benchmark PR #37](https://github.com/zerosoul13/carbon-relay-rs/pull/37)) | **Out of scope** |

### Proof status summary

- **Lean implementation refinement:** not started. `docs/plan/lean-drop-in-proofs.md`
  (issue #40) defines the contract, pure-core model, implementation link, and
  state-machine proof plan; no Lean proofs for the relay exist yet.
- **Executable parity:** `crates/parity` runs the Go oracle and Rust relay side by side
  for the scenarios cited above. Parity tests are evidence, not proof.
- **Open in-contract gaps:** `log_level`, `pid_file`, `max_procs`, `bad_metrics_max_age`,
  bad-metric retention, read-timeout parity, peer-close/error-accounting parity, CLI
  config/version parity, and GrafanaNet `spool=true` parity
  (`docs/contract/drop-in.md` §5, `crates/parity/tests/drop_in_contract.rs`, issue #40).
- **Status:** no clause is **Proven drop-in**; tested surfaces are **Tested (proof
  pending)** or **Partial**, missing surfaces are **Gap**, and contract exclusions are
  **Out of scope**.

### Cutover kit

Before switching an existing Go deployment, use the
[cutover kit](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/README.md):
a checklist plus runnable tools in `graphite-rs-stack` that surface known differences
before traffic moves.

- **Config compatibility auditor** —
  [`scripts/audit_config.py`](https://github.com/zerosoul13/graphite-rs-stack/blob/main/scripts/audit_config.py):
  reads relay TOML, go-carbon TOML and legacy graphite-api YAML/Python configs and
  reports every option as `accepted`, `mapped`, `inert` or `rejected` with named
  errors; exits non-zero on any rejection (including unknown relay options the parser
  would otherwise ignore). Run it on this relay's `deploy/relay.ini` or your own config:
  `python3 scripts/audit_config.py --kind relay /etc/carbon-relay-ng.ini`.
- **Go spool drain/replay** —
  [`scripts/go_spool.py`](https://github.com/zerosoul13/graphite-rs-stack/blob/main/scripts/go_spool.py)
  and the [spool runbook](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/spool-drain-and-replay.md):
  inspect `nsqd.DiskQueue` metadata, drain through Go, or replay the Go spool to a
  Carbon plaintext endpoint before starting this relay (ADR 0002).
- **Shadow and rollback** —
  [dual-run comparison and rollback steps](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/shadow-and-rollback.md):
  what to compare (delivered bytes, counters, outage behavior), pass criteria and the
  reverse switch.
- **ClickHouse retention and backfill** —
  [retention/TTL mapping and backfill plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/clickhouse-retention-backfill.md):
  aligns `storage-schemas.conf`, ClickHouse TTL/rollups and Whisper/Go-spool backfill.

The auditor and spool tools are tested in the stack CI (`scripts/audit_config.py`
against starter configs and fixtures; `tests/test_cutover_audit.py`,
`tests/test_cutover_spool.py`). The spool parser is verified against Go-format
fixtures; a live Go-spool round trip is not yet in CI.

### Callouts

1. **Drain the Go spool before cutover.** The Rust relay uses a different on-disk
   spool format and refuses to start when it finds an undrained Go spool
   (`docs/adr/0002-new-spool-format.md`). Use the
   [spool drain and replay guide](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/cutover/spool-drain-and-replay.md).
2. **Out-of-scope config fails closed.** Aggregation, rewriters, blocklists,
   AMQP, and Kafka/Pub/Sub/CloudWatch routes stop startup with a named error
   instead of being silently ignored.
3. **No admin or HTTP interfaces.** `admin_addr` and `http_addr` are ignored with
   a warning; telnet admin commands and the HTTP UI are unavailable. Use the
   Graphite counters or the optional native Prometheus endpoint for monitoring.
4. **Instrumentation is parity-tested for names and statistics.** Counter names and
   values match upstream; timer, histogram and gauge series names match too. Timer and
   histogram per-report statistics follow go-metrics' `WindowSample` window and
   formulas (min/max/mean, population std, interpolated percentiles): deterministic
   byte-size histogram statistics are exactly value-compared against the Go Oracle and
   wall-clock timer statistics are checked structurally and by invariants. Timer
   moving-average rates remain Rust-native (Go's 5-second meter tick differs), and
   percentiles use a 1028-sample per-window reservoir; the overflow-flush timer stays
   at zero. Go-runtime GC and graphite reporter-internal series are not emitted (there
   is no Go runtime); `process.*` and `/proc`-mapped `memory.*` series are reported
   instead. Native Prometheus histograms and gauges are separate and available when
   `prometheus_addr` is set.
5. **Some settings are accepted but inert.** `log_level`, `pid_file`, `max_procs`,
   and `bad_metrics_max_age` are parsed without effect. CPU pinning via the OS
   still works; `max_procs` does not limit the Rust relay.
6. **Spool behavior differs on purpose.** Delivery is at-least-once and can
   duplicate Points; a `kill -9` loses Points that were in flight and not yet on
   disk. The 10,000-point intake absorbs bursts that upstream's 10-slot intake
   drops (`docs/adr/0005-spool-intake-does-not-drop-bursts.md`).
7. **Upstream bug fixes are intentional.** For example, the GrafanaNet shutdown
   deadlock is not reproduced; the Rust relay drains and returns. The stray `;`
   in GrafanaNet schema lookup *is* reproduced because it changes retention.
8. **CLI parity is narrow.** The config path argument and `version` work;
   upstream profiling flags (`-cpuprofile`, `-enable-pprof`, and related
   options) are not implemented.
9. **Threading differs.** One OS thread handles each inbound connection, and the
   hand-off from the Table to a Destination is buffered (1,024 Points); see
   `docs/adr/0004-threads-and-bounded-channels.md`.
10. **Relay does not write ClickHouse.** The stack path is relay → ingest →
    ClickHouse; schema, batching, retention and deduplication belong to ingest
    (go-carbon-rs). A relay `type = "clickhouse"` route is not provided
    (`docs/adr/0006-relay-delegates-clickhouse-writes-to-ingest.md`).

See [CHANGELOG.md](CHANGELOG.md) for feature and fix history.

Derived from carbon-relay-ng, Copyright 2012-2020 Grafana Labs, Dieter Plaetinck,
Richard Crowley. See [LICENSE](LICENSE). This project is not affiliated with Grafana Labs.

- Language of the domain: [GLOSSARY.md](GLOSSARY.md)
- Decisions: [docs/adr](docs/adr)
- Work: GitHub issues

## Releasing

Component tags (`vMAJOR.MINOR.PATCH`) are gated by the shared
[release gate checklist](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/release-gate.md)
and reusable workflow: `.github/workflows/release.yml` calls
`graphite-rs-stack/.github/workflows/component-release.yml`, which verifies
version/CHANGELOG/stack-pin consistency and runs every proof-bar gate before
publishing release notes (with provenance and known gaps), binaries, SBOM and
the container image. See [CHANGELOG.md](CHANGELOG.md) for the release history.
