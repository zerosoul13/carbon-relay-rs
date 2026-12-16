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
    for option in options {
        let (name, value) = option.split_once('=').ok_or_else(unsupported)?;
        let field = match name {
            "prefix" => &mut config.prefix,
            "notPrefix" => &mut config.not_prefix,
            "sub" => &mut config.sub,
            "notSub" => &mut config.not_sub,
            "regex" => &mut config.regex,
            "notRegex" => &mut config.not_regex,
            _ => return Err(unsupported()),
        };
        *field = value.into();
    }
    config.destinations = groups
        .filter(|words| !words.is_empty())
        .map(|words| words.join(" "))
        .collect();
    Ok(config)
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
    fn everything_else_is_refused() {
        for command in [
            "addBlock prefix collectd.localhost",
            "addRoute grafanaNet key  http://foo/metrics apiKey /tmp/schemas",
            "addRoute kafkaMdm key  b topic",
            "addDest routeKey destination",
            "addRoute sendAllMatch key stray  a:1",
        ] {
            assert!(route(command).is_err(), "{command}");
        }
    }
}
