//! Acceptance criteria that the routing scenarios do not reach: regex semantics, input
//! framing and ring shapes.

use parity::{Delivery, Scenario, corpus, oracle_binary, run, subject_binary};

fn assert_same(label: &str, routes: &str, sinks: usize, input: &[u8]) {
    let scenario = Scenario {
        routes,
        sinks,
        input,
        pickle: false,
    };
    let want: Delivery = run(&oracle_binary(), &scenario);
    let got = run(&subject_binary(), &scenario);
    assert!(
        want.iter().any(|s| !s.is_empty()),
        "{label}: the Oracle delivered nothing"
    );
    for (sink, (want, got)) in want.iter().zip(&got).enumerate() {
        let at = want.iter().zip(got).take_while(|(a, b)| a == b).count();
        let show = |l: &[Vec<u8>]| {
            l.get(at)
                .map(|l| l[..l.len().min(80)].escape_ascii().to_string())
        };
        assert!(
            want == got,
            "{label}: sink{sink} differs at line {at}: Oracle {:?}, Relay {:?} ({} against {})",
            show(want),
            show(got),
            want.len(),
            got.len()
        );
    }
}

/// Go's `\d`, `\w`, `\s` and `\b` are ASCII-only, and `.` matches an invalid byte.
#[test]
fn regexes_match_as_go_does() {
    let mut input = Vec::new();
    for name in [
        &b"a1.x"[..],
        "a\u{663}.x".as_bytes(),
        "a\u{e9}.x".as_bytes(),
        b"a_.x",
        b"a\xff.x",
        "a\u{212a}.x".as_bytes(),
        b"aK.x",
        b"ak.x",
        b"a-.x",
        "a\u{e9}b.x".as_bytes(),
        b"a\xc3.x",
        "a\u{17f}.x".as_bytes(),
        b"ab.x",
        b"a:.x",
    ] {
        input.extend_from_slice(name);
        input.extend_from_slice(b" 1 1700000000\n");
    }
    for pattern in [
        r"^a\d\.",
        r"^a\w\.",
        r"^a\W\.",
        r"^a.\.",
        r"^a..\.",
        r"^a[^0-9]\.",
        r"(?i)^ak\.",
        r"^a\b",
        r"a\S\.x",
        r"^a[[:alpha:]]\.",
        r"\.x\s1",
    ] {
        let routes = format!(
            "[[route]]\nkey = \"r\"\ntype = \"sendAllMatch\"\ndestinations = ['127.0.0.1:{{sink0}} regex={pattern}', '127.0.0.1:{{sink1}} notRegex={pattern}']\n\
             [[route]]\nkey = \"k\"\ntype = \"sendAllMatch\"\nregex = '{pattern}'\ndestinations = ['127.0.0.1:{{sink2}}']\n\
             [[route]]\nkey = \"all\"\ntype = \"sendAllMatch\"\ndestinations = ['127.0.0.1:{{sink3}}']\n"
        );
        assert_same(pattern, &routes, 4, &input);
    }
}

/// Partial, empty and oversized lines. A line over Go's 64 KiB limit ends its connection.
#[test]
fn input_framing_matches() {
    const ALL: &str = "[[route]]\nkey = \"all\"\ntype = \"sendAllMatch\"\ndestinations = [\"127.0.0.1:{sink0}\"]\n";
    let long = |length: usize| format!("long.{} 1 1700000000\n", "x".repeat(length));
    for length in [4_000, 65_000, 65_517, 65_518, 65_519, 70_000, 200_000] {
        let input = format!(
            "before.it 1 1700000000\n{}after.it 1 1700000000\n",
            long(length)
        );
        assert_same(&format!("name of {length}"), ALL, 1, input.as_bytes());
    }
    assert_same("no final newline", ALL, 1, b"a.b 1 1\n\n\r\nlast.line 2 2");
    assert_same("cut mid-line", ALL, 1, b"a.b 1 1\ncut.off 2");
}

#[test]
fn hashing_places_every_series_as_go_does() {
    let input = corpus(20_000);
    for kind in ["consistentHashing", "consistentHashing-v2"] {
        for (nodes, instances) in [(2, false), (3, true), (5, false), (8, true)] {
            let destinations: Vec<String> = (0..nodes)
                .map(|i| {
                    let instance = if instances {
                        format!(":i{i}")
                    } else {
                        String::new()
                    };
                    format!("\"127.0.0.1:{{sink{i}}}{instance}\"")
                })
                .collect();
            let routes = format!(
                "[[route]]\nkey = \"h\"\ntype = \"{kind}\"\ndestinations = [{}]\n",
                destinations.join(", ")
            );
            // Without instances the ring keys are the hostname alone, so ports do not matter.
            assert_same(&format!("{kind}, {nodes} nodes"), &routes, nodes, &input);
        }
    }
}
