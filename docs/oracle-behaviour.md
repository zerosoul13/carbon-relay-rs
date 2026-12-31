# Behaviour inventory of the Oracle

Written by CodeWhale (deepseek-v4-pro) from the source at `e1c18be` (unchanged in
oracle behaviour by v1.5.23 / `1ac5405`, which only updates Go dependencies). It is a checklist for
parity tests, not proof: items are claims until a test confirms them.

Overrules:
- 3.4 (stray `;` in the grafana.net schema lookup) is **reproduced**, because it changes
  which retention a Series gets (ADR 0001).
- T1 (Spool file format) is settled by ADR 0002.

# 1. Observable behaviours a drop-in replacement must match

Key sources are abbreviated by path. Where the provided dump does not contain the implementation, the behaviour is marked **unverified**.

## 1.1 Startup, config and environment

- Default config path is `/etc/carbon-relay-ng.ini`; one argument overrides it, or `version` prints version and exits — `cmd/carbon-relay-ng/carbon-relay-ng.go:102-110`.
- Config file contents are expanded before TOML parse. Only `$HOST`, `$GRAFANA_NET_ADDR`, `$GRAFANA_NET_API_KEY`, `$GRAFANA_NET_USER_ID` are expanded; unknown `$VAR` is left literal as `$VAR` — `cmd/carbon-relay-ng/carbon-relay-ng.go:64-90`.
- `instance` must be non-empty or startup exits — `cmd/carbon-relay-ng/carbon-relay-ng.go:137-139`.
- Default `Plain_read_timeout` and `Pickle_read_timeout` are 2 minutes; default legacy validation level is `medium`, M20 level is `medium` — `cfg/cfg.go:38-48`.
- Durations in TOML are parsed with Go `time.ParseDuration` — `cfg/cfg.go:55-59`.
- `bad_metrics_max_age` is parsed with `time.ParseDuration` inside `NewTableConfig`. With no default in `NewConfig`, an unset value parses `""` and fails startup. **unverified** whether the shipped sample config always sets it — `table/table.go:35-39`, `cfg/cfg.go:38-48`.
- Config init order is fixed: `[init]` commands first, then blocklist, then aggregation, then rewriters, then routes — `cfg/table.go:19-45`. For a drop-in with the stated scope, the replacement must instead fail startup when aggregation, rewriters, blocklists, AMQP, Kafka, PubSub or CloudWatch config is present.
- Unrecognized route types are a startup error in the Go source (`cfg/table.go:384-385`). The Rust replacement should treat in-scope-unrecognized and out-of-scope route types as fatal, not ignore them.
- Inputs are started after table init; any `Start()` error exits the process — `cmd/carbon-relay-ng/carbon-relay-ng.go:238-243`.
- Shutdown waits up to `shutdownTimeout = 30s` for all inputs in parallel and exits with non-zero status if it times out — `cmd/carbon-relay-ng/carbon-relay-ng.go:44`, `input/manager/manager.go:11-47`.

## 1.2 Listener networking

- `Listener.Start` binds TCP first, then UDP; if either fails, startup fails — `input/listen.go:41-58`.
- Each protocol runs in a loop: consume (`acceptTcp` / `consumeUdp`), and on error close the socket and reopen with exponential backoff from 500 ms to 1 minute — `input/listen.go:60-103`.
- Backoff is reset after a successful reopen — `input/listen.go:87-89`.
- On shutdown the socket is closed from a separate goroutine so a blocked accept/read returns — `input/listen.go:68-72`. `Stop` closes the shutdown channel and waits — `input/listen.go:220-224`.
- TCP accept spawns one goroutine per connection — `input/listen.go:131-132`.
- TCP connections are always closed after `HandleConn` — `input/listen.go:149-150`.
- A read deadline is applied before every read when `readTimeout > 0`, so an idle connection is closed after the timeout — `input/timeout_conn.go:21-28`.
- UDP reads into a 65535-byte buffer; one `ReadFrom` per datagram; the handler is invoked for each datagram via a fresh reader — `input/listen.go:184-200`, `input/listen.go:203-214`.
- `IncNumInvalid` increments both `numIn` and `numInvalid` — `table/table.go:109-112`.

## 1.3 Plain handler

- Uses `bufio.Scanner` with default max token size 64 KiB — `input/plain.go:22-23`. A line longer than that makes `scanner.Err()` return `bufio.ErrTooLong`, which is returned by `Handle`, logged, and the connection is closed — `input/plain.go:34-35`, `input/listen.go:165-167`. (The exact `bufio` error string is not in the dump and is **unverified**.)
- The line is not trimmed before dispatch; it is passed as `scanner.Bytes()` — `input/plain.go:30-33`. Downstream `table.Dispatch` normalizes whitespace via `bytes.Fields` (see 1.5).
- Dispatch is synchronous per line; a blocking downstream propagates backpressure to reading that connection — `input/plain.go:24-33`.

## 1.4 Pickle handler

- Stream framing: 4-byte big-endian `uint32` length, then that many payload bytes — `input/pickle.go:42-85`.
- Max payload body is 500 MiB; larger closes the connection with an error — `input/pickle.go:30-56`.
- Payload protocol prefix is checked before reading: protocol 1 `]`, protocol 0 `(l`, protocols 2/3 `\x80 <ver> ]`, protocol 4 `\x80 <ver> \x95`; anything else is an error and closes the connection — `input/pickle.go:195-225`.
- EOF while reading the length prefix is normal termination (`nil`); any other error reading the prefix or payload is fatal for that connection — `input/pickle.go:43-49`, `input/pickle.go:75-78`.
- The payload is decoded once with `ogorek.Decode`; the top-level value must be `[]interface{}` or the connection is closed — `input/pickle.go:87-104`. A payload containing multiple pickled objects is only decoded as one, so trailing objects are not processed (behaviour implied by `input/pickle.go:90-105`).
- `io.ErrUnexpectedEOF` from the decoder is treated as a clean end; other decode errors close the connection — `input/pickle.go:91-97`.
- Each item may be an `ogorek.Tuple` or `[]interface{}` and must have length exactly 2; malformed items increment `IncNumInvalid` and are skipped, not connection-fatal — `input/pickle.go:109-128`.
- Item shape is `(metric, (timestamp, value))`; metric must be string; timestamp/value must be string, integer types, `*big.Int`, or float. Invalid types increment invalid count and skip the item — `input/pickle.go:130-182`.
- Serialization into the carbon line: `metric + " " + value + " " + timestamp`.
  - integer value: `%d` — `input/pickle.go:158-161`.
  - float value: `%f` (fixed, 6 decimal places) — `input/pickle.go:162-163`.
  - integer timestamp: `%d` — `input/pickle.go:174-175`.
  - float timestamp: `%.0f` (rounded to integer) — `input/pickle.go:176-177`.
- Each resulting line is dispatched individually — `input/pickle.go:184-187`.

## 1.5 Table dispatch and metric validation

- `Dispatch` copies the input before any processing — `table/table.go:122-124`.
- `numIn` increments on every dispatch attempt; validation failure increments `numInvalid` and stores the bad metric — `table/table.go:127-135`.
- Validation runs `m20.ValidatePacket(buf, legacy_level, m20_level)`; **unverified** here — the `m20` implementation is not in the dump. The Rust replacement must match it exactly on name format, value and timestamp parsing; this is a primary parity risk.
- If `Validate_order` is on, each key's timestamp must be strictly greater than the previous timestamp for that key; otherwise the metric is rejected and `numOutOfOrder` increments — `table/table.go:138-144`, `validate/ordered.go:20-31`.
- After validation, the metric is split with `bytes.Fields` and rejoined with single spaces — `table/table.go:147-170`. This whitespace normalization is visible to every route and destination.
- Each configured route is checked by `Match(fields[0])`; all matching routes receive the normalized metric. If none matched, `numUnroutable` increments and the metric is dropped — `table/table.go:172-185`.
- `DispatchAggregate` is a separate path that skips validation/blocklist/rewriters/aggregators and routes aggregation output; it is out of scope here unless aggregation is configured, which must fail startup — `table/table.go:190-207`.

## 1.6 Matcher

- Conditions are evaluated in this order: `prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex`. A metric must satisfy all positive conditions and fail all negative conditions — `matcher/matcher.go:72-96`.
- `prefix`/`sub`/`notPrefix`/`notSub` are byte operations (`HasPrefix` / `Contains`) — `matcher/matcher.go:73-84`.
- `regex` and `notRegex` are Go `regexp` (RE2) — `matcher/matcher.go:51-66`.
- `regexToPrefix` extracts a static prefix from a leading `^` plus literal characters and `\.`; it is used as a cheap pre-filter for `regex` and `notRegex` — `matcher/matcher.go:134-160`.
- `regex` requires `HasPrefix(s, prefixFromRegex)` only when a prefix was derived — `matcher/matcher.go:85-89`.
- `notRegex` is only evaluated when the metric has the derived prefix (or no prefix was derived) — `matcher/matcher.go:90-94`. This means a metric lacking the derived prefix is accepted without running the regex.
- `Match` operates on `[]byte`, so behaviour with non-UTF-8 bytes is defined by Go byte/regexp semantics, not `str` semantics — `matcher/matcher.go:72`.

## 1.7 Route dispatch

- `SendAllMatch.Dispatch` iterates all destinations in configured order and sends to each whose dest matcher matches; it does not deduplicate — `route/route.go:117-126`.
- `SendFirstMatch.Dispatch` sends to the first matching destination in order and then stops — `route/route.go:129-139`.
- `ConsistentHashing.Dispatch` takes the substring before the first space `' '`; if no space is present it logs an error and drops the metric. It routes via `GetDestinationIndex(name)` and sends the full metric — `route/route.go:142-152`.
- All three routes send with `dest.In <- buf`, and `dest.In` is an **unbuffered** channel (`destination/destination.go:191`), so route dispatch blocks until the destination's relay loop receives. This is deliberate backpressure into the table and then into the input handler — `route/route.go:124`, `route/route.go:136`, `route/route.go:149`.

## 1.8 Consistent hashing ring

- Replica count is fixed at 100 — `route/consistent_hashing.go:55-57`.
- Ring position = `md5(key)[0:2]` interpreted big-endian as `uint16` — `route/consistent_hashing.go:47-52`.
- Replica keys reproduce a Python tuple string exactly:
  `('HOST', INSTANCE):i`
  where `HOST` is `strings.Split(d.Addr, ":")[0]` (hostname only, port discarded), `INSTANCE` is the destination instance or `None` — `route/consistent_hashing.go:75-93`.
- `consistentHashing` leaves duplicate positions as-is. `consistentHashing-v2` increments `position` until it is unique against existing entries, wrapping at `uint16` — `route/consistent_hashing.go:95-106`.
- Ring is sorted by `Position`, then `Hostname`, then `Instance` — `route/consistent_hashing.go:25-36`.
- Lookup is the first ring entry with `Position >= hash`, wrapping with `% len(ring)` — `route/consistent_hashing.go:119-125`.
- `consistentHashing` and `-v2` require at least 2 destinations; destination-level matcher options are rejected in parser — `cfg/table.go:193-205`, `imperatives/imperatives.go:1327-1329`.

## 1.9 Destination lifecycle and drop reasons

- Destination address may be `server`, `server:port`, or `server:port:instance`; instance is split off only when exactly two colons are present — `destination/destination.go:17-25`.
- At `Run()`, the destination creates an unbuffered `In` and launches the relay. An initial `updateConn` goroutine is started immediately — `destination/destination.go:187-213`, `destination/destination.go:303-304`.
- Reconnect attempts happen on a `periodReConn` ticker only when `conn == nil` and no connect is in flight — `destination/destination.go:265-266`, `destination/destination.go:350-353`.
- Relay behaviour for an incoming metric (`case buf := <-dest.In`):
  - if a live conn exists: non-blocking send to `conn.In`; on full channel, drop and increment `dest=<key>.unit=Metric.action=drop.reason=slow_conn`, set `SlowNow=true` — `destination/destination.go:276-289`, `destination/destination.go:376-379`.
  - else if spool enabled: non-blocking send to `spool.InRT`; on full, drop and increment `...reason=slow_spool` — `destination/destination.go:293-301`, `destination/destination.go:380-382`.
  - else: drop and increment `...reason=conn_down_no_spool` — `destination/destination.go:383-386`.
- Counter names are created at `destination/destination.go:100-102`.
- Overspill/backpressure topology differs by channel: `dest.In` is unbuffered + blocking; `conn.In` is bounded (default 30000) + dropping; `spool.InRT` is bounded (10) + dropping.
- When the conn is found dead, `Online` becomes false; with spool, `collectRedo(conn)` is spawned to re-queue `keepSafe`/in-flight data; without spool, `clearRedo()` is called — `destination/destination.go:309-319`.
- Spool replay (`toUnspool`) is enabled only when a conn is live, spool is on, and neither `SlowLastLoop` nor `SlowNow` is set — `destination/destination.go:321-327`.
- Each `periodReConn` tick rolls `SlowLastLoop = SlowNow` and clears `SlowNow` — `destination/destination.go:354-355`.
- A newly connected conn replaces the old one; the old conn is `Close()`d (with no flush), `Online` becomes true, and slow flags reset — `destination/destination.go:337-349`.
- `Flush()` is a request/reply to the relay; when no conn exists it reports `nil` — `destination/destination.go:215-218`, `destination/destination.go:356-361`.
- Shutdown flushes and closes the current conn, then closes the spool if present — `destination/destination.go:362-371`.
- `Destination.Update` accepts only `addr` and matcher options; `addr` triggers `updateConn`, and if dial fails the old conn remains active and the address fields are unchanged — `destination/destination.go:112-159`, `destination/destination.go:229-248`.

## 1.10 Connection write path

- `Conn.In` is a buffered channel of `connBufSize` metrics (default 30000); `ioBufSize` is the byte buffer (default 2 000 000); `shutdown` is buffered capacity 2 — `destination/conn.go:79-102`, defaults from `imperatives/imperatives.go:1164-1167`.
- `HandleData` selects over `In`, the periodic flush ticker, manual flush, and shutdown — `destination/conn.go:176-250`.
  - Incoming data is added to `keepSafe`, then `Write`; a write error calls `close()` and exits — `destination/conn.go:191-202`.
  - Ticker flush failure increments `numErrFlush`, closes, exits — `destination/conn.go:209-218`.
  - Manual flush sends the error back to the caller, and on error also closes — `destination/conn.go:226-237`.
  - Shutdown returns without flushing — `destination/conn.go:244-246` (the destination shutdown path flushes first, see 1.9).
- The custom buffered `Writer` sticks on the first write error; every later write returns the same error. It copies a partial write tail back and shrinks the buffer on error — `destination/bufwriter.go:48-79`, `destination/bufwriter.go:88-119`.
- `Write`:
  - For `pickle=true`, each line is parsed into a `Datapoint` and re-encoded as a pickle frame. A parse failure writes to stderr, increments `...action=drop.reason=bad_pickle`, and returns `(0, nil)` — the metric is silently dropped, not an error — `destination/conn.go:254-263`.
  - For `pickle=false`, the exact line is written plus one trailing `\n` — `destination/conn.go:264-272`.
- `ParseDataPoint`: trims space, requires exactly 3 fields, parses value with `ParseFloat(64)` and timestamp with `ParseUint(..., 10, 32)` — `destination/metric.go:15-30`.
- `checkEOF` continuously reads from the connection to detect a remote close. EOF closes the conn; unexpected data is logged and ignored; a non-EOF read error on zero bytes closes the conn — `destination/conn.go:122-147`.
- `Close()` signals shutdown, closes the TCP conn, and waits for both `checkEOF` and `HandleData` goroutines — `destination/conn.go:290-310`.
- `keepSafe` retains at least the last 10 s of written metrics (typically 10–20 s) and `getRedo` drains `In` and returns both the old and recent windows together — `destination/conn.go:16-20`, `destination/conn.go:149-167`, `destination/keepsafe.go:8-63`. This produces at-least-once re-delivery: metrics already flushed but still in the window can be resent.

## 1.11 Spool

- Spool sits in front of `nsqd.DiskQueue`, with an `InRT` channel of capacity 10, an unbuffered `InBulk`, and `Out` throttled by `NewSlowChan` with `unspoolSleep` — `destination/spool.go:12-50`.
- Defaults (from `imperatives/imperatives.go:1170-1175`): `spoolBufSize=10000`, `spoolMaxBytesPerFile=200 MiB`, `spoolSyncEvery=10000`, `spoolSyncPeriod=1s`, `spoolSleep=500 µs`, `unspoolSleep=10 µs`.
- Writer selects over `InRT` and `InBulk` (Go select has no priority) and pushes to a bounded `queueBuffer`; fills block the Writer, which propagates to spool drops or `Ingest` blocking — `destination/spool.go:69-101`.
- `Buffer` drains `queueBuffer` into the disk queue; a slow/sync blocked disk queue blocks this goroutine — `destination/spool.go:110-123`.
- `Ingest` sends each bulk item to unbuffered `InBulk` and sleeps `spoolSleep` between items — `destination/spool.go:104-109`.
- `Close` signals writer/buffer and closes the disk queue; it does not wait for those goroutines and does not drain `Out` — `destination/spool.go:125-130`.
- The exact on-disk format, rotation, sync and recovery behaviour of `nsqd.DiskQueue` is **unverified** (implementation not in dump). This is the single most important compatibility surface for a drop-in.

## 1.12 GrafanaNet route

- `NewGrafanaNetConfig` requires an absolute `http[s]` URL whose path ends in `/metrics`/`/metrics/`, a non-empty API key, a readable/valid schemas file, and an optional valid aggregation file — `route/grafananet.go:59-88`.
- `getSchemas` requires storage-schemas with at least one retention, no interval 0, and a default `.*` pattern — `route/schemas.go:14-39`.
- Defaults: `BufSize=10 000 000`, `FlushMaxNum=5000`, `FlushMaxWait=500 ms`, `Timeout=10s`, `Concurrency=100`, `OrgID=1`, `SSLVerify=true`, `Blocking=false`, `Spool=false`, `ErrBackoffMin=100 ms`, `ErrBackoffFactor=1.5` — `route/grafananet.go:89-107`.
- TOML overrides only apply per-field when non-zero, except `SSLVerify`/`Spool`/`Blocking`, which are read from TOML metadata so explicit `false` is honoured — `cfg/table.go:249-272`, `cfg/table.go:220-247`. `Spool` is accepted but **ignored** (`route/grafananet.go:52`).
- Dispatch trims surrounding whitespace, requires one space, hashes the metric name with FNV-1a 32-bit, and selects shard `hash % Concurrency` — `route/grafananet.go:389-405`.
- Each shard's queue capacity is `BufSize / Concurrency` (integer division), so total usable capacity may be less than `BufSize` — `route/grafananet.go:216-219`.
- Non-blocking mode (`dispatchNonBlocking`) drops when the chosen shard queue is full and increments `...action=drop.reason=queue_full`; blocking mode (`dispatchBlocking`) blocks and lets `numBuffered` exceed `bufferSize` — `route/dispatch.go:5-23`, `route/grafananet.go:121-135`, `route/grafananet.go:210-214`.
- Shard workers batch up to `FlushMaxNum` or `FlushMaxWait`; on shutdown they flush before returning (but see bug 3.1) — `route/grafananet.go:262-296`.
- Flush encodes `MetricDataArray` as msgp, snappy-compresses, POSTs with `Authorization`, `Content-Type: rt-metric-binary-snappy`, `User-Agent`, and instance headers, and retries HTTP/network failures forever with backoff (min `ErrBackoffMin`, max 30 s) — `route/grafananet.go:299-347`, `route/grafananet.go:349-387`.
- HTTP transport copies Go's default transport, disables HTTP/2 via an empty `TLSNextProto`, and optionally skips TLS verification — `route/grafananet.go:223-251`.
- Schemas/aggregation config are POSTed immediately and every 6 hours with their own backoff/retry — `route/grafananet.go:413-465`.
- `Flush()` is a no-op returning `nil` — `route/grafananet.go:407-411`.

## 1.13 Internal instrumentation metrics

Exact metric key fragments observed in the dump (Rust must emit byte-compatible names, assuming the same Graphite reporter):

- `unit=Metric.direction=in`, `unit=Err.type=invalid`, `unit=Err.type=out_of_order`, `unit=Metric.direction=blocklist`, `unit=Metric.direction=unroutable` — `table/table.go:80-84`.
- Destination drops:
  - `dest=<key>.unit=Metric.action=drop.reason=conn_down_no_spool`
  - `dest=<key>.unit=Metric.action=drop.reason=slow_spool`
  - `dest=<key>.unit=Metric.action=drop.reason=slow_conn`
  - `dest=<key>.unit=Metric.action=drop.reason=bad_pickle`
  — `destination/destination.go:100-102`, `destination/conn.go:102`.
- Conn counters/timers/histograms/gauges:
  - `dest=<key>.unit=Err.type=truncated|write|flush`
  - `dest=<key>.unit=Metric.direction=out`
  - `dest=<key>.what=durationWrite`
  - `dest=<key>.what=durationFlush.type=ticker|manual`
  - `dest=<key>.unit=B.what=FlushSize.type=ticker|manual`
  - `dest=<key>.unit=Metric.what=numBuffered|bufferSize`
  - `dest=<key>.what=durationFlush.type=overflow`
  — `destination/conn.go:91-102`, `destination/bufwriter.go:44`.
- Spool:
  - `spool=<key>.operation=write`
  - `spool=<key>.operation=buffer`
  - `spool=<key>.unit=Metric.status=buffered`
  - `spool=<key>.unit=Metric.status=incomingRT|incomingBulk`
  — `destination/spool.go:55-59`.
- GrafanaNet:
  - `dest=<cleanAddr>.unit=Err.type=flush`
  - `dest=<cleanAddr>.unit=Metric.direction=out`
  - `dest=<cleanAddr>.what=durationFlush.type=ticker|manual`
  - `dest=<cleanAddr>.unit=B.what=FlushSize.type=ticker|manual`
  - `dest=<cleanAddr>.unit=Metric.what=numBuffered|bufferSize`
  - `dest=<cleanAddr>.unit=Metric.action=drop.reason=queue_full`
  — `route/grafananet.go:195-203`. `cleanAddr` derives from `util.AddrToPath` (**unverified** implementation).
- Process/memory: `what=virtual_memory.unit=Byte`, `what=memory_allocated.unit=Byte` — `cmd/carbon-relay-ng/carbon-relay-ng.go:168-175`.
- The final wire format emitted by `go-metrics` Graphite reporter is **unverified** from this dump; a byte-compatible sink test is required.

---

# 2. Top 12 migration traps (ranked by data-loss risk)

**T1. `nsqd` disk-spool on-disk format, rotation and sync are not a Rust idiom.**
Go delegates durability to a custom `nsqd.DiskQueue` (`destination/spool.go:7,23,45`). Idiomatic Rust would use a new journal format. If the on-disk bytes differ, a restart after upgrade loses or corrupts every spooled metric. This is the top data-loss risk, and the exact format is not in the dump (**unverified**).

**T2. Metric validation parity with `m20.ValidatePacket`.**
Go validation rules live in `go-metrics20/carbon20` and are called at `table/table.go:131`; the implementation is not in the dump (**unverified**). Rust `str::parse` and regexes are stricter/different. A too-strict validator silently drops valid metrics; a too-lenient one forwards metrics Go would reject and increments counters it should not.

**T3. `keepSafe`/`getRedo` re-delivery window.**
On connection failure, Go re-queues the last ~10 s plus any queued `In` data (`destination/conn.go:149-167`, `destination/keepsafe.go:8-63`). A Rust implementation that only re-queues unsent channel items loses data that was in the socket/buffered writer; one that never keeps the window drops in-flight metrics. The result must be at-least-once, not exactly-once.

**T4. Consistent-hashing ring must be byte-for-byte identical.**
Position is `md5(key)[0:2]` big-endian `uint16`, the replica key is a Python-tuple string using hostname only (port dropped), and v2 resolves collisions by incrementing (`route/consistent_hashing.go:47-52,75-106`). A conventional Rust CH (e.g. full MD5, VNodes, hostname+port, or different collision handling) routes every metric to the wrong destination.

**T5. Go RE2 regex and `[]byte` semantics vs Rust `regex` and `str`.**
Go compiles RE2 and matches bytes (`matcher/matcher.go:51-66,72-96`). Rust `regex` is RE2-like but not identical (`\d`, Unicode classes, escapes differ), and Rust requires valid UTF-8 for `&str`. A metric that Go routes one way may be misrouted or rejected.

**T6. Backpressure topology: blocking `dest.In` vs dropping `conn.In`/`InRT`.**
`dest.In` is unbuffered and route sends block (`destination/destination.go:191`, `route/route.go:124`). `conn.In` (bounded, default 30000) and `spool.InRT` (10) drop when full (`destination/destination.go:276-301`). Idiomatic Rust `async` unbounded channels, or `try_send` everywhere, removes blocking backpressure (OOM risk) or introduces drops at the wrong layer (silent loss where Go would block).

**T7. `checkEOF` read side for peer close/RST.**
Go actively reads the conn to detect EOF while writes still appear to succeed (`destination/conn.go:122-147`). Rust writing without a concurrent read can keep "successfully" writing into a half-closed/RST socket until the kernel eventually surfaces an error. Not replicating this loses or delays detection of lost traffic.

**T8. Pickle numeric formatting differs silently in Rust.**
Go formats float values with `%f` (6 places) and float timestamps with `%.0f` (`input/pickle.go:162-163,176-177`). Rust's `Display` chooses shortest repr/scientific notation. This mutates metric values and timestamps: pure data corruption, not just formatting.

**T9. Destination wire framing: plain newline vs per-metric pickle framing.**
Go appends exactly one `\n` for plain destinations and re-encodes each metric as a standalone pickle frame for pickle destinations (`destination/conn.go:254-280`, `destination/pickle.go:11-26`). Missing/misplaced newline or a wrong message-frame layout makes downstream carbon drop or misparse every metric.

**T10. Input framing edge cases: 64 KiB scanner limit and pickle partial payloads.**
Go `bufio.Scanner` fails connections on lines >64 KiB (`input/plain.go:22-35`); naively using Rust `read_line` removes that limit. Pickle read errors are connection-fatal even after a partial payload (`input/pickle.go:75-78`). Diverging here changes what a real client observes under oversized or truncated input.

**T11. GrafanaNet FNV-32a sharding and blocking/non-blocking drops.**
Go shards by `fnv1a32(metric_name) % Concurrency` and each shard queue is `BufSize/Concurrency` (`route/grafananet.go:389-405,216-219`). Rust's default `RandomState` hasher or a different mod/capacity changes batching and which shard drops under load. Non-blocking mode must drop on queue-full exactly as `dispatchNonBlocking` (`route/dispatch.go:7-13`).

**T12. Reconnect cadence and shutdown flush.**
Go reconnects on a `periodReConn` tick with a single dial in flight (`destination/destination.go:350-353`) and flushes the conn before close on shutdown (`destination/destination.go:362-371`). Rust's typical reconnect loop or an immediate close-without-flush can drop the final in-memory batch at shutdown or during an outage window.

---

# 3. Upstream bugs we should NOT replicate

**3.1 GrafanaNet `Shutdown()` deadlocks.**
`run()` increments the WaitGroup in `NewGrafanaNet` (`route/grafananet.go:216-220`), but the shutdown branch `return`s before reaching `route.wg.Done()` at line 296. `Shutdown()` then waits forever on `wg.Wait()` (`route/grafananet.go:467-475`). The replacement should drain queues and return. Citations: `route/grafananet.go:291-296`, `route/grafananet.go:467-475`.

**3.2 `validate.Ordered` leaks memory without bound.**
The global `map[uint64]uint32` is written for every distinct key and never evicted (`validate/ordered.go:11,20-31`). With `validate_order=true` and high cardinality, memory grows indefinitely. Replicate the ordering semantics, not the unbounded store.

**3.3 `Destination.WaitOnline()` can hang forever.**
`WaitOnline()` registers a channel that is only closed when a *new* conn comes online (`destination/destination.go:257-261`, `destination/destination.go:347-349`). If the destination is already online and no reconnect occurs, the caller waits forever. Replace with immediate completion when already online.

**3.4 GrafanaNet schemas lookup receives a trailing semicolon when there are no tags.**
`parseMetric` builds `nameWithTags` as `fmt.Sprintf("%s;%s", name, strings.Join(tags, ";"))`, so a tag-less metric becomes `"name;"` before `schemas.Match` (`route/schemas.go:66-72`). This can select a different retention interval than the bare name. Do not append the stray semicolon.

**3.5 GrafanaNet `Spool` is accepted but silently ignored.**
The field exists and config wiring sets it, but it is unused (`route/grafananet.go:52`). A drop-in should either implement it or fail startup on `spool=true` rather than pretending it is active.

**3.6 `Spool.Close` does not join the writer/buffer goroutines and does not signal completion.**
It signals shutdown and closes the disk queue, then returns immediately (`destination/spool.go:125-130`). Shutdown ordering can race with in-flight `queue.Put`. The replacement should join workers before declaring spool closed.

---

# 4. Black-box proofs: Go and Rust side by side

General harness: build upstream at `e1c18be` and the Rust binary; start both with identical TOML/`[init]` config against loopback fixtures (raw TCP/UDP sinks and senders, an HTTP mock for GrafanaNet, and a local graphite metrics receiver pointed at `instrumentation.graphite_addr`). Feed deterministic inputs and compare byte-level output, destination assignment, startup/exit codes, and the instrumentation counters emitted to graphite. Ignore timing only where the code does (e.g. backoff), not ordering or multiset.

**T1 — spool disk compatibility.**
Pre-populate a spool directory by running Go with `spool=true` against an unreachable destination, feed N metrics, then stop Go abruptly. Start Rust from that same spool directory with the destination now reachable; assert all N metrics are delivered. Repeat in the opposite direction. Additionally crash mid-file and diff file names/sizes, rotation at `spoolmaxbytesperfile`, and delivery after restart. Failing to consume pre-existing files is a release-blocking data-loss result.

**T2 — validation parity.**
Build a corpus of plain and pickle inputs: valid/invalid names, legal/illegal values, timestamps at boundaries, `NaN`/`Inf`, whitespace variants, and M20 tags. Run with `validation_level_legacy`/`validation_level_m20` set to each supported value and `validate_order=true/false`. Compare the exact set delivered to each destination and counters `unit=Err.type=invalid` / `unit=Err.type=out_of_order`. Log every accepted/rejected divergence.

**T3 — keepSafe/getRedo.**
Use a destination with `spool=true` and a flapping TCP sink. Send a continuous stream, force the sink to close/RST mid-stream, then restart the sink. Record the ordered multiset delivered after recovery. Assert Rust delivers at least the same post-failure set as Go (allowing duplicates because of the keepSafe window). Verify no metric from the pre-failure window is missing.

**T4 — consistent hashing.**
Configure N loopback TCP destinations for both `consistentHashing` and `consistentHashing-v2`, including `server:port` and `server:port:instance`. Send a large key corpus; record which destination each metric lands on. Require an exact per-key destination map match between Go and Rust, including metrics with no space (dropped and logged) and v1/v2 collisions.

**T5 — matcher regex/bytes.**
Create routes differing only by matcher expressions: `prefix`, `notPrefix`, `sub`, `notSub`, `regex`, `notRegex`, anchors, alternation, escapes, `\d`/`\w`, and `\.`. Send matching/non-matching keys plus raw invalid-UTF-8 bytes over TCP. Compare delivered metrics and `unit=Metric.direction=unroutable`. Any accepted/rejected divergence is a routing defect.

**T6 — backpressure topology.**
Configure a destination with a small `connbuf` and slow/short-stalled sink, and a spooled destination with a small `spoolbuf`. Drive a high sustained rate. Compare emitted counters `...reason=slow_conn`, `...reason=slow_spool`, `...reason=conn_down_no_spool` and `unit=Metric.what=numBuffered`, and measure sender blocking. Assert Rust drops at the same layers (conn/spool), not at input or route level, and that dest-level backpressure appears as sender-side stalls in both.

**T7 — checkEOF/RST.**
Write a raw-socket sink that reads a few metrics and then closes with `SO_LINGER=0` (RST, no FIN) while the sender keeps writing. Compare reconnect behaviour, post-reconnect delivery, and whether the process continues writing "successfully" into the dead socket. Both must detect the failure and transition to reconnect/spool/drop like Go; a Rust process that keeps reporting writes as successful without recovery fails the test.

**T8 — pickle numeric formatting.**
Emit handcrafted pickle frames whose values/timestamps are floats such as `1.0`, `1.2345678`, `1e20`, `1e-7`, `NaN`, `Inf`, and float timestamps like `1234567890.9`. Capture the plain line forwarded by a `sendAllMatch` route. Compare raw bytes with Go: value must use fixed-6 format and timestamp must use rounded-integer `%.0f`. Any differing byte sequence is data corruption.

**T9 — destination framing.**
Point destinations at raw TCP capture sinks with `pickle=false` and `pickle=true`. Send identical metric corpora. For plain, assert one trailing `\n` per metric and exact line bytes. For pickle, parse each frame's 4-byte BE length and assert each payload is a valid single-metric pickle matching Go's encoder bytes. Compare exact TCP byte streams.

**T10 — input framing edges.**
Send plain lines just under/at/over 64 KiB, with/without `\r\n`, and torn writes. Send pickle streams: truncated length, partial payload then FIN, multiple frames, concatenated frames, trailing bytes after a valid payload, and malformed item types. Compare connection close/keepalive behaviour, `unit=Err.type=invalid`, and delivered metrics. The over-64 KiB and partial-payload cases are the critical assertions.

**T11 — GrafanaNet sharding and drops.**
Use an HTTP mock that records snappy/msgp request bodies. With `Concurrency=1`, compare exact flush batches (deterministic modulo timer races; use `FlushMaxNum` small and feed faster than `FlushMaxWait`). With `Concurrency=2` and `FlushMaxNum=1`, verify each metric-key maps to the same shard as Go's `fnv1a32 % 2`. For drops/blocking, use a tiny `bufSize` and a slow endpoint and compare `...reason=queue_full` vs blocked-request behaviour.

**T12 — reconnect cadence and shutdown flush.**
Start both with a spooled destination whose endpoint is down; feed metrics; bring the endpoint up before several `reconn` periods elapse. Compare reconnect latency and complete delivery via spool replay. Then feed a final burst and send SIGTERM immediately; assert Go and Rust both flush the live destination before exit, with identical delivered multiset, and that the process exits 0 within the same shutdown budget.
