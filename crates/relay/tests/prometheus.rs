//! End-to-end coverage for the native Prometheus endpoint.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

fn has_line(body: &str, line: &str) -> bool {
    body.lines().any(|candidate| candidate == line)
}

fn wait_for_line(port: u16, line: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((200, body)) = http_get(port, "/metrics")
            && has_line(&body, line)
        {
            return body;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for metric line {line:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn metrics_endpoint_reports_pipeline_counters() {
    let dir = std::env::temp_dir().join(format!("carbon-relay-prometheus-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let sink = TcpListener::bind("127.0.0.1:0").expect("bind sink");
    let sink_port = sink.local_addr().expect("sink address").port();
    thread::spawn(move || {
        for stream in sink.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut scratch = [0u8; 4096];
                while matches!(stream.read(&mut scratch), Ok(1..)) {}
            });
        }
    });

    let listen = free_port();
    let metrics = free_port();
    let config = format!(
        r#"instance = "promtest"
listen_addr = "127.0.0.1:{listen}"
pickle_addr = ""
spool_dir = "{dir}"
prometheus_addr = "127.0.0.1:{metrics}"
validate_order = true

[[route]]
key = "storage"
type = "sendAllMatch"
prefix = "dc"
destinations = ["127.0.0.1:{sink_port} flush=10"]

[instrumentation]
graphite_addr = ""
graphite_interval = 10000
"#,
        dir = dir.display()
    );
    let config_path = dir.join("relay.ini");
    std::fs::write(&config_path, config).expect("write config");

    let mut child = Command::new(env!("CARGO_BIN_EXE_carbon-relay"))
        .arg(&config_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn relay");

    let destination = format!("storage_127_0_0_1_{sink_port}");
    let connected =
        format!("carbon_relay_destination_connected{{destination=\"{destination}\"}} 1");
    wait_for_line(metrics, &connected);

    let payload = b"dc.a.b 1 1700000001\ndc.a.b 2 1700000002\ndc.a.b 3 1700000001\nxx.other 4 1700000003\nnot a point\n";
    let mut input = TcpStream::connect(("127.0.0.1", listen)).expect("connect input");
    input.write_all(payload).expect("send points");
    input.flush().expect("flush input");
    drop(input);

    let sent = format!("carbon_relay_points_sent_total{{destination=\"{destination}\"}} 2");
    let mut metrics_body = wait_for_line(metrics, &sent);

    assert!(has_line(
        &metrics_body,
        &format!(
            "carbon_relay_build_info{{version=\"{}\"}} 1",
            env!("CARGO_PKG_VERSION")
        )
    ));
    assert!(has_line(
        &metrics_body,
        "carbon_relay_points_received_total{protocol=\"plaintext\"} 5"
    ));
    assert!(has_line(
        &metrics_body,
        "carbon_relay_points_accepted_total{protocol=\"plaintext\"} 3"
    ));
    assert!(has_line(
        &metrics_body,
        "carbon_relay_points_rejected_total{protocol=\"plaintext\",reason=\"invalid\"} 1"
    ));
    assert!(has_line(
        &metrics_body,
        "carbon_relay_points_rejected_total{protocol=\"plaintext\",reason=\"out_of_order\"} 1"
    ));
    assert!(has_line(
        &metrics_body,
        "carbon_relay_points_unroutable_total{protocol=\"plaintext\"} 1"
    ));
    let queue_zero =
        format!("carbon_relay_destination_queue_depth{{destination=\"{destination}\"}} 0");
    if !has_line(&metrics_body, &queue_zero) {
        metrics_body = wait_for_line(metrics, &queue_zero);
    }
    assert!(has_line(&metrics_body, &queue_zero));
    assert!(has_line(&metrics_body, &sent));
    let flush_count = format!(
        "carbon_relay_destination_flush_duration_seconds_count{{destination=\"{destination}\"}}"
    );
    assert!(
        metrics_body
            .lines()
            .any(|line| line.starts_with(&flush_count) && !line.ends_with(" 0")),
        "flush histogram did not record an observation:\n{metrics_body}"
    );
    assert!(metrics_body.contains("carbon_relay_process_resident_memory_bytes "));

    assert_eq!(
        http_get(metrics, "/health").map(|(status, _)| status),
        Some(200)
    );
    assert_eq!(
        http_get(metrics, "/missing").map(|(status, _)| status),
        Some(404)
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
