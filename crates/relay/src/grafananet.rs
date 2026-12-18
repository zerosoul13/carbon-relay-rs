//! The grafana.net Route: batches Points as `MetricData`, msgpack in snappy frames over
//! HTTP, in shards chosen by Series name so one Series stays in order.

use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, after, bounded, select, unbounded};
use md5::{Digest, Md5};

use crate::destination::Line;
use crate::prom;
use crate::schemas::Schemas;
use crate::stats::{self, Counter, Gauge, Histogram, Timer};
use crate::validate::{fields, parse_float};

#[derive(Debug, Clone)]
pub struct Settings {
    pub address: String,
    pub api_key: String,
    pub instance: String,
    pub org_id: i64,
    pub buffer: usize,
    pub flush_max_points: usize,
    pub flush_max_wait: Duration,
    pub timeout: Duration,
    pub concurrency: usize,
    pub verify_tls: bool,
    /// Block the input when a shard is full, instead of dropping.
    pub blocking: bool,
    pub backoff_min: Duration,
    pub backoff_factor: f64,
}

impl Settings {
    /// The metrics, schema and aggregation URLs behind the configured address.
    fn urls(&self) -> Result<[String; 3], String> {
        let bad = || {
            format!(
                "invalid addr {:?}: need an absolute http[s] url ending in /metrics",
                self.address
            )
        };
        let address = self.address.strip_suffix('/').unwrap_or(&self.address);
        let host = address
            .strip_prefix("http://")
            .or_else(|| address.strip_prefix("https://"))
            .ok_or_else(bad)?;
        if host.starts_with('/') {
            return Err(bad());
        }
        let base = address.strip_suffix("/metrics").ok_or_else(bad)?;
        let base = base.strip_suffix("/graphite").unwrap_or(base);
        Ok([
            address.to_string(),
            format!("{base}/graphite/config/storageSchema"),
            format!("{base}/graphite/config/storageAggregation"),
        ])
    }
}

/// Appends a msgpack string header and its bytes.
fn put_str(out: &mut Vec<u8>, value: &[u8]) {
    match value.len() {
        n @ 0..=31 => out.push(0xa0 | n as u8),
        n @ 32..=0xff => out.extend([0xd9, n as u8]),
        n @ 0x100..=0xffff => {
            out.push(0xda);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(0xdb);
            out.extend((n as u32).to_be_bytes());
        }
    }
    out.extend(value);
}

/// The smallest signed msgpack integer, as the Go encoder chooses it.
fn put_int(out: &mut Vec<u8>, n: i64) {
    if (-32..=127).contains(&n) {
        out.push(n as u8);
    } else if let Ok(n) = i8::try_from(n) {
        out.extend([0xd0, n as u8]);
    } else if let Ok(n) = i16::try_from(n) {
        out.push(0xd1);
        out.extend(n.to_be_bytes());
    } else if let Ok(n) = i32::try_from(n) {
        out.push(0xd2);
        out.extend(n.to_be_bytes());
    } else {
        out.push(0xd3);
        out.extend(n.to_be_bytes());
    }
}

fn put_array(out: &mut Vec<u8>, n: usize) {
    match n {
        0..=15 => out.push(0x90 | n as u8),
        16..=0xffff => {
            out.push(0xdc);
            out.extend((n as u16).to_be_bytes());
        }
        _ => {
            out.push(0xdd);
            out.extend((n as u32).to_be_bytes());
        }
    }
}

/// Collapses repeated dots and removes leading and trailing ones.
fn eat_dots(name: &str) -> String {
    name.split('.')
        .filter(|node| !node.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn valid_tag(tag: &str) -> bool {
    tag.len() >= 3
        && tag.split_once('=').is_some_and(|(key, value)| {
            !key.is_empty()
                && !key.contains([';', '!', '^'])
                && !value.is_empty()
                && !value.starts_with('~')
                && !value.contains(';')
        })
}

/// One line as a msgpack `MetricData` map. `Err` explains why it is not a valid metric.
fn metric_data(line: &[u8], schemas: &Schemas, org_id: i64) -> Result<Vec<u8>, &'static str> {
    let [name, value, time] = fields(line).try_into().map_err(|_| "need 3 fields")?;
    let value = parse_float(value).ok_or("bad value")?;
    let time: u32 = std::str::from_utf8(time)
        .ok()
        .filter(|t| t.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|t| t.parse().ok())
        .ok_or("bad timestamp")?;
    let name = std::str::from_utf8(name).map_err(|_| "name is not UTF-8")?;
    let mut parts = name.split(';');
    let name = parts.next().unwrap_or_default();
    let mut tags: Vec<&str> = parts.collect();
    tags.sort_unstable();
    // Upstream matches `name;tags`, with the `;` even when there are no tags.
    let series = format!("{name};{}", tags.join(";"));
    let interval = schemas.interval(series.as_bytes()).ok_or("no schema")?;
    let name = eat_dots(name);
    if name.is_empty() {
        return Err("empty name");
    }
    if !tags.iter().all(|t| valid_tag(t)) {
        return Err("invalid tag");
    }

    let mut hash = Md5::new();
    hash.update(format!("{name}\0unknown\0gauge\0{interval}"));
    for tag in &tags {
        hash.update([0]);
        hash.update(tag);
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();

    let mut out = vec![0x89];
    put_str(&mut out, b"Id");
    put_str(&mut out, format!("{org_id}.{digest}").as_bytes());
    put_str(&mut out, b"OrgId");
    put_int(&mut out, org_id);
    put_str(&mut out, b"Name");
    put_str(&mut out, name.as_bytes());
    put_str(&mut out, b"Interval");
    put_int(&mut out, interval.into());
    put_str(&mut out, b"Value");
    out.push(0xcb);
    // Go's NaN has the low bit set.
    let bits = if value.is_nan() {
        0x7ff8_0000_0000_0001
    } else {
        value.to_bits()
    };
    out.extend(bits.to_be_bytes());
    put_str(&mut out, b"Unit");
    put_str(&mut out, b"unknown");
    put_str(&mut out, b"Time");
    put_int(&mut out, time.into());
    put_str(&mut out, b"Mtype");
    put_str(&mut out, b"gauge");
    put_str(&mut out, b"Tags");
    put_array(&mut out, tags.len());
    for tag in tags {
        put_str(&mut out, tag.as_bytes());
    }
    Ok(out)
}

/// The request body: format byte, message id 0, then the array, in snappy frames.
fn body(batch: &[Vec<u8>]) -> std::io::Result<Vec<u8>> {
    let mut message = vec![1, 0, 0, 0, 0, 0, 0, 0, 0];
    put_array(&mut message, batch.len());
    batch.iter().for_each(|metric| message.extend(metric));
    let mut frames = snap::write::FrameEncoder::new(Vec::new());
    frames.write_all(&message)?;
    frames
        .into_inner()
        .map_err(|e| std::io::Error::other(e.to_string()))
}

#[derive(Clone)]
struct Client {
    agent: ureq::Agent,
    settings: Arc<Settings>,
}

impl Client {
    fn new(settings: Settings) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .disable_verification(!settings.verify_tls)
            .build();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(settings.timeout))
            .http_status_as_error(false)
            .max_idle_connections_per_host(settings.concurrency)
            .max_idle_connections(settings.concurrency)
            .tls_config(tls)
            .build();
        Self {
            agent: config.into(),
            settings: Arc::new(settings),
        }
    }

    /// The status and the start of the response body.
    fn post(
        &self,
        url: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<(u16, String), ureq::Error> {
        let mut request = self
            .agent
            .post(url)
            .header("Authorization", format!("Bearer {}", self.settings.api_key))
            .header(
                "User-Agent",
                concat!("Carbon-relay-NG / rs-", env!("CARGO_PKG_VERSION")),
            )
            .header("Carbon-Relay-NG-Instance", &self.settings.instance);
        if let Some(content_type) = content_type {
            request = request.header("Content-Type", content_type);
        }
        let mut response = request.send(body)?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        Ok((status, text.chars().take(2000).collect()))
    }

    /// The wait before attempt `n + 1`, between half and all of the exponential step.
    fn backoff(&self, attempt: u32, limit: Duration) -> Duration {
        let factor = self
            .settings
            .backoff_factor
            .max(1.0)
            .powf(f64::from(attempt.min(1000)));
        let step = (self.settings.backoff_min.as_secs_f64() * factor).min(limit.as_secs_f64());
        let nanos = std::time::SystemTime::UNIX_EPOCH
            .elapsed()
            .map_or(0, |t| t.subsec_nanos());
        Duration::from_secs_f64(step * (0.5 + f64::from(nanos % 1000) / 2000.0))
    }
}

/// Which trigger caused a flush: a deadline tick or the batch reaching its size limit.
#[derive(Clone, Copy)]
enum FlushKind {
    Ticker,
    Manual,
}

/// The per-route flush metrics, registered once and shared by every shard.
#[derive(Clone)]
struct FlushMetrics {
    ticker: Timer,
    manual: Timer,
    ticker_size: Histogram,
    manual_size: Histogram,
}

impl FlushMetrics {
    fn timer(&self, kind: FlushKind) -> &Timer {
        match kind {
            FlushKind::Ticker => &self.ticker,
            FlushKind::Manual => &self.manual,
        }
    }

    fn size(&self, kind: FlushKind) -> &Histogram {
        match kind {
            FlushKind::Ticker => &self.ticker_size,
            FlushKind::Manual => &self.manual_size,
        }
    }
}

struct Shard {
    client: Client,
    url: String,
    schemas: Arc<Schemas>,
    stopping: Receiver<()>,
    errors: Counter,
    sent: Counter,
    flush_metrics: FlushMetrics,
}

impl Shard {
    fn run(self, points: &Receiver<Line>) {
        let wait = self.client.settings.flush_max_wait;
        let mut batch = Vec::new();
        let mut deadline = after(wait);
        loop {
            select! {
                recv(points) -> line => {
                    let Ok(line) = line else { break };
                    match metric_data(&line, &self.schemas, self.client.settings.org_id) {
                        Ok(metric) => batch.push(metric),
                        Err(error) => eprintln!("grafanaNet: skipping metric: {error}"),
                    }
                    if batch.len() >= self.client.settings.flush_max_points {
                        self.flush(&mut batch, FlushKind::Manual);
                        deadline = after(wait);
                    }
                }
                recv(deadline) -> _ => {
                    self.flush(&mut batch, FlushKind::Ticker);
                    deadline = after(wait);
                }
                recv(self.stopping) -> _ => {
                    for line in points.try_iter() {
                        if let Ok(metric) = metric_data(&line, &self.schemas, self.client.settings.org_id) {
                            batch.push(metric);
                        }
                    }
                    break;
                }
            }
        }
        self.flush(&mut batch, FlushKind::Ticker);
    }

    /// Retries until the endpoint accepts the batch. While shutting down it tries once, so
    /// that an unreachable endpoint cannot hold the process.
    fn flush(&self, batch: &mut Vec<Vec<u8>>, kind: FlushKind) {
        if batch.is_empty() {
            return;
        }
        let start = Instant::now();
        let limit = self.client.settings.flush_max_points.max(1);
        let mut bytes = 0usize;
        for part in batch.chunks(limit) {
            let body = match body(part) {
                Ok(body) => body,
                Err(error) => {
                    eprintln!("grafanaNet: cannot encode batch: {error}");
                    continue;
                }
            };
            bytes += body.len();
            for attempt in 0.. {
                let failure =
                    match self
                        .client
                        .post(&self.url, Some("rt-metric-binary-snappy"), &body)
                    {
                        Ok((200..300, reply)) => {
                            if reply.contains("\"invalid\"") && !reply.contains("\"invalid\":0") {
                                eprintln!("grafanaNet: endpoint dropped metrics: {reply}");
                            }
                            (0..part.len()).for_each(|_| self.sent.inc());
                            break;
                        }
                        Ok((status, reply)) => format!("http {status} - {reply}"),
                        Err(error) => error.to_string(),
                    };
                self.errors.inc();
                eprintln!("grafanaNet: failed to submit to {}: {failure}", self.url);
                let pause = self.client.backoff(attempt, Duration::from_secs(30));
                if self.stopping.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
                    eprintln!(
                        "grafanaNet: shutting down, discarding {} metrics",
                        part.len()
                    );
                    break;
                }
            }
        }
        batch.clear();
        self.flush_metrics.timer(kind).update(start.elapsed());
        self.flush_metrics.size(kind).update(bytes as i64);
    }
}

/// Posts a config file now and every six hours.
fn upload(client: &Client, url: &str, text: &str, stopping: &Receiver<()>) {
    loop {
        for attempt in 0.. {
            let pause = match client.post(url, None, text.as_bytes()) {
                Ok(_) => break,
                Err(error) => {
                    eprintln!("grafanaNet: {url}: {error}");
                    client.backoff(attempt, Duration::from_secs(1800))
                }
            };
            if stopping.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
        if stopping.recv_timeout(Duration::from_secs(6 * 3600)) != Err(RecvTimeoutError::Timeout) {
            return;
        }
    }
}

pub struct GrafanaNet {
    shards: Vec<Sender<Line>>,
    capacity: usize,
    blocking: Option<Vec<Sender<()>>>,
    full: Counter,
    num_buffered: Gauge,
    /// Dropping it tells every thread to finish.
    stop: Mutex<Option<Sender<()>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl GrafanaNet {
    pub fn start(
        settings: Settings,
        schemas: Schemas,
        aggregation: Option<String>,
    ) -> Result<Self, String> {
        let [metrics_url, schema_url, aggregation_url] = settings.urls()?;
        if settings.api_key.is_empty() {
            return Err("invalid apiKey: must be a non-empty string".into());
        }
        let path = settings.address.replace(['.', ':'], "_").replace('/', "");
        let counter = |rest: &str| {
            let name = format!("dest={path}.{rest}");
            let prom = match rest {
                "unit=Metric.direction=out" => Some(prom::counter(
                    "carbon_relay_points_sent_total",
                    "Points delivered to a destination.",
                    &[("destination", &path)],
                )),
                "unit=Err.type=flush" => Some(prom::counter(
                    "carbon_relay_destination_errors_total",
                    "Delivery errors by destination and kind: connect, write, flush or truncated.",
                    &[("destination", &path), ("kind", "flush")],
                )),
                "unit=Metric.action=drop.reason=queue_full" => Some(prom::counter(
                    "carbon_relay_points_dropped_total",
                    "Points dropped before delivery, by destination and reason.",
                    &[("destination", &path), ("reason", "queue_full")],
                )),
                _ => None,
            };
            match prom {
                Some(prom) => stats::dual_counter(name, prom),
                None => stats::counter(name),
            }
        };
        let timer = |rest: &str| stats::timer(format!("dest={path}.{rest}"));
        let histogram = |rest: &str| stats::histogram(format!("dest={path}.{rest}"));
        let gauge = |rest: &str| stats::gauge(format!("dest={path}.{rest}"));
        let client = Client::new(settings);
        let (stop, stopping) = bounded::<()>(0);
        let schemas = Arc::new(schemas);
        let mut threads = Vec::new();

        let uploads = [
            (schema_url, Some(schemas.text().to_string())),
            (aggregation_url, aggregation),
        ];
        for (url, text) in uploads {
            if let Some(text) = text {
                let (client, stopping) = (client.clone(), stopping.clone());
                thread::spawn(move || upload(&client, &url, &text, &stopping));
            }
        }

        let concurrency = client.settings.concurrency.max(1);
        let capacity = (client.settings.buffer / concurrency).max(1);
        gauge("unit=Metric.what=bufferSize").set(capacity as i64);
        let num_buffered = gauge("unit=Metric.what=numBuffered");
        let flush_metrics = FlushMetrics {
            ticker: timer("what=durationFlush.type=ticker"),
            manual: timer("what=durationFlush.type=manual"),
            ticker_size: histogram("unit=B.what=FlushSize.type=ticker"),
            manual_size: histogram("unit=B.what=FlushSize.type=manual"),
        };
        let shards: Vec<Sender<Line>> = (0..concurrency)
            .map(|_| {
                // Unbounded with a checked length: memory grows with use, not up front.
                let (points, inbox) = unbounded();
                let shard = Shard {
                    client: client.clone(),
                    url: metrics_url.clone(),
                    schemas: schemas.clone(),
                    stopping: stopping.clone(),
                    errors: counter("unit=Err.type=flush"),
                    sent: counter("unit=Metric.direction=out"),
                    flush_metrics: flush_metrics.clone(),
                };
                threads.push(thread::spawn(move || shard.run(&inbox)));
                points
            })
            .collect();
        let gauge_shards = shards.clone();
        prom::gauge_fn(
            "carbon_relay_destination_queue_depth",
            "Points waiting in the destination's worker inbox and connection queue.",
            &[("destination", &path)],
            move || gauge_shards.iter().map(Sender::len).sum::<usize>() as f64,
        );
        Ok(Self {
            capacity,
            blocking: client.settings.blocking.then(Vec::new),
            shards,
            full: counter("unit=Metric.action=drop.reason=queue_full"),
            num_buffered,
            stop: Mutex::new(Some(stop)),
            threads: Mutex::new(threads),
        })
    }

    pub fn send(&self, line: &Line) {
        let Some(space) = line.iter().position(|c| *c == b' ') else {
            return;
        };
        // FNV-1a, 32 bit.
        let hash = line[..space].iter().fold(0x811c_9dc5u32, |h, c| {
            (h ^ u32::from(*c)).wrapping_mul(0x0100_0193)
        });
        let shard = &self.shards[hash as usize % self.shards.len()];
        while shard.len() >= self.capacity {
            if self.blocking.is_none() {
                self.update_num_buffered();
                return self.full.inc();
            }
            thread::sleep(Duration::from_millis(1));
        }
        let _ = shard.send(line.clone());
        self.update_num_buffered();
    }

    fn update_num_buffered(&self) {
        let buffered = self.shards.iter().map(|shard| shard.len()).sum::<usize>();
        self.num_buffered.set(buffered as i64);
    }

    /// Sends what is queued and stops. Upstream never returns from this.
    pub fn stop(&self) {
        drop(
            self.stop
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        let threads =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schemas() -> Schemas {
        Schemas::parse("[d]\npattern = .*\nretentions = 10s:1d\n").expect("schemas")
    }

    #[test]
    fn urls_hang_off_the_base_address() {
        let mut settings = Settings {
            address: "https://h/graphite/metrics/".into(),
            api_key: "k".into(),
            instance: "i".into(),
            org_id: 1,
            buffer: 1,
            flush_max_points: 1,
            flush_max_wait: Duration::from_secs(1),
            timeout: Duration::from_secs(1),
            concurrency: 1,
            verify_tls: true,
            blocking: false,
            backoff_min: Duration::from_millis(1),
            backoff_factor: 1.5,
        };
        assert_eq!(
            settings.urls().expect("valid")[1],
            "https://h/graphite/config/storageSchema"
        );
        for bad in ["h/metrics", "http:///metrics", "http://h/metric"] {
            settings.address = bad.into();
            assert!(settings.urls().is_err(), "{bad}");
        }
    }

    #[test]
    fn invalid_metrics_are_refused() {
        for bad in [
            "a 1",
            "a x 1",
            "a 1 -1",
            "a;=b 1 1",
            "a;k=~v 1 1",
            "... 1 1",
        ] {
            assert!(metric_data(bad.as_bytes(), &schemas(), 1).is_err(), "{bad}");
        }
    }
}
