# carbon-relay-rs

A Rust drop-in replacement for the ingestion and delivery paths of
[grafana/carbon-relay-ng](https://github.com/grafana/carbon-relay-ng), pinned at
v1.5.22 (`e1c18be`). Status: released; behaviour is compared with that version in CI. Not yet run against real
Grafana Cloud or production traffic, so shadow your Go relay before cutting over. Internal
timers, histograms and meters are not reported yet.

## Run

```sh
docker compose up -d --wait   # relay plus two stand-in carbon backends
./deploy/smoke.sh             # outage and kill -9 end to end, then tears down
```

The image takes an upstream `carbon-relay-ng.ini`: `carbon-relay /etc/carbon-relay-ng.ini`.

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

Derived from carbon-relay-ng, Copyright 2012-2020 Grafana Labs, Dieter Plaetinck,
Richard Crowley. See [LICENSE](LICENSE). This project is not affiliated with Grafana Labs.

- Language of the domain: [GLOSSARY.md](GLOSSARY.md)
- Decisions: [docs/adr](docs/adr)
- Work: GitHub issues
