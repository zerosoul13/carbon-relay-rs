//! Accept or reject a plaintext line exactly as upstream's `carbon20.ValidatePacket` does.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LegacyLevel {
    Strict,
    #[default]
    Medium,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum M20Level {
    #[default]
    Medium,
    None,
}

/// Splits on Unicode white space like Go's `bytes.Fields`. Invalid UTF-8 is never space.
pub fn fields(line: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let (mut offset, mut start) = (0, None);
    for chunk in line.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_whitespace() {
                if let Some(s) = start.take() {
                    out.push(&line[s..offset]);
                }
            } else {
                start.get_or_insert(offset);
            }
            offset += c.len_utf8();
        }
        if !chunk.invalid().is_empty() {
            start.get_or_insert(offset);
            offset += chunk.invalid().len();
        }
    }
    if let Some(s) = start {
        out.push(&line[s..]);
    }
    out
}

/// The accepted name fields of a line, and its timestamp.
pub struct Accepted<'a> {
    pub fields: [&'a [u8]; 3],
    pub timestamp: u32,
}

pub fn validate(line: &[u8], legacy: LegacyLevel, m20: M20Level) -> Option<Accepted<'_>> {
    let [name, value, time] = fields(line).try_into().ok()?;
    let key = name.strip_prefix(b".").unwrap_or(name);
    let valid_name = match version(name) {
        Version::Legacy => valid_legacy(key, legacy),
        Version::M20 => m20 == M20Level::None || valid_m20(key, b"unit=", b"mtype=", b"_is_"),
        Version::M20NoEquals => {
            m20 == M20Level::None || valid_m20(key, b"unit_is_", b"mtype_is_", b"=")
        }
    };
    if !valid_name {
        return None;
    }
    parse_float(value)?;
    let timestamp = go_uint32(parse_float(time)?);
    Some(Accepted {
        fields: [name, value, time],
        timestamp,
    })
}

/// Go's `uint32(float64)` on amd64: through `int64`, which is 0 in the low half when out
/// of range, then truncated.
fn go_uint32(value: f64) -> u32 {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if (-LIMIT..LIMIT).contains(&value) {
        value as i64 as u32
    } else {
        0
    }
}

enum Version {
    Legacy,
    M20,
    M20NoEquals,
}

fn version(name: &[u8]) -> Version {
    for (i, c) in name.iter().enumerate() {
        match c {
            b'=' => return Version::M20,
            b'_' if name.len() > i + 3 && &name[i + 1..i + 4] == b"is_" => {
                return Version::M20NoEquals;
            }
            b'.' => break,
            _ => {}
        }
    }
    Version::Legacy
}

pub(crate) fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
}

/// A metrics2.0 name needs both tags, no mixed style, and at least two dots.
fn valid_m20(name: &[u8], unit: &[u8], mtype: &[u8], forbidden: &[u8]) -> bool {
    let has_tag = |tag: &[u8]| name.starts_with(tag) || contains(name, &[b".", tag].concat());
    !contains(name, forbidden)
        && has_tag(unit)
        && has_tag(mtype)
        && name.iter().filter(|c| **c == b'.').count() >= 2
}

fn valid_legacy(name: &[u8], level: LegacyLevel) -> bool {
    if level == LegacyLevel::None {
        return true;
    }
    let mut key = name;
    if let Some(semicolon) = name.iter().position(|c| *c == b';') {
        if semicolon == 0 || !valid_tags(&name[semicolon..]) {
            return false;
        }
        key = &name[..semicolon];
    }
    let sensible = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    if level == LegacyLevel::Strict && (contains(key, b"..") || !key.iter().all(sensible)) {
        return false;
    }
    name.iter().all(|c| *c != 0 && c.is_ascii())
}

/// `;key=value` repeated. Mirrors `ValidateTagAppendixB`, including what it lets through.
fn valid_tags(mut tags: &[u8]) -> bool {
    loop {
        if tags.len() < 4 || tags[0] != b';' || tags[1] == b'=' {
            return false;
        }
        let Some(equals) = tags
            .iter()
            .skip(1)
            .position(|c| matches!(c, b'=' | b';' | b'!'))
        else {
            return false;
        };
        let mut pos = equals + 1;
        if tags[pos] != b'=' {
            return false;
        }
        pos += 1;
        if pos == tags.len() || tags[pos] == b';' {
            return false;
        }
        match tags[pos..].iter().position(|c| matches!(c, b';' | b'=')) {
            None => return true,
            Some(end) if tags[pos + end] == b';' => tags = &tags[pos + end..],
            Some(_) => return false,
        }
    }
}

/// Go's `strconv.ParseFloat(s, 64)`: unlike Rust it takes hex floats and `_` between
/// digits, and rejects values that overflow.
pub fn parse_float(text: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(text).ok()?;
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if ["inf", "infinity", "nan"]
        .iter()
        .any(|s| unsigned.eq_ignore_ascii_case(s))
    {
        // Go takes no sign on NaN.
        let signed_nan = unsigned.len() != text.len() && unsigned.eq_ignore_ascii_case("nan");
        return text.parse().ok().filter(|_| !signed_nan);
    }
    let hex = unsigned.strip_prefix("0x").or(unsigned.strip_prefix("0X"));
    if text.contains('_') && !underscores_separate_digits(unsigned, hex.is_some()) {
        return None;
    }
    let plain = text.replace('_', "");
    match hex {
        Some(_) => parse_hex_float(&plain),
        None => plain.parse::<f64>().ok().filter(|v| v.is_finite()),
    }
}

/// Every `_` must follow a digit or the base prefix, and precede a digit.
fn underscores_separate_digits(unsigned: &str, hex: bool) -> bool {
    let prefix = if hex { 2 } else { 0 };
    let digit = |c: u8| c.is_ascii_digit() || (hex && c.is_ascii_hexdigit());
    let bytes = unsigned.as_bytes();
    bytes.iter().enumerate().all(|(i, c)| {
        *c != b'_'
            || (i > 0
                && (digit(bytes[i - 1]) || (hex && i == prefix))
                && bytes.get(i + 1).is_some_and(|next| digit(*next)))
    })
}

fn parse_hex_float(text: &str) -> Option<f64> {
    let negative = text.starts_with('-');
    let digits = text.trim_start_matches(['+', '-']).get(2..)?;
    let (mantissa, exponent) = digits.split_once(['p', 'P'])?;
    let exponent: i32 = exponent.parse().ok()?;
    let (mut value, mut scale, mut count, mut dot) = (0f64, 0i32, 0, false);
    for c in mantissa.chars() {
        if c == '.' && !dot {
            dot = true;
        } else {
            value = value * 16.0 + f64::from(c.to_digit(16)?);
            scale -= if dot { 4 } else { 0 };
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    // In two steps, because `powi` underflows to zero before the subnormal range ends.
    let power = exponent.saturating_add(scale);
    let first = power.clamp(-1000, 1000);
    let value = value * 2f64.powi(first) * 2f64.powi(power.saturating_sub(first));
    Some(if negative { -value } else { value }).filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go on amd64 yields 0 for anything outside `int64`, where Rust's `as` saturates.
    #[test]
    fn timestamps_convert_as_go_does() {
        let timestamp = |time: &str| {
            let line = format!("a.b 1 {time}");
            validate(line.as_bytes(), LegacyLevel::Medium, M20Level::Medium).map(|a| a.timestamp)
        };
        for time in [
            "inf",
            "+Inf",
            "-inf",
            "nan",
            "1e19",
            "9223372036854775808",
            "-1e300",
        ] {
            assert_eq!(timestamp(time), Some(0), "{time}");
        }
        assert_eq!(timestamp("-1"), Some(u32::MAX));
        assert_eq!(timestamp("4294967297"), Some(1));
    }

    fn accepts(line: &[u8]) -> bool {
        validate(line, LegacyLevel::Medium, M20Level::Medium).is_some()
    }

    /// Vectors come from Go itself: `scripts/vectors/parse_float.go`.
    #[test]
    fn numbers_parse_exactly_as_go_does() {
        let wrong: Vec<String> = include_str!("../testdata/parse_float.tsv")
            .lines()
            .filter_map(|line| {
                let (input, want) = line.split_once('\t')?;
                let got = parse_float(input.as_bytes())
                    .map_or("err".to_string(), |v| format!("{:016x}", v.to_bits()));
                let nan =
                    |s: &str| u64::from_str_radix(s, 16).is_ok_and(|b| f64::from_bits(b).is_nan());
                (got != want && !(nan(&got) && nan(want)))
                    .then(|| format!("{input:?}: Go {want}, Rust {got}"))
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "{} differ, e.g. {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(15)]
        );
    }

    #[test]
    fn medium_requires_clean_ascii_and_three_fields() {
        assert!(accepts(b"bad..dots 1 2"));
        assert!(accepts(b".leading 1 2"));
        assert!(accepts(b"a.x;b=2;a=1 1 2"));
        // `=` before the first dot makes it a metrics2.0 name, which lacks `unit`.
        assert!(!accepts(b"a;b=2 1 2"));
        assert!(!accepts(b"bad.utf8.\xff 1 2"));
        assert!(!accepts(b"a 1"));
        assert!(!accepts(b"a;b= 1 2"));
        assert!(!accepts(b";a=1 1 2"));
    }

    #[test]
    fn metrics20_names_need_unit_and_mtype() {
        assert!(accepts(b"unit=B.mtype=gauge.host=a 1 2"));
        assert!(!accepts(b"unit=B.host=a.dc=b 1 2"));
    }
}
