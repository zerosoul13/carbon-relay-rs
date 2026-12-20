# Proof status by contract clause (carbon-relay-rs)

One row per clause of the relay [drop-in compatibility contract](contract/drop-in.md)
(C1–C9). Status vocabulary is the shared README Proof Wall vocabulary
(**Proven drop-in / Tested (proof pending) / Partial / Gap / Out of scope**).
No clause is **Proven drop-in**: the relay has no Lean contract model or
implementation-refinement proof yet ([issue #40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)).

What implementation refinement means, the model-to-code proof plan, cost, and
change control are recorded in
[graphite-rs-stack ADR 0002](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/adr/0002-lean-implementation-refinement-proof-bar.md)
and the
[Lean implementation-refinement plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/plan/lean-implementation-refinement.md).
This table is checked by `scripts/proof_freshness.py` in graphite-rs-stack CI
and in this repository's PR workflow. Update it in the same change as any
contract clause or behavioural evidence change.

| Clause | Requirement | Proof obligation | Lean model | Refinement | Evidence | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `C1` | Plaintext wire framing, 64 KiB line limit, pickle framing, numeric formatting and read timeouts match. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `routing`, `criteria::input_framing_matches`, `pickle`; read timeouts are not separately parity-gated (tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)). | **Partial** |
| `C2` | Legacy and M20 validation levels, whitespace normalization and `validate_order` match. | refinement (pure) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity test `differential` with differential fuzzing. | **Tested (proof pending)** |
| `C3` | Byte-level prefix/sub/regex semantics and `regexToPrefix` behavior match. | refinement (pure) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity test `criteria` including RE2 and non-UTF-8 inputs. | **Tested (proof pending)** |
| `C4` | Route selection and `md5` ring placement, including collisions, match for `sendAllMatch`, `sendFirstMatch`, consistent hashing and `grafanaNet`. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `routing`, `criteria`, `grafananet`. | **Tested (proof pending)** |
| `C5` | Destination wire framing, pickle encoding, flush, reconnect, drop reasons and reconciliation of replayed Points match. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `pickle`, `outage`; peer-close detection and write/flush error accounting are not separately parity-gated (tracked in [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)). | **Partial** |
| `C6` | In-scope spool behavior is at-least-once, survives outages and kill -9, and refuses undrained Go spool files; the on-disk format is excluded. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `outage::sink_outage_loses_nothing`, `outage::relay_kill_during_an_outage_loses_nothing`; on-disk format exclusion in [ADR 0002](adr/0002-new-spool-format.md) and [contract §2](contract/drop-in.md#2-exclusions). | **Tested (proof pending)** |
| `C7` | Inputs drain and Destinations flush before exit. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity test `outage::termination_right_after_a_burst_loses_nothing`. | **Tested (proof pending)** |
| `C8` | In-scope TOML parsing, defaults, variable expansion and `[init]` commands match; inert fields are a known gap. | refinement (pure) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `routing`, `grafananet`; unit test `config::only_known_variables_expand`; BRO-48 adversarial corpus confirms startup accept/reject parity (empty destination matcher values reject; zero numeric destination options accepted; routing/matcher/pickle wire cases match); `log_level`, `pid_file`, `max_procs` and `bad_metrics_max_age` remain inert and open ([contract §5](contract/drop-in.md#5-known-gaps-and-exclusions-with-executable-witnesses), [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)). | **Partial** |
| `C9` | Counter, gauge, timer and histogram series names match the Oracle for in-scope features; counter values follow contract §3.4. | refinement (stateful) | none (no relay Lean model yet) | none (not started; [#40](https://github.com/zerosoul13/carbon-relay-rs/issues/40)) | Parity tests `instrumentation` (`counters_match`, `metric_series_names_match`, `timer_histogram_values_match`, `runtime_series_match`) value-check timer/histogram counts and per-report statistics against the Go Oracle (go-metrics `WindowSample` window, population std, interpolated percentiles; deterministic histogram byte counts exact, wall-clock timer statistics structural/invariant); Go-runtime GC and graphite reporter-internal series are excluded ([contract §2](contract/drop-in.md#2-exclusions)); timer moving-average rates remain Rust-native (invariant/unit checked) and percentiles use a 1028-sample per-window reservoir ([#13](https://github.com/zerosoul13/carbon-relay-rs/issues/13)). | **Tested (proof pending)** |

Parity tests are executable evidence, not proof. No clause advances to
**Proven drop-in** until it has a Lean contract model, a machine-checked
refinement proof linked to the Rust source, and the behavioural evidence above.
