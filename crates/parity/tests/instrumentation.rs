//! Operators alarm on these series, so names, counts and statistic values must match.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use parity::{Scenario, corpus, oracle_binary, run, subject_binary};

type Report = BTreeMap<String, String>;

/// The series name with the destination port blanked.
fn blank_port(name: &str) -> String {
    match name.split_once("_127_0_0_1_") {
        Some((head, tail)) => format!(
            "{head}{}",
            tail.trim_start_matches(|c: char| c.is_ascii_digit())
        ),
        None => name.to_string(),
    }
}

/// Runs `binary` with a Graphite listener and one destination. Returns the
/// delivered lines (including their newline) and the instrumentation reports
/// in timestamp order, each series value keyed by port-blanked name.
fn collect(
    binary: &Path,
    spooled: bool,
    flush_ms: Option<u64>,
    input: &[u8],
) -> (Vec<Vec<u8>>, Vec<Report>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let received = Arc::new(Mutex::new(Vec::<String>::new()));
    let reports = received.clone();
    thread::spawn(move || {
        // The Go relay also holds a second connection open, so each needs its own reader.
        for mut stream in listener.incoming().flatten() {
            let reports = reports.clone();
            thread::spawn(move || {
                let mut report = String::new();
                if stream.read_to_string(&mut report).is_ok() {
                    reports.lock().expect("lock").push(report);
                }
            });
        }
    });
    let mut options = String::new();
    if spooled {
        options.push_str(" spool=true");
    }
    if let Some(flush_ms) = flush_ms {
        options.push_str(&format!(" flush={flush_ms}"));
    }
    let routes = format!(
        r#"
[[route]]
key = "all"
type = "sendAllMatch"
prefix = "dc"
destinations = ["127.0.0.1:{{sink0}}{options}"]

[instrumentation]
graphite_addr = "127.0.0.1:{port}"
graphite_interval = 1000
"#
    );
    let scenario = Scenario {
        routes: &routes,
        sinks: 1,
        input,
        pickle: false,
    };
    let delivered = run(binary, &scenario);
    let mut by_time: BTreeMap<u64, Report> = BTreeMap::new();
    for text in received.lock().expect("lock").iter() {
        for line in text.lines() {
            let mut words = line.split(' ');
            let (Some(name), Some(value), Some(ts)) = (words.next(), words.next(), words.next())
            else {
                continue;
            };
            let Ok(ts) = ts.parse::<u64>() else {
                continue;
            };
            by_time
                .entry(ts)
                .or_default()
                .insert(blank_port(name), value.to_string());
        }
    }
    let lines = delivered.into_iter().flatten().collect();
    (lines, by_time.into_values().collect())
}

/// The last value of every relay counter, with the destination port blanked.
fn counters(binary: &Path) -> BTreeMap<String, String> {
    let input = corpus(500);
    let (_, reports) = collect(binary, false, None, &input);
    let mut out = BTreeMap::new();
    for report in reports {
        for (name, value) in report {
            if name.starts_with("service_is_")
                && name.contains(".mtype_is_counter.")
                // Aggregators are not migrated.
                && !name.contains("aggregator")
            {
                out.insert(name, value);
            }
        }
    }
    out
}

#[test]
fn counters_match() {
    let want = counters(&oracle_binary());
    assert!(want.len() > 5, "Oracle reported {want:?}");
    assert_eq!(want, counters(&subject_binary()));
}

/// Every metric series name the relay reports, with the destination port blanked.
fn series_names(binary: &Path) -> BTreeSet<String> {
    // A spooled destination exercises the destination, spool and table series together.
    let input = corpus(500);
    let (_, reports) = collect(binary, true, None, &input);
    reports
        .into_iter()
        .flat_map(|report| report.into_keys())
        .collect()
}

#[test]
fn metric_series_names_match() {
    // Aggregators are not migrated, and `spool_write` is a Rust-only extension (the Go
    // Oracle silently loses a Point on a spool write error and never counts it).
    let in_scope = |name: &str| {
        name.starts_with("service_is_")
            && !name.contains("aggregator")
            && !name.contains("reason_is_spool_write")
    };
    let oracle: BTreeSet<String> = series_names(&oracle_binary())
        .into_iter()
        .filter(|name| in_scope(name))
        .collect();
    assert!(
        oracle
            .iter()
            .any(|name| name.contains("what_is_durationWrite")),
        "Oracle reported no timer series: {oracle:#?}"
    );
    assert!(
        oracle.iter().any(|name| name.contains("what_is_FlushSize")),
        "Oracle reported no histogram series: {oracle:#?}"
    );
    assert!(
        oracle
            .iter()
            .any(|name| name.contains("what_is_numBuffered")),
        "Oracle reported no gauge series: {oracle:#?}"
    );
    assert!(
        oracle
            .iter()
            .any(|name| name.contains("status_is_buffered")),
        "Oracle reported no spool gauge: {oracle:#?}"
    );
    let rust: BTreeSet<String> = series_names(&subject_binary())
        .into_iter()
        .filter(|name| in_scope(name))
        .collect();
    assert_eq!(oracle, rust);
}

/// The value of the unique series ending in `suffix`.
fn series<'a>(report: &'a Report, suffix: &str) -> &'a str {
    report
        .iter()
        .find_map(|(name, value)| name.ends_with(suffix).then_some(value.as_str()))
        .unwrap_or_else(|| panic!("missing series ending {suffix} in report: {report:#?}"))
}

fn number<T: std::str::FromStr>(report: &Report, suffix: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    series(report, suffix)
        .parse()
        .unwrap_or_else(|error| panic!("bad value for {suffix}: {error:?}"))
}

/// go-metrics' `SamplePercentiles` for one percentile, `pos = p * (size + 1)`.
fn go_percentile(values: &[i64], p: f64) -> f64 {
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

const FLUSH_COUNT: &str =
    ".dest_is_all.unit_is_Metric.what_is_FlushSize.type_is_ticker.orig_unit_is_B";
const FLUSH_BASE: &str = ".dest_is_all.unit_is_B.what_is_FlushSize.type_is_ticker";
const WRITE_COUNT: &str = ".unit_is_Metric.dest_is_all.what_is_durationWrite.orig_unit_is_ns";
const WRITE_BASE: &str = ".dest_is_all.what_is_durationWrite";

#[test]
fn timer_histogram_values_match() {
    const PERCENTILES: [(&str, f64); 5] = [
        ("50", 0.5),
        ("75", 0.75),
        ("95", 0.95),
        ("99", 0.99),
        ("999", 0.999),
    ];
    // One line makes the durationWrite timer's single sample exact in structure
    // (min = max = mean = percentiles, std = 0), and the short flush interval puts
    // several deterministic byte counts in each report window, exercising count,
    // mean, population std and percentile interpolation.
    let input = b"dc0.host0.cpu0.user 7 1700000000\n";
    let (oracle_lines, oracle_reports) = collect(&oracle_binary(), false, Some(100), input);
    let (rust_lines, rust_reports) = collect(&subject_binary(), false, Some(100), input);
    assert_eq!(oracle_lines.len(), 1, "oracle delivered {oracle_lines:?}");
    assert_eq!(rust_lines.len(), 1, "rust delivered {rust_lines:?}");
    assert_eq!(oracle_lines, rust_lines, "delivered lines differ");
    let oracle_bytes: i64 = oracle_lines.iter().map(|line| line.len() as i64).sum();
    assert!(oracle_bytes > 0, "no bytes delivered");

    for (label, all_reports) in [("oracle", &oracle_reports), ("rust", &rust_reports)] {
        // The Go oracle's runtime reporter sends carbon-relay-ng.stats.* on a second
        // connection at its own cadence; only reports carrying service_is_ series are
        // comparable here.
        let reports: Vec<&Report> = all_reports
            .iter()
            .filter(|report| report.keys().any(|name| name.ends_with(FLUSH_COUNT)))
            .collect();
        assert!(
            !reports.is_empty(),
            "{label} sent no instrumentation reports"
        );
        let mut saw_flush_sample = false;
        let mut saw_multiple_flushes = false;
        let mut writes = 0u64;
        for report in reports {
            // Histogram: FlushSize.type=ticker only receives the delivered byte count and
            // empty (zero-byte) ticker flushes, so the statistic values are deterministic
            // functions of the sample count and the delivered bytes.
            let count: u64 = number(report, FLUSH_COUNT);
            let min: i64 = number(report, &format!("{FLUSH_BASE}.stat_is_min"));
            let max: i64 = number(report, &format!("{FLUSH_BASE}.stat_is_max"));
            let mean: f64 = number(report, &format!("{FLUSH_BASE}.stat_is_mean"));
            let std: f64 = number(report, &format!("{FLUSH_BASE}.stat_is_std"));
            if count == 0 {
                assert_eq!((min, max), (0, 0), "{label} empty FlushSize min/max");
                assert_eq!(mean, 0.0, "{label} empty FlushSize mean");
                assert_eq!(std, 0.0, "{label} empty FlushSize std");
                for (name, _) in PERCENTILES {
                    let p: f64 = number(report, &format!("{FLUSH_BASE}.stat_is_max_{name}"));
                    assert_eq!(p, 0.0, "{label} empty FlushSize p{name}");
                }
            } else {
                assert!(
                    min == 0 || min == oracle_bytes,
                    "{label} FlushSize min {min} is neither 0 nor {oracle_bytes}"
                );
                assert!(
                    max == 0 || max == oracle_bytes,
                    "{label} FlushSize max {max} is neither 0 nor {oracle_bytes}"
                );
                assert!(min <= max, "{label} FlushSize min {min} > max {max}");
                let nonzero = usize::from(max == oracle_bytes);
                if nonzero == 1 {
                    saw_flush_sample = true;
                }
                if count > 1 {
                    saw_multiple_flushes = true;
                }
                let expected_min = if count == 1 { max } else { 0 };
                assert_eq!(
                    min, expected_min,
                    "{label} FlushSize min for {count} samples"
                );
                let expected_mean = nonzero as f64 * oracle_bytes as f64 / count as f64;
                assert!(
                    (mean - expected_mean).abs() <= 0.011,
                    "{label} FlushSize mean {mean} != {expected_mean} for {count} samples"
                );
                // go-metrics' SampleVariance is the population variance.
                let expected_std = if nonzero == 1 {
                    oracle_bytes as f64 * ((count - 1) as f64).sqrt() / count as f64
                } else {
                    0.0
                };
                assert!(
                    (std - expected_std).abs() <= 0.011,
                    "{label} FlushSize std {std} != {expected_std} for {count} samples"
                );
                let mut samples = vec![0i64; count as usize];
                if nonzero == 1 {
                    samples[count as usize - 1] = oracle_bytes;
                }
                for (name, p) in PERCENTILES {
                    let got: f64 = number(report, &format!("{FLUSH_BASE}.stat_is_max_{name}"));
                    let want = go_percentile(&samples, p);
                    assert!(
                        (got - want).abs() <= 0.011,
                        "{label} FlushSize p{name} {got} != {want} for {count} samples (max {max})"
                    );
                }
            }

            // Timer: durationWrite saw exactly one line, so its wall-clock value is
            // unknown but every single-sample statistic must equal that value.
            let count: u64 = number(report, WRITE_COUNT);
            if count == 0 {
                continue;
            }
            assert_eq!(count, 1, "{label} durationWrite count for one line");
            writes += count;
            let min: i64 = number(report, &format!("{WRITE_BASE}.stat_is_min"));
            let max: i64 = number(report, &format!("{WRITE_BASE}.stat_is_max"));
            let mean: f64 = number(report, &format!("{WRITE_BASE}.stat_is_mean"));
            let std: f64 = number(report, &format!("{WRITE_BASE}.stat_is_std"));
            assert!(min >= 0, "{label} durationWrite min {min}");
            assert_eq!(min, max, "{label} single-sample min/max");
            assert!(
                (mean - max as f64).abs() <= 0.011,
                "{label} single-sample mean {mean} != {max}"
            );
            assert_eq!(std, 0.0, "{label} single-sample std");
            for (name, _) in PERCENTILES {
                let p: f64 = number(report, &format!("{WRITE_BASE}.stat_is_max_{name}"));
                assert!(
                    (p - max as f64).abs() <= 0.011,
                    "{label} single-sample p{name} {p} != {max}"
                );
            }
            for suffix in [
                ".stat_is_mean__60",
                ".stat_is_mean__300",
                ".stat_is_mean__900",
            ] {
                let rate: f64 = number(report, &format!("{WRITE_BASE}{suffix}"));
                assert!(
                    rate.is_finite() && rate >= 0.0,
                    "{label} durationWrite {suffix} {rate}"
                );
            }
            let mean_rate: f64 = number(report, &format!("{WRITE_BASE}.stat_is_mean__start"));
            assert!(
                mean_rate.is_finite() && mean_rate > 0.0,
                "{label} durationWrite stat_is_mean__start {mean_rate}"
            );
        }
        assert!(
            saw_flush_sample,
            "{label} reported no FlushSize sample of {oracle_bytes} bytes"
        );
        assert!(
            saw_multiple_flushes,
            "{label} reported no report window with multiple FlushSize samples"
        );
        assert_eq!(
            writes,
            oracle_lines.len() as u64,
            "{label} durationWrite count does not match delivered lines"
        );
    }

    // Families that received no samples report zero statistics in both binaries.
    for report in oracle_reports
        .iter()
        .chain(rust_reports.iter())
        .filter(|report| report.keys().any(|name| name.ends_with(FLUSH_COUNT)))
    {
        for suffix in [
            ".unit_is_Metric.dest_is_all.what_is_durationFlush.type_is_manual.orig_unit_is_ns",
            ".unit_is_Metric.dest_is_all.what_is_durationFlush.type_is_overflow.orig_unit_is_ns",
            ".dest_is_all.unit_is_Metric.what_is_FlushSize.type_is_manual.orig_unit_is_B",
        ] {
            assert_eq!(series(report, suffix), "0", "{suffix}");
        }
        for base in [
            ".dest_is_all.what_is_durationFlush.type_is_manual",
            ".dest_is_all.what_is_durationFlush.type_is_overflow",
            ".dest_is_all.unit_is_B.what_is_FlushSize.type_is_manual",
        ] {
            for suffix in [
                ".stat_is_min",
                ".stat_is_max",
                ".stat_is_mean",
                ".stat_is_std",
                ".stat_is_max_50",
                ".stat_is_max_75",
                ".stat_is_max_95",
                ".stat_is_max_99",
                ".stat_is_max_999",
            ] {
                assert_eq!(
                    number::<f64>(report, &format!("{base}{suffix}")),
                    0.0,
                    "{base}{suffix}"
                );
            }
        }
    }
}

#[test]
fn runtime_series_match() {
    // The runtime series a Rust process can honestly report: process telemetry plus the
    // two memory gauges mapped from /proc. The Go-GC-only series are excluded by ADR.
    const IN_SCOPE: [&str; 7] = [
        "process.virtual_memory_bytes.gauge64",
        "process.resident_memory_bytes.gauge64",
        "process.minor_page_faults.counter64",
        "process.major_page_faults.counter64",
        "process.cpu_seconds_total.counter64",
        "memory.bytes.obtained_from_sys.gauge64",
        "memory.bytes.allocated_in_heap.gauge64",
    ];
    let strip = |name: &str| {
        name.strip_prefix("carbon-relay-ng.stats.")
            .and_then(|rest| rest.split_once('.').map(|(_, series)| series))
            .unwrap_or(name)
            .to_string()
    };
    let collect = |binary: &Path| -> BTreeSet<String> {
        series_names(binary)
            .into_iter()
            .filter(|name| name.starts_with("carbon-relay-ng.stats."))
            .map(|name| strip(&name))
            .collect()
    };
    let oracle = collect(&oracle_binary());
    let rust = collect(&subject_binary());
    for series in IN_SCOPE {
        assert!(
            oracle.contains(series),
            "Oracle missing runtime series {series}: {oracle:#?}"
        );
        assert!(
            rust.contains(series),
            "Rust missing runtime series {series}: {rust:#?}"
        );
    }
    assert!(
        !rust.iter().any(|name| {
            name.starts_with("memory.gc.")
                || name.starts_with("memory.total_")
                || name.contains("total_gc_cycles")
        }),
        "Rust fabricated Go-GC-only series: {rust:#?}"
    );
}
