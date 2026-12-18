//! Upstream's TOML config, limited to what this Relay does. Anything else that would
//! change delivery is an error.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::destination::Settings;
use crate::grafananet;
use crate::matcher::{Conditions, Matcher};
use crate::spool::SpoolSettings;
use crate::validate::{LegacyLevel, M20Level};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub instance: String,
    pub listen_addr: String,
    pub pickle_addr: String,
    pub admin_addr: String,
    pub http_addr: String,
    /// Optional native Prometheus endpoint address (`host:port`). Empty disables it.
    pub prometheus_addr: String,
    pub spool_dir: String,
    pub plain_read_timeout: Option<String>,
    pub pickle_read_timeout: Option<String>,
    pub validation_level_legacy: LegacyLevel,
    pub validation_level_m20: M20Level,
    pub validate_order: bool,
    pub route: Vec<RouteConfig>,
    #[serde(rename = "blocklist")]
    block_list: Vec<String>,
    #[serde(rename = "blacklist")]
    black_list: Vec<String>,
    aggregation: Vec<toml::Value>,
    rewriter: Vec<toml::Value>,
    amqp: Amqp,
    init: Init,
    pub instrumentation: Instrumentation,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Instrumentation {
    pub graphite_addr: String,
    /// Milliseconds.
    pub graphite_interval: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Amqp {
    amqp_enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Init {
    cmds: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RouteConfig {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub prefix: String,
    #[serde(rename = "notprefix")]
    pub not_prefix: String,
    pub substr: String,
    pub sub: String,
    #[serde(rename = "notsub")]
    pub not_sub: String,
    pub regex: String,
    #[serde(rename = "notregex")]
    pub not_regex: String,
    pub destinations: Vec<String>,
    // grafanaNet only.
    pub addr: String,
    #[serde(rename = "apikey")]
    pub api_key: String,
    #[serde(rename = "schemasfile")]
    pub schemas_file: String,
    #[serde(rename = "aggregationfile")]
    pub aggregation_file: String,
    #[serde(rename = "orgid")]
    pub org_id: i64,
    #[serde(rename = "bufsize")]
    pub buffer: usize,
    #[serde(rename = "flushmaxnum")]
    pub flush_max_points: usize,
    #[serde(rename = "flushmaxwait")]
    pub flush_max_wait: u64,
    pub timeout: u64,
    pub concurrency: usize,
    #[serde(rename = "sslverify")]
    pub verify_tls: Option<bool>,
    pub blocking: bool,
    /// Accepted and ignored, as upstream does for this Route.
    pub spool: bool,
    #[serde(rename = "errbackoffmin")]
    pub backoff_min: u64,
    #[serde(rename = "errbackofffactor")]
    pub backoff_factor: f64,
}

/// Upstream expands only these variables and leaves any other `$NAME` as written.
pub fn expand_variables(text: &str, lookup: impl Fn(&str) -> String) -> String {
    [
        "HOST",
        "GRAFANA_NET_ADDR",
        "GRAFANA_NET_API_KEY",
        "GRAFANA_NET_USER_ID",
    ]
    .iter()
    .fold(text.to_string(), |text, name| {
        let value = lookup(name);
        text.replace(&format!("${{{name}}}"), &value)
            .replace(&format!("${name}"), &value)
    })
}

/// TOML keys are case-insensitive upstream (`notPrefix`, `Notprefix`).
fn lowercase_keys(value: toml::Value) -> toml::Value {
    match value {
        toml::Value::Table(table) => toml::Value::Table(
            table
                .into_iter()
                .map(|(k, v)| (k.to_lowercase(), lowercase_keys(v)))
                .collect(),
        ),
        toml::Value::Array(items) => {
            toml::Value::Array(items.into_iter().map(lowercase_keys).collect())
        }
        other => other,
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: toml::Value = text.parse().map_err(|e| format!("invalid config: {e}"))?;
        let mut config: Self = lowercase_keys(value)
            .try_into()
            .map_err(|e| format!("invalid config: {e}"))?;
        config.reject_unsupported()?;
        // Upstream applies the commands before the `[[route]]` tables.
        let mut routes = config
            .init
            .cmds
            .iter()
            .map(|c| crate::imperatives::route(c))
            .collect::<Result<Vec<_>, _>>()?;
        routes.append(&mut config.route);
        config.route = routes;
        Ok(config)
    }

    fn reject_unsupported(&self) -> Result<(), String> {
        let unsupported = [
            (
                "blocklist",
                !self.block_list.is_empty() || !self.black_list.is_empty(),
            ),
            ("aggregation", !self.aggregation.is_empty()),
            ("rewriter", !self.rewriter.is_empty()),
            ("amqp", self.amqp.amqp_enabled),
        ];
        match unsupported.iter().find(|(_, used)| *used) {
            Some((name, _)) => Err(format!("unsupported config: {name}")),
            None if self.instance.is_empty() => Err("instance identifier cannot be empty".into()),
            None => Ok(()),
        }
    }

    pub fn read_timeouts(&self) -> Result<(Duration, Duration), String> {
        let timeout = |value: &Option<String>| match value.as_deref() {
            None => Ok(Duration::from_secs(120)),
            Some(text) => crate::duration::parse(text),
        };
        Ok((
            timeout(&self.plain_read_timeout)?,
            timeout(&self.pickle_read_timeout)?,
        ))
    }
}

impl RouteConfig {
    /// Settings of a `grafanaNet` Route. Zero means upstream's default.
    pub fn grafana_net(&self, instance: &str) -> grafananet::Settings {
        fn or<T: Default + PartialEq>(value: T, default: T) -> T {
            if value == T::default() {
                default
            } else {
                value
            }
        }
        grafananet::Settings {
            address: self.addr.clone(),
            api_key: self.api_key.clone(),
            instance: instance.into(),
            org_id: or(self.org_id, 1),
            buffer: or(self.buffer, 10_000_000),
            flush_max_points: or(self.flush_max_points, 5000),
            flush_max_wait: Duration::from_millis(or(self.flush_max_wait, 500)),
            timeout: Duration::from_millis(or(self.timeout, 10_000)),
            concurrency: or(self.concurrency, 100),
            verify_tls: self.verify_tls.unwrap_or(true),
            blocking: self.blocking,
            backoff_min: Duration::from_millis(or(self.backoff_min, 100)),
            backoff_factor: or(self.backoff_factor, 1.5),
        }
    }

    pub fn matcher(&self) -> Result<Matcher, String> {
        Matcher::new(Conditions {
            prefix: self.prefix.clone(),
            not_prefix: self.not_prefix.clone(),
            sub: if self.sub.is_empty() {
                &self.substr
            } else {
                &self.sub
            }
            .clone(),
            not_sub: self.not_sub.clone(),
            regex: self.regex.clone(),
            not_regex: self.not_regex.clone(),
        })
    }
}

/// `host:port[:instance]` followed by `option=value` words.
pub fn destination(text: &str, spool_dir: &Path) -> Result<(Settings, Conditions), String> {
    let mut words = text.split_whitespace();
    let address = words.next().ok_or("addr not set for endpoint")?;
    let (address, instance) = match address.matches(':').count() {
        2 => address.rsplit_once(':').unwrap_or((address, "")),
        _ => (address, ""),
    };
    let mut settings = Settings {
        address: address.to_string(),
        instance: instance.to_string(),
        flush: Duration::from_millis(1000),
        reconnect: Duration::from_millis(10_000),
        connection_buffer: 30_000,
        io_buffer: 2_000_000,
        pickle: false,
        spool: None,
    };
    let mut conditions = Conditions::default();
    let mut spool = false;
    let mut spooling = SpoolSettings {
        dir: spool_dir.into(),
        buffer: 10_000,
        max_bytes_per_file: 200 * 1024 * 1024,
        sync_every: 10_000,
        sync_period: Duration::from_secs(1),
        unspool_sleep: Duration::from_micros(10),
    };
    for word in words {
        let (option, value) = word
            .split_once('=')
            .ok_or_else(|| format!("unrecognized destination option {word:?}"))?;
        let number = || {
            value
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0 || option != "reconn")
                .ok_or_else(|| format!("{option} needs a positive number, got {value:?}"))
        };
        let matcher_value = || {
            if value.is_empty() {
                Err(format!("{option} needs a non-empty value"))
            } else {
                Ok(value.to_string())
            }
        };
        match option {
            "prefix" => conditions.prefix = matcher_value()?,
            "notPrefix" => conditions.not_prefix = matcher_value()?,
            "sub" => conditions.sub = matcher_value()?,
            "notSub" => conditions.not_sub = matcher_value()?,
            "regex" => conditions.regex = matcher_value()?,
            "notRegex" => conditions.not_regex = matcher_value()?,
            "flush" => settings.flush = Duration::from_millis(number()? as u64),
            "reconn" => settings.reconnect = Duration::from_millis(number()? as u64),
            "connbuf" => settings.connection_buffer = number()?,
            "iobuf" => settings.io_buffer = number()?,
            "pickle" if value == "true" || value == "false" => settings.pickle = value == "true",
            "spool" if value == "true" || value == "false" => spool = value == "true",
            "spoolbuf" => spooling.buffer = number()?,
            "spoolmaxbytesperfile" => spooling.max_bytes_per_file = number()? as u64,
            "spoolsyncevery" => spooling.sync_every = number()? as u64,
            "spoolsyncperiod" => spooling.sync_period = Duration::from_millis(number()? as u64),
            "unspoolsleep" => spooling.unspool_sleep = Duration::from_micros(number()? as u64),
            // Redelivery goes straight to disk here, so there is no pace to set.
            "spoolsleep" => {
                number()?;
            }
            _ => return Err(format!("unsupported destination option {word:?}")),
        }
    }
    settings.spool = spool.then_some(spooling);
    Ok((settings, conditions))
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_is_accepted_where_upstream_accepts_it() {
        let dir = std::path::Path::new("/tmp");
        let (settings, _) = super::destination("a:1 connbuf=0", dir).expect("connbuf");
        assert_eq!(settings.connection_buffer, 0);
        super::destination("a:1 spool=true unspoolsleep=0 spoolsleep=0", dir).expect("sleeps");
        for option in [
            "flush=0",
            "iobuf=0",
            "spoolbuf=0",
            "spoolmaxbytesperfile=0",
            "spoolsyncevery=0",
            "spoolsyncperiod=0",
        ] {
            super::destination(&format!("a:1 {option}"), dir)
                .unwrap_or_else(|error| panic!("{option}: {error}"));
        }
        // Upstream accepts `reconn=0` at parse time and then panics in
        // `time.NewTicker`; fail fast at parse time instead.
        assert!(super::destination("a:1 reconn=0", dir).is_err());
        // Upstream's tokenizer rejects an empty destination matcher value.
        for option in [
            "prefix=",
            "notPrefix=",
            "sub=",
            "notSub=",
            "regex=",
            "notRegex=",
        ] {
            assert!(
                super::destination(&format!("a:1 {option}"), dir).is_err(),
                "{option}"
            );
        }
    }

    use super::*;

    const BASE: &str = "instance = \"a\"\n";

    #[test]
    fn out_of_scope_features_stop_startup() {
        for extra in [
            "blocklist = [\"prefix a\"]",
            "[[rewriter]]\nold = \"a\"",
            "[amqp]\namqp_enabled = true",
        ] {
            let error = Config::parse(&format!("{BASE}{extra}")).expect_err(extra);
            assert!(error.starts_with("unsupported config"), "{error}");
        }
    }

    #[test]
    fn keys_are_case_insensitive() {
        let text =
            format!("{BASE}[[route]]\nkey = \"k\"\ntype = \"sendAllMatch\"\nnotPrefix = \"x\"");
        assert_eq!(
            Config::parse(&text).expect("valid").route[0].not_prefix,
            "x"
        );
    }

    #[test]
    fn destination_with_instance_and_options() {
        let (settings, conditions) =
            destination("h:2003:a prefix=x flush=5", Path::new("/s")).expect("valid");
        assert_eq!(
            (settings.address.as_str(), settings.instance.as_str()),
            ("h:2003", "a")
        );
        assert_eq!(settings.flush, Duration::from_millis(5));
        assert_eq!(conditions.prefix, "x");
    }

    #[test]
    fn spool_is_off_unless_asked_for() {
        let spool = |text| destination(text, Path::new("/s")).expect("valid").0.spool;
        assert!(spool("h:1 spool=false pickle=false").is_none());
        assert_eq!(spool("h:1 spool=true spoolbuf=7").expect("on").buffer, 7);
        assert!(destination("h:1 nonsense=1", Path::new("/s")).is_err());
    }

    #[test]
    fn only_known_variables_expand() {
        assert_eq!(
            expand_variables("${HOST} $HOST $x", |_| "h".into()),
            "h h $x"
        );
    }
}
