# Verified Drop-in Coverage

One number the team follows for the Graphite modernization: the weighted share of catalogued, in-scope capabilities that are **Proven drop-in**.

## Score — 2.2%

**1** proven of **45** in-scope capabilities (15 out-of-scope capabilities excluded).

Parity diagnostic: **71.1%** of in-scope capabilities are Proven or parity-tested (the drop-in progress that is ahead of the Lean-refinement headline). Recorded as `tested_coverage_diagnostic` in `scorecard.json`.

Baseline date: **2026-12-20**. Weighting: **equal-count (Phase 0): every in-scope capability has weight 1.0; out-of-scope capabilities have weight 0.0 and are excluded from both numerator and denominator**.

Pinned oracle versions:

- **relay**: carbon-relay-ng v1.5.22 (`e1c18be`)
- **cache**: go-carbon v0.19.1 (`9a857e8`)
- **api**: graphite-web (drop-in target) / graphite-api (API subset) v1.1.3 (`00a0e5b`)

## Status counts

| Status | Count | Definition |
| --- | --- | --- |
| Proven drop-in | 1 | implemented + parity-tested + Lean-proven + README-visible |
| Tested (proof pending) | 31 | implemented + parity-tested + README-visible; Lean proof pending |
| Partial | 4 | implemented but missing parity evidence and/or README visibility |
| Gap | 9 | in-scope but not implemented |
| Out of scope | 15 | deliberate non-goal (weight 0, excluded) |

## By component

| Component | In scope | Proven | Tested | Partial | Gap | Out of scope |
| --- | --- | --- | --- | --- | --- | --- |
| relay | 24 | 0 | 19 | 3 | 2 | 10 |
| cache | 16 | 1 | 8 | 1 | 6 | 2 |
| api | 5 | 0 | 4 | 0 | 1 | 3 |

## Movement rules

A capability **counts** as Proven drop-in only when all four gates hold; the scorecard derives status from the gates, so a hand-written status cannot drift:

1. **implemented** — the code path exists and is wired in.
2. **parity_tested** — executable evidence (parity harness, differential fuzz, or oracle-derived unit/conformance test) that behaviour matches the pinned oracle.
3. **lean_proven** — a Lean 4 proof linked to the implementation (refinement), not just a model check.
4. **readme_visible** — the capability appears on the compatibility matrix / README.

> Note: only capabilities with a Lean implementation-refinement proof linked to Rust source hashes count as Proven drop-in. At this snapshot go-carbon-rs has one (`DROP-CFG-02` / `cache.config.write-strategy-rejection`); its other Lean proofs check the contract model only, and the relay has no Lean proofs.

## Capability catalog

| ID | Component | Area | Capability | Status | Evidence |
| --- | --- | --- | --- | --- | --- |
| `relay.input.plaintext-tcp-udp` | relay | Input | Plaintext over TCP and UDP | Tested (proof pending) | parity: routing, criteria, differential |
| `relay.input.pickle-framing` | relay | Input | Pickle input framing and decoding | Tested (proof pending) | parity: pickle |
| `relay.input.line-limit` | relay | Input | 64 KiB plaintext line limit; oversized line closes the connection | Tested (proof pending) | parity: criteria::input_framing_matches |
| `relay.input.read-timeouts` | relay | Input | Read timeouts (2 min defaults) | Partial | implemented; not separately parity-gated |
| `relay.routing.send-all-first` | relay | Routing | sendAllMatch, sendFirstMatch | Tested (proof pending) | parity: routing |
| `relay.routing.consistent-hashing` | relay | Routing | consistentHashing, consistentHashing-v2 | Tested (proof pending) | parity: routing, criteria (collisions) |
| `relay.routing.grafananet` | relay | Routing | grafanaNet route (msgpack/snappy batches, config uploads, sharding, backoff) | Tested (proof pending) | parity: grafananet |
| `relay.matchers.set` | relay | Matchers | prefix, notPrefix, sub, notSub, regex, notRegex | Tested (proof pending) | parity: criteria (RE2, non-UTF-8) |
| `relay.validation.levels` | relay | Validation | Legacy strict/medium/none, M20 medium/none, validate_order | Tested (proof pending) | parity: differential fuzzing |
| `relay.config.case-insensitive` | relay | Config | TOML keys are case-insensitive | Tested (proof pending) | parity: routing |
| `relay.config.var-expansion` | relay | Config | Variable expansion ($HOST, $GRAFANA_NET_*; unknown variables stay literal) | Tested (proof pending) | unit: config::only_known_variables_expand |
| `relay.config.init-addroute` | relay | Config | [init] addRoute commands | Tested (proof pending) | parity: routing, grafananet |
| `relay.config.dest-options` | relay | Config | Destination options (flush, reconn, connbuf, iobuf, pickle, spool*, unspoolsleep, spoolsleep) | Tested (proof pending) | supported; flush/reconn/spool behaviours parity-gated (outage, pickle); spoolsleep accepted+ignored (ADR 0005) |
| `relay.config.inert-fields` | relay | Config | log_level, pid_file, max_procs, bad_metrics_max_age | Gap | parsed but ignored; open gap (contract section 5) |
| `relay.destination.pickle-encoding` | relay | Destination | Pickle destination encoding | Tested (proof pending) | parity: pickle |
| `relay.delivery.reconnect-replay` | relay | Delivery | Reconnect after a backend outage and replay spooled Points | Tested (proof pending) | parity: outage |
| `relay.delivery.peer-close` | relay | Delivery | Concurrent peer-close detection and write/flush error accounting | Partial | implemented; not separately parity-gated |
| `relay.delivery.graceful-shutdown` | relay | Delivery | Graceful shutdown drains inputs and flushes destinations | Tested (proof pending) | parity: outage::termination_right_after_a_burst_loses_nothing |
| `relay.spool.disk-replay` | relay | Spool | Disk-backed outage replay, at-least-once delivery, kill -9 recovery | Tested (proof pending) | parity: outage::sink_outage_loses_nothing, outage::relay_kill_during_an_outage_loses_nothing |
| `relay.spool.format` | relay | Spool | On-disk spool format and cross-version migration | Out of scope | deliberately incompatible (ADR 0002): drain the Go spool before cutover |
| `relay.spool.burst-intake` | relay | Spool | Burst intake during an outage | Out of scope | deliberate difference (ADR 0005) |
| `relay.instrumentation.counters` | relay | Instrumentation | Counters reported to Graphite under upstream names | Tested (proof pending) | parity: instrumentation |
| `relay.instrumentation.timers-histograms` | relay | Instrumentation | Timers, histograms, meters and other gauges | Tested (proof pending) | parity: instrumentation::metric_series_names_match, instrumentation::timer_histogram_values_match (counts and per-report statistics value-checked; timer moving-average rates Rust-native) |
| `relay.observability.prometheus` | relay | Observability | Native Prometheus /metrics endpoint | Out of scope | additive extension; not part of the drop-in claim |
| `relay.storage.clickhouse-sink` | relay | Storage | Relay-direct ClickHouse storage sink | Out of scope | not adopted (ADR 0006): ingest (go-carbon-rs) owns ClickHouse writes |
| `relay.interfaces.admin-http` | relay | Interfaces | Telnet admin interface and HTTP UI | Out of scope | not provided (ADR 0001) |
| `relay.interfaces.bad-metric-store` | relay | Interfaces | Bad-metric retention and inspection | Gap | not stored; bad_metrics_max_age ignored |
| `relay.cli.config-version` | relay | CLI | Config path argument and version subcommand | Partial | supported; not separately parity-gated |
| `relay.cli.profiling` | relay | CLI | CPU/memory profiling flags and pprof endpoints | Out of scope | out of scope |
| `relay.features.aggregation-rewriters-blocklists` | relay | Features | Aggregation, rewriters, blocklists | Out of scope | refused at startup (ADR 0001) |
| `relay.features.amqp-kafka-pubsub-cloudwatch` | relay | Features | AMQP input; Kafka, Pub/Sub, CloudWatch routes | Out of scope | refused at startup (ADR 0001) |
| `relay.features.grafananet-spool` | relay | Features | grafanaNet spool=true | Tested (proof pending) | accepted and ignored; same as upstream |
| `relay.runtime.concurrency` | relay | Runtime | Inbound connection concurrency model | Out of scope | deliberate difference (ADR 0004) |
| `relay.performance.benchmarks` | relay | Performance | Steady/saturated/outage performance baselines | Out of scope | measured separately in bench/; excluded from the drop-in claim |
| `cache.ingest.plaintext` | cache | Ingestion | TCP/UDP plaintext ingestion | Partial | BRO-48 adversarial corpus: metric names with empty dot segments normalize differently from the go-carbon v0.19.1 Whisper path oracle (NUL/over-long name drops fixed); tracked in BRO-51; parity tcp_plaintext_values/udp_plaintext still pass |
| `cache.ingest.pickle` | cache | Ingestion | Pickle protocols 0-5 over the framed listener | Tested (proof pending) | parity: pickle_protocols_0_to_5, pickle_multi_series_and_merges, pickle_strings_and_skips |
| `cache.ingest.alignment-duplicates` | cache | Ingestion | Epoch alignment and duplicate resolution | Tested (proof pending) | parity: tcp_alignment_and_duplicates |
| `cache.ingest.future-timestamp` | cache | Ingestion | Future timestamp within retention is stored and aligned | Tested (proof pending) | parity: tcp_future_timestamp |
| `cache.ingest.tags` | cache | Ingestion | Tag normalization and ordering | Tested (proof pending) | parity: tags_normalization |
| `cache.ingest.invalid-retention` | cache | Ingestion | Invalid input and retention drops produce no stored points | Tested (proof pending) | parity: invalid_inputs_and_retention_drops |
| `cache.storage.schemas` | cache | Storage | storage-schemas.conf retention policy | Tested (proof pending) | parity: retention scenarios; golden-signal storage |
| `cache.storage.aggregation` | cache | Storage | storage-aggregation.conf rollups | Tested (proof pending) | parity: storage_aggregation_rollups (go-carbon-rs parity report, 10/10 in-contract); materialized ClickHouse <table>_rollups; contract DROP-STO-03 v0.2.0; [evidence](https://github.com/zerosoul13/go-carbon-rs/blob/main/README.md#compatibility-matrix-contract-v020) |
| `cache.storage.whisper` | cache | Storage | Whisper on-disk storage | Out of scope | deliberate: ClickHouse ReplacingMergeTree replaces Whisper |
| `cache.input.stream` | cache | Input | Compact binary stream input (autodetect, optional zstd) | Gap | upstream go-carbon feature; not in go-carbon-rs ingestion slice |
| `cache.input.http` | cache | Input | HTTP input | Gap | upstream go-carbon feature; not evidenced |
| `cache.input.kafka` | cache | Input | Apache Kafka input | Gap | upstream go-carbon feature; not evidenced |
| `cache.carbonlink` | cache | API | Carbonlink cache queries from graphite-web | Out of scope | deliberately excluded (go-carbon-rs ADR 0001): graphite-api reads ClickHouse directly; [carbonlink] enabled = true fails startup with carbonlink.enabled |
| `cache.grpc` | cache | API | Carbonlink-like gRPC API | Gap | upstream go-carbon feature; not evidenced |
| `cache.dump-restore` | cache | Ops | USR2 dump/restore of the cache | Gap | upstream go-carbon feature; not evidenced |
| `cache.config-reload` | cache | Ops | HUP config reload (whisper, storage-schemas, storage-aggregation) | Gap | upstream go-carbon feature; not evidenced |
| `cache.config.toml` | cache | Config | Classic go-carbon TOML config (deny_unknown_fields, kebab-case keys) | Tested (proof pending) | go-carbon-rs README; golden-signal config.check |
| `cache.config.write-strategy-rejection` | cache | Config | Unsupported cache write-strategy rejected with required diagnostics (DROP-CFG-02) | Proven drop-in | conformance config-invalid; go-carbon-rs README DROP-CFG-02 Proven drop-in; Lean refines_DROP_CFG_02 in graphite-rs-stack proofs/lean/Refinement/ConfigPolicy.lean with refinement-manifest.json |
| `api.render` | api | Render | /render HTTP API (graphite-web rendering) | Tested (proof pending) | BRO-49 aligned render grid (leading nulls, empty-data-window null series, summarize bucket span) with both pinned oracles; golden-signal render (16/16, graphite-rs-stack) and adversarial corpus pass |
| `api.render-png` | api | Render | Image (PNG) rendering (format=png) | Out of scope | deliberately excluded (graphite-api-rs ADR 0002): graphite-web renders PNGs but graphite-api-rs serves JSON only |
| `api.tags` | api | Render | Tagged series rendering | Tested (proof pending) | golden-signal tags (16/16, graphite-rs-stack) |
| `api.metrics-find` | api | Render | /metrics/find | Tested (proof pending) | oracle parity fixture regenerated from pinned graphite-api v1.1.3 (00a0e5b): 62/62 cases pass (cargo test --locked --test find_expand_oracle_parity); additive json/nodelist/msgpack extensions tested separately; contract §6 includes endpoint (BRO-236); golden-signal conformance 16/16 (graphite-rs-stack); Lean refinement proof pending |
| `api.metrics-expand` | api | Render | /metrics/expand | Tested (proof pending) | oracle parity fixture regenerated from pinned graphite-api v1.1.3 (00a0e5b): 62/62 cases pass (cargo test --locked --test find_expand_oracle_parity); contract §6 includes endpoint (BRO-236); golden-signal conformance 16/16 (graphite-rs-stack); Lean refinement proof pending |
| `api.functions` | api | Render | Graphite-web function library | Gap | upstream function library; not evidenced |
| `api.finders` | api | Storage | Finders (Whisper/Carbonlink) | Out of scope | deliberately excluded (graphite-api-rs ADR 0001): graphite-api-rs reads ClickHouse directly through its own storage finder; legacy WhisperFinder/CarbonlinkFinder surfaces are not re-implemented |
| `api.dashboard-events` | api | Render | /dashboard/* and /events/* endpoints | Out of scope | no-ops in graphite-api; excluded |

_Generated by `docs/scorecard/vdc.py` from `docs/scorecard/capabilities.json`. Refresh weekly or on merge._
