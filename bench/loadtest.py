#!/usr/bin/env python3
"""Reproducible Go vs Rust carbon-relay load test suite.

Every relay runs with the same CPU budget (pinned with taskset) and the same
config. The load generator runs on separate CPUs, uses deterministic payloads,
alternates Go/Rust run order, checks delivery, and writes JSON + Markdown.

Scenarios:
  steady      fixed offered rate, measures CPU, memory and end-to-end latency
  throughput  saturated closed-loop senders, measures max delivered lines/s
  outage      spooled steady load with one backend down, verifies no loss

Both relays are pinned to the same CPUs; Go gets GOMAXPROCS equal to that CPU
count, Rust is constrained by the same affinity mask. The load generator gets
its own disjoint CPUs.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import pathlib
import platform
import shutil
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

LINE_FMT = b"bench.series.%09d %03d 1700000000\n"
LINE_BYTES = len(LINE_FMT % (0, 0))
PREFIX_LEN = len(b"bench.series.")
SEQ_SLICE = slice(PREFIX_LEN, PREFIX_LEN + 9)
assert LINE_BYTES == 38 and SEQ_SLICE == slice(13, 22)
CHUNK_LINES = 26_214
CHUNK_BYTES = CHUNK_LINES * LINE_BYTES
TICK = os.sysconf("SC_CLK_TCK")

SCENARIOS = {
    "steady": {
        "rate": 50_000,
        "duration": 15.0,
        "senders": 4,
        "sinks": 4,
        "flush_ms": 10,
        "connbuf": 30_000,
        "spool": False,
        "timeout": 20.0,
    },
    "throughput": {
        "duration": 10.0,
        "senders": 4,
        "sinks": 4,
        "flush_ms": 10,
        "connbuf": 30_000,
        "spool": False,
        "timeout": 60.0,
    },
    "outage": {
        "rate": 10_000,
        "duration": 15.0,
        "outage_start": 5.0,
        "outage_end": 8.0,
        "senders": 4,
        "sinks": 4,
        "flush_ms": 10,
        "connbuf": 30_000,
        "spool": True,
        "reconn_ms": 500,
        "timeout": 120.0,
    },
}


def sleep_until(target: float) -> None:
    while True:
        delay = target - time.monotonic()
        if delay <= 0:
            return
        time.sleep(min(delay, 0.05))


def proc_metrics(pid: int) -> tuple[float, float, float]:
    """Return (CPU seconds, VmHWM MB, VmRSS MB) for a live process."""
    fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    cpu = (int(fields[11]) + int(fields[12])) / TICK
    status = pathlib.Path(f"/proc/{pid}/status").read_text()
    peak = int(status.split("VmHWM:")[1].split()[0]) / 1024
    rss = int(status.split("VmRSS:")[1].split()[0]) / 1024
    return cpu, peak, rss


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def log_tail(path: pathlib.Path) -> str:
    try:
        text = path.read_text(errors="replace")
    except OSError:
        return ""
    return text[-3000:]


class ConnState:
    __slots__ = ("lines", "delivered", "duplicates", "latencies", "last_recv")

    def __init__(self) -> None:
        self.lines = 0
        self.delivered = 0
        self.duplicates = 0
        self.latencies: list[float] = []
        self.last_recv = 0.0


class Sink:
    """A carbon backend. Counts bytes/lines, or parses sequence IDs for verification."""

    def __init__(
        self,
        *,
        parse: bool,
        seen: bytearray | None = None,
        seen_lock: threading.Lock | None = None,
        sent_at: list[float] | None = None,
    ) -> None:
        self.parse = parse
        self.seen = seen
        self.sent_at = sent_at
        self.seen_lock = seen_lock if seen_lock is not None else threading.Lock()
        self.lock = threading.Lock()
        self.port = 0
        self.server: socket.socket | None = None
        self.accept_thread: threading.Thread | None = None
        self.states: list[ConnState] = []
        self.conns: list[socket.socket] = []
        self.connections = 0
        self.accepted = 0
        self.stopping = True
        self.name = ""

    def start(self) -> None:
        server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("127.0.0.1", self.port))
        self.port = server.getsockname()[1]
        server.listen(64)
        server.settimeout(0.1)
        self.server = server
        self.stopping = False
        self.accept_thread = threading.Thread(
            target=self._accept, args=(server,), daemon=True
        )
        self.accept_thread.start()

    def _accept(self, server: socket.socket) -> None:
        while True:
            try:
                conn, _ = server.accept()
            except socket.timeout:
                if self.stopping:
                    return
                continue
            except OSError:
                return
            if self.stopping:
                conn.close()
                return
            try:
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            except OSError:
                pass
            state = ConnState()
            with self.lock:
                self.accepted += 1
                self.connections += 1
                self.states.append(state)
                self.conns.append(conn)
            threading.Thread(
                target=self._read, args=(conn, state), daemon=True
            ).start()

    def _read(self, conn: socket.socket, state: ConnState) -> None:
        buf = b""
        try:
            while True:
                chunk = conn.recv(1 << 20)
                if not chunk:
                    break
                now = time.monotonic()
                if not self.parse:
                    state.lines += chunk.count(b"\n")
                    state.last_recv = now
                    continue
                buf += chunk
                if b"\n" not in buf:
                    continue
                parts = buf.split(b"\n")
                buf = parts.pop()
                for line in parts:
                    if not line:
                        continue
                    seq = int(line[SEQ_SLICE])
                    with self.seen_lock:
                        if self.seen[seq]:
                            state.duplicates += 1
                        else:
                            self.seen[seq] = 1
                            state.delivered += 1
                            if self.sent_at is not None:
                                state.latencies.append(now - self.sent_at[seq])
                state.lines += len(parts)
                state.last_recv = now
        except OSError:
            pass
        except Exception as exc:  # pragma: no cover - loadgen diagnostics
            print(f"sink {self.name} reader error: {exc!r}", file=sys.stderr)
        finally:
            try:
                conn.close()
            except OSError:
                pass
            with self.lock:
                self.connections = max(0, self.connections - 1)
                if conn in self.conns:
                    self.conns.remove(conn)

    def is_connected(self) -> bool:
        with self.lock:
            return self.connections > 0

    def lines_count(self) -> int:
        with self.lock:
            states = list(self.states)
        return sum(s.lines for s in states)

    def delivered_count(self) -> int:
        with self.lock:
            states = list(self.states)
        return sum(s.delivered for s in states)

    def duplicates_count(self) -> int:
        with self.lock:
            states = list(self.states)
        return sum(s.duplicates for s in states)

    def all_latencies(self) -> list[float]:
        with self.lock:
            states = list(self.states)
        out: list[float] = []
        for state in states:
            out.extend(state.latencies)
        return out

    def last_recv(self) -> float:
        with self.lock:
            states = list(self.states)
        return max((s.last_recv for s in states), default=0.0)

    def stop(self) -> None:
        self.stopping = True
        server, self.server = self.server, None
        if server is not None:
            try:
                server.close()
            except OSError:
                pass
        with self.lock:
            conns = list(self.conns)
            self.conns = []
        for conn in conns:
            try:
                conn.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                conn.close()
            except OSError:
                pass
        thread, self.accept_thread = self.accept_thread, None
        if thread is not None:
            thread.join(timeout=1.0)


def wait_sinks_connected(
    sinks: list[Sink], relay: subprocess.Popen, log_path: pathlib.Path, timeout: float
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if relay.poll() is not None:
            raise RuntimeError(
                f"relay exited during startup with code {relay.returncode}\n"
                f"{log_tail(log_path)}"
            )
        if all(sink.is_connected() for sink in sinks):
            return
        time.sleep(0.02)
    raise RuntimeError(
        "relay did not connect to all sinks during startup\n" + log_tail(log_path)
    )


def wait_delivery(
    sinks: list[Sink],
    target: int,
    timeout: float,
    relay: subprocess.Popen,
    log_path: pathlib.Path,
    parse: bool,
    quiet: float = 3.0,
) -> tuple[bool, float]:
    """Wait for target lines, or until delivery has been quiet for `quiet` seconds.

    Returns (reached_target, last_progress_time). If lines were lost, we stop
    after the quiet window instead of waiting for a timeout that can never pass.
    """
    started = time.monotonic()
    deadline = started + timeout
    last_count = -1
    last_progress = started
    while True:
        count = sum(
            (s.delivered_count if parse else s.lines_count)() for s in sinks
        )
        now = time.monotonic()
        if count >= target:
            return True, now
        if count != last_count:
            last_count = count
            last_progress = now
        if now - last_progress >= quiet or now >= deadline:
            return False, last_progress
        if relay.poll() is not None:
            raise RuntimeError(
                f"relay exited during measurement with code {relay.returncode}\n"
                f"{log_tail(log_path)}"
            )
        time.sleep(0.02)


def build_sender_payloads(params: dict) -> dict:
    rate = params["rate"]
    duration = params["duration"]
    senders = params["senders"]
    total = int(rate * duration)
    ticks = int(round(duration / 0.05))
    per_sender = total // senders
    batch_lines = per_sender // ticks
    if per_sender * senders != total or batch_lines * ticks != per_sender:
        raise ValueError("rate/duration/senders must divide into whole batches")
    payloads = []
    for index in range(senders):
        seq_start = index * per_sender
        payload = b"".join(
            LINE_FMT % (seq_start + j, (seq_start + j) % 1000)
            for j in range(per_sender)
        )
        payloads.append(payload)
    return {
        "total": total,
        "ticks": ticks,
        "per_sender": per_sender,
        "batch_lines": batch_lines,
        "payloads": payloads,
        "dt": 0.05,
    }


def fixed_rate_sender(
    sock: socket.socket,
    payload: bytes,
    *,
    seq_start: int,
    batch_lines: int,
    ticks: int,
    dt: float,
    start_at: float,
    start_event: threading.Event,
    sent_at: list[float],
    result: dict,
) -> None:
    start_event.wait()
    offset = 0
    sent = 0
    try:
        for tick in range(ticks):
            sleep_until(start_at + (tick + 1) * dt)
            now = time.monotonic()
            seq0 = seq_start + tick * batch_lines
            sent_at[seq0 : seq0 + batch_lines] = [now] * batch_lines
            end = offset + batch_lines * LINE_BYTES
            sock.sendall(payload[offset:end])
            offset = end
            sent += batch_lines
    except OSError as exc:
        result["error"] = repr(exc)
    finally:
        try:
            sock.close()
        except OSError:
            pass
    result["sent"] = sent
    result["end"] = time.monotonic()


def saturation_sender(
    sock: socket.socket,
    chunk: bytes,
    *,
    start_at: float,
    start_event: threading.Event,
    stop_event: threading.Event,
    result: dict,
) -> None:
    start_event.wait()
    sleep_until(start_at)
    sent = 0
    try:
        while not stop_event.is_set():
            sock.sendall(chunk)
            sent += CHUNK_LINES
    except OSError as exc:
        result["error"] = repr(exc)
    finally:
        try:
            sock.close()
        except OSError:
            pass
    result["sent"] = sent
    result["end"] = time.monotonic()


def connect_clients(port: int, count: int, timeout: float = 5.0) -> list[socket.socket]:
    clients = []
    deadline = time.monotonic() + timeout
    while len(clients) < count:
        try:
            sock = socket.create_connection(("127.0.0.1", port), timeout=1)
            # Connect quickly, then allow blocking sends under backpressure.
            # A stale 1s connect timeout makes saturated sendall() calls fail spuriously.
            sock.settimeout(30.0)
            try:
                sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            except OSError:
                pass
            clients.append(sock)
        except OSError:
            if time.monotonic() >= deadline:
                for sock in clients:
                    sock.close()
                raise
            time.sleep(0.02)
    return clients


def write_config(
    directory: pathlib.Path,
    listen_port: int,
    sinks: list[Sink],
    params: dict,
) -> pathlib.Path:
    destinations = []
    for index, sink in enumerate(sinks):
        options = f"flush={params['flush_ms']} connbuf={params['connbuf']}"
        if params.get("spool"):
            options += f" spool=true reconn={params['reconn_ms']}"
        destinations.append(f'"127.0.0.1:{sink.port}:s{index} {options}"')
    config = directory / "bench.ini"
    config.write_text(
        f'instance = "bench"\n'
        f'listen_addr = "127.0.0.1:{listen_port}"\n'
        f'log_level = "warn"\n'
        f"spool_dir = {json.dumps(str(directory))}\n"
        f'bad_metrics_max_age = "24h"\n'
        f"[[route]]\n"
        f'key = "hash"\n'
        f'type = "consistentHashing"\n'
        f"destinations = [{', '.join(destinations)}]\n"
        f"[instrumentation]\n"
        f'graphite_addr = ""\n'
        f"graphite_interval = 10000\n"
    )
    return config


def run_once(
    scenario: str,
    relay_name: str,
    binary: pathlib.Path,
    params: dict,
    prepared: dict,
    relay_cpus: list[int],
) -> dict:
    with tempfile.TemporaryDirectory(prefix=f"relaybench-{scenario}-{relay_name}-") as tmp:
        directory = pathlib.Path(tmp)
        log_path = directory / "relay.log"
        log_file = open(log_path, "wb")
        relay: subprocess.Popen | None = None
        sinks: list[Sink] = []
        try:
            parse = scenario in ("steady", "outage")
            seen = bytearray(prepared["total"]) if parse else None
            sent_at = [0.0] * prepared["total"] if scenario == "steady" else None
            seen_lock = threading.Lock()
            sinks = [
                Sink(parse=parse, seen=seen, seen_lock=seen_lock, sent_at=sent_at)
                for _ in range(params["sinks"])
            ]
            for index, sink in enumerate(sinks):
                sink.name = f"s{index}"
                sink.start()

            listen_port = free_port()
            config = write_config(directory, listen_port, sinks, params)
            env = os.environ.copy()
            env.pop("GOMAXPROCS", None)
            if relay_name == "go":
                env["GOMAXPROCS"] = str(len(relay_cpus))
            taskset = shutil.which("taskset")
            if taskset is None:
                raise RuntimeError("taskset is required for reproducible CPU pinning")
            command = [
                taskset,
                "-c",
                ",".join(str(cpu) for cpu in relay_cpus),
                str(binary),
                str(config),
            ]
            relay = subprocess.Popen(
                command,
                stdin=subprocess.DEVNULL,
                stdout=log_file,
                stderr=log_file,
                env=env,
            )
            wait_sinks_connected(sinks, relay, log_path, timeout=10.0)
            time.sleep(0.1)

            if scenario == "steady":
                result = run_steady(
                    relay, sinks, listen_port, prepared, sent_at, relay_cpus,
                    log_path, params,
                )
            elif scenario == "throughput":
                result = run_throughput(
                    relay, sinks, listen_port, prepared, relay_cpus, log_path, params
                )
            elif scenario == "outage":
                result = run_outage(
                    relay, sinks, listen_port, prepared, seen, relay_cpus,
                    log_path, params,
                )
            else:  # pragma: no cover
                raise ValueError(scenario)
            result["relay"] = relay_name
            if not result.get("delivered_all", True):
                result["relay_log_tail"] = log_tail(log_path)[-600:]
            return result
        finally:
            for sink in sinks:
                try:
                    sink.stop()
                except Exception:
                    pass
            if relay is not None:
                if relay.poll() is None:
                    relay.terminate()
                    try:
                        relay.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        relay.kill()
                        relay.wait()
                else:
                    relay.wait()
            log_file.close()


def run_steady(
    relay: subprocess.Popen,
    sinks: list[Sink],
    listen_port: int,
    prepared: dict,
    sent_at: list[float],
    relay_cpus: list[int],
    log_path: pathlib.Path,
    params: dict,
) -> dict:
    senders = params["senders"]
    sockets = connect_clients(listen_port, senders)
    start_event = threading.Event()
    start_at = time.monotonic() + 0.3
    results = [{} for _ in range(senders)]
    threads = []
    per_sender = prepared["per_sender"]
    for index, sock in enumerate(sockets):
        thread = threading.Thread(
            target=fixed_rate_sender,
            args=(sock, prepared["payloads"][index]),
            kwargs={
                "seq_start": index * per_sender,
                "batch_lines": prepared["batch_lines"],
                "ticks": prepared["ticks"],
                "dt": prepared["dt"],
                "start_at": start_at,
                "start_event": start_event,
                "sent_at": sent_at,
                "result": results[index],
            },
            daemon=True,
        )
        threads.append(thread)
        thread.start()
    cpu_before, _, _ = proc_metrics(relay.pid)
    start_event.set()
    for thread in threads:
        thread.join()
    send_end = max(float(r.get("end", time.monotonic())) for r in results)
    for r in results:
        if "error" in r:
            raise RuntimeError(f"sender error: {r['error']}")
    sent = sum(int(r.get("sent", 0)) for r in results)
    total = prepared["total"]
    delivered_ok, finish = wait_delivery(
        sinks, total, params["timeout"], relay, log_path, parse=True
    )
    cpu_after, peak, _ = proc_metrics(relay.pid)
    last = max((sink.last_recv() for sink in sinks), default=0.0)
    wall = max(last, finish) - start_at
    delivered = sum(sink.delivered_count() for sink in sinks)
    duplicates = sum(sink.duplicates_count() for sink in sinks)
    latencies = []
    for sink in sinks:
        latencies.extend(sink.all_latencies())
    latencies.sort()

    def percentile_ms(fraction: float) -> float:
        if not latencies:
            return 0.0
        index = min(len(latencies) - 1, int(fraction * (len(latencies) - 1)))
        return round(latencies[index] * 1000.0, 3)

    cpu_seconds = cpu_after - cpu_before
    metrics_seconds = max(finish - start_at, wall, 1e-9)
    return {
        "sent": sent,
        "delivered": delivered,
        "duplicates": duplicates,
        "missing": total - delivered,
        "delivered_all": bool(delivered_ok and delivered == total and sent == total),
        "offered_lines_per_s": params["rate"],
        "achieved_lines_per_s": round(delivered / wall, 1) if wall > 0 else 0.0,
        "send_window_s": round(send_end - start_at, 3),
        "wall_seconds": round(wall, 3),
        "latency_samples": len(latencies),
        "latency_p50_ms": percentile_ms(0.50),
        "latency_p99_ms": percentile_ms(0.99),
        "latency_p999_ms": percentile_ms(0.999),
        "cpu_seconds": round(cpu_seconds, 3),
        "cpu_us_per_line": round(cpu_seconds * 1e6 / delivered, 3) if delivered else 0.0,
        "cpu_percent_of_budget": round(cpu_seconds / metrics_seconds * 100.0 / len(relay_cpus), 1),
        "peak_rss_mb": round(peak, 1),
    }


def run_throughput(
    relay: subprocess.Popen,
    sinks: list[Sink],
    listen_port: int,
    prepared: dict,
    relay_cpus: list[int],
    log_path: pathlib.Path,
    params: dict,
) -> dict:
    senders = params["senders"]
    sockets = connect_clients(listen_port, senders)
    chunk = prepared["chunk"]
    start_event = threading.Event()
    stop_event = threading.Event()
    start_at = time.monotonic() + 0.3
    results = [{} for _ in range(senders)]
    threads = []
    for index, sock in enumerate(sockets):
        thread = threading.Thread(
            target=saturation_sender,
            args=(sock, chunk),
            kwargs={
                "start_at": start_at,
                "start_event": start_event,
                "stop_event": stop_event,
                "result": results[index],
            },
            daemon=True,
        )
        threads.append(thread)
        thread.start()
    cpu_before, _, _ = proc_metrics(relay.pid)
    start_event.set()
    sleep_until(start_at + params["duration"])
    stop_event.set()
    for thread in threads:
        thread.join()
    send_end = max(float(r.get("end", time.monotonic())) for r in results)
    for r in results:
        if "error" in r:
            raise RuntimeError(f"sender error: {r['error']}")
    sent = sum(int(r.get("sent", 0)) for r in results)
    delivered_ok, finish = wait_delivery(
        sinks, sent, params["timeout"], relay, log_path, parse=False
    )
    cpu_after, peak, _ = proc_metrics(relay.pid)
    last = max((sink.last_recv() for sink in sinks), default=0.0)
    wall = max(last, finish) - start_at
    delivered = sum(sink.lines_count() for sink in sinks)
    cpu_seconds = cpu_after - cpu_before
    return {
        "sent": sent,
        "delivered": delivered,
        "extra": max(0, delivered - sent),
        "missing": max(0, sent - delivered),
        "delivered_all": bool(delivered_ok and delivered == sent),
        "send_window_s": round(send_end - start_at, 3),
        "wall_seconds": round(wall, 3),
        "lines_per_s": round(delivered / wall, 1) if wall > 0 else 0.0,
        "cpu_seconds": round(cpu_seconds, 3),
        "cpu_us_per_line": round(cpu_seconds * 1e6 / delivered, 3) if delivered else 0.0,
        "cpu_percent_of_budget": round(cpu_seconds / max(finish - start_at, wall, 1e-9) * 100.0 / len(relay_cpus), 1),
        "peak_rss_mb": round(peak, 1),
    }


def run_outage(
    relay: subprocess.Popen,
    sinks: list[Sink],
    listen_port: int,
    prepared: dict,
    seen: bytearray | None,
    relay_cpus: list[int],
    log_path: pathlib.Path,
    params: dict,
) -> dict:
    senders = params["senders"]
    assert seen is not None
    down_index = 2
    down_sink = sinks[down_index]
    sockets = connect_clients(listen_port, senders)
    start_event = threading.Event()
    start_at = time.monotonic() + 0.3
    results = [{} for _ in range(senders)]
    threads = []
    per_sender = prepared["per_sender"]
    sent_at = [0.0] * prepared["total"]
    for index, sock in enumerate(sockets):
        thread = threading.Thread(
            target=fixed_rate_sender,
            args=(sock, prepared["payloads"][index]),
            kwargs={
                "seq_start": index * per_sender,
                "batch_lines": prepared["batch_lines"],
                "ticks": prepared["ticks"],
                "dt": prepared["dt"],
                "start_at": start_at,
                "start_event": start_event,
                "sent_at": sent_at,
                "result": results[index],
            },
            daemon=True,
        )
        threads.append(thread)
        thread.start()
    cpu_before, _, _ = proc_metrics(relay.pid)
    start_event.set()

    sleep_until(start_at + params["outage_start"])
    down_sink.stop()
    outage_stopped_at = time.monotonic()
    sleep_until(start_at + params["outage_end"])
    _, _, rss_at_outage_end = proc_metrics(relay.pid)
    down_sink.start()
    restart_at = time.monotonic()
    for thread in threads:
        thread.join()
    send_end = max(float(r.get("end", time.monotonic())) for r in results)
    for r in results:
        if "error" in r:
            raise RuntimeError(f"sender error: {r['error']}")
    sent = sum(int(r.get("sent", 0)) for r in results)
    total = prepared["total"]
    delivered_ok, finish = wait_delivery(
        sinks, total, params["timeout"], relay, log_path, parse=True
    )
    cpu_after, peak, _ = proc_metrics(relay.pid)
    delivered = sum(sink.delivered_count() for sink in sinks)
    duplicates = sum(sink.duplicates_count() for sink in sinks)
    cpu_seconds = cpu_after - cpu_before
    return {
        "sent": sent,
        "delivered_unique": delivered,
        "duplicates": duplicates,
        "missing": total - delivered,
        "delivered_all": bool(delivered_ok and delivered == total and sent == total),
        "offered_lines_per_s": params["rate"],
        "outage_start_s": params["outage_start"],
        "outage_end_s": params["outage_end"],
        "outage_actual_s": round(restart_at - outage_stopped_at, 3),
        "send_window_s": round(send_end - start_at, 3),
        "drain_seconds_after_send": round(max(0.0, finish - send_end), 3),
        "restart_to_complete_seconds": round(max(0.0, finish - restart_at), 3),
        "wait_for_delivery": "complete" if delivered_ok else "quiet_timeout",
        "pending_at_quiet": max(0, total - delivered),
        "cpu_seconds": round(cpu_seconds, 3),
        "cpu_us_per_line": round(cpu_seconds * 1e6 / delivered, 3) if delivered else 0.0,
        "cpu_percent_of_budget": round(cpu_seconds / max(finish - start_at, 1e-9) * 100.0 / len(relay_cpus), 1),
        "peak_rss_mb": round(peak, 1),
        "rss_at_outage_end_mb": round(rss_at_outage_end, 1),
    }


def cpu_sets(requested: int) -> tuple[list[int], list[int]]:
    available = sorted(os.sched_getaffinity(0))
    if len(available) < 2:
        raise RuntimeError(f"need at least 2 CPUs for a meaningful benchmark, have {len(available)}")
    relay_count = min(requested, max(1, len(available) - 2))
    relay = available[:relay_count]
    remaining = available[relay_count:]
    loadgen_count = min(4, len(remaining))
    return relay, remaining[:loadgen_count]


def summarize(runs: list[dict]) -> dict:
    keys = [
        key for key, value in runs[0].items()
        if isinstance(value, (int, float)) and not isinstance(value, bool)
    ]
    summary = {}
    for key in keys:
        values = [float(run[key]) for run in runs]
        summary[key] = {
            "median": round(statistics.median(values), 4),
            "min": round(min(values), 4),
            "max": round(max(values), 4),
            "runs": values,
        }
    bools = [key for key, value in runs[0].items() if isinstance(value, bool)]
    for key in bools:
        summary[key] = all(run[key] for run in runs)
    return summary


def binary_version(binary: pathlib.Path) -> str:
    try:
        out = subprocess.run(
            [str(binary), "version"], capture_output=True, text=True, timeout=5
        )
        return (out.stdout or out.stderr).strip()
    except Exception as exc:  # pragma: no cover - environment diagnostics
        return f"unavailable: {exc}"


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def environment() -> dict:
    cpu_model = ""
    try:
        for line in pathlib.Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    git_commit = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True
    ).stdout.strip()
    git_dirty = bool(
        subprocess.run(
            ["git", "status", "--porcelain"], cwd=ROOT, capture_output=True, text=True
        ).stdout.strip()
    )
    return {
        "generated_at": dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "git_commit": git_commit,
        "git_dirty": git_dirty,
        "loadavg_start": list(os.getloadavg()),
        "binaries": {
            name: {
                "path": str(path.relative_to(ROOT)) if path.is_relative_to(ROOT) else str(path),
                "version": binary_version(path),
                "sha256": sha256(path),
            }
            for name, path in BINARIES.items()
        },
    }


def fmt_median(summary: dict, key: str, decimals: int = 2) -> str:
    item = summary.get(key)
    if not isinstance(item, dict):
        return "—"
    if decimals == 0:
        return f"{item['median']:,.0f} ({item['min']:,.0f}–{item['max']:,.0f})"
    return (
        f"{item['median']:,.{decimals}f} "
        f"({item['min']:,.{decimals}f}–{item['max']:,.{decimals}f})"
    )


def pct_diff(go_med: float, rust_med: float) -> str:
    if go_med == 0:
        return "—"
    change = (rust_med - go_med) / abs(go_med) * 100.0
    if abs(change) < 0.05:
        return "same"
    direction = "lower" if change < 0 else "higher"
    return f"{abs(change):.1f}% {direction}"


def markdown_report(data: dict) -> str:
    env = data["environment"]
    lines = [
        "# Go vs Rust carbon-relay benchmark",
        "",
        f"Generated {env['generated_at']} from commit `{env['git_commit']}`"
        + (" (dirty working tree)" if env["git_dirty"] else "") + ".",
        "",
        "Machine: " + (env["cpu_model"] or "unknown CPU")
        + f", {env['cpu_count']} CPUs, kernel {env['kernel']}, Python {env['python']}.",
        "",
        "Both relays received the same CPU budget and config; the load generator ran on "
        "separate CPUs. Order of Go/Rust alternated every repeat. Values are median "
        "(min–max) over repeats.",
        "",
        "## Environment",
        "",
        "```text",
        f"relay CPUs:     {data['config']['relay_cpus']}",
        f"loadgen CPUs:   {data['config']['loadgen_cpus']}",
        f"repeats:        {data['config']['runs']}",
        f"loadavg start:  {env['loadavg_start']}",
    ]
    for name in ("go", "rust"):
        binary = env["binaries"][name]
        lines.append(f"{name}: {binary['version']} sha256={binary['sha256'][:16]}…")
    lines += ["```", ""]

    for scenario in data["scenarios"]:
        params = scenario["params"]
        result = scenario["results"]
        go = result["go"]["summary"]
        rust = result["rust"]["summary"]
        lines += [
            f"## {scenario['name']}",
            "",
            scenario["description"],
            "",
            f"Config: `{scenario['config_summary']}`",
            "",
        ]
        if scenario["name"] == "steady":
            rows = [
                ("Delivered lines", "delivered", 0),
                ("Achieved lines/s", "achieved_lines_per_s", 0),
                ("CPU seconds", "cpu_seconds", 2),
                ("CPU µs/line", "cpu_us_per_line", 2),
                ("CPU % of budget", "cpu_percent_of_budget", 1),
                ("Peak RSS MB", "peak_rss_mb", 1),
                ("Latency p50 ms", "latency_p50_ms", 2),
                ("Latency p99 ms", "latency_p99_ms", 2),
                ("Latency p99.9 ms", "latency_p999_ms", 2),
            ]
            lower = {"cpu_seconds", "cpu_us_per_line", "cpu_percent_of_budget", "peak_rss_mb", "latency_p50_ms", "latency_p99_ms", "latency_p999_ms", "duplicates"}
            higher = {"delivered", "achieved_lines_per_s"}
        elif scenario["name"] == "throughput":
            rows = [
                ("Delivered lines", "delivered", 0),
                ("Throughput lines/s", "lines_per_s", 0),
                ("CPU seconds", "cpu_seconds", 2),
                ("CPU µs/line", "cpu_us_per_line", 2),
                ("CPU % of budget", "cpu_percent_of_budget", 1),
                ("Peak RSS MB", "peak_rss_mb", 1),
            ]
            lower = {"cpu_seconds", "cpu_us_per_line", "cpu_percent_of_budget", "peak_rss_mb"}
            higher = {"delivered", "lines_per_s"}
        else:
            rows = [
                ("Delivered unique lines", "delivered_unique", 0),
                ("Missing lines", "missing", 0),
                ("Duplicates", "duplicates", 0),
                ("CPU seconds", "cpu_seconds", 2),
                ("CPU µs/line", "cpu_us_per_line", 2),
                ("CPU % of budget", "cpu_percent_of_budget", 1),
                ("Peak RSS MB", "peak_rss_mb", 1),
                ("RSS at outage end MB", "rss_at_outage_end_mb", 1),
                ("Drain after send s", "drain_seconds_after_send", 2),
                ("Restart to complete s", "restart_to_complete_seconds", 2),
            ]
            lower = {"missing", "cpu_seconds", "cpu_us_per_line", "cpu_percent_of_budget", "peak_rss_mb", "rss_at_outage_end_mb", "drain_seconds_after_send", "restart_to_complete_seconds", "duplicates"}
            higher = {"delivered_unique"}
        lines += [
            f"Delivery complete for every run: Go={result['go']['summary'].get('delivered_all')}, "
            f"Rust={result['rust']['summary'].get('delivered_all')}.",
            "",
            "| Metric | Go | Rust | Rust vs Go |",
            "| --- | --- | --- | --- |",
        ]
        for label, key, decimals in rows:
            go_value = go.get(key)
            rust_value = rust.get(key)
            if not isinstance(go_value, dict):
                continue
            diff = "—"
            if key in lower or key in higher:
                go_med = go_value["median"]
                rust_med = rust_value["median"]
                if go_med == rust_med:
                    diff = "same"
                elif decimals == 0:
                    delta = rust_med - go_med
                    diff = f"{delta:+,.0f}" if key in higher else f"{delta:+,.0f} (lower is better)"
                elif key in higher and go_med > 0:
                    diff = f"{rust_med / go_med:.2f}x; {pct_diff(go_med, rust_med)}"
                elif key in lower and go_med:
                    diff = pct_diff(go_med, rust_med)
            lines.append(
                f"| {label} | {fmt_median(result['go']['summary'], key, decimals)} | "
                f"{fmt_median(result['rust']['summary'], key, decimals)} | {diff} |"
            )
        lines.append("")
    return "\n".join(lines) + "\n"


SCENARIO_DESCRIPTIONS = {
    "steady": (
        "Fixed 50,000 lines/s for 15 s, 4 concurrent TCP senders, 4 consistent-hashing "
        "sinks. Measures CPU cost, memory and end-to-end latency while every line is "
        "delivered exactly once."
    ),
    "throughput": (
        "Saturated closed-loop load for 10 s: 4 senders continuously write as fast as "
        "TCP backpressure allows to 4 consistent-hashing sinks. Measures maximum "
        "delivered lines/s under the shared CPU budget."
    ),
    "outage": (
        "Spooled steady load of 10,000 lines/s for 15 s; one backend is down from "
        "5 s to 8 s. Verifies every line arrives at least once and measures RSS, CPU "
        "and drain time."
    ),
}


def scenario_config_summary(scenario: str, params: dict) -> str:
    common = (
        f"senders={params['senders']}, sinks={params['sinks']}, "
        f"flush={params['flush_ms']}ms, connbuf={params['connbuf']}"
    )
    if scenario == "steady":
        return f"rate={params['rate']}/s, duration={params['duration']}s, {common}"
    if scenario == "throughput":
        return f"duration={params['duration']}s, {common}"
    return (
        f"rate={params['rate']}/s, duration={params['duration']}s, "
        f"outage={params['outage_start']}–{params['outage_end']}s, "
        f"spool=true, reconn={params['reconn_ms']}ms, {common}"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--runs", type=int, default=3, help="repeats per relay per scenario (default 3)"
    )
    parser.add_argument(
        "--scenarios",
        default="steady,throughput,outage",
        help="comma-separated scenarios: steady,throughput,outage",
    )
    parser.add_argument(
        "--relay-cpus",
        type=int,
        default=2,
        help="CPUs given to each relay (default 2, capped to leave loadgen CPUs)",
    )
    parser.add_argument(
        "--json-out", default=str(ROOT / "bench/results/latest.json")
    )
    parser.add_argument(
        "--markdown-out", default=str(ROOT / "bench/results/latest.md")
    )
    args = parser.parse_args()

    selected = [s.strip() for s in args.scenarios.split(",") if s.strip()]
    unknown = [s for s in selected if s not in SCENARIOS]
    if unknown:
        parser.error(f"unknown scenarios: {unknown}")
    if args.runs < 1:
        parser.error("--runs must be >= 1")
    for name, binary in BINARIES.items():
        if not binary.exists():
            parser.error(f"{name} binary not found: {binary}")

    relay_cpus, loadgen_cpus = cpu_sets(args.relay_cpus)
    os.sched_setaffinity(0, set(loadgen_cpus))
    print(
        f"relay CPUs {relay_cpus}, loadgen CPUs {loadgen_cpus}, "
        f"runs={args.runs}, scenarios={selected}",
        file=sys.stderr,
        flush=True,
    )
    env = environment()
    results: dict[str, dict] = {}
    report_scenarios = []

    for scenario in selected:
        params = SCENARIOS[scenario]
        if scenario in ("steady", "outage"):
            prepared = build_sender_payloads(params)
        else:
            prepared = {
                "chunk": b"".join(
                    LINE_FMT % (i, i % 1000) for i in range(CHUNK_LINES)
                )
            }
        scenario_runs: dict[str, list[dict]] = {"go": [], "rust": []}
        for attempt in range(args.runs):
            order = ["go", "rust"] if attempt % 2 == 0 else ["rust", "go"]
            for relay_name in order:
                started = time.monotonic()
                result = run_once(
                    scenario,
                    relay_name,
                    BINARIES[relay_name],
                    params,
                    prepared,
                    relay_cpus,
                )
                scenario_runs[relay_name].append(result)
                elapsed = time.monotonic() - started
                print(
                    f"{scenario} [{attempt + 1}/{args.runs}] {relay_name}: "
                    f"{json.dumps(result, sort_keys=True)} ({elapsed:.1f}s)",
                    file=sys.stderr,
                    flush=True,
                )
        result_by_relay = {
            name: {
                "runs": scenario_runs[name],
                "summary": summarize(scenario_runs[name]),
            }
            for name in ("go", "rust")
        }
        results[scenario] = result_by_relay
        report_scenarios.append(
            {
                "name": scenario,
                "description": SCENARIO_DESCRIPTIONS[scenario],
                "params": params,
                "config_summary": scenario_config_summary(scenario, params),
                "results": result_by_relay,
            }
        )

    env["loadavg_end"] = list(os.getloadavg())
    data = {
        "schema": 1,
        "environment": env,
        "config": {
            "relay_cpus": relay_cpus,
            "loadgen_cpus": loadgen_cpus,
            "runs": args.runs,
            "scenarios": selected,
        },
        "scenarios": report_scenarios,
    }
    json_path = pathlib.Path(args.json_out)
    md_path = pathlib.Path(args.markdown_out)
    json_path.parent.mkdir(parents=True, exist_ok=True)
    md_path.parent.mkdir(parents=True, exist_ok=True)
    json_path.write_text(json.dumps(data, indent=2) + "\n")
    md_path.write_text(markdown_report(data))

    warnings = []
    fatal = []
    for scenario, relays in results.items():
        for name, block in relays.items():
            if not block["summary"].get("delivered_all"):
                (fatal if name == "rust" else warnings).append(f"{scenario}/{name}")
    print(f"wrote {json_path} and {md_path}", file=sys.stderr)
    if warnings:
        print(
            "observed data loss: " + ", ".join(sorted(warnings)),
            file=sys.stderr,
        )
    if fatal:
        sys.exit("RUST VALIDATION FAILED: " + ", ".join(sorted(fatal)))


if __name__ == "__main__":
    main()
