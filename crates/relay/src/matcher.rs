//! The name conditions of a Route or Destination.

use regex::bytes::{Regex, RegexBuilder};

use crate::validate::contains;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Conditions {
    pub prefix: String,
    pub not_prefix: String,
    pub sub: String,
    pub not_sub: String,
    pub regex: String,
    pub not_regex: String,
}

#[derive(Debug)]
pub struct Matcher {
    conditions: Conditions,
    regex: Option<(Vec<u8>, Regex)>,
    not_regex: Option<(Vec<u8>, Regex)>,
}

/// Go's `\d`, `\w` and `\s` are ASCII-only, so Unicode mode is tried last.
fn compile(pattern: &str) -> Result<Option<(Vec<u8>, Regex)>, String> {
    if pattern.is_empty() {
        return Ok(None);
    }
    let regex = RegexBuilder::new(pattern)
        .unicode(false)
        .build()
        .or_else(|_| Regex::new(pattern))
        .map_err(|e| format!("invalid regex {pattern:?}: {e}"))?;
    Ok(Some((static_prefix(pattern.as_bytes()), regex)))
}

/// Upstream's `regexToPrefix`. It is observable: see `matches`.
fn static_prefix(regex: &[u8]) -> Vec<u8> {
    let mut prefix = Vec::new();
    let Some(mut rest) = regex.strip_prefix(b"^") else {
        return prefix;
    };
    loop {
        match rest {
            [c, tail @ ..] if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-') => {
                prefix.push(*c);
                rest = tail;
            }
            [b'\\', b'.', tail @ ..] => {
                prefix.push(b'.');
                rest = tail;
            }
            _ => return prefix,
        }
    }
}

impl Matcher {
    pub fn new(conditions: Conditions) -> Result<Self, String> {
        Ok(Self {
            regex: compile(&conditions.regex)?,
            not_regex: compile(&conditions.not_regex)?,
            conditions,
        })
    }

    pub fn matches(&self, s: &[u8]) -> bool {
        let c = &self.conditions;
        if !s.starts_with(c.prefix.as_bytes())
            || (!c.not_prefix.is_empty() && s.starts_with(c.not_prefix.as_bytes()))
            || !contains(s, c.sub.as_bytes())
            || (!c.not_sub.is_empty() && contains(s, c.not_sub.as_bytes()))
        {
            return false;
        }
        if let Some((prefix, regex)) = &self.regex
            && !(s.starts_with(prefix) && regex.is_match(s))
        {
            return false;
        }
        // Upstream skips `notRegex` when the derived prefix is absent.
        !matches!(&self.not_regex, Some((prefix, regex)) if s.starts_with(prefix) && regex.is_match(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(set: impl FnOnce(&mut Conditions)) -> Matcher {
        let mut conditions = Conditions::default();
        set(&mut conditions);
        Matcher::new(conditions).expect("valid matcher")
    }

    #[test]
    fn all_conditions_must_hold() {
        let m = matcher(|c| (c.prefix, c.not_sub) = ("a.".into(), "tmp".into()));
        assert!(m.matches(b"a.cpu"));
        assert!(!m.matches(b"b.cpu"));
        assert!(!m.matches(b"a.tmp"));
    }

    #[test]
    fn regex_prefix_is_derived_as_upstream_does() {
        assert_eq!(static_prefix(br"^ab\.c[0-9]"), b"ab.c");
        assert_eq!(static_prefix(b"ab"), b"");
    }
}
