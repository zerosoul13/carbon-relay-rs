# Reproducible Go vs Rust load test

`loadtest.py` compares `carbon-relay-ng` (Go, pinned upstream v1.5.22) with
`carbon-relay` (Rust) under the same CPU budget and config.

## Run

```sh
cargo build --locked --release -p carbon-relay
./scripts/build-oracle.sh          # if target/oracle/carbon-relay-ng is absent
python3 bench/loadtest.py --runs 3
```

The suite prints JSON lines to stderr and writes:

- `bench/results/latest.json` — all runs, environment, binary hashes
- `bench/results/latest.md` — side-by-side tables

Options: `--scenarios steady,throughput,outage`, `--runs N`, `--relay-cpus 2`.

## What makes it comparable

- Both binaries run on the same CPU set via `taskset`; Go gets `GOMAXPROCS`
  equal to that set. The Python load generator runs on different CPUs.
- Go and Rust runs alternate order on every repeat.
- Payloads are deterministic and identical for both relays.
- Every scenario checks delivery. Rust must deliver every line or the command
  exits non-zero; observed Go loss is reported, not hidden.
- Sinks and senders use separate threads/processes so a slow sink does not
  serially limit the measurement.

## Scenarios

- `steady`: 50,000 lines/s for 15 s into 4 consistent-hashing sinks, 4 senders.
  Reports achieved throughput, CPU per line, peak RSS, and end-to-end latency
  percentiles.
- `throughput`: 10 s of saturated closed-loop load from 4 senders. Reports
  delivered lines/s and CPU per line under the same two-CPU budget.
- `outage`: 10,000 lines/s for 15 s with spooling enabled; one backend is down
  for 3 s. Reports missing lines, duplicates, RSS, drain time, and CPU.

The `outage` scenario uses defaults close to production (`spoolbuf` is not
overridden). Upstream's spool intake is much smaller than this Relay's, so the
Go relay can drop a few lines during an outage; that is the documented
difference in `docs/adr/0005-spool-intake-does-not-drop-bursts.md`.

For the shorter CI CPU gate, see `bench/bench.py`.
