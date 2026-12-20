//! Carbon's pickle protocol, both directions.
//!
//! The decoder knows the opcodes that build lists and tuples of strings and numbers. It
//! never executes anything and limits nesting, because its input is untrusted.

use std::collections::HashMap;
use std::io::{BufRead, Read};
use std::rc::Rc;

use crate::input::Protocol;
use crate::table::Table;
use crate::validate::{fields, parse_float};

const MAX_PAYLOAD: u32 = 500 * 1024 * 1024;
const MAX_DEPTH: u8 = 32;

#[derive(Clone, Debug)]
enum Value {
    Text(Rc<[u8]>),
    Int(i128),
    Float(f64),
    /// A list or tuple, with its nesting depth.
    Sequence(Rc<Vec<Value>>, u8),
    /// Anything a Point cannot contain: `None`, booleans, byte strings.
    Other,
}

fn sequence(items: Vec<Value>) -> Result<Value, String> {
    let deepest = items
        .iter()
        .map(|v| match v {
            Value::Sequence(_, depth) => *depth,
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    if deepest >= MAX_DEPTH {
        return Err("pickle nested too deeply".into());
    }
    Ok(Value::Sequence(Rc::new(items), deepest + 1))
}

struct Decoder<'a> {
    input: &'a [u8],
    stack: Vec<Value>,
    marks: Vec<usize>,
    memo: HashMap<u64, Value>,
}

impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (head, tail) = self.input.split_at_checked(n).ok_or("truncated pickle")?;
        self.input = tail;
        Ok(head)
    }

    /// A little-endian unsigned integer of `n` bytes.
    fn unsigned(&mut self, n: usize) -> Result<u64, String> {
        let bytes = self.take(n)?;
        Ok(bytes
            .iter()
            .rev()
            .fold(0, |acc, b| acc << 8 | u64::from(*b)))
    }

    fn counted(&mut self, width: usize) -> Result<&'a [u8], String> {
        let n = self.unsigned(width)?;
        self.take(usize::try_from(n).map_err(|_| "length overflow")?)
    }

    fn line(&mut self) -> Result<&'a [u8], String> {
        let end = self
            .input
            .iter()
            .position(|c| *c == b'\n')
            .ok_or("truncated pickle")?;
        let line = self.take(end + 1)?;
        Ok(&line[..end])
    }

    fn pop(&mut self) -> Result<Value, String> {
        self.stack
            .pop()
            .ok_or_else(|| "pickle stack underflow".into())
    }

    fn pop_to_mark(&mut self) -> Result<Vec<Value>, String> {
        let mark = self.marks.pop().ok_or("pickle without mark")?;
        if mark > self.stack.len() {
            return Err("pickle stack underflow".into());
        }
        Ok(self.stack.split_off(mark))
    }

    fn append(&mut self, items: Vec<Value>) -> Result<(), String> {
        let Value::Sequence(list, _) = self.pop()? else {
            return Err("pickle appends to a non-list".into());
        };
        let mut list = Rc::unwrap_or_clone(list);
        list.extend(items);
        self.stack.push(sequence(list)?);
        Ok(())
    }

    fn remember(&mut self, at: u64) -> Result<(), String> {
        let top = self.stack.last().ok_or("pickle stack underflow")?.clone();
        self.memo.insert(at, top);
        Ok(())
    }

    fn recall(&mut self, at: u64) -> Result<(), String> {
        let value = self.memo.get(&at).ok_or("pickle memo miss")?.clone();
        self.stack.push(value);
        Ok(())
    }

    fn decode(mut self) -> Result<Value, String> {
        loop {
            let opcode = self.take(1)?[0];
            let value = match opcode {
                b'.' => return self.pop(),
                0x80 => {
                    self.take(1)?;
                    continue;
                }
                0x95 => {
                    self.take(8)?;
                    continue;
                }
                b'(' => {
                    self.marks.push(self.stack.len());
                    continue;
                }
                b']' | b')' => sequence(Vec::new())?,
                b'l' | b't' => sequence(self.pop_to_mark()?)?,
                0x85..=0x87 => {
                    let n = usize::from(opcode - 0x84);
                    let at = self
                        .stack
                        .len()
                        .checked_sub(n)
                        .ok_or("pickle stack underflow")?;
                    sequence(self.stack.split_off(at))?
                }
                b'a' => {
                    let item = self.pop()?;
                    self.append(vec![item])?;
                    continue;
                }
                b'e' => {
                    let items = self.pop_to_mark()?;
                    self.append(items)?;
                    continue;
                }
                b'K' => Value::Int(self.unsigned(1)?.into()),
                b'M' => Value::Int(self.unsigned(2)?.into()),
                b'J' => Value::Int((self.unsigned(4)? as u32 as i32).into()),
                0x8a => signed(self.counted(1)?),
                0x8b => signed(self.counted(4)?),
                b'I' | b'L' => integer_line(self.line()?)?,
                b'G' => {
                    let bytes = self.take(8)?.try_into().map_err(|_| "short float")?;
                    Value::Float(f64::from_be_bytes(bytes))
                }
                b'F' => Value::Float(parse_float(self.line()?).ok_or("bad float")?),
                b'S' => quoted(self.line()?)?,
                b'V' => Value::Text(self.line()?.into()),
                b'U' | 0x8c => Value::Text(self.counted(1)?.into()),
                b'T' | b'X' => Value::Text(self.counted(4)?.into()),
                0x8d => Value::Text(self.counted(8)?.into()),
                b'C' => self.counted(1).map(|_| Value::Other)?,
                b'B' => self.counted(4).map(|_| Value::Other)?,
                0x8e => self.counted(8).map(|_| Value::Other)?,
                b'N' | 0x88 | 0x89 => Value::Other,
                // An object reference and the call that builds it. Nothing is called: the
                // result is opaque, so only the Point holding it is rejected.
                b'c' => {
                    self.line()?;
                    self.line()?;
                    Value::Other
                }
                b'R' => {
                    self.pop()?;
                    self.pop()?;
                    Value::Other
                }
                0x93 => {
                    self.pop()?;
                    self.pop()?;
                    Value::Other
                }
                0x94 => {
                    self.remember(self.memo.len() as u64)?;
                    continue;
                }
                b'q' => {
                    let at = self.unsigned(1)?;
                    self.remember(at)?;
                    continue;
                }
                b'r' => {
                    let at = self.unsigned(4)?;
                    self.remember(at)?;
                    continue;
                }
                b'p' => {
                    let at = decimal(self.line()?)?;
                    self.remember(at)?;
                    continue;
                }
                b'h' => {
                    let at = self.unsigned(1)?;
                    self.recall(at)?;
                    continue;
                }
                b'j' => {
                    let at = self.unsigned(4)?;
                    self.recall(at)?;
                    continue;
                }
                b'g' => {
                    let at = decimal(self.line()?)?;
                    self.recall(at)?;
                    continue;
                }
                other => return Err(format!("unsupported pickle opcode {other:#x}")),
            };
            self.stack.push(value);
        }
    }
}

fn decimal<T: std::str::FromStr>(text: &[u8]) -> Result<T, String> {
    std::str::from_utf8(text)
        .ok()
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| "bad number in pickle".into())
}

fn integer_line(text: &[u8]) -> Result<Value, String> {
    Ok(match text {
        b"00" | b"01" => Value::Other,
        _ => Value::Int(decimal(text.strip_suffix(b"L").unwrap_or(text))?),
    })
}

/// Two's complement, little-endian. Integers wider than 128 bits are not Points.
fn signed(bytes: &[u8]) -> Value {
    if bytes.len() > 16 {
        return Value::Other;
    }
    let negative = bytes.last().is_some_and(|b| b & 0x80 != 0);
    let mut full = [if negative { 0xff } else { 0 }; 16];
    full[..bytes.len()].copy_from_slice(bytes);
    Value::Int(i128::from_le_bytes(full))
}

/// Protocol 0 strings, as Python's `repr` writes them.
fn quoted(line: &[u8]) -> Result<Value, String> {
    let [first @ (b'\'' | b'"'), body @ .., last] = line else {
        return Err("unquoted string in pickle".into());
    };
    if first != last {
        return Err("unquoted string in pickle".into());
    }
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body.iter().copied();
    while let Some(c) = rest.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        out.push(match rest.next().ok_or("bad escape")? {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'x' => {
                let hex = [
                    rest.next().ok_or("bad escape")?,
                    rest.next().ok_or("bad escape")?,
                ];
                std::str::from_utf8(&hex)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or("bad escape")?
            }
            other => other,
        });
    }
    Ok(Value::Text(out.into()))
}

/// `%f` for values, `%.0f` for timestamps, spelled as Go spells infinities.
fn float_text(value: f64, decimals: usize) -> String {
    if value.is_infinite() {
        return if value > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    format!("{value:.decimals$}")
}

fn number(value: &Value, decimals: usize) -> Option<Vec<u8>> {
    match value {
        Value::Text(text) => Some(text.to_vec()),
        Value::Int(n) => Some(n.to_string().into_bytes()),
        Value::Float(f) => Some(float_text(*f, decimals).into_bytes()),
        _ => None,
    }
}

/// `(name, (timestamp, value))` as a plaintext line.
fn line(item: &Value) -> Option<Vec<u8>> {
    let Value::Sequence(item, _) = item else {
        return None;
    };
    let [Value::Text(name), Value::Sequence(data, _)] = item.as_slice() else {
        return None;
    };
    let [time, value] = data.as_slice() else {
        return None;
    };
    Some([name.to_vec(), number(value, 6)?, number(time, 0)?].join(&b' '))
}

fn protocol_is_known(payload: &[u8]) -> bool {
    matches!(
        payload,
        [b']', ..] | [b'(', b'l', ..] | [0x80, _, b']' | 0x95, ..]
    )
}

/// The items of one payload. A truncated pickle is `None`: upstream ends quietly there.
fn items(payload: &[u8]) -> Result<Option<Rc<Vec<Value>>>, String> {
    let decoder = Decoder {
        input: payload,
        stack: Vec::new(),
        marks: Vec::new(),
        memo: HashMap::new(),
    };
    match decoder.decode() {
        Ok(Value::Sequence(items, _)) => Ok(Some(items)),
        Ok(_) => Err("pickled data is not a list".into()),
        Err(error) if error == "truncated pickle" => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reads length-prefixed frames until the sender closes.
pub fn read_frames(mut source: impl BufRead, table: &Table) -> Result<(), String> {
    let io = |e: std::io::Error| format!("couldn't read payload: {e}");
    let mut payload = Vec::new();
    loop {
        if source.fill_buf().map_err(io)?.is_empty() {
            return Ok(());
        }
        let mut length = [0; 4];
        source.read_exact(&mut length).map_err(io)?;
        let length = u32::from_be_bytes(length);
        if length > MAX_PAYLOAD {
            return Err(format!(
                "payload length of {length} is more than the maximum"
            ));
        }
        payload.clear();
        // Grows as bytes arrive, so a forged length cannot reserve memory.
        let read = (&mut source)
            .take(length.into())
            .read_to_end(&mut payload)
            .map_err(io)?;
        if read < length as usize {
            return Err("couldn't read payload: connection closed".into());
        }
        if !protocol_is_known(&payload) {
            return Err("invalid payload prefix".into());
        }
        let Some(items) = items(&payload)? else {
            return Ok(());
        };
        for item in items.iter() {
            match line(item) {
                Some(line) => table.dispatch(Protocol::Pickle, &line),
                None => table.reject(Protocol::Pickle),
            }
        }
    }
}

/// The frame a pickle Destination sends for one line, byte-compatible with upstream.
/// `None` when the line is not a Point.
pub fn encode(line: &[u8]) -> Option<Vec<u8>> {
    let line = std::str::from_utf8(line).ok()?;
    let [name, value, time] = fields(line.as_bytes()).try_into().ok()?;
    let value = parse_float(value)?;
    // Go's `ParseUint` takes digits only.
    let time: u32 = time
        .iter()
        .all(u8::is_ascii_digit)
        .then(|| decimal(time).ok())??;

    let mut payload = vec![0x80, 2, b'('];
    match u8::try_from(name.len()) {
        Ok(length) => payload.extend([b'U', length]),
        Err(_) => {
            payload.push(b'T');
            payload.extend(u32::try_from(name.len()).ok()?.to_le_bytes());
        }
    }
    payload.extend(name);
    match time {
        0..=0xff => payload.extend([b'K', time as u8]),
        0x100..=0xffff => {
            payload.push(b'M');
            payload.extend((time as u16).to_le_bytes());
        }
        0x1_0000..=0x7fff_ffff => {
            payload.push(b'J');
            payload.extend(time.to_le_bytes());
        }
        _ => payload.extend(format!("I{time}\n").into_bytes()),
    }
    payload.push(b'G');
    // Go's NaN has the low bit set.
    let bits = if value.is_nan() {
        0x7ff8_0000_0000_0001
    } else {
        value.to_bits()
    };
    payload.extend(bits.to_be_bytes());
    payload.extend([0x86, 0x86, b'l', b'.']);

    let mut frame = u32::try_from(payload.len()).ok()?.to_be_bytes().to_vec();
    frame.extend(payload);
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vectors come from upstream itself: `scripts/vectors/pickle_encode.go`.
    #[test]
    fn frames_are_byte_identical_to_upstream() {
        for row in include_str!("../testdata/pickle_encode.tsv").lines() {
            let (input, want) = row.split_once('\t').expect("two columns");
            let got: String = encode(input.as_bytes())
                .expect(input)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(got, want, "{input}");
        }
    }

    #[test]
    fn hostile_nesting_is_refused_not_crashed() {
        let mut payload = vec![b']'; 1_000_000];
        payload.extend(vec![b'a'; 999_999]);
        payload.push(b'.');
        assert!(items(&payload).is_err());
    }

    #[test]
    fn junk_never_panics() {
        let mut accepted = 0usize;
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let payloads: [&[u8]; 2] = [
                    &[0x80, 2, b']', a, b, b'.'],
                    &[a, b, 0xff, 0xff, 0xff, 0xff, b'.'],
                ];
                for payload in payloads {
                    // Junk may fail, report truncation, or decode a tiny bounded value,
                    // but it must never decode a valid metric line or a large object.
                    if let Ok(Some(values)) = items(payload) {
                        accepted += 1;
                        assert!(
                            values.len() <= 2,
                            "junk {payload:?} decoded too many items: {values:?}"
                        );
                        assert!(
                            values.iter().all(|value| line(value).is_none()),
                            "junk {payload:?} decoded a metric line: {values:?}"
                        );
                    }
                }
            }
        }
        // Only tiny leading/trailing opcode fragments decode; the bulk is rejected or
        // reported as truncated.
        assert!(
            accepted <= 4096,
            "too many junk payloads decoded: {accepted}"
        );
        let empty_list = items(&[0x80, 2, b']', b'.'])
            .expect("a valid pickled empty list")
            .expect("not truncated");
        assert!(empty_list.is_empty());
    }
}
