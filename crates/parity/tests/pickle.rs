use parity::{Scenario, corpus, oracle_binary, run, subject_binary};

const PICKLE_OUT: &str = r#"
[[route]]
key = "all"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink0} pickle=true", "127.0.0.1:{sink1}"]
"#;

fn assert_parity(input: &[u8], pickle: bool) {
    let scenario = Scenario {
        routes: PICKLE_OUT,
        sinks: 2,
        input,
        pickle,
    };
    let expected = run(&oracle_binary(), &scenario);
    assert!(
        expected.iter().all(|s| !s.is_empty()),
        "Oracle delivered nothing"
    );
    let actual = run(&subject_binary(), &scenario);
    for (i, (want, got)) in expected.iter().zip(&actual).enumerate() {
        let (want, got) = (want.concat(), got.concat());
        let at = want.iter().zip(&got).take_while(|(a, b)| a == b).count();
        let around = |b: &[u8]| {
            b[at.saturating_sub(30)..b.len().min(at + 30)]
                .escape_ascii()
                .to_string()
        };
        assert!(
            want == got,
            "sink{i} differs at byte {at}: Oracle {}, subject {}",
            around(&want),
            around(&got)
        );
    }
}

#[test]
fn pickle_destination() {
    assert_parity(&corpus(500), false);
}

/// Real Python pickles, protocols 0 to 4: `scripts/vectors/pickle_input.py`.
#[test]
fn pickle_input() {
    assert_parity(include_bytes!("../testdata/pickle_input.bin"), true);
}
