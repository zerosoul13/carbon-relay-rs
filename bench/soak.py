#!/usr/bin/env python3
"""Steady load with repeated backend outages. Every line must arrive at least once.

usage: soak.py <relay binary> [minutes]
"""

import os
import pathlib
import socket
import subprocess
import sys
import tempfile
import threading
import time

RATE = 20_000  # lines per second
CYCLE, DOWN = 180, 45  # seconds


class Sink:
    def __init__(self, seen):
        self.seen, self.server, self.conns, self.port = seen, None, [], 0
        self.start()

    def start(self):
        self.server = socket.create_server(("127.0.0.1", self.port))
        self.port = self.server.getsockname()[1]
        threading.Thread(target=self.accept, args=(self.server,), daemon=True).start()

    def accept(self, server):
        while True:
            try:
                conn, _ = server.accept()
            except OSError:
                return
            self.conns.append(conn)
            threading.Thread(target=self.read, args=(conn,), daemon=True).start()

    def read(self, conn):
        rest = b""
        try:
            while chunk := conn.recv(1 << 16):
                *lines, rest = (rest + chunk).split(b"\n")
                for line in lines:
                    number = int(line[5 : line.index(b" ")])
                    self.seen[number] = 1
        except OSError:
            pass

    def stop(self):
        for s in [self.server, *self.conns]:
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            s.close()
        self.conns = []


def rss_mb(pid):
    status = pathlib.Path(f"/proc/{pid}/status").read_text()
    return int(status.split("VmRSS:")[1].split()[0]) / 1024


def main():
    binary, minutes = sys.argv[1], float(sys.argv[2]) if len(sys.argv) > 2 else 30
    seconds = int(minutes * 60)
    seen = bytearray(RATE * seconds)
    sinks = [Sink(seen), Sink(seen)]
    directory = tempfile.mkdtemp(prefix="soak-")
    with socket.create_server(("127.0.0.1", 0)) as probe:
        listen = probe.getsockname()[1]
    config = pathlib.Path(directory, "soak.ini")
    destinations = ", ".join(
        f'"127.0.0.1:{s.port}:{n} spool=true reconn=500"' for s, n in zip(sinks, "ab")
    )
    config.write_text(
        f'instance = "soak"\nlisten_addr = "127.0.0.1:{listen}"\nspool_dir = "{directory}"\n'
        f'log_level = "warn"\nbad_metrics_max_age = "24h"\n'
        f'[[route]]\nkey = "hash"\ntype = "consistentHashing"\ndestinations = [{destinations}]\n'
    )
    log = open(pathlib.Path(directory, "relay.log"), "wb")
    relay = subprocess.Popen([binary, config], stdout=log, stderr=log)
    time.sleep(1)
    client = socket.create_connection(("127.0.0.1", listen))
    start, sent, down, outages, samples = time.monotonic(), 0, None, 0, []
    for tick in range(seconds * 10):
        second = tick // 10
        # Outages alternate between the sinks and stop early enough to drain.
        if tick % (CYCLE * 10) == 600 and second + CYCLE < seconds:
            down = sinks[outages % 2]
            outages += 1
            down.stop()
            print(f"t={second}s outage {outages} begins", flush=True)
        if down and tick % (CYCLE * 10) == 600 + DOWN * 10:
            down.start()
            down = None
            print(f"t={second}s outage ends", flush=True)
        batch = range(sent, sent + RATE // 10)
        client.sendall(b"".join(b"soak.%d 1 1700000000\n" % i for i in batch))
        sent += len(batch)
        if tick % 300 == 0:
            samples.append(rss_mb(relay.pid))
            print(f"t={second}s sent={sent} delivered={seen.count(1)} rss={samples[-1]:.0f}MB", flush=True)
        time.sleep(max(0, start + (tick + 1) / 10 - time.monotonic()))
    client.close()
    deadline = time.monotonic() + 180
    while seen.count(1) < sent and time.monotonic() < deadline:
        time.sleep(1)
    alive = relay.poll() is None
    missing = sent - seen.count(1)
    relay.terminate()
    relay.wait(30)
    print(
        f"RESULT minutes={minutes} outages={outages} sent={sent} missing={missing} "
        f"alive={alive} rss_max={max(samples):.0f}MB exit={relay.returncode}"
    )
    print(pathlib.Path(directory, "relay.log").read_text()[-2000:])
    sys.exit(0 if missing == 0 and alive else 1)


if __name__ == "__main__":
    main()
