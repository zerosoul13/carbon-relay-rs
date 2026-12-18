//! Native Prometheus metrics and the `/metrics`, `/health` and `/readyz` HTTP endpoints.
//!
//! The Graphite counters in [`crate::stats`] mirror upstream carbon-relay-ng. This module is
//! additive: it exposes the shared Prometheus contract used by the Graphite stack without
//! changing how points are routed or how upstream counters are reported.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::stats;

/// Latency buckets shared by every duration histogram in the stack.
pub const LATENCY_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[derive(Clone)]
pub struct Counter(Arc<AtomicU64>);

impl Counter {
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct Gauge(Arc<GaugeInner>);

enum GaugeInner {
    Value(AtomicI64),
    Callback(Box<dyn Fn() -> f64 + Send + Sync>),
}

impl Gauge {
    pub fn set(&self, value: i64) {
        if let GaugeInner::Value(current) = &*self.0 {
            current.store(value, Ordering::Relaxed);
        }
    }

    pub fn get(&self) -> f64 {
        match &*self.0 {
            GaugeInner::Value(current) => current.load(Ordering::Relaxed) as f64,
            GaugeInner::Callback(callback) => callback(),
        }
    }
}

#[derive(Clone)]
pub struct Histogram(Arc<HistogramInner>);

struct HistogramInner {
    buckets: &'static [f64],
    counts: Vec<AtomicU64>,
    sum_nanos: AtomicU64,
    count: AtomicU64,
}

impl HistogramInner {
    fn new(buckets: &'static [f64]) -> Self {
        Self {
            buckets,
            counts: buckets.iter().map(|_| AtomicU64::new(0)).collect(),
            sum_nanos: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }
}

impl Histogram {
    pub fn observe(&self, seconds: f64) {
        let seconds = if seconds.is_finite() && seconds >= 0.0 {
            seconds
        } else {
            0.0
        };
        // Buckets are cumulative, so every bound at or above the observation goes up.
        for (count, bound) in self.0.counts.iter().zip(self.0.buckets) {
            if seconds <= *bound {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.0.count.fetch_add(1, Ordering::Relaxed);
        self.0
            .sum_nanos
            .fetch_add((seconds * 1e9) as u64, Ordering::Relaxed);
    }
}

enum Family {
    Counter {
        help: &'static str,
        series: BTreeMap<String, Arc<AtomicU64>>,
    },
    Gauge {
        help: &'static str,
        series: BTreeMap<String, Gauge>,
    },
    Histogram {
        help: &'static str,
        series: BTreeMap<String, Arc<HistogramInner>>,
    },
}

impl Family {
    fn help(&self) -> &'static str {
        match self {
            Family::Counter { help, .. }
            | Family::Gauge { help, .. }
            | Family::Histogram { help, .. } => help,
        }
    }
}

#[derive(Default)]
struct Registry {
    families: BTreeMap<&'static str, Family>,
}

impl Registry {
    fn counter(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
    ) -> Counter {
        let labels_key = canonical_labels(labels);
        let family = self
            .families
            .entry(name)
            .or_insert_with(|| Family::Counter {
                help,
                series: BTreeMap::new(),
            });
        let Family::Counter { series, .. } = family else {
            panic!("metric {name} was registered with two different types");
        };
        let value = series.entry(labels_key).or_default().clone();
        Counter(value)
    }

    fn gauge(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
    ) -> Gauge {
        let labels_key = canonical_labels(labels);
        let family = self.families.entry(name).or_insert_with(|| Family::Gauge {
            help,
            series: BTreeMap::new(),
        });
        let Family::Gauge { series, .. } = family else {
            panic!("metric {name} was registered with two different types");
        };
        series
            .entry(labels_key)
            .or_insert_with(|| Gauge(Arc::new(GaugeInner::Value(AtomicI64::new(0)))))
            .clone()
    }

    fn gauge_fn(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        callback: impl Fn() -> f64 + Send + Sync + 'static,
    ) -> Gauge {
        let labels_key = canonical_labels(labels);
        let family = self.families.entry(name).or_insert_with(|| Family::Gauge {
            help,
            series: BTreeMap::new(),
        });
        let Family::Gauge { series, .. } = family else {
            panic!("metric {name} was registered with two different types");
        };
        series
            .entry(labels_key)
            .or_insert_with(|| Gauge(Arc::new(GaugeInner::Callback(Box::new(callback)))))
            .clone()
    }

    fn histogram(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        buckets: &'static [f64],
    ) -> Histogram {
        let labels_key = canonical_labels(labels);
        let family = self
            .families
            .entry(name)
            .or_insert_with(|| Family::Histogram {
                help,
                series: BTreeMap::new(),
            });
        let Family::Histogram { series, .. } = family else {
            panic!("metric {name} was registered with two different types");
        };
        let inner = series
            .entry(labels_key)
            .or_insert_with(|| Arc::new(HistogramInner::new(buckets)))
            .clone();
        Histogram(inner)
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for (name, family) in &self.families {
            let help = family.help().replace('\\', "\\\\").replace('\n', "\\n");
            let kind = match family {
                Family::Counter { .. } => "counter",
                Family::Gauge { .. } => "gauge",
                Family::Histogram { .. } => "histogram",
            };
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} {kind}");
            match family {
                Family::Counter { series, .. } => {
                    for (labels, value) in series {
                        write_sample(
                            &mut out,
                            name,
                            labels,
                            None,
                            value.load(Ordering::Relaxed) as f64,
                        );
                    }
                }
                Family::Gauge { series, .. } => {
                    for (labels, gauge) in series {
                        write_sample(&mut out, name, labels, None, gauge.get());
                    }
                }
                Family::Histogram { series, .. } => {
                    for (labels, histogram) in series {
                        for (index, bound) in histogram.buckets.iter().enumerate() {
                            let bound = bound.to_string();
                            write_sample(
                                &mut out,
                                &format!("{name}_bucket"),
                                labels,
                                Some(("le", &bound)),
                                histogram.counts[index].load(Ordering::Relaxed) as f64,
                            );
                        }
                        let total = histogram.count.load(Ordering::Relaxed);
                        write_sample(
                            &mut out,
                            &format!("{name}_bucket"),
                            labels,
                            Some(("le", "+Inf")),
                            total as f64,
                        );
                        write_sample(
                            &mut out,
                            &format!("{name}_sum"),
                            labels,
                            None,
                            histogram.sum_nanos.load(Ordering::Relaxed) as f64 / 1e9,
                        );
                        write_sample(
                            &mut out,
                            &format!("{name}_count"),
                            labels,
                            None,
                            total as f64,
                        );
                    }
                }
            }
        }
        out
    }
}

fn canonical_labels(labels: &[(&'static str, &str)]) -> String {
    let mut sorted: Vec<_> = labels.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    sorted
        .iter()
        .map(|(name, value)| format!("{name}=\"{}\"", escape_label(value)))
        .collect::<Vec<_>>()
        .join(",")
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn write_sample(
    out: &mut String,
    name: &str,
    labels: &str,
    extra: Option<(&str, &str)>,
    value: f64,
) {
    let labels = match extra {
        None => labels.to_string(),
        Some((name, value)) if labels.is_empty() => format!("{name}=\"{}\"", escape_label(value)),
        Some((name, value)) => format!("{labels},{name}=\"{}\"", escape_label(value)),
    };
    if labels.is_empty() {
        let _ = writeln!(out, "{name} {value}");
    } else {
        let _ = writeln!(out, "{name}{{{labels}}} {value}");
    }
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

/// A named readiness condition evaluated by `GET /readyz`.
///
/// Returning `Err` makes the relay report HTTP 503; the reason is included in the
/// response body so operators and the stack readiness gate can see what is failing.
type ReadinessCheck = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

static READINESS: LazyLock<Mutex<Vec<(String, ReadinessCheck)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Registers (or replaces) a named readiness check.
pub fn readiness_check(
    name: String,
    check: impl Fn() -> Result<(), String> + Send + Sync + 'static,
) {
    let mut checks = READINESS.lock().unwrap_or_else(PoisonError::into_inner);
    checks.retain(|(existing, _)| existing != &name);
    checks.push((name, Box::new(check)));
}

/// Evaluates every registered readiness check, reporting all failures at once.
fn evaluate_readiness(checks: &[(String, ReadinessCheck)]) -> Result<(), String> {
    let failures: Vec<String> = checks
        .iter()
        .filter_map(|(name, check)| check().err().map(|reason| format!("{name}: {reason}")))
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("not ready: {}", failures.join("; ")))
    }
}

fn readiness() -> Result<(), String> {
    let checks = READINESS.lock().unwrap_or_else(PoisonError::into_inner);
    evaluate_readiness(&checks)
}

pub fn counter(name: &'static str, help: &'static str, labels: &[(&'static str, &str)]) -> Counter {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .counter(name, help, labels)
}

pub fn gauge(name: &'static str, help: &'static str, labels: &[(&'static str, &str)]) -> Gauge {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .gauge(name, help, labels)
}

pub fn gauge_fn(
    name: &'static str,
    help: &'static str,
    labels: &[(&'static str, &str)],
    callback: impl Fn() -> f64 + Send + Sync + 'static,
) -> Gauge {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .gauge_fn(name, help, labels, callback)
}

pub fn histogram(
    name: &'static str,
    help: &'static str,
    labels: &[(&'static str, &str)],
    buckets: &'static [f64],
) -> Histogram {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .histogram(name, help, labels, buckets)
}

pub fn render() -> String {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .render()
}

pub fn init_process_metrics() {
    gauge(
        "carbon_relay_build_info",
        "Build information for carbon-relay-rs.",
        &[("version", env!("CARGO_PKG_VERSION"))],
    )
    .set(1);
    gauge_fn(
        "carbon_relay_process_resident_memory_bytes",
        "Resident memory of the relay process.",
        &[],
        || stats::process_bytes("VmRSS:").unwrap_or(0) as f64,
    );
    gauge_fn(
        "carbon_relay_process_virtual_memory_bytes",
        "Virtual memory of the relay process.",
        &[],
        || stats::process_bytes("VmSize:").unwrap_or(0) as f64,
    );
}

/// Starts a small HTTP server exposing `/metrics`, `/health` and `/readyz`.
pub fn serve(addr: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            thread::spawn(move || {
                if let Err(error) = handle(stream) {
                    eprintln!("prometheus: request failed: {error}");
                }
            });
        }
    });
    Ok(())
}

fn handle(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while request.len() < 16 * 1024 {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n")
            || request.windows(2).any(|window| window == b"\n\n")
        {
            break;
        }
    }
    let request = String::from_utf8_lossy(&request);
    let mut words = request
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace();
    let method = words.next().unwrap_or_default();
    let target = words.next().unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default();
    let (status, reason, content_type, body) = match (method, path) {
        ("GET" | "HEAD", "/metrics") => (
            "200",
            "OK",
            "text/plain; version=0.0.4; charset=utf-8",
            render(),
        ),
        ("GET" | "HEAD", "/health" | "/healthz") => {
            ("200", "OK", "text/plain; charset=utf-8", "ok\n".into())
        }
        ("GET" | "HEAD", "/readyz") => match readiness() {
            Ok(()) => ("200", "OK", "text/plain; charset=utf-8", "ok\n".into()),
            Err(reason) => (
                "503",
                "Service Unavailable",
                "text/plain; charset=utf-8",
                format!("{reason}\n"),
            ),
        },
        (_, "/metrics" | "/health" | "/healthz" | "/readyz") => (
            "405",
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            "method not allowed\n".into(),
        ),
        _ => (
            "404",
            "Not Found",
            "text/plain; charset=utf-8",
            "not found\n".into(),
        ),
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    if method != "HEAD" {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_render_labels_and_escape_values() {
        let mut registry = Registry::default();
        let counter = registry.counter("test_events_total", "Event count.", &[("route", "a\"b")]);
        (0..3).for_each(|_| counter.inc());
        let text = registry.render();
        assert!(text.contains("# HELP test_events_total Event count.\n"));
        assert!(text.contains("# TYPE test_events_total counter\n"));
        assert!(text.contains("test_events_total{route=\"a\\\"b\"} 3\n"));
    }

    #[test]
    fn histograms_render_cumulative_buckets_and_sum() {
        let mut registry = Registry::default();
        let histogram =
            registry.histogram("test_latency_seconds", "Latency.", &[], LATENCY_BUCKETS);
        histogram.observe(0.02);
        histogram.observe(0.2);
        let text = registry.render();
        assert!(text.contains("test_latency_seconds_bucket{le=\"0.01\"} 0\n"));
        assert!(text.contains("test_latency_seconds_bucket{le=\"0.025\"} 1\n"));
        assert!(text.contains("test_latency_seconds_bucket{le=\"0.25\"} 2\n"));
        assert!(text.contains("test_latency_seconds_bucket{le=\"+Inf\"} 2\n"));
        assert!(text.contains("test_latency_seconds_sum 0.22\n"));
        assert!(text.contains("test_latency_seconds_count 2\n"));
    }

    #[test]
    fn callback_gauges_are_read_at_scrape_time() {
        let mut registry = Registry::default();
        let value = Arc::new(AtomicI64::new(3));
        let read = value.clone();
        let gauge = registry.gauge_fn("test_depth", "Queued items.", &[], move || {
            read.load(Ordering::Relaxed) as f64
        });
        assert!(registry.render().contains("test_depth 3\n"));
        value.store(7, Ordering::Relaxed);
        assert!(registry.render().contains("test_depth 7\n"));
        gauge.set(0);
        assert!(registry.render().contains("test_depth 7\n"));
    }

    #[test]
    fn readiness_reports_all_failing_checks() {
        let checks: Vec<(String, ReadinessCheck)> = vec![
            ("destination a".into(), Box::new(|| Ok(()))),
            (
                "destination b".into(),
                Box::new(|| Err("destination disconnected".into())),
            ),
            (
                "destination c".into(),
                Box::new(|| Err("spool stalled".into())),
            ),
        ];
        assert_eq!(
            evaluate_readiness(&checks),
            Err(
                "not ready: destination b: destination disconnected; destination c: spool stalled"
                    .into()
            )
        );
        assert_eq!(evaluate_readiness(&checks[..1]), Ok(()));
    }
}
