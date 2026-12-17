//! A backend that stops reading. How many Points are dropped depends on timing, so the
//! proof is accounting: every Point is either delivered or counted under the same reason.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use parity::{oracle_binary, subject_binary};

const LINES: usize = 100_000;

struct Relay(Child);

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Outcome {
    delivered: usize,
    /// Drop counters that are not zero, by reason.
    drops: BTreeMap<String, usize>,
}

fn run(binary: &Path) -> Outcome {
    let listener = |()| TcpListener::bind("127.0.0.1:0").expect("bind");
    let (backend, stats) = (listener(()), listener(()));
    let port = |l: &TcpListener| l.local_addr().expect("address").port();
    let listen = port(&listener(()));
    let dir = std::env::temp_dir().join(format!("parity-bp-{}-{listen}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let config = dir.join("relay.ini");
    std::fs::write(
        &config,
        format!(
            "instance = \"bp\"\nlisten_addr = \"127.0.0.1:{listen}\"\nlog_level = \"warn\"\n\
             spool_dir = \"{dir}\"\npid_file = \"{dir}/pid\"\nbad_metrics_max_age = \"24h\"\n\
             [[route]]\nkey = \"r\"\ntype = \"sendAllMatch\"\n\
             destinations = [\"127.0.0.1:{backend} connbuf=1000 iobuf=4096\"]\n\
             [instrumentation]\ngraphite_addr = \"127.0.0.1:{stats}\"\ngraphite_interval = 1000\n",
            dir = dir.display(),
            backend = port(&backend),
            stats = port(&stats),
        ),
    )
    .expect("config");

    let latest = Arc::new(Mutex::new(String::new()));
    let reports = latest.clone();
    thread::spawn(move || {
        // The Go relay also holds a second connection open, so each needs its own reader.
        for mut stream in stats.incoming().flatten() {
            let reports = reports.clone();
            thread::spawn(move || {
                let mut report = String::new();
                if stream.read_to_string(&mut report).is_ok() && report.contains("mtype_is_counter")
                {
                    *reports.lock().expect("lock") = report;
                }
            });
        }
    });
    let relay = Relay(
        Command::new(binary)
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn"),
    );

    let (mut peer, _) = backend.accept().expect("accept");
    thread::sleep(Duration::from_millis(500));
    let mut client = TcpStream::connect(("127.0.0.1", listen)).expect("connect");
    let filler = "x".repeat(500);
    let input: String = (0..LINES)
        .map(|i| format!("bp.{filler}.{i} 1 1700000000\n"))
        .collect();
    client.write_all(input.as_bytes()).expect("send");
    drop(client);
    // The backend has read nothing so far.
    thread::sleep(Duration::from_secs(2));

    let received = Arc::new(Mutex::new(0));
    let count = received.clone();
    thread::spawn(move || {
        let mut chunk = vec![0; 1 << 16];
        while let Ok(n) = peer.read(&mut chunk) {
            if n == 0 {
                break;
            }
            *count.lock().expect("lock") += chunk[..n].iter().filter(|b| **b == b'\n').count();
        }
    });
    let (mut last, mut since, start) = (0, Instant::now(), Instant::now());
    while since.elapsed() < Duration::from_secs(3) && start.elapsed() < Duration::from_secs(60) {
        thread::sleep(Duration::from_millis(100));
        let now = *received.lock().expect("lock");
        if now != last {
            (last, since) = (now, Instant::now());
        }
    }

    let drops = latest
        .lock()
        .expect("lock")
        .lines()
        .filter(|l| l.contains("action_is_drop") || l.contains("direction_is_unroutable"))
        .filter_map(|l| {
            let mut words = l.split(' ');
            let name = words.next()?;
            let value: usize = words.next()?.parse().ok()?;
            let reason = name.rsplit('.').next()?.to_string();
            (value > 0).then_some((reason, value))
        })
        .collect();
    drop(relay);
    let _ = std::fs::remove_dir_all(&dir);
    Outcome {
        delivered: last,
        drops,
    }
}

#[test]
fn every_point_a_slow_backend_misses_is_counted_as_go_counts_it() {
    let reasons: Vec<Vec<String>> = [oracle_binary(), subject_binary()]
        .iter()
        .map(|binary| {
            let outcome = run(binary);
            let dropped: usize = outcome.drops.values().sum();
            println!(
                "{binary:?}: delivered {} dropped {:?}",
                outcome.delivered, outcome.drops
            );
            assert!(dropped > 0, "{binary:?} was not slow enough to drop");
            assert_eq!(
                outcome.delivered + dropped,
                LINES,
                "{binary:?}: unaccounted"
            );
            outcome.drops.into_keys().collect()
        })
        .collect();
    assert_eq!(reasons[0], reasons[1]);
}
