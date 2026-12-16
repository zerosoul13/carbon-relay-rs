use std::collections::HashSet;

use parity::{Scenario, corpus, oracle_binary, run, subject_binary};

const SERIES: usize = 3000;

fn assert_parity(routes: &str, sinks: usize) {
    let input = corpus(SERIES);
    let scenario = Scenario {
        routes,
        sinks,
        input: &input,
        pickle: false,
    };
    let expected = run(&oracle_binary(), &scenario);
    let delivered: HashSet<&Vec<u8>> = expected.iter().flatten().collect();
    assert!(
        delivered.len() >= SERIES,
        "Oracle delivered only {} of the corpus",
        delivered.len()
    );
    let actual = run(&subject_binary(), &scenario);
    for (i, (want, got)) in expected.iter().zip(&actual).enumerate() {
        let at = want.iter().zip(got).take_while(|(a, b)| a == b).count();
        let show = |lines: &[Vec<u8>]| lines.get(at).map(|l| l.escape_ascii().to_string());
        assert!(
            want == got,
            "sink{i}: Oracle got {} lines, subject got {}; line {at}: Oracle {:?}, subject {:?}",
            want.len(),
            got.len(),
            show(want),
            show(got)
        );
    }
}

const SEND_ALL: &str = r#"
[[route]]
key = "all"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink0}", "127.0.0.1:{sink1}"]
"#;

const SEND_FIRST: &str = r#"
[[route]]
key = "first"
type = "sendFirstMatch"
destinations = ["127.0.0.1:{sink0} prefix=dc0.", "127.0.0.1:{sink1} sub=host1", "127.0.0.1:{sink2}"]
"#;

const HASHING: &str = r#"
[[route]]
key = "hash"
type = "consistentHashing"
destinations = ["127.0.0.1:{sink0}:a", "127.0.0.1:{sink1}:b", "127.0.0.1:{sink2}:c"]
"#;

#[test]
fn send_all_match() {
    assert_parity(SEND_ALL, 2);
}

#[test]
fn send_first_match() {
    assert_parity(SEND_FIRST, 3);
}

#[test]
fn consistent_hashing() {
    assert_parity(HASHING, 3);
}

#[test]
fn consistent_hashing_v2() {
    assert_parity(
        &HASHING.replace("consistentHashing", "consistentHashing-v2"),
        3,
    );
}

/// Proves the harness can fail: a different ring must not compare equal.
#[test]
fn detects_a_different_ring() {
    let input = corpus(500);
    let deliver = |routes: &str| {
        run(
            &oracle_binary(),
            &Scenario {
                routes,
                sinks: 3,
                input: &input,
                pickle: false,
            },
        )
    };
    assert_ne!(deliver(HASHING), deliver(&HASHING.replace(":c\"", ":z\"")));
}

#[test]
fn keys_match_regardless_of_case() {
    assert_parity(
        &SEND_ALL
            .replace("type =", "Type =")
            .replace("destinations =", "Destinations ="),
        2,
    );
}

#[test]
fn capitalised_matcher_keys() {
    let routes = r#"
[[route]]
key = "upper"
type = "sendAllMatch"
Prefix = "dc0."
destinations = ["127.0.0.1:{sink0}"]

[[route]]
key = "rest"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink1}"]
"#;
    assert_parity(routes, 2);
}

#[test]
fn init_commands() {
    let routes = r#"
[init]
cmds = [
  'addRoute sendFirstMatch first  127.0.0.1:{sink0} prefix=dc0.  127.0.0.1:{sink1}',
  'addRoute consistentHashing hash sub=host  127.0.0.1:{sink2}:a  127.0.0.1:{sink3}:b',
]
"#;
    assert_parity(routes, 4);
}
