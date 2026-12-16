//! Spooled Destinations must deliver everything accepted while their sinks were down.
//! Replay order and duplicates are not fixed, so the delivered sets are compared.

use std::collections::BTreeSet;
use std::path::Path;

use parity::{Outage, Scenario, corpus, oracle_binary, run_with_outage, subject_binary};

const SPOOLED: &str = r#"
[[route]]
key = "all"
type = "sendAllMatch"
destinations = ["127.0.0.1:{sink0} spool=true reconn=200"]
"#;

const SERIES: usize = 2000;

fn delivered(binary: &Path, outage: Outage) -> BTreeSet<Vec<u8>> {
    let input = corpus(SERIES);
    let scenario = Scenario {
        routes: SPOOLED,
        sinks: 1,
        input: &input,
        pickle: false,
    };
    run_with_outage(binary, &scenario, outage)
        .concat()
        .into_iter()
        .collect()
}

fn assert_nothing_lost(outage: Outage) {
    let expected = delivered(&oracle_binary(), Outage::None);
    assert!(expected.len() >= SERIES);
    let actual = delivered(&subject_binary(), outage);
    let missing = expected.difference(&actual).count();
    let extra = actual.difference(&expected).count();
    assert_eq!((missing, extra), (0, 0), "missing and unexpected lines");
}

#[test]
fn sink_outage_loses_nothing() {
    assert_nothing_lost(Outage::Sinks);
}

#[test]
fn relay_kill_during_an_outage_loses_nothing() {
    assert_nothing_lost(Outage::SinksAndRelayKill);
}

/// Everything written before SIGTERM must be delivered before the relay exits.
#[test]
fn termination_right_after_a_burst_loses_nothing() {
    let input = corpus(100_000);
    let routes = "[[route]]\nkey = \"all\"\ntype = \"sendAllMatch\"\ndestinations = [\"127.0.0.1:{sink0} connbuf=200000\"]\n";
    let scenario = Scenario {
        routes,
        sinks: 1,
        input: &input,
        pickle: false,
    };
    let want = run_with_outage(&oracle_binary(), &scenario, Outage::None)
        .concat()
        .len();
    let got = run_with_outage(&subject_binary(), &scenario, Outage::TerminateRelay)
        .concat()
        .len();
    assert!(want > 100_000, "Oracle delivered {want}");
    assert_eq!(want, got, "lines delivered");
}
