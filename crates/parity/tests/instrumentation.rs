//! Operators alarm on these series, so names and counts must match.

use std::collections::BTreeMap;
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
