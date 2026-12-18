mod config;
mod destination;
mod disk;
mod duration;
mod go_sort;
mod grafananet;
mod imperatives;
mod input;
mod matcher;
mod pickle;
mod prom;
mod ring;
mod schemas;
mod spool;
mod stats;
mod table;
mod validate;

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use config::{Config, RouteConfig};
use destination::Destination;
use grafananet::GrafanaNet;
use input::{Inputs, Protocol};
use matcher::{Conditions, Matcher};
use ring::Ring;
use schemas::Schemas;
use table::{Policy, Route, Table};

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read {path:?}: {e}"))
}

fn grafana_net(config: &RouteConfig, instance: &str) -> Result<GrafanaNet, String> {
    if config.schemas_file.is_empty() {
        return Err("invalid schemasFile: set it to the path of your storage-schemas.conf".into());
    }
    let schemas = Schemas::parse(&read(&config.schemas_file)?)?;
    let aggregation = (!config.aggregation_file.is_empty())
        .then(|| schemas::aggregation_text(&read(&config.aggregation_file)?))
        .transpose()?;
    GrafanaNet::start(config.grafana_net(instance), schemas, aggregation)
}

fn build_route(config: &RouteConfig, spool_dir: &Path, instance: &str) -> Result<Route, String> {
    let in_route = |e: String| format!("route {:?}: {e}", config.key);
    if config.kind == "grafanaNet" {
        return Ok(Route {
            matcher: config.matcher().map_err(in_route)?,
            policy: Policy::GrafanaNet(grafana_net(config, instance).map_err(in_route)?),
            destinations: Vec::new(),
        });
    }
    let parsed = config
        .destinations
        .iter()
        .map(|d| config::destination(d, spool_dir))
        .collect::<Result<Vec<_>, _>>()
        .map_err(in_route)?;
    let hashing = config.kind.starts_with("consistentHashing");
    let minimum = if hashing { 2 } else { 1 };
    if parsed.len() < minimum {
        return Err(in_route(format!("needs at least {minimum} destinations")));
    }
    let matchers = || {
        parsed
            .iter()
            .map(|(_, conditions)| Matcher::new(conditions.clone()))
            .collect::<Result<Vec<_>, _>>()
    };
    let policy = match config.kind.as_str() {
        "sendAllMatch" => Policy::All(matchers().map_err(in_route)?),
        "sendFirstMatch" => Policy::First(matchers().map_err(in_route)?),
        "consistentHashing" | "consistentHashing-v2" => {
            if parsed.iter().any(|(_, c)| *c != Conditions::default()) {
                return Err(in_route(
                    "matchers are not allowed on hashed destinations".into(),
                ));
            }
            let nodes: Vec<_> = parsed
                .iter()
                .map(|(s, _)| (s.address.as_str(), s.instance.as_str()))
                .collect();
            Policy::Hash(Ring::new(&nodes, config.kind.ends_with("-v2")))
        }
        other => return Err(in_route(format!("unsupported route type {other:?}"))),
    };
    let matcher = config.matcher().map_err(in_route)?;
    let destinations = parsed
        .into_iter()
        .map(|(settings, _)| Destination::start(&config.key, settings))
        .collect::<Result<_, _>>()
        .map_err(|e| in_route(e.to_string()))?;
    Ok(Route {
        matcher,
        policy,
        destinations,
    })
}

fn hostname() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    name.trim()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string()
}

fn run(path: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path:?}: {e}"))?;
    let text = config::expand_variables(&text, |name| match name {
        "HOST" => hostname(),
        other => std::env::var(other).unwrap_or_default(),
    });
    let config = Config::parse(&text)?;
    if !config.admin_addr.is_empty() || !config.http_addr.is_empty() {
        eprintln!("warning: admin_addr and http_addr are not provided by this relay");
    }
    prom::init_process_metrics();
    let mut signals = Signals::new([SIGINT, SIGTERM]).map_err(|e| e.to_string())?;
    let routes = config
        .route
        .iter()
        .map(|r| build_route(r, Path::new(&config.spool_dir), &config.instance))
        .collect::<Result<_, _>>()?;
    let table = Table::new(
        routes,
        config.validation_level_legacy,
        config.validation_level_m20,
        config.validate_order,
    );
    // Start the HTTP endpoints only after routes exist so `/readyz` never reports ready
    // before every destination has registered its readiness check.
    if !config.prometheus_addr.is_empty() {
        prom::serve(&config.prometheus_addr).map_err(|error| {
            format!(
                "cannot listen on {:?} for Prometheus metrics: {error}",
                config.prometheus_addr
            )
        })?;
    }
    let report = &config.instrumentation;
    if !report.graphite_addr.is_empty() && report.graphite_interval > 0 {
        stats::send_reports(
            report.graphite_addr.clone(),
            config.instance.clone(),
            Duration::from_millis(report.graphite_interval),
        );
    }
    let (plain, pickled) = config.read_timeouts()?;
    let inputs = Inputs::default();
    for (protocol, address, timeout) in [
        (Protocol::Plain, &config.listen_addr, plain),
        (Protocol::Pickle, &config.pickle_addr, pickled),
    ] {
        if !address.is_empty() {
            inputs
                .listen(protocol, address, timeout, &table)
                .map_err(|e| format!("cannot listen on {address:?}: {e}"))?;
        }
    }
    signals.forever().next();
    inputs.stop();
    table.stop();
    Ok(())
}

fn main() -> ExitCode {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/etc/carbon-relay-ng.ini".into());
    if path == "version" {
        println!("carbon-relay-rs {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run(&path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
