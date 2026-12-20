//! Upstream-named instrumentation, in the Oracle's metrics2.0 graphite format.
//!
//! The Go Oracle exposes four metric kinds through `stats` (a fork of go-metrics):
//! `Counter`, `Gauge`, `Histogram` and `Timer`, all reported under the
//! `service_is_carbon-relay-ng.instance_is_<instance>.` prefix. This module mirrors
//! the graphite serialisation of that library exactly: the series *names* match the
//! Oracle, so operators' dashboards keep resolving. Timers and histograms also carry
//! the meter/histogram statistics (min/max/mean/std/percentiles and the four rates).
//! Their statistics cover the samples since the previous report, matching go-metrics'
//! `WindowSample` snapshot semantics (a snapshot resets the window) and its formulas
//! (min/max/mean, population standard deviation, and interpolated percentiles). Timer
//! moving-average rates use a lazy per-report EWMA rather than go-metrics' 5-second
//! meter tick, so those rate values are Rust-native and checked by invariants and
//! unit tests rather than exact parity.
//!
//! The Oracle additionally reports process/runtime series through its `statsmt`
//! library under a second prefix, `carbon-relay-ng.stats.<instance>.`. The subset that
//! is meaningful for a Rust process is reported here (see [`statsmt_report`]); the
//! Go-GC-only series are excluded by ADR (a Rust process has no Go runtime).

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How many recent samples a histogram/timer keeps for percentile calculation.
const RESERVOIR: usize = 1028;

// ---- Handles ---------------------------------------------------------------

#[derive(Clone, Default)]
pub struct Counter {
    value: Arc<AtomicU64>,
    prom: Option<crate::prom::Counter>,
}

impl Counter {
    pub fn inc(&self) {
        self.value.fetch_add(1, Ordering::Relaxed);
        if let Some(prom) = &self.prom {
            prom.inc();
        }
    }
}

#[derive(Clone, Default)]
pub struct Gauge(Arc<AtomicI64>);

impl Gauge {
    pub fn set(&self, value: i64) {
        self.0.store(value, Ordering::Relaxed);
    }
}

/// A sliding reservoir of samples with running min/max/mean/variance.
#[derive(Default)]
struct Sample {
    count: u64,
    min: i64,
    max: i64,
    /// Running mean (Welford), zero for no samples.
    mean: f64,
    /// Running sum of squared deviations from the mean (Welford M2).
    m2: f64,
    reservoir: VecDeque<i64>,
}

impl Sample {
    fn update(&mut self, value: i64) {
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        self.count += 1;
        let delta = value as f64 - self.mean;
        self.mean += delta / self.count as f64;
        self.m2 += delta * (value as f64 - self.mean);
        if self.reservoir.len() == RESERVOIR {
            self.reservoir.pop_front();
        }
        self.reservoir.push_back(value);
    }

    /// Count, min, max, mean, standard deviation and the five percentiles the Oracle
    /// exports, over the samples in the current reporting window. Every value is zero
    /// for an empty sample, matching the Oracle.
    ///
    /// Like go-metrics' `WindowSample.Snapshot`, this consumes the window: the next
    /// report starts from zero. Min/max/mean/variance cover every sample in the window;
    /// the reservoir bounds percentile memory to the most recent [`RESERVOIR`] samples.
    fn snapshot(&mut self) -> Stats {
        let variance = if self.count == 0 {
            0.0
        } else {
            // go-metrics' SampleVariance divides by the sample count (population).
            self.m2 / self.count as f64
        };
        let percentiles = if self.reservoir.is_empty() {
            [0.0; 5]
        } else {
            let mut values: Vec<i64> = self.reservoir.iter().copied().collect();
            values.sort_unstable();
            let percentile = |p: f64| sample_percentile(&values, p);
            [
                percentile(0.5),
                percentile(0.75),
                percentile(0.95),
                percentile(0.99),
                percentile(0.999),
            ]
        };
        let stats = Stats {
            count: self.count,
            min: if self.count == 0 { 0 } else { self.min },
            max: if self.count == 0 { 0 } else { self.max },
            mean: if self.count == 0 { 0.0 } else { self.mean },
            std: variance.sqrt(),
            percentiles,
            rate1: 0.0,
            rate5: 0.0,
            rate15: 0.0,
            rate_mean: 0.0,
        };
        *self = Sample::default();
        stats
    }
}

/// go-metrics' `SamplePercentiles` for one percentile: nearest-rank interpolation
/// with `pos = p * (size + 1)`, clamped to the first/last value.
fn sample_percentile(values: &[i64], p: f64) -> f64 {
    let size = values.len();
    if size == 0 {
        return 0.0;
    }
    let pos = p * (size as f64 + 1.0);
    if pos < 1.0 {
        values[0] as f64
    } else if pos >= size as f64 {
        values[size - 1] as f64
    } else {
        let lower = values[pos as usize - 1] as f64;
        let upper = values[pos as usize] as f64;
        lower + (pos - pos.floor()) * (upper - lower)
    }
}

/// The values a histogram (or timer) reports.
struct Stats {
    count: u64,
    min: i64,
    max: i64,
    mean: f64,
    std: f64,
    percentiles: [f64; 5],
    rate1: f64,
    rate5: f64,
    rate15: f64,
    rate_mean: f64,
}

#[derive(Clone, Default)]
pub struct Histogram(Arc<Mutex<Sample>>);

impl Histogram {
    pub fn update(&self, value: i64) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .update(value);
    }
}

/// A timer: a histogram plus the one/five/fifteen-minute and mean rates the Oracle's
/// `NewCustomTimer` emits. Rates tick lazily on snapshot, as go-metrics does.
#[derive(Clone)]
pub struct Timer(Arc<Mutex<TimerState>>);

impl Default for Timer {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(TimerState::default())))
    }
}

impl Timer {
    pub fn update(&self, took: Duration) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.sample.update(took.as_nanos() as i64);
        state.uncounted += 1;
        state.total += 1;
    }
}

struct TimerState {
    sample: Sample,
    start: Instant,
    last_tick: Instant,
    /// Events since the previous snapshot, for the moving-average rates.
    uncounted: u64,
    /// Events since the timer was created, for `stat_is_mean__start` (the Go meter's
    /// cumulative count, which is not reset by a histogram snapshot).
    total: u64,
    rate1: f64,
    rate5: f64,
    rate15: f64,
}

impl Default for TimerState {
    fn default() -> Self {
        Self {
            sample: Sample::default(),
            start: Instant::now(),
            last_tick: Instant::now(),
            uncounted: 0,
            total: 0,
            rate1: 0.0,
            rate5: 0.0,
            rate15: 0.0,
        }
    }
}

impl TimerState {
    fn snapshot(&mut self) -> Stats {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&mut self, now: Instant) -> Stats {
        let mut stats = self.sample.snapshot();
        let elapsed = now.duration_since(self.last_tick).as_secs_f64();
        let uncounted = std::mem::take(&mut self.uncounted);
        if elapsed > 0.0 {
            let rate = uncounted as f64 / elapsed;
            self.rate1 = tick_ewma(self.rate1, rate, 60.0);
            self.rate5 = tick_ewma(self.rate5, rate, 300.0);
            self.rate15 = tick_ewma(self.rate15, rate, 900.0);
        }
        self.last_tick = now;
        let total = now.duration_since(self.start).as_secs_f64();
        stats.rate1 = self.rate1;
        stats.rate5 = self.rate5;
        stats.rate15 = self.rate15;
        stats.rate_mean = if total > 0.0 {
            self.total as f64 / total
        } else {
            0.0
        };
        stats
    }
}

/// One EWMA tick, using go-metrics' `1 - exp(-5s/period)` alpha.
fn tick_ewma(current: f64, rate: f64, period_seconds: f64) -> f64 {
    let alpha = 1.0 - (-5.0 / period_seconds).exp();
    alpha * rate + (1.0 - alpha) * current
}

// ---- Registry --------------------------------------------------------------

#[derive(Clone)]
enum Metric {
    Counter(Counter),
    Gauge(Gauge),
    Histogram(Histogram),
    Timer(Timer),
}

static REGISTRY: Mutex<BTreeMap<String, Metric>> = Mutex::new(BTreeMap::new());

pub fn counter(name: String) -> Counter {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    match registry.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            let counter = Counter::default();
            entry.insert(Metric::Counter(counter.clone()));
            counter
        }
        std::collections::btree_map::Entry::Occupied(entry) => match entry.get() {
            Metric::Counter(counter) => counter.clone(),
            _ => panic!("metric registered with a different kind"),
        },
    }
}

pub fn gauge(name: String) -> Gauge {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    match registry.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            let gauge = Gauge::default();
            entry.insert(Metric::Gauge(gauge.clone()));
            gauge
        }
        std::collections::btree_map::Entry::Occupied(entry) => match entry.get() {
            Metric::Gauge(gauge) => gauge.clone(),
            _ => panic!("metric registered with a different kind"),
        },
    }
}

pub fn histogram(name: String) -> Histogram {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    match registry.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            let histogram = Histogram::default();
            entry.insert(Metric::Histogram(histogram.clone()));
            histogram
        }
        std::collections::btree_map::Entry::Occupied(entry) => match entry.get() {
            Metric::Histogram(histogram) => histogram.clone(),
            _ => panic!("metric registered with a different kind"),
        },
    }
}

pub fn timer(name: String) -> Timer {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    match registry.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            let timer = Timer::default();
            entry.insert(Metric::Timer(timer.clone()));
            timer
        }
        std::collections::btree_map::Entry::Occupied(entry) => match entry.get() {
            Metric::Timer(timer) => timer.clone(),
            _ => panic!("metric registered with a different kind"),
        },
    }
}

// ---- Serialisation ---------------------------------------------------------

/// The Oracle's `carbon20.CountMetric` transform for the `_is_` (M20NoEquals) key form:
/// the `mtype_is_*` segment becomes `mtype_is_count`, every `unit_is_*` segment becomes
/// `unit_is_Metric` and a trailing `orig_unit_is_<unit>` is appended in order.
fn count_series(expanded: &str) -> String {
    let segments: Vec<&str> = expanded.split('.').collect();
    let mut changed: Vec<&str> = Vec::with_capacity(segments.len());
    let mut original_units: Vec<String> = Vec::new();
    for segment in segments {
        if let Some(unit) = segment.strip_prefix("unit_is_") {
            changed.push("unit_is_Metric");
            original_units.push(format!("orig_unit_is_{unit}"));
        } else if segment.starts_with("mtype_is_") {
            changed.push("mtype_is_count");
        } else {
            changed.push(segment);
        }
    }
    let mut out = changed.join(".");
    for unit in original_units {
        out.push('.');
        out.push_str(&unit);
    }
    out
}

/// Appends the histogram/timer statistics series for one expanded key.
fn push_stats(out: &mut String, expanded: &str, stats: &Stats, ts: u64, timer: bool) {
    out.push_str(&format!(
        "{} {} {ts}\n",
        count_series(expanded),
        stats.count
    ));
    out.push_str(&format!("{expanded}.stat_is_min {} {ts}\n", stats.min));
    out.push_str(&format!("{expanded}.stat_is_max {} {ts}\n", stats.max));
    out.push_str(&format!("{expanded}.stat_is_mean {:.2} {ts}\n", stats.mean));
    out.push_str(&format!("{expanded}.stat_is_std {:.2} {ts}\n", stats.std));
    for (suffix, value) in ["50", "75", "95", "99", "999"]
        .iter()
        .zip(stats.percentiles)
    {
        out.push_str(&format!(
            "{expanded}.stat_is_max_{suffix} {value:.2} {ts}\n"
        ));
    }
    if timer {
        out.push_str(&format!(
            "{expanded}.stat_is_mean__60 {:.2} {ts}\n",
            stats.rate1
        ));
        out.push_str(&format!(
            "{expanded}.stat_is_mean__300 {:.2} {ts}\n",
            stats.rate5
        ));
        out.push_str(&format!(
            "{expanded}.stat_is_mean__900 {:.2} {ts}\n",
            stats.rate15
        ));
        out.push_str(&format!(
            "{expanded}.stat_is_mean__start {:.2} {ts}\n",
            stats.rate_mean
        ));
    }
}

/// Reads one `VmSize:`/`VmRSS:` field (in KiB) from `/proc/self/status`, in bytes.
pub(crate) fn process_bytes(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix(field))?;
    let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kilobytes * 1024)
}

/// Process and memory series under the Oracle's `carbon-relay-ng.stats.<instance>.`
/// prefix. Only the series meaningful for a Rust process are reported; the Go-GC-only
/// series (`total_bytes_allocated`, `total_gc_cycles`, `gc.*`) have no Rust equivalent.
fn statsmt_report(instance: &str, ts: u64) -> String {
    let Some(stat) = proc_stat() else {
        return String::new();
    };
    let prefix = format!("carbon-relay-ng.stats.{instance}");
    let mut out = String::new();
    out.push_str(&format!(
        "{prefix}.process.virtual_memory_bytes.gauge64 {} {ts}\n",
        stat.vsize
    ));
    out.push_str(&format!(
        "{prefix}.process.resident_memory_bytes.gauge64 {} {ts}\n",
        stat.rss
    ));
    out.push_str(&format!(
        "{prefix}.process.minor_page_faults.counter64 {} {ts}\n",
        stat.minflt
    ));
    out.push_str(&format!(
        "{prefix}.process.major_page_faults.counter64 {} {ts}\n",
        stat.majflt
    ));
    out.push_str(&format!(
        "{prefix}.process.cpu_seconds_total.counter64 {} {ts}\n",
        stat.cpu_seconds
    ));
    // Go's `memory.bytes.obtained_from_sys` is the system bytes (VSZ) and
    // `memory.bytes.allocated_in_heap` is the resident set, both from /proc.
    out.push_str(&format!(
        "{prefix}.memory.bytes.obtained_from_sys.gauge64 {} {ts}\n",
        stat.vsize
    ));
    out.push_str(&format!(
        "{prefix}.memory.bytes.allocated_in_heap.gauge64 {} {ts}\n",
        stat.rss
    ));
    out
}

struct ProcStat {
    vsize: u64,
    rss: u64,
    minflt: u64,
    majflt: u64,
    cpu_seconds: f64,
}

/// Reads `/proc/self/stat`. Field positions are fixed on Linux; page size and clock
/// tick rate are the standard x86_64 values the relay targets.
fn proc_stat() -> Option<ProcStat> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The comm field is parenthesised and may itself contain spaces and `)`, so the
    // closing paren is the last `)` on the line.
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After comm, field N (1-based) sits at fields[N - 3].
    let minflt: u64 = fields.get(7)?.parse().ok()?;
    let majflt: u64 = fields.get(9)?.parse().ok()?;
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let vsize: u64 = fields.get(20)?.parse().ok()?;
    let rss_pages: u64 = fields.get(21)?.parse().ok()?;
    const PAGE_SIZE: u64 = 4096;
    const CLK_TCK: u64 = 100;
    Some(ProcStat {
        vsize,
        rss: rss_pages * PAGE_SIZE,
        minflt,
        majflt,
        cpu_seconds: (utime + stime) as f64 / CLK_TCK as f64,
    })
}

// ---- Reporting -------------------------------------------------------------

/// Every metric in carbon's plaintext format, under upstream's names.
fn report(instance: &str, unix_seconds: u64) -> String {
    let prefix = format!("service_is_carbon-relay-ng.instance_is_{instance}");
    let metrics: Vec<(String, Metric)> = {
        let registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        registry
            .iter()
            .map(|(name, metric)| (name.clone(), metric.clone()))
            .collect()
    };
    let mut out = String::new();
    for (name, metric) in metrics {
        let rest = name.replace('=', "_is_");
        match metric {
            Metric::Counter(counter) => {
                let value = counter.value.load(Ordering::Relaxed);
                out.push_str(&format!(
                    "{prefix}.mtype_is_counter.{rest} {value} {unix_seconds}\n"
                ));
            }
            Metric::Gauge(gauge) => {
                let value = gauge.0.load(Ordering::Relaxed);
                out.push_str(&format!(
                    "{prefix}.mtype_is_gauge.{rest} {value} {unix_seconds}\n"
                ));
            }
            Metric::Histogram(histogram) => {
                let mut sample = histogram.0.lock().unwrap_or_else(PoisonError::into_inner);
                let stats = sample.snapshot();
                let expanded = format!("{prefix}.mtype_is_gauge.{rest}");
                push_stats(&mut out, &expanded, &stats, unix_seconds, false);
            }
            Metric::Timer(timer) => {
                let mut state = timer.0.lock().unwrap_or_else(PoisonError::into_inner);
                let stats = state.snapshot();
                let expanded = format!("{prefix}.mtype_is_gauge.unit_is_ns.{rest}");
                push_stats(&mut out, &expanded, &stats, unix_seconds, true);
            }
        }
    }
    for (what, field) in [
        ("virtual_memory", "VmSize:"),
        ("memory_allocated", "VmRSS:"),
    ] {
        if let Some(bytes) = process_bytes(field) {
            out.push_str(&format!(
                "{prefix}.mtype_is_gauge.what_is_{what}.unit_is_Byte {bytes} {unix_seconds}\n"
            ));
        }
    }
    out.push_str(&statsmt_report(instance, unix_seconds));
    out
}

/// Sends a report to `address` every `interval`, on a fresh connection as upstream does.
pub fn send_reports(address: String, instance: String, interval: Duration) {
    thread::spawn(move || {
        loop {
            thread::sleep(interval);
            let now = UNIX_EPOCH.elapsed().map_or(0, |t| t.as_secs());
            let report = report(&instance, now);
            let sent =
                TcpStream::connect(&address).and_then(|mut s| s.write_all(report.as_bytes()));
            if let Err(error) = sent {
                eprintln!("instrumentation: cannot report to {address}: {error}");
            }
        }
    });
}

/// A counter that is reported to Graphite under its upstream name and to Prometheus
/// under a native contract name at the same time.
pub fn dual_counter(name: String, prom: crate::prom::Counter) -> Counter {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    match registry.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            let counter = Counter {
                value: Arc::new(AtomicU64::new(0)),
                prom: Some(prom),
            };
            entry.insert(Metric::Counter(counter.clone()));
            counter
        }
        std::collections::btree_map::Entry::Occupied(entry) => match entry.get() {
            Metric::Counter(counter) => {
                let mut counter = counter.clone();
                counter.prom = Some(prom);
                counter
            }
            _ => panic!("metric registered with a different kind"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stats registry is process-wide and a report snapshots (and resets) the
    /// histogram/timer windows, so these tests must not run concurrently.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn value(report: &str, series: &str) -> String {
        let prefix = format!("{series} ");
        let line = report
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing series {series} in report:\n{report}"));
        line.split(' ').nth(1).expect("value column").to_string()
    }

    fn assert_stat(report: &str, base: &str, suffix: &str, want: &str) {
        let series = format!("{base}{suffix}");
        assert_eq!(value(report, &series), want, "{series}");
    }

    #[test]
    fn count_series_matches_the_oracle_transform() {
        let _guard = lock();
        // Verified against the Oracle binary's output for a timer and a histogram.
        assert_eq!(
            count_series(
                "s.instance_is_c.mtype_is_gauge.unit_is_ns.dest_is_x.what_is_durationWrite"
            ),
            "s.instance_is_c.mtype_is_count.unit_is_Metric.dest_is_x.what_is_durationWrite.orig_unit_is_ns"
        );
        assert_eq!(
            count_series("s.instance_is_c.mtype_is_gauge.dest_is_x.unit_is_B.what_is_FlushSize"),
            "s.instance_is_c.mtype_is_count.dest_is_x.unit_is_Metric.what_is_FlushSize.orig_unit_is_B"
        );
    }

    #[test]
    fn gauge_and_counter_expand_to_upstream_names() {
        let _guard = lock();
        let gauge = gauge("dest=x.unit=Metric.what=bufferSize".into());
        gauge.set(30_000);
        let counter = counter("unit=Metric.direction=in".into());
        counter.inc();
        let report = report("c", 1);
        assert!(report.contains(
            "service_is_carbon-relay-ng.instance_is_c.mtype_is_gauge.dest_is_x.unit_is_Metric.what_is_bufferSize 30000 1"
        ));
        assert!(report.contains(
            "service_is_carbon-relay-ng.instance_is_c.mtype_is_counter.unit_is_Metric.direction_is_in 1 1"
        ));
    }

    #[test]
    fn timer_emits_histogram_stats_and_rates() {
        let _guard = lock();
        let base = "service_is_carbon-relay-ng.instance_is_c.mtype_is_gauge.\
                    unit_is_ns.dest_is_timer_stats_unit.what_is_durationWrite";
        let count_series = "service_is_carbon-relay-ng.instance_is_c.mtype_is_count.\
                            unit_is_Metric.dest_is_timer_stats_unit.what_is_durationWrite.orig_unit_is_ns";
        let timer = timer("dest=timer_stats_unit.what=durationWrite".into());
        for nanos in [100, 200, 300, 400, 500] {
            timer.update(Duration::from_nanos(nanos));
        }
        let first = report("c", 1);
        assert_eq!(value(&first, count_series), "5");
        assert_stat(&first, base, ".stat_is_min", "100");
        assert_stat(&first, base, ".stat_is_max", "500");
        assert_stat(&first, base, ".stat_is_mean", "300.00");
        // Population variance: 20000, sqrt = 141.42.
        assert_stat(&first, base, ".stat_is_std", "141.42");
        assert_stat(&first, base, ".stat_is_max_50", "300.00");
        assert_stat(&first, base, ".stat_is_max_75", "450.00");
        assert_stat(&first, base, ".stat_is_max_95", "500.00");
        assert_stat(&first, base, ".stat_is_max_99", "500.00");
        assert_stat(&first, base, ".stat_is_max_999", "500.00");
        for suffix in [
            ".stat_is_mean__60",
            ".stat_is_mean__300",
            ".stat_is_mean__900",
            ".stat_is_mean__start",
        ] {
            let rate: f64 = value(&first, &format!("{base}{suffix}"))
                .parse()
                .expect("rate is numeric");
            assert!(rate.is_finite() && rate >= 0.0, "{suffix}={rate}");
        }

        // A report snapshots the window, like go-metrics' WindowSample: the next
        // report starts again from an empty sample.
        let next = report("c", 1);
        assert_eq!(value(&next, count_series), "0");
        assert_stat(&next, base, ".stat_is_min", "0");
        assert_stat(&next, base, ".stat_is_max", "0");
        assert_stat(&next, base, ".stat_is_mean", "0.00");
        assert_stat(&next, base, ".stat_is_std", "0.00");
        assert_stat(&next, base, ".stat_is_max_50", "0.00");
    }

    #[test]
    fn histogram_statistics_use_go_metrics_formulas() {
        let _guard = lock();
        let base = "service_is_carbon-relay-ng.instance_is_c.mtype_is_gauge.\
                    dest_is_hist_stats_unit.unit_is_B.what_is_FlushSize.type_is_ticker";
        let count_series = "service_is_carbon-relay-ng.instance_is_c.mtype_is_count.\
                            dest_is_hist_stats_unit.unit_is_Metric.what_is_FlushSize.type_is_ticker.orig_unit_is_B";
        let histogram = histogram("dest=hist_stats_unit.unit=B.what=FlushSize.type=ticker".into());
        for value in [10, 20, 30, 40] {
            histogram.update(value);
        }
        let first = report("c", 1);
        assert_eq!(value(&first, count_series), "4");
        assert_stat(&first, base, ".stat_is_min", "10");
        assert_stat(&first, base, ".stat_is_max", "40");
        assert_stat(&first, base, ".stat_is_mean", "25.00");
        // Population variance 125, sqrt = 11.18.
        assert_stat(&first, base, ".stat_is_std", "11.18");
        // go-metrics interpolates at pos = p * (size + 1).
        assert_stat(&first, base, ".stat_is_max_50", "25.00");
        assert_stat(&first, base, ".stat_is_max_75", "37.50");
        assert_stat(&first, base, ".stat_is_max_95", "40.00");
        assert_stat(&first, base, ".stat_is_max_99", "40.00");
        assert_stat(&first, base, ".stat_is_max_999", "40.00");

        let next = report("c", 1);
        assert_eq!(value(&next, count_series), "0");
        assert_stat(&next, base, ".stat_is_mean", "0.00");
    }

    #[test]
    fn tick_ewma_matches_go_metrics_alpha() {
        let _guard = lock();
        for period in [60.0_f64, 300.0_f64, 900.0_f64] {
            let alpha = 1.0 - (-5.0 / period).exp();
            let got = tick_ewma(0.0, 10.0, period);
            assert!((got - 10.0 * alpha).abs() < 1e-12, "period {period}: {got}");
            let decayed = tick_ewma(4.0, 0.0, period);
            assert!(
                (decayed - 4.0 * (1.0 - alpha)).abs() < 1e-12,
                "period {period}: {decayed}"
            );
        }
    }

    #[test]
    fn timer_rates_use_elapsed_time_between_injected_snapshots() {
        let _guard = lock();
        let start = Instant::now();
        let mut state = TimerState {
            sample: Sample::default(),
            start,
            last_tick: start,
            uncounted: 4,
            total: 4,
            rate1: 0.0,
            rate5: 0.0,
            rate15: 0.0,
        };
        for nanos in [100, 200, 300, 400] {
            state.sample.update(nanos);
        }
        let now = start + Duration::from_secs(2);
        let stats = state.snapshot_at(now);
        assert_eq!(stats.count, 4);
        assert_eq!(stats.min, 100);
        assert_eq!(stats.max, 400);
        let instant_rate = 4.0 / 2.0;
        let expect = |period: f64| instant_rate * (1.0 - (-5.0 / period).exp());
        assert!((stats.rate1 - expect(60.0)).abs() < 1e-12);
        assert!((stats.rate5 - expect(300.0)).abs() < 1e-12);
        assert!((stats.rate15 - expect(900.0)).abs() < 1e-12);
        assert!((stats.rate_mean - 2.0).abs() < 1e-12); // 4 updates over 2 wall seconds

        // The histogram window resets, and a quiet interval decays the EWMAs.
        let stats = state.snapshot_at(now + Duration::from_secs(2));
        assert_eq!(stats.count, 0);
        let alpha = 1.0 - (-5.0_f64 / 60.0).exp();
        assert!((stats.rate1 - expect(60.0) * (1.0 - alpha)).abs() < 1e-12);
        assert!((stats.rate_mean - 1.0).abs() < 1e-12); // 4 updates over 4 wall seconds
    }

    #[test]
    fn empty_histogram_reports_zero_statistics() {
        let _guard = lock();
        histogram("dest=empty_unit_test.unit=B.what=FlushSize.type=ticker".into());
        let report = report("c", 1);
        // The registry is process-wide and other tests register live destinations.
        let name = "service_is_carbon-relay-ng.instance_is_c.mtype_is_gauge.\
                    dest_is_empty_unit_test.unit_is_B.what_is_FlushSize.type_is_ticker.stat_is_mean";
        let line = report
            .lines()
            .find(|line| line.starts_with(&format!("{name} ")))
            .unwrap();
        assert!(line.ends_with("0.00 1"), "{line}");
    }
}
