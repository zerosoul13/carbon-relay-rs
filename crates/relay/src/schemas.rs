//! `storage-schemas.conf` and `storage-aggregation.conf`, as the grafana.net Route reads
//! them. Their re-serialised form is uploaded, so it matches upstream's text exactly.

use std::fmt::Write;

use regex::bytes::Regex;

struct Section {
    name: String,
    /// `(key, value)` in file order.
    entries: Vec<(String, String)>,
}

impl Section {
    fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

fn sections(text: &str) -> Result<Vec<Section>, String> {
    let mut sections: Vec<Section> = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        let at = || format!("line {}", number + 1);
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest
                .strip_suffix(']')
                .map(str::trim)
                .filter(|n| !n.is_empty());
            sections.push(Section {
                name: name
                    .ok_or_else(|| format!("{}: bad section name", at()))?
                    .into(),
                entries: Vec::new(),
            });
            continue;
        }
        let section = sections
            .last_mut()
            .ok_or_else(|| format!("{}: no section", at()))?;
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{}: no `=`", at()))?;
        section
            .entries
            .push((key.trim().into(), value.trim().into()));
    }
    Ok(sections)
}

fn pattern(text: &str) -> Result<Regex, String> {
    Regex::new(text).map_err(|e| format!("bad pattern {text:?}: {e}"))
}

/// Seconds in a duration such as `10s`, `5min` or `1d12h`; a bare number is seconds.
fn seconds(text: &str) -> Result<u32, String> {
    let error = || format!("bad duration {text:?}");
    let mut rest = text;
    let mut sum = 0u32;
    if rest.is_empty() {
        return Err(error());
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let number: u32 = rest[..digits].parse().map_err(|_| error())?;
        rest = &rest[digits..];
        let end = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = match &rest[..end] {
            "" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hour" | "hours" => 3600,
            "d" | "day" | "days" => 86_400,
            "w" | "week" | "weeks" => 604_800,
            "mon" | "month" | "months" => 2_592_000,
            "y" | "year" | "years" => 31_536_000,
            _ => return Err(error()),
        };
        sum = sum.wrapping_add(number.wrapping_mul(unit));
        rest = &rest[end..];
    }
    Ok(sum)
}

/// The resolution of the first retention, after checking all of them.
fn interval(retentions: &str) -> Result<u32, String> {
    let mut first = None;
    for retention in retentions.split(',') {
        let (precision, points) = retention
            .trim()
            .split_once(':')
            .filter(|(_, points)| !points.contains(':'))
            .ok_or_else(|| format!("bad retentions spec {retention:?}"))?;
        let precision = seconds(precision)?;
        seconds(points)?;
        if precision == 0 {
            return Err("cannot have interval 0".into());
        }
        first.get_or_insert(precision);
    }
    first.ok_or_else(|| "retention setting cannot be empty".into())
}

pub struct Schemas {
    /// Highest priority first.
    rules: Vec<(Regex, u32)>,
    text: String,
}

impl Schemas {
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut rules = Vec::new();
        for (index, section) in sections(source)?.into_iter().enumerate() {
            // Upstream's reader ignores the case of keys and strips quotes.
            let section = Section {
                entries: section
                    .entries
                    .into_iter()
                    .map(|(k, v)| (k.to_lowercase(), v.trim_matches(['"', '\'']).into()))
                    .collect(),
                ..section
            };
            let name = &section.name;
            let source = section.get("pattern").filter(|p| !p.is_empty());
            let source = source.ok_or_else(|| format!("empty pattern for [{name}]"))?;
            let regex = pattern(source)?;
            let retentions = section.get("retentions").unwrap_or_default();
            let step = interval(retentions)?;
            let priority: i64 = match section.get("priority").filter(|p| !p.is_empty()) {
                Some(p) => p
                    .parse()
                    .map_err(|_| format!("bad priority {p:?} for [{name}]"))?,
                None => 0,
            };
            // Equal priorities keep file order.
            let priority = (priority << 32) - index as i64;
            let mut text = format!(
                "[{name}]\npattern = {source}\nretentions = {retentions}\npriority = {priority}\n"
            );
            for (key, label) in [
                ("intervals", "intervals"),
                ("relativetoquery", "relativeToQuery"),
            ] {
                if let Some(value) = section.get(key).filter(|v| !v.is_empty()) {
                    let _ = writeln!(text, "{label} = {value}");
                }
            }
            rules.push((priority, regex, step, text, source == ".*"));
        }
        if !rules.iter().any(|r| r.4) {
            return Err("storage-conf does not have a default '.*' pattern".into());
        }
        rules.sort_by_key(|r| std::cmp::Reverse(r.0));
        Ok(Self {
            text: rules.iter().map(|r| r.3.as_str()).collect(),
            rules: rules.into_iter().map(|r| (r.1, r.2)).collect(),
        })
    }

    /// The interval of the first rule matching `name;tag;...`.
    pub fn interval(&self, series: &[u8]) -> Option<u32> {
        self.rules
            .iter()
            .find(|(p, _)| p.is_match(series))
            .map(|r| r.1)
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Validates an aggregation file and returns the text upstream would upload.
pub fn aggregation_text(source: &str) -> Result<String, String> {
    let sections = sections(source)?;
    if sections.is_empty() {
        return Err("no aggregation rules found".into());
    }
    let mut blocks = Vec::new();
    for section in sections {
        let name = &section.name;
        // ` ;` and ` #` start a comment.
        let value = |key: &str| {
            section.get(key).map(|v| {
                let end = [" ;", " #"].iter().filter_map(|c| v.find(c)).min();
                v[..end.unwrap_or(v.len())].trim()
            })
        };
        let source = value("pattern").ok_or_else(|| format!("[{name}]: missing pattern"))?;
        pattern(source)?;
        let factor: f64 = match value("xFilesFactor") {
            Some(f) => f
                .parse()
                .map_err(|_| format!("[{name}]: bad xFilesFactor {f:?}"))?,
            None => 0.5,
        };
        let methods = value("aggregationMethod")
            .unwrap_or("average")
            .split(',')
            .map(|method| match method {
                "average" | "avg" => Ok("avg"),
                "sum" => Ok("sum"),
                "last" => Ok("last"),
                "max" => Ok("max"),
                "min" => Ok("min"),
                other => Err(format!("[{name}]: unknown aggregation method {other:?}")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        blocks.push(format!(
            "[{name}]\npattern = {source}\nxFilesFactor = {factor:.1}\naggregationMethod = {}\n",
            methods.join(",")
        ));
    }
    Ok(blocks.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "[low]\npattern = ^a\\.\nretentions = 60:1440\n[hi]\nPattern = \"^a\\.b\"\nretentions = 5min:1d,1h:1y\npriority = 2\n[default]\npattern = .*\nretentions = 10s:1d\n";

    #[test]
    fn priority_then_file_order() {
        let schemas = Schemas::parse(FILE).expect("valid");
        assert_eq!(schemas.interval(b"a.b.c;"), Some(300));
        assert_eq!(schemas.interval(b"a.x;"), Some(60));
        assert_eq!(schemas.interval(b"z;"), Some(10));
        assert!(schemas.text().starts_with(
            "[hi]\npattern = ^a\\.b\nretentions = 5min:1d,1h:1y\npriority = 8589934591\n"
        ));
    }

    #[test]
    fn a_default_rule_is_required() {
        assert!(Schemas::parse("[a]\npattern = ^a\nretentions = 10s:1d\n").is_err());
    }
}
