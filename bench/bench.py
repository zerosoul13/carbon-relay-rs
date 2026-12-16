#!/usr/bin/env python3
"""Throughput, CPU and memory of the Go and Rust relays, alternating runs.

One TCP sender, two consistent-hashing sinks. A run counts only if every line arrives.
"""

import json
import os
import pathlib
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parents[1]
BINARIES = {
    "go": ROOT / "target/oracle/carbon-relay-ng",
    "rust": ROOT / "target/release/carbon-relay",
}
LINES = int(os.environ.get("BENCH_LINES", 2_000_000))
RUNS = int(os.environ.get("BENCH_RUNS", 5))
TICK = os.sysconf("SC_CLK_TCK")


class Sink:
    def __init__(self):
        self.lines = 0
        self.last = 0.0
        self.server = socket.create_server(("127.0.0.1", 0))
        self.port = self.server.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        conn, _ = self.server.accept()
        while chunk := conn.recv(1 << 20):
            self.lines += chunk.count(b"\n")
            self.last = time.monotonic()


def process(pid):
    fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    cpu = (int(fields[11]) + int(fields[12])) / TICK
    status = pathlib.Path(f"/proc/{pid}/status").read_text()
    peak = int(status.split("VmHWM:")[1].split()[0]) / 1024
    return cpu, peak


def run(binary, payload, directory):
    sinks = [Sink(), Sink()]
    with socket.create_server(("127.0.0.1", 0)) as probe:
        listen = probe.getsockname()[1]
    config = pathlib.Path(directory, "bench.ini")
    destinations = ", ".join(
        f'"127.0.0.1:{s.port}:{name} connbuf={LINES} flush=10"' for s, name in zip(sinks, "ab")
    )
    config.write_text(
        f'instance = "bench"\nlisten_addr = "127.0.0.1:{listen}"\nlog_level = "warn"\n'
        f'spool_dir = "{directory}"\npid_file = "{directory}/pid"\nbad_metrics_max_age = "24h"\n'
        f'[[route]]\nkey = "hash"\ntype = "consistentHashing"\ndestinations = [{destinations}]\n'
        '[instrumentation]\ngraphite_addr = ""\ngraphite_interval = 10000\n'
    )
    relay = subprocess.Popen([binary, config], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        time.sleep(1)
        client = socket.create_connection(("127.0.0.1", listen))
        cpu_before, _ = process(relay.pid)
        start = time.monotonic()
        client.sendall(payload)
        client.close()
        while True:
            time.sleep(0.2)
            received = sum(s.lines for s in sinks)
            last = max(s.last for s in sinks)
            if received >= LINES or time.monotonic() - max(last, start) > 5:
                break
        cpu_after, peak = process(relay.pid)
        return {
            "seconds": last - start,
            "delivered": received,
            "cpu_seconds": cpu_after - cpu_before,
            "peak_rss_mb": peak,
        }
    finally:
        relay.kill()
        relay.wait()


def main():
    payload = b"".join(
        b"dc%d.host%d.cpu%d.user %d 1700000000\n" % (i % 3, i % 101, i, i % 97)
        for i in range(LINES)
    )
    results = {name: [] for name in BINARIES}
    print(f"cores={os.cpu_count()} load={os.getloadavg()[0]:.2f} lines={LINES}", file=sys.stderr)
    with tempfile.TemporaryDirectory() as directory:
        for attempt in range(RUNS):
            for name, binary in BINARIES.items():
                result = run(binary, payload, directory)
                results[name].append(result)
                print(attempt, name, json.dumps(result), file=sys.stderr)
    summary = {}
    for name, runs in results.items():
        summary[name] = {
            key: {
                "median": round(statistics.median(r[key] for r in runs), 2),
                "min": round(min(r[key] for r in runs), 2),
                "max": round(max(r[key] for r in runs), 2),
            }
            for key in runs[0]
        }
    print(json.dumps({"lines": LINES, "runs": RUNS, "cores": os.cpu_count(), **summary}, indent=2))
    if any(r["delivered"] != LINES for runs in results.values() for r in runs):
        sys.exit("FAILED: not every line was delivered")
    # CPU time is far steadier than wall time on a shared runner.
    if summary["rust"]["cpu_seconds"]["median"] > summary["go"]["cpu_seconds"]["median"] * 1.5:
        sys.exit("FAILED: the Rust relay uses over 1.5 times the CPU of the Go relay")


if __name__ == "__main__":
    main()
