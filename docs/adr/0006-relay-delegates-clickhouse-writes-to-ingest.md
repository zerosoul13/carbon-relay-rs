# Relay delegates ClickHouse writes to ingest

Status: Accepted (2026-12-18, BRO-22). Reviewed plan:
[`docs/plan/clickhouse-migration.md`](../plan/clickhouse-migration.md).

The Brownfield stack's data path is `client -> carbon-relay -> ingest ->
ClickHouse` (`graphite-rs-stack` `docs/metrics-contract.md`, `README.md`).
`ingest` runs the `go-carbon-rs` port, which owns the ClickHouse writer: the
`ReplacingMergeTree(received_at)` schema with `FINAL` last-write-wins reads,
batching, `[clickhouse]` settings, retention enforcement from
`storage-schemas.conf`, and ClickHouse write metrics/health. `carbon-relay-rs`
owns Carbon ingestion, validation, routing, delivery, spooling and Graphite
instrumentation parity with `carbon-relay-ng` v1.5.22. It has no ClickHouse
destination upstream, so a `type = "clickhouse"` route would be a new
non-oracle capability.

The migration plan proposed adding a `type = "clickhouse"` route, a RowBinary
HTTP batcher, multi-shard round-robin failover and an OpenMetrics endpoint
directly in the relay. It is not adopted:

- **Single writer.** Two independent writers to the same table would each
  batch, retry and spool Points without observing the other's ordering. With
  `ReplacingMergeTree(received_at)` and `FINAL` last-write-wins, duplicate
  delivery ordering and retention policy would become ambiguous. Ingest already
  implements the writer, its schema and its retention semantics and is pinned
  in the stack compose file.
- **No oracle.** Upstream `carbon-relay-ng` v1.5.22 has no ClickHouse route, so
  row delivery cannot be parity-tested against the Go Oracle. The plan itself
  records that its 10M-scale numbers and ClickHouse behaviour are unproven.
- **Observability is already covered.** The native Prometheus endpoint landed
  separately in PR #45 (`prometheus_addr`, `crates/relay/src/prom.rs`) against
  the shared metrics contract. The plan's PR-03 (`metrics.rs`, `[prometheus]
  listen_addr`, `carbon_relay_ingested_total`/`carbon_relay_batches_total`
  names) is superseded and conflicts with the contract names and labels.
- **Smaller surface.** Keeping relay delivery on Carbon adds no new route type,
  config keys, schema ownership or failure mode; the existing Carbon route and
  spool contract stay the only delivery path.

## Consequences

- Relay-direct ClickHouse storage is a deliberate exclusion in the drop-in
  contract (§2) and the README compatibility matrix; it is not a `Gap` to
  close for drop-in parity.
- The migration plan's PR-01..PR-07 are not scheduled. The plan stays as a
  design input; any future relay-direct storage requirement (for example, a
  measured need to bypass ingest) needs a new ADR that assigns schema,
  retention, deduplication and spool ownership to exactly one service.
- The stack cutover path is unchanged: `carbon-relay-rs` forwards to ingest,
  and ClickHouse retention/backfill planning stays in the stack cutover kit
  (`docs/cutover/clickhouse-retention-backfill.md`).
