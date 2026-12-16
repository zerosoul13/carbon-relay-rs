//! Seeded random input, much of it malformed, through both relays. Whatever the Go relay
//! delivers, this one must deliver byte for byte.

use parity::{Delivery, Scenario, oracle_binary, random_lines, run, run_udp, subject_binary};

fn assert_same(want: &Delivery, got: &Delivery, at_least: usize) {
    let total: usize = want.iter().map(Vec::len).sum();
    assert!(total >= at_least, "the Oracle delivered only {total}");
    for (sink, (want, got)) in want.iter().zip(got).enumerate() {
        let at = want.iter().zip(got).take_while(|(a, b)| a == b).count();
        let show = |l: &[Vec<u8>]| l.get(at).map(|l| l.escape_ascii().to_string());
        assert!(
            want == got,
            "sink{sink} differs at line {at}: Oracle {:?}, Relay {:?} ({} against {})",
            show(want),
            show(got),
            want.len(),
            got.len()
        );
    }
}

const ROUTES: &str = r#"
[[route]]
key = "all"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink0}"]

[[route]]
key = "some"
type = "sendFirstMatch"
destinations = [
  "127.0.0.1:{sink1} regex=cpu[^.]*\\.",
  "127.0.0.1:{sink2} notSub=host",
]

[[route]]
key = "hash"
type = "consistentHashing"
destinations = ["127.0.0.1:{sink3}:a", "127.0.0.1:{sink4}:b"]
"#;

#[test]
fn every_validation_setting_accepts_and_forwards_the_same_lines() {
    let settings = [
        "",
        "validation_level_legacy = \"strict\"",
        "validation_level_legacy = \"none\"",
        "validation_level_m20 = \"none\"",
        "validate_order = true",
    ];
    // FUZZ_ROUNDS widens the search beyond what CI runs.
    let rounds = std::env::var("FUZZ_ROUNDS").map_or(2, |n| n.parse().expect("FUZZ_ROUNDS"));
    for (i, setting) in settings.iter().enumerate() {
        for round in 0..rounds {
            let seed = 0x9E37_79B9 + (i * 1000 + round) as u64;
            println!("seed {seed:#x} {setting}");
            let input = random_lines(seed, 20_000);
            let routes = format!("{setting}\n{ROUTES}");
            let scenario = Scenario {
                routes: &routes,
                sinks: 5,
                input: &input,
                pickle: false,
            };
            assert_same(
                &run(&oracle_binary(), &scenario),
                &run(&subject_binary(), &scenario),
                500,
            );
        }
    }
}

#[test]
fn udp_input() {
    let input = random_lines(7, 5_000);
    let scenario = Scenario {
        routes: ROUTES,
        sinks: 5,
        input: &input,
        pickle: false,
    };
    assert_same(
        &run_udp(&oracle_binary(), &scenario),
        &run_udp(&subject_binary(), &scenario),
        500,
    );
}
