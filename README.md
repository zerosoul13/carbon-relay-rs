# carbon-relay-rs

A Rust port of the ingestion and delivery paths of
[grafana/carbon-relay-ng](https://github.com/grafana/carbon-relay-ng), pinned at
v1.5.22 (`e1c18be`), for the Brownfield Graphite stack.

**Status: Released — Partial slice, Tested (proof pending); not a proven drop-in replacement.**
Behaviour is compared with the pinned Go oracle by parity tests in CI, but the Lean 4
implementation-refinement proofs required for **Proven drop-in** are planned and not yet
written (`docs/plan/lean-drop-in-proofs.md`, issue #40), and named gaps remain listed
below. Not yet run against real Grafana Cloud or production traffic, so shadow your Go
relay before cutting over. Internal timers, histograms and meters are not reported to
Graphite yet; native Prometheus metrics are available when `prometheus_addr` is set.

### Proof status vocabulary

Shared across the Brownfield component READMEs (README Proof Wall, BRO-10):

| Status | Meaning |
| --- | --- |
| **Proven drop-in** | Pinned-oracle parity/conformance evidence **and** a Lean 4 implementation-refinement proof linking the Rust code to the contract model. |
| **Tested (proof pending)** | Behaviour matches the pinned oracle under recorded parity/conformance or focused tests; the Lean implementation-refinement proof is not yet written. |
| **Partial** | Some cases are tested, with named gaps or limits in the row. |
| **Gap** | Required or claimed behaviour is missing or not verified. |
| **Out of scope** | Explicitly excluded from the drop-in claim (ADR or contract exclusion). |

No row in this repository is currently **Proven drop-in**.

## Run

```sh
docker compose up -d --wait   # relay plus two stand-in carbon backends
./deploy/smoke.sh             # outage and kill -9 end to end, then tears down
```

The image takes an upstream `carbon-relay-ng.ini`: `carbon-relay /etc/carbon-relay-ng.ini`.

## Monitoring

Set `prometheus_addr = "0.0.0.0:9110"` in the relay config to serve native Prometheus
metrics at `GET /metrics` and a liveness check at `GET /health`. The address is optional;
leaving it empty keeps the previous behaviour. Metric names, labels and buckets follow the
shared [metrics contract](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/metrics-contract.md).

```sh
curl -s http://127.0.0.1:9110/metrics
```

The endpoint reports received, accepted, rejected, unroutable and delivered points,
per-destination drops and errors, destination queue/connection state, spool intake depth,
destination flush latency, build information and process memory. The Graphite counters
continue to match upstream names and values; the Prometheus endpoint is additive.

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

## Compatibility matrix

Compared with upstream `carbon-relay-ng` v1.5.22 (`e1c18be`). This is the proof-status
table for the relay contract clauses (`docs/contract/drop-in.md`). “Parity tested” means
`crates/parity` runs both binaries side by side and compares the bytes delivered; parity
is test evidence, not a Lean proof. No clause currently has a Lean implementation-refinement
proof, so no row is **Proven drop-in**.

| Area | Capability | Go Oracle | Rust relay | Status |
| --- | --- | --- | --- | --- |
| Input | Plaintext over TCP and UDP | Yes | Yes | **Tested (proof pending)** — parity (`routing`, `criteria`, `differential`) |
| Input | Pickle input framing and decoding | Yes | Yes | **Tested (proof pending)** — parity (`pickle`) |
| Input | 64 KiB plaintext line limit; oversized line closes the connection | Yes | Yes | **Tested (proof pending)** — parity (`criteria::input_framing_matches`) |
| Input | Read timeouts (2 min defaults) | Yes | Yes | **Partial** — implemented; not separately parity-gated |
| Routing | `sendAllMatch`, `sendFirstMatch` | Yes | Yes | **Tested (proof pending)** — parity (`routing`) |
| Routing | `consistentHashing`, `consistentHashing-v2` | Yes | Yes | **Tested (proof pending)** — parity, including collisions (`routing`, `criteria`) |
| Routing | `grafanaNet` route (msgpack/snappy batches, config uploads, sharding, backoff) | Yes | Yes | **Tested (proof pending)** — parity (`grafananet`) |
| Matchers | `prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex` | Yes | Yes | **Tested (proof pending)** — parity, including RE2 and non-UTF-8 (`criteria`) |
| Validation | Legacy `strict`/`medium`/`none`, M20 `medium`/`none`, `validate_order` | Yes | Yes | **Tested (proof pending)** — parity with differential fuzzing (`differential`) |
| Config | TOML keys are case-insensitive | Yes | Yes | **Tested (proof pending)** — parity (`routing`) |
| Config | Variable expansion (`$HOST`, `$GRAFANA_NET_*`; unknown variables stay literal) | Yes | Yes | **Tested (proof pending)** — unit test (`config::only_known_variables_expand`); not parity-gated |
| Config | `[init]` `addRoute` commands for supported route types | Yes | Yes | **Tested (proof pending)** — parity (`routing`, `grafananet`) |
| Config | Destination options (`flush`, `reconn`, `connbuf`, `iobuf`, `pickle`, `spool*`, `unspoolsleep`, `spoolsleep`) | Yes | Yes | **Partial** — supported; `spoolsleep` is accepted and ignored on replay (ADR 0005) |
| Config | `admin_addr`, `http_addr` | Yes | Ignored with a warning | **Out of scope** — not provided (ADR 0001) |
| Config | `log_level`, `pid_file`, `max_procs`, `bad_metrics_max_age` | Yes | Accepted and ignored | **Gap** — parsed without effect |
| Destination | Pickle destination encoding | Yes | Yes | **Tested (proof pending)** — parity (`pickle`) |
| Delivery | Reconnect after a backend outage and replay spooled Points | Yes | Yes | **Tested (proof pending)** — parity (`outage`) |
| Delivery | Concurrent peer-close detection and write/flush error accounting | Yes | Yes | **Partial** — implemented; not separately parity-gated |
| Delivery | Graceful shutdown drains inputs and flushes destinations | Yes | Yes | **Tested (proof pending)** — parity (`outage::termination_right_after_a_burst_loses_nothing`) |
| Spool | Disk-backed outage replay, at-least-once delivery, kill -9 recovery | Yes | Yes | **Tested (proof pending)** — parity (`outage::sink_outage_loses_nothing`, `outage::relay_kill_during_an_outage_loses_nothing`) |
| Spool | On-disk spool format and cross-version migration | `nsqd.DiskQueue` format | Own segment format | **Out of scope** — deliberately incompatible (ADR 0002); drain the Go spool before cutover |
| Spool | Burst intake during an outage | 10-slot intake; drops on burst | 10,000-point intake by default; replay never dropped | **Out of scope** — deliberate difference (ADR 0005) |
| Instrumentation | Counters reported to Graphite under upstream names | Yes | Yes | **Tested (proof pending)** — parity (`instrumentation`) |
| Instrumentation | Timers, histograms, meters and other gauges | Yes | Not reported yet (two memory gauges only) | **Gap** — not reported to Graphite |
| Observability | Native Prometheus `/metrics` endpoint | No | Yes, when `prometheus_addr` is set | **Out of scope** — additive extension outside the drop-in contract; shared stack metric contract (tested) |
| Interfaces | Telnet admin interface and HTTP UI | Yes | Not provided | **Out of scope** — ADR 0001 |
| Interfaces | Bad-metric retention and inspection | Yes | Not stored (`bad_metrics_max_age` ignored) | **Gap** — not provided |
| CLI | Config path argument and `version` subcommand | Yes | Yes | **Partial** — works; no dedicated parity/test evidence cited |
| CLI | CPU/memory profiling flags and pprof endpoints | Yes | Not provided | **Out of scope** |
| Features | Aggregation, rewriters, blocklists | Yes | Refused at startup | **Out of scope** — by design (ADR 0001) |
| Features | AMQP input; Kafka, Pub/Sub, CloudWatch routes | Yes | Refused at startup | **Out of scope** — by design (ADR 0001) |
| Features | GrafanaNet `spool=true` | Accepted and ignored | Accepted and ignored | **Partial** — same as upstream; no dedicated test cited |
| Runtime | Inbound connection concurrency | Goroutine per connection | OS thread per connection | **Out of scope** — deliberate difference (ADR 0004) |
| Performance | Steady-load, saturated-throughput and spooled-outage baseline | Reference numbers | Comparison numbers | **Out of scope** — benchmarked separately; saturated throughput 2.67x; CPU per line 54% lower steady, 61% lower saturated, 32% lower outage; peak RSS 95% lower steady, 98% lower saturated, 75% lower outage ([benchmark PR #37](https://github.com/zerosoul13/carbon-relay-rs/pull/37)) |

### Proof status summary

- **Lean implementation refinement:** not started. `docs/plan/lean-drop-in-proofs.md`
  (issue #40) defines the contract, pure-core model, implementation link, and
  state-machine proof plan; no Lean proofs for the relay exist yet.
- **Executable parity:** `crates/parity` runs the Go oracle and Rust relay side by side
  for the scenarios cited above. Parity tests are evidence, not proof.
- **Open in-contract gaps:** `log_level`, `pid_file`, `max_procs`, `bad_metrics_max_age`,
  read-timeout parity, peer-close/error-accounting parity, and timers/histograms/gauges
  (`docs/contract/drop-in.md` §5 and `crates/parity/tests/drop_in_contract.rs`).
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
4. **Only counters are reported.** Internal timers, histograms, meters, and most
   gauges are not emitted to Graphite yet; counter names and values match upstream.
   Native Prometheus histograms and gauges are separate and available when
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

See [CHANGELOG.md](CHANGELOG.md) for feature and fix history.

Derived from carbon-relay-ng, Copyright 2012-2020 Grafana Labs, Dieter Plaetinck,
Richard Crowley. See [LICENSE](LICENSE). This project is not affiliated with Grafana Labs.

- Language of the domain: [GLOSSARY.md](GLOSSARY.md)
- Decisions: [docs/adr](docs/adr)
- Work: GitHub issues
