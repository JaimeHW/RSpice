//! `rspice run` on a `.TRAN ... STEADY` deck: the run reports when it reached its steady state
//! and writes only the steady-state window.

mod common;

use std::process::Command;

const BUCK: &str = "\
* ccm buck, 500 kHz, 12 V to about 6 V into 1 ohm
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.99u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 1
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.options ststclocks=4
.tran 10n 2m 0 50n steady
.end
";

#[test]
fn a_steady_run_reports_its_steady_state_and_writes_only_its_window() {
    let dir = common::test_dir("steady_state_run");
    let deck = dir.join("buck.cir");
    std::fs::write(&deck, BUCK).expect("write the deck");
    let csv = dir.join("buck.csv");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&deck)
        .arg("-o")
        .arg(&csv)
        .args(["-f", "csv"])
        .output()
        .expect("run rspice");
    common::passed(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Steady state reached at"), "{stdout}");
    assert!(
        stdout.contains("a switching frequency of 500 kHz"),
        "{stdout}"
    );
    assert!(
        stdout.contains("the start-up before it was discarded"),
        "{stdout}"
    );
    // A residual reads as a percent of the swing.
    assert!(
        stdout
            .lines()
            .any(|line| line.contains(" settled last: ") && line.ends_with(" % of its swing")),
        "{stdout}"
    );
    let text = std::fs::read_to_string(&csv).expect("read the csv");
    let time = common::csv_column(&text, "time");
    let (first, last) = (time[0], time[time.len() - 1]);
    // Four 2 us cycles, from a clock edge on.
    assert!(first > 0.0, "the start-up was written: {first}");
    assert!(((last - first) - 8e-6).abs() < 1e-12, "{first} {last}");
    assert!(
        ((first / 2e-6) - (first / 2e-6).round()).abs() < 1e-6,
        "{first}"
    );
}
