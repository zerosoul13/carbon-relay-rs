# Go vs Rust carbon-relay benchmark

Generated 2026-12-17T02:10:15+00:00 from commit `9e4fa755340d121e757e1c57a6a66b1b8c0a6231` (dirty working tree).

Machine: AMD Ryzen 7 5700G with Radeon Graphics, 16 CPUs, kernel 6.18.58.1-microsoft-standard-WSL2, Python 3.14.0.

Both relays received the same CPU budget and config; the load generator ran on separate CPUs. Order of Go/Rust alternated every repeat. Values are median (min–max) over repeats.

## Environment

```text
relay CPUs:     [0, 1]
loadgen CPUs:   [2, 3, 4, 5]
repeats:        3
loadavg start:  [4.52734375, 4.08984375, 4.0595703125]
go: carbon-relay-ng unknown (built with go1.26.12) sha256=c0cac118eaab5982…
rust: carbon-relay-rs 0.1.2 sha256=5a6103de1b2cd55f…
```

## steady

Fixed 50,000 lines/s for 15 s, 4 concurrent TCP senders, 4 consistent-hashing sinks. Measures CPU cost, memory and end-to-end latency while every line is delivered exactly once.

Config: `rate=50000/s, duration=15.0s, senders=4, sinks=4, flush=10ms, connbuf=30000`

Delivery complete for every run: Go=True, Rust=True.

| Metric | Go | Rust | Rust vs Go |
| --- | --- | --- | --- |
| Delivered lines | 750,000 (750,000–750,000) | 750,000 (750,000–750,000) | same |
| Achieved lines/s | 49,928 (49,855–49,930) | 49,926 (49,926–49,930) | -2 |
| CPU seconds | 3.89 (3.76–5.89) | 1.78 (1.53–3.44) | 54.2% lower |
| CPU µs/line | 5.19 (5.01–7.85) | 2.37 (2.04–4.59) | 54.3% lower |
| CPU % of budget | 12.9 (12.5–19.6) | 5.9 (5.1–11.4) | 54.3% lower |
| Peak RSS MB | 153.5 (150.3–158.2) | 8.3 (8.3–8.4) | 94.6% lower |
| Latency p50 ms | 12.24 (8.98–14.08) | 8.98 (8.28–12.14) | 26.6% lower |
| Latency p99 ms | 21.94 (19.75–41.23) | 17.10 (14.41–52.59) | 22.1% lower |
| Latency p99.9 ms | 33.28 (31.20–66.74) | 19.05 (18.09–261.68) | 42.8% lower |

## throughput

Saturated closed-loop load for 10 s: 4 senders continuously write as fast as TCP backpressure allows to 4 consistent-hashing sinks. Measures maximum delivered lines/s under the shared CPU budget.

Config: `duration=10.0s, senders=4, sinks=4, flush=10ms, connbuf=30000`

Delivery complete for every run: Go=True, Rust=True.

| Metric | Go | Rust | Rust vs Go |
| --- | --- | --- | --- |
| Delivered lines | 3,145,680 (2,516,544–3,565,104) | 8,388,480 (6,763,212–10,171,032) | +5,242,800 |
| Throughput lines/s | 307,152 (233,221–345,404) | 819,542 (650,328–999,311) | +512,390 |
| CPU seconds | 19.16 (19.16–19.59) | 19.97 (19.42–20.05) | 4.2% higher |
| CPU µs/line | 6.09 (5.50–7.61) | 2.39 (1.96–2.87) | 60.8% lower |
| CPU % of budget | 93.5 (88.8–94.9) | 97.9 (93.4–98.1) | 4.7% higher |
| Peak RSS MB | 511.3 (418.9–599.4) | 9.7 (9.6–9.8) | 98.1% lower |

## outage

Spooled steady load of 10,000 lines/s for 15 s; one backend is down from 5 s to 8 s. Verifies every line arrives at least once and measures RSS, CPU and drain time.

Config: `rate=10000/s, duration=15.0s, outage=5.0–8.0s, spool=true, reconn=500ms, senders=4, sinks=4, flush=10ms, connbuf=30000`

Delivery complete for every run: Go=False, Rust=True.

| Metric | Go | Rust | Rust vs Go |
| --- | --- | --- | --- |
| Delivered unique lines | 149,994 (149,994–149,997) | 150,000 (150,000–150,000) | +6 |
| Missing lines | 6 (3–6) | 0 (0–0) | -6 (lower is better) |
| Duplicates | 10,991 (10,991–10,991) | 10,991 (10,991–10,991) | same |
| CPU seconds | 2.66 (2.60–2.75) | 1.82 (1.64–1.92) | 31.6% lower |
| CPU µs/line | 17.73 (17.33–18.33) | 12.13 (10.93–12.80) | 31.6% lower |
| CPU % of budget | 7.5 (7.3–7.7) | 6.1 (5.5–6.4) | 18.7% lower |
| Peak RSS MB | 84.3 (75.4–84.9) | 21.2 (20.8–21.4) | 74.9% lower |
| RSS at outage end MB | 60.9 (60.5–61.0) | 14.1 (13.7–14.6) | 76.8% lower |
| Drain after send s | 2.83 (2.73–2.89) | 0.02 (0.02–0.02) | 99.3% lower |
| Restart to complete s | 9.82 (9.72–9.88) | 7.02 (7.01–7.02) | 28.6% lower |

