#!/usr/bin/env bash
# End to end in containers: deliver, survive a backend outage and a relay kill, lose nothing.
set -euo pipefail
cd "$(dirname "$0")/.."
trap 'docker compose logs --tail=40 relay; docker compose down -v' EXIT

send() { # prefix count
  exec 3<>/dev/tcp/127.0.0.1/2003
  for i in $(seq "$2"); do echo "$1.series$i 1 1700000000"; done >&3
  exec 3>&-
}
distinct() {
  for s in sink-a sink-b; do docker compose exec -T "$s" cat /tmp/received 2>/dev/null || true; done |
    grep "^$1\." | sort -u | wc -l
}
expect() { # prefix count
  for _ in $(seq 60); do
    [ "$(distinct "$1")" -eq "$2" ] && { echo "ok: $1 delivered $2/$2"; return; }
    sleep 1
  done
  echo "FAILED: $1 delivered $(distinct "$1")/$2"; exit 1
}

docker compose up -d --wait
send steady 2000
expect steady 2000

docker compose stop sink-b
sleep 2
send outage 2000
sleep 3
docker compose kill -s SIGKILL relay
docker compose start sink-b
docker compose up -d --wait relay
expect outage 2000

docker compose stats --no-stream
