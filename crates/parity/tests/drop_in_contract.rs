//! Executable witnesses for the drop-in contract's known gaps.
//!
//! Each test compares the pinned Go Oracle with the Rust relay and asserts the
//! difference recorded in `docs/contract/drop-in.md`. When a gap is closed, its
//! witness is expected to fail and the contract must be updated.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parity::{Outage, Scenario, corpus, oracle_binary, run, run_with_outage, subject_binary};

static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
static NEXT_PORT: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("drop-in-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A port below the ephemeral range and disjoint from the parity harness's
/// 10_000..30_000 range, so parallel tests cannot be handed the same port.
/// The 31_000..36_000 block sits above the harness range and below the
/// configured ephemeral range (36430..40525).
fn free_port() -> u16 {
    loop {
        let offset = std::process::id() * 32 + NEXT_PORT.fetch_add(1, Ordering::SeqCst);
        let port = 31_000 + (offset % 5_000) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn write_config(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("relay.ini");
    fs::write(&path, body).expect("write config");
    path
}

fn spawn(binary: &Path, config: &Path, log: &Path) -> Child {
    let file = File::options()
        .create(true)
        .append(true)
        .open(log)
        .expect("open log");
    Command::new(binary)
        .arg(config)
        .stdout(Stdio::from(file.try_clone().expect("clone log")))
        .stderr(Stdio::from(file))
        .spawn()
        .expect("spawn relay")
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    done()
}

fn wait_port(port: u16, limit: Duration) -> bool {
    wait_until(limit, || TcpStream::connect(("127.0.0.1", port)).is_ok())
}

fn read_log(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// A backend that accepts connections and drains what it is sent.
struct Sink {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

impl Sink {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind sink");
        let port = listener.local_addr().expect("sink address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut scratch = [0u8; 8192];
                    while matches!(stream.read(&mut scratch), Ok(1..)) {}
                });
            }
        });
        Self { port, accepted }
    }

    fn wait_connected(&self, limit: Duration) -> bool {
        wait_until(limit, || self.accepted.load(Ordering::SeqCst) > 0)
    }
}

fn base_config(instance: &str, listen: u16, pickle: u16, dir: &Path) -> String {
    format!(
        "instance = \"{instance}\"\nlisten_addr = \"127.0.0.1:{listen}\"\n\
         pickle_addr = \"127.0.0.1:{pickle}\"\nspool_dir = \"{}\"\n\
         log_level = \"info\"\nbad_metrics_max_age = \"24h\"\n",
        dir.display()
    )
}

fn thread_count(pid: u32) -> Result<usize, String> {
    let path = format!("/proc/{pid}/status");
    let status = fs::read_to_string(&path).map_err(|error| {
        format!("cannot read {path}: {error}; this witness requires Linux /proc")
    })?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .ok_or_else(|| format!("{path} has no Threads field"))?
        .trim()
        .parse()
        .map_err(|error| format!("{path} has an invalid Threads field: {error}"))
}

#[test]
fn thread_count_fails_when_proc_is_unreadable() {
    let error =
        thread_count(u32::MAX).expect_err("a missing /proc entry must be an error, not a skip");
    assert!(error.contains("/proc/4294967295/status"), "{error}");
    assert!(error.contains("requires Linux /proc"), "{error}");
}

#[test]
fn witness_undrained_go_spool_is_refused_by_rust() {
    let sink = Sink::start();
    let dir = TempDir::new("spool");
    let listen = free_port();
    let pickle = free_port();
    let key = format!("spool_hash_127_0_0_1_{}", sink.port);
    fs::write(
        dir.0.join(format!("{key}.diskqueue.meta.dat")),
        "7\n0,0\n0,9\n",
    )
    .expect("write Go spool metadata");
    let config = write_config(
        &dir.0,
        &format!(
            "{}[[route]]\nkey = \"hash\"\ntype = \"sendAllMatch\"\n\
             destinations = [\"127.0.0.1:{} spool=true\"]\n",
            base_config("spool", listen, pickle, &dir.0),
            sink.port
        ),
    );

    let rust_log = dir.0.join("rust.log");
    let mut rust = spawn(&subject_binary(), &config, &rust_log);
    let exited = wait_until(Duration::from_secs(3), || {
        rust.try_wait().expect("wait").is_some()
    });
    let status = rust.try_wait().expect("wait");
    let log = read_log(&rust_log);
    assert!(exited, "Rust relay should refuse the undrained Go spool");
    assert_eq!(status.and_then(|s| s.code()), Some(1), "rust log: {log}");
    assert!(
        log.contains("still holds points spooled by the Go relay"),
        "rust log: {log}"
    );

    let go_log = dir.0.join("go.log");
    let mut go = spawn(&oracle_binary(), &config, &go_log);
    thread::sleep(Duration::from_secs(1));
    assert!(
        go.try_wait().expect("wait").is_none(),
        "Go Oracle should start with an undrained spool; log: {}",
        read_log(&go_log)
    );
    let _ = go.kill();
    let _ = go.wait();
}

#[test]
fn witness_pid_file_and_admin_http_are_missing_in_rust() {
    for (label, binary, expects_interfaces) in [
        ("go", oracle_binary(), true),
        ("rust", subject_binary(), false),
    ] {
        let sink = Sink::start();
        let dir = TempDir::new(&format!("extra-{label}"));
        let listen = free_port();
        let pickle = free_port();
        let admin = free_port();
        let http = free_port();
        let pid = dir.0.join("relay.pid");
        let config = write_config(
            &dir.0,
            &format!(
                "{}pid_file = \"{}\"\nadmin_addr = \"127.0.0.1:{admin}\"\n\
                 http_addr = \"127.0.0.1:{http}\"\n[[route]]\nkey = \"all\"\n\
                 type = \"sendAllMatch\"\ndestinations = [\"127.0.0.1:{}\"]\n",
                base_config("extra", listen, pickle, &dir.0),
                pid.display(),
                sink.port
            ),
        );
        let log_path = dir.0.join("relay.log");
        let mut relay = spawn(&binary, &config, &log_path);
        assert!(
            wait_port(listen, Duration::from_secs(3)),
            "{label} relay did not listen; log: {}",
            read_log(&log_path)
        );
        assert!(sink.wait_connected(Duration::from_secs(3)));

        if expects_interfaces {
            assert!(
                wait_until(Duration::from_secs(2), || pid.exists()),
                "Go Oracle did not create pid_file"
            );
            assert!(wait_port(admin, Duration::from_secs(2)), "Go admin port");
            assert!(wait_port(http, Duration::from_secs(2)), "Go http port");
        } else {
            thread::sleep(Duration::from_millis(500));
            assert!(!pid.exists(), "Rust relay created pid_file");
            assert!(
                TcpStream::connect(("127.0.0.1", admin)).is_err(),
                "Rust relay unexpectedly listened on admin_addr"
            );
            assert!(
                TcpStream::connect(("127.0.0.1", http)).is_err(),
                "Rust relay unexpectedly listened on http_addr"
            );
            let log = read_log(&log_path);
            assert!(
                log.contains("admin_addr and http_addr are not provided by this relay"),
                "rust log: {log}"
            );
        }
        let _ = relay.kill();
        let _ = relay.wait();
    }
}

#[test]
fn witness_out_of_scope_config_fails_closed_in_rust() {
    for (label, binary) in [("go", oracle_binary()), ("rust", subject_binary())] {
        let sink = Sink::start();
        let dir = TempDir::new(&format!("blocklist-{label}"));
        let listen = free_port();
        let pickle = free_port();
        let config = write_config(
            &dir.0,
            &format!(
                "{}blocklist = [\"prefix dc0.\"]\n[[route]]\nkey = \"all\"\n\
                 type = \"sendAllMatch\"\ndestinations = [\"127.0.0.1:{}\"]\n",
                base_config("blocklist", listen, pickle, &dir.0),
                sink.port
            ),
        );
        let log_path = dir.0.join("relay.log");
        let mut relay = spawn(&binary, &config, &log_path);
        let exited = wait_until(Duration::from_secs(3), || {
            relay.try_wait().expect("wait").is_some()
        });
        if label == "go" {
            assert!(
                !exited && relay.try_wait().expect("wait").is_none(),
                "Go Oracle should start with blocklist config; log: {}",
                read_log(&log_path)
            );
        } else {
            let status = relay.try_wait().expect("wait");
            let log = read_log(&log_path);
            assert!(exited, "Rust relay should refuse blocklist config");
            assert_eq!(status.and_then(|s| s.code()), Some(1), "rust log: {log}");
            assert!(
                log.contains("unsupported config: blocklist"),
                "rust log: {log}"
            );
        }
        let _ = relay.kill();
        let _ = relay.wait();
    }
}

#[test]
fn witness_connection_thread_scaling_differs() {
    let mut deltas = Vec::new();
    for (label, binary) in [("go", oracle_binary()), ("rust", subject_binary())] {
        let sink = Sink::start();
        let dir = TempDir::new(&format!("threads-{label}"));
        let listen = free_port();
        let pickle = free_port();
        let config = write_config(
            &dir.0,
            &format!(
                "{}[[route]]\nkey = \"all\"\ntype = \"sendAllMatch\"\n\
                 destinations = [\"127.0.0.1:{}\"]\n",
                base_config("threads", listen, pickle, &dir.0),
                sink.port
            ),
        );
        let log_path = dir.0.join("relay.log");
        let mut relay = spawn(&binary, &config, &log_path);
        assert!(wait_port(listen, Duration::from_secs(3)));
        assert!(sink.wait_connected(Duration::from_secs(3)));
        thread::sleep(Duration::from_millis(700));
        let before = match thread_count(relay.id()) {
            Ok(count) => count,
            Err(error) => {
                let _ = relay.kill();
                let _ = relay.wait();
                panic!("cannot measure the {label} relay's threads: {error}");
            }
        };
        let mut clients = Vec::new();
        for _ in 0..12 {
            clients.push(TcpStream::connect(("127.0.0.1", listen)).expect("connect"));
        }
        thread::sleep(Duration::from_millis(600));
        let after = match thread_count(relay.id()) {
            Ok(count) => count,
            Err(error) => {
                drop(clients);
                let _ = relay.kill();
                let _ = relay.wait();
                panic!(
                    "cannot measure the {label} relay's threads after connecting clients: {error}"
                );
            }
        };
        deltas.push((label, after.saturating_sub(before)));
        drop(clients);
        let _ = relay.kill();
        let _ = relay.wait();
    }
    let go_delta = deltas[0].1;
    let rust_delta = deltas[1].1;
    println!("thread delta with 12 connections: go={go_delta}, rust={rust_delta}");
    assert!(
        rust_delta >= 8,
        "Rust relay should add about one OS thread per inbound connection, delta {rust_delta}"
    );
    assert!(
        go_delta <= 2,
        "Go Oracle should keep its OS thread count roughly flat, delta {go_delta}"
    );
}

#[test]
fn witness_outage_burst_intake_differs() {
    const SPOOLED: &str = "[[route]]\nkey = \"all\"\ntype = \"sendAllMatch\"\n\
                           destinations = [\"127.0.0.1:{sink0} spool=true reconn=200\"]\n";
    let input = corpus(2000);
    let scenario = Scenario {
        routes: SPOOLED,
        sinks: 1,
        input: &input,
        pickle: false,
    };
    let counted = |binary: &Path, outage: Outage| -> usize {
        run_with_outage(binary, &scenario, outage)
            .concat()
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    let go_normal = run(&oracle_binary(), &scenario).concat().len();
    let go_outage = counted(&oracle_binary(), Outage::Sinks);
    let rust_normal = run(&subject_binary(), &scenario).concat().len();
    let rust_outage = counted(&subject_binary(), Outage::Sinks);
    println!("outage burst: go {go_normal}->{go_outage}, rust {rust_normal}->{rust_outage}");
    assert!(
        go_outage < go_normal,
        "Go Oracle was expected to drop part of the outage burst"
    );
    assert_eq!(
        rust_outage, rust_normal,
        "Rust relay should buffer the outage burst without loss"
    );
}
