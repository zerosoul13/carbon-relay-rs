//! Named counters, using upstream's series names.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

static COUNTERS: Mutex<BTreeMap<String, Counter>> = Mutex::new(BTreeMap::new());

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

/// Every counter in carbon's plaintext format, under upstream's names.
fn report(instance: &str, unix_seconds: u64) -> String {
    let prefix = format!("service_is_carbon-relay-ng.instance_is_{instance}");
    let counters = COUNTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut out: String = counters
        .iter()
        .map(|(name, counter)| {
            let name = name.replace('=', "_is_");
            let value = counter.value.load(Ordering::Relaxed);
            format!("{prefix}.mtype_is_counter.{name} {value} {unix_seconds}\n")
        })
        .collect();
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
    out
}

pub(crate) fn process_bytes(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix(field))?;
    let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kilobytes * 1024)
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

pub fn counter(name: String) -> Counter {
    let mut counters = COUNTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let value = counters.entry(name).or_default().value.clone();
    Counter { value, prom: None }
}

/// A counter that is reported to Graphite under its upstream name and to Prometheus
/// under a native contract name at the same time.
pub fn dual_counter(name: String, prom: crate::prom::Counter) -> Counter {
    let mut counters = COUNTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let value = counters.entry(name).or_default().value.clone();
    Counter {
        value,
        prom: Some(prom),
    }
}
