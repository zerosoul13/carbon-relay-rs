#!/usr/bin/env bash
# Builds the pinned upstream Go relay (the Oracle) into target/oracle/.
set -euo pipefail
commit=e1c18be
root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/upstream"
[ -d "$src/.git" ] || git clone -q https://github.com/grafana/carbon-relay-ng.git "$src"
git -C "$src" checkout -q "$commit"
mkdir -p "$root/target/oracle"
(cd "$src" && CGO_ENABLED=0 go build -o "$root/target/oracle/carbon-relay-ng" ./cmd/carbon-relay-ng)
echo "$root/target/oracle/carbon-relay-ng"
