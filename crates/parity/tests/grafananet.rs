//! What each relay posts to grafana.net, decoded. Batch boundaries depend on timing, so
//! metrics are compared as one ordered stream.

use std::io::Read;
use std::path::Path;

use parity::random_lines;
use parity::{
    Endpoint, Request, Scenario, corpus, oracle_binary, run_with_endpoint, subject_binary,
};

const SCHEMAS: &str = "# comment
[tagged]
pattern = ;b=2
retentions = 1min:7d
priority = 3

[dc0]
Pattern = \"^dc0\\.\"
retentions = 60:1440,1h:1y
relativeToQuery = true

[default]
pattern = .*
retentions = 10s:1d,5min:30d
intervals = 0:10s
";

const AGGREGATION: &str = "[min]
pattern = \\.min$ # trailing comment
xFilesFactor = 0.1
aggregationMethod = min

[sum]
pattern = \\.count$
aggregationMethod = sum,max,last,average

[default]
pattern = .*
";

struct Posted {
    metrics: Vec<u8>,
    count: usize,
    schema: Vec<u8>,
    aggregation: Vec<u8>,
    headers: Vec<String>,
}

/// Checks the framing and splits off the msgpack array header.
fn batch(body: &[u8]) -> (usize, Vec<u8>) {
    let mut message = Vec::new();
    snap::read::FrameDecoder::new(body)
        .read_to_end(&mut message)
        .expect("snappy frames");
    let (prefix, array) = message.split_at(9);
    assert_eq!(
        prefix,
        [1, 0, 0, 0, 0, 0, 0, 0, 0],
        "format byte and message id"
    );
    let (count, header) = match array[0] {
        n @ 0x90..=0x9f => (usize::from(n & 0x0f), 1),
        0xdc => (usize::from(u16::from_be_bytes([array[1], array[2]])), 3),
        0xdd => (
            u32::from_be_bytes([array[1], array[2], array[3], array[4]]) as usize,
            5,
        ),
        other => panic!("not an array: {other:#x}"),
    };
    (count, array[header..].to_vec())
}

fn posted(binary: &Path, input: &[u8], init: bool) -> Posted {
    let endpoint = Endpoint::start();
    let dir = std::env::temp_dir().join(format!(
        "parity-gn-{}-{}",
        std::process::id(),
        endpoint.port
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("schemas.conf"), SCHEMAS).expect("schemas");
    std::fs::write(dir.join("aggregation.conf"), AGGREGATION).expect("aggregation");
    let routes = format!(
        r#"
[[route]]
key = "cloud"
type = "grafanaNet"
addr = "http://127.0.0.1:{port}/graphite/metrics"
apikey = "parity-key"
schemasFile = "{dir}/schemas.conf"
aggregationFile = "{dir}/aggregation.conf"
concurrency = 1
flushMaxNum = 100
flushMaxWait = 200
"#,
        port = endpoint.port,
        dir = dir.display()
    );
    // The same Route through the deprecated `[init]` syntax.
    let routes = if init {
        format!(
            "[init]\ncmds = [\"addRoute grafanaNet cloud  http://127.0.0.1:{}/graphite/metrics parity-key {dir}/schemas.conf aggregationFile={dir}/aggregation.conf concurrency=1 flushMaxNum=100 flushMaxWait=200\"]\n",
            endpoint.port,
            dir = dir.display()
        )
    } else {
        routes
    };
    let scenario = Scenario {
        routes: &routes,
        sinks: 0,
        input,
        pickle: false,
    };
    run_with_endpoint(binary, &scenario, &endpoint);
    let _ = std::fs::remove_dir_all(&dir);

    let requests = endpoint.requests();
    let to = |suffix: &str| -> Vec<&Request> {
        requests
            .iter()
            .filter(|r| r.path.ends_with(suffix))
            .collect()
    };
    let metric_requests = to("/graphite/metrics");
    let first = metric_requests.first().expect("no metrics posted");
    let headers = ["authorization", "content-type", "carbon-relay-ng-instance"]
        .iter()
        .map(|h| format!("{h}: {:?}", first.header(h)))
        .collect();
    let (mut metrics, mut count) = (Vec::new(), 0);
    for request in &metric_requests {
        let (n, bytes) = batch(&request.body);
        assert!(n <= 100, "batch of {n} exceeds flushMaxNum");
        count += n;
        metrics.extend(bytes);
    }
    let body = |suffix: &str| {
        to(suffix)
            .first()
            .map(|r| r.body.clone())
            .unwrap_or_default()
    };
    Posted {
        metrics,
        count,
        schema: body("/graphite/config/storageSchema"),
        aggregation: body("/graphite/config/storageAggregation"),
        headers,
    }
}

#[test]
fn posts_the_same_metrics_and_config() {
    compare(false);
}

#[test]
fn init_command_configures_the_same_route() {
    compare(true);
}

fn compare(init: bool) {
    let mut input = corpus(1000);
    for line in [
        "tagged.z;b=2;a=1 1 1700000000",
        "double..dot.and.trailing. 2 1700000000",
        "big.time 3 4294967295",
        "negative.zero -0 0",
        "bad.tag;k=~v 1 1700000000",
        "signed.time 1 +1700000000",
        "infinite.time 1 inf",
        "signed.time 1 +1700000000",
        "infinite.time 1 inf",
    ] {
        input.extend_from_slice(line.as_bytes());
        input.push(b'\n');
    }
    input.extend(random_lines(11, 5_000));
    input.extend(random_lines(11, 5_000));
    let want = posted(&oracle_binary(), &input, init);
    let got = posted(&subject_binary(), &input, init);

    assert!(want.count > 1000, "Oracle posted only {}", want.count);
    assert_eq!(want.count, got.count, "number of metrics");
    let at = want
        .metrics
        .iter()
        .zip(&got.metrics)
        .take_while(|(a, b)| a == b)
        .count();
    let around = |b: &[u8]| {
        b[at.saturating_sub(60)..b.len().min(at + 40)]
            .escape_ascii()
            .to_string()
    };
    assert!(
        want.metrics == got.metrics,
        "differs at byte {at}:\n{}\n{}",
        around(&want.metrics),
        around(&got.metrics)
    );
    assert_eq!(want.headers, got.headers);
    assert_eq!(
        String::from_utf8_lossy(&want.schema),
        String::from_utf8_lossy(&got.schema)
    );
    assert_eq!(
        String::from_utf8_lossy(&want.aggregation),
        String::from_utf8_lossy(&got.aggregation)
    );
}
