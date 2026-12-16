//! The deprecated `[init] cmds` route syntax, which existing configs still use.

use crate::config::RouteConfig;

/// `addRoute <type> <key> [option=value]  <destination>  [<destination>...]`
///
/// A double space separates the route from each destination. Upstream turns it into `##`
/// before splitting on white space, and so does this.
pub fn route(command: &str) -> Result<RouteConfig, String> {
    let unsupported = || format!("unsupported init command: {command}");
    let marked = command.replace("  ", " ## ");
    let mut groups = marked
        .split("##")
        .map(|group| group.split_whitespace().collect::<Vec<_>>());

    let head = groups.next().unwrap_or_default();
    let ["addRoute", kind, key, options @ ..] = head.as_slice() else {
        return Err(unsupported());
    };
    if *kind == "grafanaNet" {
        let settings: Vec<_> = groups.collect();
        let [settings] = settings.as_slice() else {
            return Err(unsupported());
        };
        return grafana_net(key, options, settings).ok_or_else(unsupported);
    }
    if !matches!(
        *kind,
        "sendAllMatch" | "sendFirstMatch" | "consistentHashing" | "consistentHashing-v2"
    ) {
        return Err(unsupported());
    }
    let mut config = RouteConfig {
        key: (*key).into(),
        kind: (*kind).into(),
        ..RouteConfig::default()
    };
    matchers(&mut config, options).ok_or_else(unsupported)?;
    config.destinations = groups
        .filter(|words| !words.is_empty())
        .map(|words| words.join(" "))
        .collect();
    Ok(config)
}

fn matchers(config: &mut RouteConfig, options: &[&str]) -> Option<()> {
    for option in options {
        let (name, value) = option.split_once('=')?;
        let field = match name {
            "prefix" => &mut config.prefix,
            "notPrefix" => &mut config.not_prefix,
            "sub" => &mut config.sub,
            "notSub" => &mut config.not_sub,
            "regex" => &mut config.regex,
            "notRegex" => &mut config.not_regex,
            _ => return None,
        };
        *field = value.into();
    }
    Some(())
}

/// `addRoute grafanaNet <key> [matchers]  <addr> <apiKey> <schemasFile> [option=value...]`
fn grafana_net(key: &str, options: &[&str], settings: &[&str]) -> Option<RouteConfig> {
    let [address, api_key, schemas_file, extra @ ..] = settings else {
        return None;
    };
    let mut config = RouteConfig {
        key: key.into(),
        kind: "grafanaNet".into(),
        addr: (*address).into(),
        api_key: (*api_key).into(),
        schemas_file: (*schemas_file).into(),
        ..RouteConfig::default()
    };
    matchers(&mut config, options)?;
    for option in extra {
        let (name, value) = option.split_once('=')?;
        match name {
            "aggregationFile" => config.aggregation_file = value.into(),
            "blocking" => config.blocking = value.parse().ok()?,
            "spool" => config.spool = value.parse().ok()?,
            "sslverify" => config.verify_tls = Some(value.parse().ok()?),
            "concurrency" => config.concurrency = value.parse().ok()?,
            "bufSize" => config.buffer = value.parse().ok()?,
            "flushMaxNum" => config.flush_max_points = value.parse().ok()?,
            "flushMaxWait" => config.flush_max_wait = value.parse().ok()?,
            "timeout" => config.timeout = value.parse().ok()?,
            "orgId" => config.org_id = value.parse().ok().filter(|id| *id > 0)?,
            "errBackoffMin" => config.backoff_min = value.parse().ok()?,
            "errBackoffFactor" => config.backoff_factor = value.parse().ok()?,
            _ => return None,
        }
    }
    Some(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_examples() {
        let config =
            route("addRoute sendAllMatch carbon-tagger sub==  127.0.0.1:2006").expect("ok");
        assert_eq!(
            (config.key.as_str(), config.sub.as_str()),
            ("carbon-tagger", "=")
        );
        assert_eq!(config.destinations, ["127.0.0.1:2006"]);

        let config = route(
            "addRoute sendFirstMatch analytics regex=(Err/s|logger)  a:2003 prefix=prod. spool=true  b:2003 pickle=true",
        )
        .expect("ok");
        assert_eq!(config.regex, "(Err/s|logger)");
        assert_eq!(
            config.destinations,
            ["a:2003 prefix=prod. spool=true", "b:2003 pickle=true"]
        );
    }

    #[test]
    fn grafana_net() {
        let config = route(
            "addRoute grafanaNet cloud prefix=dc  http://foo/metrics key /tmp/schemas aggregationFile=/tmp/agg orgId=7 sslverify=false blocking=true concurrency=2 bufSize=10 flushMaxNum=20 flushMaxWait=30 timeout=40 errBackoffMin=50 errBackoffFactor=2.5 spool=true",
        )
        .expect("ok");
        assert_eq!(
            (config.kind.as_str(), config.prefix.as_str()),
            ("grafanaNet", "dc")
        );
        assert_eq!(
            (
                config.addr.as_str(),
                config.api_key.as_str(),
                config.schemas_file.as_str()
            ),
            ("http://foo/metrics", "key", "/tmp/schemas")
        );
        assert_eq!(config.aggregation_file, "/tmp/agg");
        assert_eq!(
            (config.org_id, config.concurrency, config.buffer),
            (7, 2, 10)
        );
        assert_eq!((config.flush_max_points, config.flush_max_wait), (20, 30));
        assert_eq!((config.timeout, config.backoff_min), (40, 50));
        assert_eq!(config.verify_tls, Some(false));
        assert!(config.blocking && config.spool && config.backoff_factor == 2.5);
    }

    #[test]
    fn everything_else_is_refused() {
        for command in [
            "addBlock prefix collectd.localhost",
            // A double space is required before the address.
            "addRoute grafanaNet key http://foo/metrics apiKey /tmp/schemas",
            "addRoute grafanaNet key  http://foo/metrics apiKey",
            "addRoute kafkaMdm key  b topic",
            "addDest routeKey destination",
            "addRoute sendAllMatch key stray  a:1",
        ] {
            assert!(route(command).is_err(), "{command}");
        }
    }
}
