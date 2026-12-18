//! End-to-end coverage for `/readyz` with an unreachable destination and recovery.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("local address")
        .port()
}

fn http_get(port: u16, path: &str) -> Option<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let (head, body) = response.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some((status, body.to_string()))
}

fn wait_for_status(port: u16, path: &str, expected: u16) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((status, body)) = http_get(port, path)
            && status == expected
        {
            return body;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {path} to return HTTP {expected}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_bytes(sink: &Arc<Mutex<Vec<u8>>>, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if String::from_utf8_lossy(&sink.lock().expect("sink lock")).contains(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for sink to receive {expected:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn readyz_fails_while_destination_is_down_and_recovers_on_reconnect() {
    let dir = std::env::temp_dir().join(format!("carbon-relay-readiness-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // Reserve a destination port, then release it so the relay's first dial is refused.
    let sink_port = free_port();
    let listen = free_port();
    let metrics = free_port();
    let config = format!(
        r#"instance = "readytest"
listen_addr = "127.0.0.1:{listen}"
pickle_addr = ""
spool_dir = "{dir}"
prometheus_addr = "127.0.0.1:{metrics}"
validate_order = false

[[route]]
key = "storage"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink_port} spool=true reconn=100 flush=100"]
"#,
        dir = dir.display()
    );
    let config_path = dir.join("relay.ini");
    std::fs::write(&config_path, config).expect("write config");

    let child = Command::new(env!("CARGO_BIN_EXE_carbon-relay"))
        .arg(&config_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn relay");
    let _guard = ChildGuard(child);

    // Liveness stays green while readiness reports the destination outage.
    let body = wait_for_status(metrics, "/readyz", 503);
    assert!(
        body.contains("not ready:"),
        "unexpected readyz body: {body:?}"
    );
    assert!(
        body.contains("destination disconnected"),
        "unexpected readyz body: {body:?}"
    );
    let health = wait_for_status(metrics, "/health", 200);
    assert_eq!(health.trim(), "ok");

    // Bring the destination up on the same port: the relay reconnects and becomes ready.
    let sink = TcpListener::bind(("127.0.0.1", sink_port)).expect("bind sink");
    let received = Arc::new(Mutex::new(Vec::new()));
    let received_for_thread = received.clone();
    thread::spawn(move || {
        for stream in sink.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => received_for_thread
                        .lock()
                        .expect("received lock")
                        .extend_from_slice(&buffer[..read]),
                }
            }
        }
    });

    let body = wait_for_status(metrics, "/readyz", 200);
    assert_eq!(body.trim(), "ok");
    assert_eq!(
        http_get(metrics, "/health").map(|(status, _)| status),
        Some(200)
    );

    // A point sent after reconnect reaches the recovered destination.
    let mut input = TcpStream::connect(("127.0.0.1", listen)).expect("connect input");
    input
        .write_all(b"ready.test 1 1700000000\n")
        .expect("write point");
    input.flush().expect("flush input");
    wait_for_bytes(&received, "ready.test 1 1700000000");

    let _ = std::fs::remove_dir_all(&dir);
}
