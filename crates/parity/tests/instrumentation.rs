//! Operators alarm on these series, so names and counts must match.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use parity::{Scenario, corpus, oracle_binary, run, subject_binary};

/// The last value of every relay counter, with the destination port blanked.
fn counters(binary: &Path) -> BTreeMap<String, String> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let received = Arc::new(Mutex::new(String::new()));
    let reports = received.clone();
    thread::spawn(move || {
        // The Go relay also holds a second connection open, so each needs its own reader.
        for mut stream in listener.incoming().flatten() {
            let reports = reports.clone();
            thread::spawn(move || {
                let mut report = String::new();
                if stream.read_to_string(&mut report).is_ok() {
                    reports.lock().expect("lock").push_str(&report);
                }
            });
        }
    });
    let routes = format!(
        r#"
[[route]]
key = "all"
type = "sendAllMatch"
prefix = "dc"
destinations = ["127.0.0.1:{{sink0}}"]

[instrumentation]
graphite_addr = "127.0.0.1:{port}"
graphite_interval = 1000
"#
    );
    let input = corpus(500);
    let scenario = Scenario {
        routes: &routes,
        sinks: 1,
        input: &input,
        pickle: false,
    };
    let delivered = run(binary, &scenario);
    let sink_port = |name: &str| match name.split_once("_127_0_0_1_") {
        Some((head, tail)) => format!(
            "{head}{}",
            tail.trim_start_matches(|c: char| c.is_ascii_digit())
        ),
        None => name.to_string(),
    };
    assert!(!delivered[0].is_empty());
    let report = received.lock().expect("lock");
    report
        .lines()
        .filter(|l| l.starts_with("service_is_") && l.contains(".mtype_is_counter."))
        // Aggregators are not migrated.
        .filter(|l| !l.contains("aggregator"))
        .filter_map(|l| {
            let mut words = l.split(' ');
            Some((sink_port(words.next()?), words.next()?.to_string()))
        })
        .collect()
}

#[test]
fn counters_match() {
    let want = counters(&oracle_binary());
    assert!(want.len() > 5, "Oracle reported {want:?}");
    assert_eq!(want, counters(&subject_binary()));
}

/// Every metric series name the relay reports, with the destination port blanked.
fn series_names(binary: &Path) -> BTreeSet<String> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let received = Arc::new(Mutex::new(String::new()));
    let reports = received.clone();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let reports = reports.clone();
            thread::spawn(move || {
                let mut report = String::new();
                if stream.read_to_string(&mut report).is_ok() {
                    reports.lock().expect("lock").push_str(&report);
                }
            });
        }
    });
    // A spooled destination exercises the destination, spool and table series together.
    let routes = format!(
        r#"
[[route]]
key = "all"
type = "sendAllMatch"
prefix = "dc"
destinations = ["127.0.0.1:{{sink0}} spool=true"]

[instrumentation]
graphite_addr = "127.0.0.1:{port}"
graphite_interval = 1000
"#
    );
    let input = corpus(500);
    let scenario = Scenario {
        routes: &routes,
        sinks: 1,
        input: &input,
        pickle: false,
    };
    run(binary, &scenario);
    let sink_port = |name: &str| match name.split_once("_127_0_0_1_") {
        Some((head, tail)) => format!(
            "{head}{}",
            tail.trim_start_matches(|c: char| c.is_ascii_digit())
        ),
        None => name.to_string(),
    };
    received
        .lock()
        .expect("lock")
        .lines()
        .filter_map(|line| line.split(' ').next())
        .map(sink_port)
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
