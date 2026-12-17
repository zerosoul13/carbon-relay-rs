# carbon-relay-rs

A Rust drop-in replacement for the ingestion and delivery paths of
[grafana/carbon-relay-ng](https://github.com/grafana/carbon-relay-ng), pinned at
v1.5.22 (`e1c18be`). Status: released; behaviour is compared with that version in CI. Not yet run against real
Grafana Cloud or production traffic, so shadow your Go relay before cutting over. Internal
timers, histograms and meters are not reported to Graphite yet; native Prometheus metrics
are available when `prometheus_addr` is set.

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

## Compatibility matrix

Compared with upstream `carbon-relay-ng` v1.5.22 (`e1c18be`). “Parity tested” means
`crates/parity` runs both binaries side by side and compares the bytes delivered.

| Area | Capability | Go Oracle | Rust relay | Compatibility |
| --- | --- | --- | --- | --- |
| Input | Plaintext over TCP and UDP | Yes | Yes | Parity tested (`routing`, `criteria`, `differential`) |
| Input | Pickle input framing and decoding | Yes | Yes | Parity tested (`pickle`) |
| Input | 64 KiB plaintext line limit; oversized line closes the connection | Yes | Yes | Parity tested (`criteria::input_framing_matches`) |
| Input | Read timeouts (2 min defaults) | Yes | Yes | Implemented; not separately parity-gated |
| Routing | `sendAllMatch`, `sendFirstMatch` | Yes | Yes | Parity tested (`routing`) |
| Routing | `consistentHashing`, `consistentHashing-v2` | Yes | Yes | Parity tested, including collisions (`routing`, `criteria`) |
| Routing | `grafanaNet` route (msgpack/snappy batches, config uploads, sharding, backoff) | Yes | Yes | Parity tested (`grafananet`) |
| Matchers | `prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex` | Yes | Yes | Parity tested, including RE2 and non-UTF-8 (`criteria`) |
| Validation | Legacy `strict`/`medium`/`none`, M20 `medium`/`none`, `validate_order` | Yes | Yes | Parity tested with differential fuzzing (`differential`) |
| Config | TOML keys are case-insensitive | Yes | Yes | Parity tested (`routing`) |
| Config | Variable expansion (`$HOST`, `$GRAFANA_NET_*`; unknown variables stay literal) | Yes | Yes | Unit tested (`config::only_known_variables_expand`) |
| Config | `[init]` `addRoute` commands for supported route types | Yes | Yes | Parity tested (`routing`, `grafananet`) |
| Config | Destination options (`flush`, `reconn`, `connbuf`, `iobuf`, `pickle`, `spool*`, `unspoolsleep`, `spoolsleep`) | Yes | Yes | Supported; `spoolsleep` is accepted and ignored on replay (ADR 0005) |
| Config | `admin_addr`, `http_addr` | Yes | Ignored with a warning | Not provided (ADR 0001) |
| Config | `log_level`, `pid_file`, `max_procs`, `bad_metrics_max_age` | Yes | Accepted and ignored | Gap |
| Destination | Pickle destination encoding | Yes | Yes | Parity tested (`pickle`) |
| Delivery | Reconnect after a backend outage and replay spooled Points | Yes | Yes | Parity tested (`outage`) |
| Delivery | Concurrent peer-close detection and write/flush error accounting | Yes | Yes | Implemented; not separately parity-gated |
| Delivery | Graceful shutdown drains inputs and flushes destinations | Yes | Yes | Parity tested (`outage::termination_right_after_a_burst_loses_nothing`) |
| Spool | Disk-backed outage replay, at-least-once delivery, kill -9 recovery | Yes | Yes | Parity tested (`outage::sink_outage_loses_nothing`, `outage::relay_kill_during_an_outage_loses_nothing`) |
| Spool | On-disk spool format and cross-version migration | `nsqd.DiskQueue` format | Own segment format | Deliberately incompatible (ADR 0002): drain the Go spool before cutover |
| Spool | Burst intake during an outage | 10-slot intake; drops on burst | 10,000-point intake by default; replay never dropped | Deliberate difference (ADR 0005) |
| Instrumentation | Counters reported to Graphite under upstream names | Yes | Yes | Parity tested (`instrumentation`) |
| Instrumentation | Timers, histograms, meters and other gauges | Yes | Not reported yet (two memory gauges only) | Gap |
| Observability | Native Prometheus `/metrics` endpoint | No | Yes, when `prometheus_addr` is set | Additive extension; shared stack metric contract |
| Interfaces | Telnet admin interface and HTTP UI | Yes | Not provided | Out of scope (ADR 0001) |
| Interfaces | Bad-metric retention and inspection | Yes | Not stored (`bad_metrics_max_age` ignored) | Not provided |
| CLI | Config path argument and `version` subcommand | Yes | Yes | Supported |
| CLI | CPU/memory profiling flags and pprof endpoints | Yes | Not provided | Out of scope |
| Features | Aggregation, rewriters, blocklists | Yes | Refused at startup | Out of scope by design (ADR 0001) |
| Features | AMQP input; Kafka, Pub/Sub, CloudWatch routes | Yes | Refused at startup | Out of scope by design (ADR 0001) |
| Features | GrafanaNet `spool=true` | Accepted and ignored | Accepted and ignored | Same as upstream |
| Runtime | Inbound connection concurrency | Goroutine per connection | OS thread per connection | Deliberate difference (ADR 0004) |
| Performance | Steady-load, saturated-throughput and spooled-outage baseline | Reference numbers | Comparison numbers | Saturated throughput 2.67x; CPU per line 54% lower steady, 61% lower saturated, 32% lower outage; peak RSS 95% lower steady, 98% lower saturated, 75% lower outage ([benchmark PR #37](https://github.com/zerosoul13/carbon-relay-rs/pull/37)) |

### Callouts

1. **Drain the Go spool before cutover.** The Rust relay uses a different on-disk
   spool format and refuses to start when it finds an undrained Go spool
   (`docs/adr/0002-new-spool-format.md`).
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
