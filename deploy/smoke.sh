#!/usr/bin/env bash
# End to end in containers: deliver, survive a backend outage and a relay kill, lose nothing.
# What arrives is queried back from the sinks and saved, per sink and as one set, so the
# Go relay's readback can be diffed against this one's.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "$0")/.."

image="${RELAY_IMAGE:-carbon-relay-rs:dev}"
readback="${SMOKE_READBACK:-target/smoke-readback/$(printf '%s' "$image" | tr '/:' '__')}"
rm -rf "$readback"
mkdir -p "$readback"
echo "relay image: $image; readback dir: $readback"
trap 'docker compose logs --tail=40 relay; docker compose down -v' EXIT

sent() { # prefix count
  for i in $(seq "$2"); do echo "$1.series$i 1 1700000000"; done
}
send() { # prefix count
  exec 3<>/dev/tcp/127.0.0.1/2003
  sent "$1" "$2" >&3
  exec 3>&-
}
on_sink() { # sink prefix
  { docker compose exec -T "$1" cat /tmp/received 2>/dev/null || true; } | grep "^$2\." || true
}
query() { # prefix
  for s in sink-a sink-b; do on_sink "$s" "$1"; done | sort -u
}
snapshot() { # prefix
  for s in sink-a sink-b; do
    on_sink "$s" "$1" | sort -u > "$readback/$1.$s.txt"
  done
  sort -u "$readback/$1."sink-*.txt > "$readback/$1.txt"
}
show() { # prefix
  snapshot "$1"
  echo "--- $1 queried back from the sinks ---"
  for s in sink-a sink-b; do
    echo "$s: $(wc -l < "$readback/$1.$s.txt") series, first: $(head -n 1 "$readback/$1.$s.txt")"
  done
  echo "$1 total: $(wc -l < "$readback/$1.txt") series"
  head -n 3 "$readback/$1.txt" | sed 's/^/  /'
  echo "  ..."
  tail -n 2 "$readback/$1.txt" | sed 's/^/  /'
  echo "readback saved: $readback/$1.txt (per sink: sink-a.txt, sink-b.txt)"
}
expect() { # prefix count
  local want got missing extra
  want="$(sent "$1" "$2" | sort -u)"
  for _ in $(seq 60); do
    got="$(query "$1")"
    [ "$got" = "$want" ] && break
    sleep 1
  done
  if [ "$got" = "$want" ]; then
    echo "ok: $1 delivered $(query "$1" | wc -l)/$2, names, values and timestamps intact"
    show "$1"
    return
  fi
  missing="$(comm -23 <(printf '%s\n' "$want") <(printf '%s\n' "$got") | wc -l)"
  extra="$(comm -13 <(printf '%s\n' "$want") <(printf '%s\n' "$got") | wc -l)"
  echo "FAILED: $1 delivered $(query "$1" | wc -l)/$2, missing $missing, unexpected $extra"
  snapshot "$1"
  echo "missing sample:"; comm -23 <(printf '%s\n' "$want") <(printf '%s\n' "$got") | head -n 5 | sed 's/^/  /'
  echo "unexpected sample:"; comm -13 <(printf '%s\n' "$want") <(printf '%s\n' "$got") | head -n 5 | sed 's/^/  /'
  echo "partial readback saved: $readback/$1.txt"
  exit 1
}

metrics_has_line() { # exact line
  for _ in $(seq 50); do
    if curl -fsS http://127.0.0.1:9110/metrics 2>/dev/null | grep -qxF -- "$1"; then
      return 0
    fi
    sleep 0.2
  done
  echo "FAILED: Prometheus metric line missing: $1"
  curl -fsS http://127.0.0.1:9110/metrics || true
  exit 1
}

metrics_has_re() { # extended regex
  for _ in $(seq 50); do
    if curl -fsS http://127.0.0.1:9110/metrics 2>/dev/null | grep -qE -- "$1"; then
      return 0
    fi
    sleep 0.2
  done
  echo "FAILED: Prometheus metric missing: $1"
  curl -fsS http://127.0.0.1:9110/metrics || true
  exit 1
}

docker compose up -d --wait
send steady 2000
expect steady 2000
metrics_has_line 'carbon_relay_points_accepted_total{protocol="plaintext"} 2000'
metrics_has_re '^carbon_relay_points_sent_total\{destination="storage_[^"]+"\} [1-9][0-9]*$'
metrics_has_re '^carbon_relay_destination_connected\{destination="storage_[^"]+"\} 1$'
echo "ok: Prometheus /metrics reports the delivered points"

docker compose stop sink-b
sleep 2
send outage 2000
sleep 3
docker compose kill -s SIGKILL relay
docker compose start sink-b
docker compose up -d --wait relay
expect outage 2000

docker compose stats --no-stream
