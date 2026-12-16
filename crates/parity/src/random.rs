//! Seeded, mostly malformed plaintext lines.

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, of: &[&'a [u8]]) -> &'a [u8] {
        of[self.below(of.len())]
    }
}

const PARTS: &[&[u8]] = &[
    b"dc0",
    b"dc1",
    b"host",
    b"cpu",
    b"a",
    b"b",
    b"unit=B",
    b"mtype=gauge",
    b"what=x",
    b"a=b",
    b"tag=",
    b";k=v",
    b";k",
    b"_is_",
    b"-",
    b"_",
    b"*",
    b"!",
    b"%",
    b"\"",
    b"'",
    b"\\",
    b"/",
    b"{",
    b":",
    b"#",
    b"$",
    b"(",
    b"~",
    b"^",
    b"\xc3\xa9",
    b"\xff",
    b"\x00",
    b"\x01",
    b"\x7f",
    b"\xc2\xa0",
    b"\x0b",
];
const DOTS: &[&[u8]] = &[b".", b".", b".", b".", b"", b"..", b"="];
const GAPS: &[&[u8]] = &[
    b" ", b" ", b" ", b" ", b" ", b"  ", b"\t", b" \t", b"", b"\r",
];
const VALUES: &[&[u8]] = &[
    b"1",
    b"0",
    b"-0",
    b"42.5",
    b"1e3",
    b"1E-3",
    b"+1",
    b".5",
    b"5.",
    b"nan",
    b"NaN",
    b"-nan",
    b"inf",
    b"-Inf",
    b"infinity",
    b"0x1p4",
    b"0x1.8p1",
    b"0x10",
    b"1_000",
    b"_1",
    b"1__0",
    b"1e999",
    b"1e-999",
    b"0b1",
    b"0o7",
    b"--1",
    b"1,5",
    b"abc",
    b"",
];
const TIMES: &[&[u8]] = &[
    b"1700000000",
    b"1700000000",
    b"1700000000",
    b"1700000001",
    b"1699999999",
    b"0",
    b"-1",
    b"4294967295",
    b"4294967296",
    b"1.7e9",
    b"1700000000.9",
    b"nan",
    b"inf",
    b"now",
    b"N",
    b"",
];

pub fn random_lines(seed: u64, count: usize) -> Vec<u8> {
    let mut random = Random(seed);
    let mut out = Vec::new();
    for _ in 0..count {
        let mut line = b"dc0.".to_vec();
        for i in 0..=random.below(3) {
            if i > 0 {
                line.extend_from_slice(random.pick(DOTS));
            }
            line.extend_from_slice(random.pick(PARTS));
        }
        for (gaps, words) in [(GAPS, VALUES), (GAPS, TIMES)] {
            line.extend_from_slice(random.pick(gaps));
            line.extend_from_slice(random.pick(words));
        }
        if random.below(20) == 0 {
            line.extend_from_slice(b" extra");
        }
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    out
}
