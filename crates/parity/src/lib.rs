//! Black-box harness: runs a relay binary against fake carbon sinks and records what arrives.

mod endpoint;
mod random;

pub use endpoint::{Endpoint, Request};
pub use random::random_lines;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const STARTUP_LIMIT: Duration = Duration::from_secs(10);
/// Longer than the default destination flush interval (1s).
const QUIET_PERIOD: Duration = Duration::from_millis(2500);
const DELIVERY_LIMIT: Duration = Duration::from_secs(60);

fn oracle_path() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/parity is two levels below the workspace root");
    workspace.join("target/oracle/carbon-relay-ng")
}

pub fn oracle_binary() -> PathBuf {
    let path = oracle_path();
    assert!(
        path.is_file(),
        "pinned Go oracle not found at {}: run `./scripts/build-oracle.sh` from the \
         repository root (requires Go 1.26.12+ and git; see README.md Testing section)",
        path.display()
    );
    path
}

/// The binary under test, from `PARITY_SUBJECT`. There is no default, so a missing
/// setting cannot pass as a tested subject; the Go oracle is rejected as a subject
/// because comparing it with itself would not test the Rust relay.
pub fn subject_binary() -> PathBuf {
    resolve_subject(std::env::var_os("PARITY_SUBJECT"))
}

fn resolve_subject(value: Option<std::ffi::OsString>) -> PathBuf {
    let value = value.unwrap_or_else(|| {
        panic!(
            "PARITY_SUBJECT is not set: build the Rust relay with \
             `cargo build --locked --release -p carbon-relay`, then run \
             `PARITY_SUBJECT=\"$PWD/target/release/carbon-relay\" cargo test --workspace --locked` \
             from the repository root. See README.md Testing section."
        )
    });
    if value == "oracle" {
        panic!(
            "PARITY_SUBJECT=oracle is rejected: the subject must be the Rust relay binary, \
             not the Go oracle. Comparing the oracle to itself cannot test parity. Build the \
             Rust relay with `cargo build --locked --release -p carbon-relay` and set \
             `PARITY_SUBJECT=\"$PWD/target/release/carbon-relay\"`. See README.md Testing section."
        );
    }
    let path = PathBuf::from(value);
    assert!(
        path.is_file(),
        "PARITY_SUBJECT={} is not a file: build the Rust relay with \
         `cargo build --locked --release -p carbon-relay` and pass an absolute path, \
         e.g. `PARITY_SUBJECT=\"$PWD/target/release/carbon-relay\"` from the repository \
         root (tests run from crates/parity). See README.md Testing section.",
        path.display()
    );
    let oracle = oracle_path();
    if oracle.is_file()
        && let (Ok(subject), Ok(oracle)) = (path.canonicalize(), oracle.canonicalize())
    {
        assert!(
            subject != oracle,
            "PARITY_SUBJECT={} points at the Go oracle binary; the subject must be the \
             Rust relay binary. See README.md Testing section.",
            path.display()
        );
    }
    path
}

struct Sink {
    port: u16,
    received: Arc<Mutex<Vec<u8>>>,
    connections: Arc<AtomicU32>,
    open: Arc<AtomicU32>,
}

impl Sink {
    fn start(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind sink");
        let port = listener.local_addr().expect("sink address").port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicU32::new(0));
        let open = Arc::new(AtomicU32::new(0));
        let (data, count, live) = (received.clone(), connections.clone(), open.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                count.fetch_add(1, Ordering::SeqCst);
                live.fetch_add(1, Ordering::SeqCst);
                let (data, live) = (data.clone(), live.clone());
                thread::spawn(move || {
                    let mut chunk = [0u8; 8192];
                    while let Ok(n @ 1..) = stream.read(&mut chunk) {
                        data.lock()
                            .expect("sink lock")
                            .extend_from_slice(&chunk[..n]);
                    }
                    live.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            port,
            received,
            connections,
            open,
        }
    }
}

struct Relay(Child);

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A port to hand to a process before it binds. Taken from below the ephemeral range, so
/// that sinks and clients of parallel tests cannot be given it in the meantime.
fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let offset = std::process::id() * 64 + NEXT.fetch_add(1, Ordering::SeqCst);
        let port = 10_000 + (offset % 20_000) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok()
            && UdpSocket::bind(("127.0.0.1", port)).is_ok()
        {
            return port;
        }
    }
}

fn wait_until(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// One routing setup. `routes` is TOML in which `{sink0}`, `{sink1}`, ... are sink ports.
pub struct Scenario<'a> {
    pub routes: &'a str,
    pub sinks: usize,
    pub input: &'a [u8],
    /// Send `input` to the pickle port instead of the plaintext one.
    pub pickle: bool,
}

/// What happens to the sinks while the input is sent.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Outage {
    /// They are up throughout.
    #[default]
    None,
    /// They come up only after the input was sent.
    Sinks,
    /// As `Sinks`, and the relay is killed and restarted in between.
    SinksAndRelayKill,
    /// The sinks are up, and the relay is sent SIGTERM as soon as the input is written.
    TerminateRelay,
}

/// The lines each sink received, in arrival order.
pub type Delivery = Vec<Vec<Vec<u8>>>;

pub fn run(binary: &Path, scenario: &Scenario) -> Delivery {
    run_with_outage(binary, scenario, Outage::None)
}

pub fn run_with_outage(binary: &Path, scenario: &Scenario, outage: Outage) -> Delivery {
    execute(binary, scenario, outage, false, &|| 0)
}

/// As `run`, with `input` sent as UDP datagrams of whole lines.
pub fn run_udp(binary: &Path, scenario: &Scenario) -> Delivery {
    execute(binary, scenario, Outage::None, true, &|| 0)
}

/// As `run`, for Routes that post to an `Endpoint`: delivery also settles on its traffic.
pub fn run_with_endpoint(binary: &Path, scenario: &Scenario, endpoint: &Endpoint) -> Delivery {
    execute(binary, scenario, Outage::None, false, &|| {
        endpoint.bytes_received()
    })
}

fn execute(
    binary: &Path,
    scenario: &Scenario,
    outage: Outage,
    udp: bool,
    other_traffic: &dyn Fn() -> usize,
) -> Delivery {
    static RUN: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "parity-{}-{}",
        std::process::id(),
        RUN.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("create run dir");

    // Sinks that are up from the start pick their own port. Late ones need it reserved.
    let start_sinks = |ports: &[u16]| ports.iter().map(|p| Sink::start(*p)).collect::<Vec<_>>();
    let sinks_up = matches!(outage, Outage::None | Outage::TerminateRelay);
    let early = sinks_up.then(|| start_sinks(&vec![0; scenario.sinks]));
    let ports: Vec<u16> = match &early {
        Some(sinks) => sinks.iter().map(|s| s.port).collect(),
        None => (0..scenario.sinks).map(|_| free_port()).collect(),
    };
    let (listen, pickle) = (free_port(), free_port());
    let mut routes = scenario.routes.to_string();
    for (i, port) in ports.iter().enumerate() {
        routes = routes.replace(&format!("{{sink{i}}}"), &port.to_string());
    }
    let dir_text = dir.display();
    let config = format!(
        r#"instance = "parity"
listen_addr = "127.0.0.1:{listen}"
pickle_addr = "127.0.0.1:{pickle}"
spool_dir = "{dir_text}"
pid_file = "{dir_text}/relay.pid"
log_level = "info"
bad_metrics_max_age = "24h"

{routes}
"#
    );
    // A scenario may bring its own instrumentation section.
    let config = if scenario.routes.contains("[instrumentation]") {
        config
    } else {
        format!("{config}[instrumentation]\ngraphite_addr = \"\"\ngraphite_interval = 10000\n")
    };
    let config_path = dir.join("relay.ini");
    std::fs::write(&config_path, config).expect("write config");
    let start_relay = || {
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(dir.join("relay.log"))
            .expect("open log");
        Relay(
            Command::new(binary)
                .arg(&config_path)
                .stdout(Stdio::from(log.try_clone().expect("clone log")))
                .stderr(Stdio::from(log))
                .spawn()
                .expect("spawn relay"),
        )
    };
    let connected = |relay: &mut Relay, sinks: &[Sink]| {
        let start = Instant::now();
        while !sinks
            .iter()
            .all(|s| s.connections.load(Ordering::SeqCst) > 0)
        {
            if start.elapsed() >= STARTUP_LIMIT {
                let log = std::fs::read_to_string(dir.join("relay.log")).unwrap_or_default();
                let tail: Vec<&str> = log.lines().rev().take(8).collect();
                let status = relay.0.try_wait();
                panic!(
                    "relay status {status:?}; {binary:?} did not connect to its destinations; log, newest first: {tail:#?}"
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    };
    let port = if scenario.pickle { pickle } else { listen };
    let open_input = || {
        let mut client = None;
        wait_until(STARTUP_LIMIT, "input", || {
            client = TcpStream::connect(("127.0.0.1", port)).ok();
            client.is_some()
        });
        client.expect("connected")
    };

    let mut relay = start_relay();
    if let Some(sinks) = &early {
        connected(&mut relay, sinks);
    }
    let mut client = open_input();
    // The sink sees the connection slightly before the relay marks the destination online.
    thread::sleep(Duration::from_millis(500));
    if udp {
        send_datagrams(port, scenario.input);
    } else if let Err(error) = client.write_all(scenario.input) {
        let log = std::fs::read_to_string(dir.join("relay.log")).unwrap_or_default();
        let tail: Vec<&str> = log.lines().rev().take(15).collect();
        panic!(
            "send input to {binary:?} on port {port}: {error}\nrelay log, newest first: {tail:#?}"
        );
    }
    drop(client);

    if outage == Outage::SinksAndRelayKill {
        // Longer than the Spool's sync period.
        thread::sleep(Duration::from_secs(3));
        drop(relay);
        relay = start_relay();
        drop(open_input());
    } else if outage == Outage::TerminateRelay {
        let status = Command::new("kill")
            .arg(relay.0.id().to_string())
            .status()
            .expect("kill");
        assert!(status.success(), "could not signal the relay");
        wait_until(STARTUP_LIMIT, "the relay to exit", || {
            relay.0.try_wait().expect("wait").is_some()
        });
    } else if outage == Outage::Sinks {
        thread::sleep(Duration::from_secs(1));
    }
    let sinks = early.unwrap_or_else(|| {
        let sinks = start_sinks(&ports);
        connected(&mut relay, &sinks);
        sinks
    });

    let total = || {
        sinks
            .iter()
            .map(|s| s.received.lock().expect("sink lock").len())
            .sum::<usize>()
            + other_traffic()
    };
    let (mut last, mut since) = (total(), Instant::now());
    wait_until(DELIVERY_LIMIT, "delivery to settle", || {
        let now = total();
        if now != last {
            (last, since) = (now, Instant::now());
        }
        since.elapsed() >= QUIET_PERIOD
    });

    // A second connection would interleave lines and make their order meaningless.
    for (i, sink) in sinks.iter().enumerate() {
        let count = sink.connections.load(Ordering::SeqCst);
        assert_eq!(count, 1, "sink{i} saw {count} connections");
    }
    drop(relay);
    wait_until(STARTUP_LIMIT, "sinks to drain", || {
        sinks.iter().all(|s| s.open.load(Ordering::SeqCst) == 0)
    });
    let _ = std::fs::remove_dir_all(&dir);

    sinks
        .iter()
        .map(|s| {
            let data = s.received.lock().expect("sink lock");
            data.split_inclusive(|b| *b == b'\n')
                .map(<[u8]>::to_vec)
                .collect()
        })
        .collect()
}

/// Whole lines, paced so that neither relay's socket buffer overflows.
fn send_datagrams(port: u16, input: &[u8]) {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind sender");
    let mut datagram = Vec::new();
    let send = |datagram: &mut Vec<u8>| {
        socket
            .send_to(datagram, ("127.0.0.1", port))
            .expect("send datagram");
        datagram.clear();
        thread::sleep(Duration::from_millis(1));
    };
    for line in input.split_inclusive(|b| *b == b'\n') {
        if datagram.len() + line.len() > 1400 {
            send(&mut datagram);
        }
        datagram.extend_from_slice(line);
    }
    send(&mut datagram);
}

/// A deterministic mix of valid and invalid plaintext lines.
pub fn corpus(series: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..series {
        let line = format!(
            "dc{}.host{}.cpu{}.user {} 1700000000\n",
            i % 3,
            i % 101,
            i,
            i % 97
        );
        out.extend_from_slice(line.as_bytes());
    }
    for odd in [
        &b"tagged.series;b=2;a=1 1 1700000000"[..],
        b"float.value 1.5e3 1700000000",
        b"nan.value NaN 1700000000",
        b"inf.value +Inf 1700000000",
        b"hex.value 0x1p4 1700000000",
        b"under_score.value 1_000 1700000000",
        b"float.time 1 1700000000.5",
        b"minus.time 1 -1",
        b"two.fields 1",
        b"four.fields 1 2 3",
        b"bad.value abc 1700000000",
        b"bad..dots 1 1700000000",
        b".leading.dot 1 1700000000",
        b"bad*char 1 1700000000",
        b"bad.utf8.\xff\xfe 1 1700000000",
        b"  padded.line   1   1700000000  ",
        b"crlf.line 1 1700000000\r",
        b"tab\tseparated 1 1700000000",
        b"",
    ] {
        out.extend_from_slice(odd);
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panic_message(error: Box<dyn std::any::Any + Send>) -> String {
        error
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default()
    }

    #[test]
    fn oracle_subject_is_rejected() {
        let error = std::panic::catch_unwind(|| resolve_subject(Some("oracle".into())))
            .expect_err("PARITY_SUBJECT=oracle must fail");
        let message = panic_message(error);
        assert!(
            message.contains("PARITY_SUBJECT=oracle is rejected"),
            "{message}"
        );
    }

    #[test]
    fn missing_subject_panics_with_setup_help() {
        let error = std::panic::catch_unwind(|| resolve_subject(None))
            .expect_err("a missing PARITY_SUBJECT must fail");
        let message = panic_message(error);
        assert!(message.contains("PARITY_SUBJECT is not set"), "{message}");
    }
}
