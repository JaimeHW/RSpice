//! `.SAVEBIAS` writes the point a run solved into the deck's folder, and
//! `.LOADBIAS` starts a later run from it.

mod common;

use common::{run_rspice, test_dir};
use std::path::Path;

const DIVIDER: &str = "divider\nV1 in 0 5\nR1 in out 1k\nR2 out 0 3k\n";

fn run(deck: &Path) -> std::process::Output {
    run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--deck-output-dir",
        deck.parent().unwrap().to_str().unwrap(),
        "--replace-deck-files",
    ])
}

fn ok(deck: &Path) {
    let output = run(deck);
    assert!(
        output.status.success(),
        "rspice run {} failed: {}",
        deck.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `name=value` pairs of a bias file's `.nodeset` line.
fn node_set(text: &str) -> Vec<(String, f64)> {
    let line = text
        .lines()
        .find(|line| line.starts_with(".nodeset"))
        .unwrap_or_else(|| panic!("no .nodeset line in {text}"));
    line.split_whitespace()
        .skip(1)
        .map(|pair| {
            let (name, value) = pair.split_once('=').expect("V(node)=value");
            (name.to_owned(), value.parse().expect("number"))
        })
        .collect()
}

fn voltage(text: &str, name: &str) -> f64 {
    node_set(text)
        .into_iter()
        .find(|(node, _)| node.eq_ignore_ascii_case(&format!("V({name})")))
        .unwrap_or_else(|| panic!("no V({name}) in {text}"))
        .1
}

#[test]
fn an_operating_point_is_saved_beside_the_deck_and_a_later_run_starts_from_it() {
    let dir = test_dir("bias-op");
    let save = dir.join("save.cir");
    std::fs::write(&save, format!("{DIVIDER}.savebias bias.txt\n.op\n.end\n")).unwrap();
    ok(&save);
    let text = std::fs::read_to_string(dir.join("bias.txt")).expect("bias file beside the deck");
    assert!(
        text.starts_with("* .SAVEBIAS from circuit: "),
        "LTspice's header: {text}"
    );
    assert_eq!(
        node_set(&text),
        [("V(in)".to_owned(), 5.0), ("V(out)".to_owned(), 3.75)]
    );

    let load = dir.join("load.cir");
    std::fs::write(&load, format!("{DIVIDER}.loadbias bias.txt\n.op\n.end\n")).unwrap();
    ok(&load);
}

#[test]
fn a_small_signal_analysis_saves_the_point_it_linearizes_at() {
    let dir = test_dir("bias-ac");
    let deck = dir.join("ac.cir");
    std::fs::write(
        &deck,
        "ac\nV1 in 0 2 ac 1\nR1 in out 1k\nC1 out 0 1n\nR2 out 0 1k\n.savebias ac.txt\n\
         .ac dec 2 1k 10k\n.end\n",
    )
    .unwrap();
    ok(&deck);
    let text = std::fs::read_to_string(dir.join("ac.txt")).expect("bias file");
    assert_eq!(voltage(&text, "out"), 1.0);
}

#[test]
fn a_transient_saves_the_point_its_time_picks() {
    let dir = test_dir("bias-tran");
    let deck = dir.join("rc.cir");
    std::fs::write(
        &deck,
        "rc\nV1 in 0 pwl(0 0 1u 1)\nR1 in out 1k\nC1 out 0 1u\n\
         .savebias start.txt\n.savebias later.txt time=2m\n.tran 10u 5m\n.end\n",
    )
    .unwrap();
    ok(&deck);
    let start = std::fs::read_to_string(dir.join("start.txt")).expect("start file");
    assert!(!start.contains("* time="), "{start}");
    assert!(voltage(&start, "out").abs() < 1e-9, "{start}");

    let later = std::fs::read_to_string(dir.join("later.txt")).expect("later file");
    let time: f64 = later
        .lines()
        .find_map(|line| line.strip_prefix("* time="))
        .expect("the time it was taken at")
        .parse()
        .unwrap();
    assert!((2e-3..2.1e-3).contains(&time), "{later}");
    // One time constant is 1 ms: 1 - e^-2 at 2 ms.
    let expected = 1.0 - (-time / 1e-3_f64).exp();
    assert!(
        (voltage(&later, "out") - expected).abs() < 2e-3,
        "{later}: expected about {expected}"
    );
}

#[test]
fn a_dc_sweep_saves_the_point_dc1_picks_or_its_first() {
    let dir = test_dir("bias-dc");
    let deck = dir.join("dc.cir");
    std::fs::write(
        &deck,
        format!("{DIVIDER}.savebias first.txt\n.savebias three.txt DC1=3\n.dc V1 0 5 1\n.end\n"),
    )
    .unwrap();
    ok(&deck);
    let first = std::fs::read_to_string(dir.join("first.txt")).unwrap();
    assert_eq!(voltage(&first, "in"), 0.0);
    let three = std::fs::read_to_string(dir.join("three.txt")).unwrap();
    assert_eq!(voltage(&three, "in"), 3.0);
    assert_eq!(voltage(&three, "out"), 2.25);
}

#[test]
fn a_stepped_run_saves_the_step_its_card_names_and_otherwise_the_last() {
    let dir = test_dir("bias-step");
    let deck = dir.join("step.cir");
    std::fs::write(
        &deck,
        "step\n.param top=1k\nV1 in 0 4\nR1 in out {top}\nR2 out 0 1k\n\
         .savebias one.txt step=1\n.savebias last.txt\n.step param top list 1k 3k 7k\n.op\n.end\n",
    )
    .unwrap();
    ok(&deck);
    let one = std::fs::read_to_string(dir.join("one.txt")).unwrap();
    assert!(one.contains("* step=1\n"), "{one}");
    assert_eq!(voltage(&one, "out"), 1.0);
    let last = std::fs::read_to_string(dir.join("last.txt")).unwrap();
    assert_eq!(voltage(&last, "out"), 0.5);
}

#[test]
fn a_file_outside_the_deck_folder_is_refused_before_the_run_solves() {
    let dir = test_dir("bias-outside");
    let absolute = dir.join("absolute.txt");
    for (card, reason) in [
        (
            ".savebias ../up.txt".to_owned(),
            "outside the selected output directory",
        ),
        (
            format!(".savebias \"{}\"", absolute.display()),
            "absolute path",
        ),
    ] {
        let deck = dir.join("refused.cir");
        std::fs::write(&deck, format!("{DIVIDER}{card}\n.op\n.end\n")).unwrap();
        let output = run(&deck);
        assert!(!output.status.success(), "{card} ran");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{card}: {stderr}");
    }
    assert!(!absolute.exists());
    assert!(!dir.parent().unwrap().join("up.txt").exists());
}

#[test]
fn a_saved_point_edited_into_ic_lines_starts_a_transient_there() {
    let dir = test_dir("bias-ic");
    let op = dir.join("op.cir");
    let rc = "R1 in out 1k\nC1 out 0 1u\nR2 out 0 10k\n";
    std::fs::write(
        &op,
        format!("rc\nV1 in 0 5\n{rc}.savebias op.txt\n.op\n.end\n"),
    )
    .unwrap();
    ok(&op);
    // What the help tells a user to do: keep the capacitor's node, as .ic.
    let saved = std::fs::read_to_string(dir.join("op.txt")).unwrap();
    let start = voltage(&saved, "out");
    std::fs::write(dir.join("ic.txt"), format!(".ic V(out)={start}\n")).unwrap();

    let tran = dir.join("tran.cir");
    let csv = dir.join("tran.csv");
    std::fs::write(
        &tran,
        format!("rc\nV1 in 0 0\n{rc}.loadbias ic.txt\n.tran 10u 2m\n.end\n"),
    )
    .unwrap();
    let output = run_rspice(&[
        "--quiet",
        "run",
        tran.to_str().unwrap(),
        "-o",
        csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let table = std::fs::read_to_string(&csv).unwrap();
    let time = common::csv_column(&table, "time");
    let out = common::csv_column(&table, "V(out)");
    assert!((start - 50.0 / 11.0).abs() < 1e-12, "{saved}");
    assert_eq!(out[0], start);
    // With the source at 0 V the capacitor discharges through 1k || 10k.
    let tau = 1e3 * 1e4 / 1.1e4 * 1e-6;
    let last = time.len() - 1;
    let expected = start * (-time[last] / tau).exp();
    assert!(
        (out[last] - expected).abs() < 1e-4,
        "{} against {expected}",
        out[last]
    );
}

#[test]
fn a_missing_loadbias_file_fails_the_run_as_ltspice_does() {
    let dir = test_dir("bias-missing");
    let deck = dir.join("missing.cir");
    std::fs::write(&deck, format!("{DIVIDER}.loadbias gone.txt\n.op\n.end\n")).unwrap();
    let output = run(&deck);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("gone.txt"), "{stderr}");
}

/// A `.loadbias` card in a subcircuit's body is read for that subcircuit
/// alone, as LTspice reads it: a file naming the subcircuit's own port
/// starts the capacitor behind it at 0.25 V, and the transient charges it
/// toward the 1 V drive from there.
#[test]
fn a_loadbias_card_in_a_subcircuit_sets_its_own_nodes() {
    let dir = test_dir("bias-subckt");
    std::fs::write(dir.join("cap.txt"), ".ic V(a)=0.25\n").unwrap();
    let deck = dir.join("rc.cir");
    std::fs::write(
        &deck,
        "rc\nV1 in 0 1\nR1 in out 1k\nX1 out cap\n.subckt cap a\nC1 a 0 1u\n\
         .loadbias cap.txt\n.ends cap\n.tran 10u 2m\n.end\n",
    )
    .unwrap();
    let csv = dir.join("rc.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let table = std::fs::read_to_string(&csv).unwrap();
    let time = common::csv_column(&table, "time");
    let out = common::csv_column(&table, "V(out)");
    assert_eq!(out[0], 0.25);
    let last = time.len() - 1;
    let expected = 1.0 - 0.75 * (-time[last] / 1e-3_f64).exp();
    assert!(
        (out[last] - expected).abs() < 1e-4,
        "{} against {expected}",
        out[last]
    );
}

#[test]
fn deck_cards_require_explicit_write_and_replace_authority() {
    for (card, name) in [
        (".savebias state.inc", "state.inc"),
        (".wave sound.wav 16 1000 V(in)", "sound.wav"),
    ] {
        let dir = test_dir(&format!("deck_authority_{name}"));
        let export = dir.join("export");
        std::fs::create_dir(&export).unwrap();
        let deck = dir.join("input.cir");
        let library = dir.join("vendor.inc");
        std::fs::write(&library, format!("* included\n{card}\n")).unwrap();
        std::fs::write(
            &deck,
            format!("{DIVIDER}.include vendor.inc\n.tran 1m 10m\n.end\n"),
        )
        .unwrap();
        let invoke = |flags: &[&str]| {
            std::process::Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(&dir)
                .args(["--isolated", "run", "input.cir", "--spice-dialect", "xyce"])
                .args(flags)
                .output()
                .unwrap()
        };
        let denied = invoke(&[]);
        assert!(!denied.status.success(), "{denied:?}");
        assert!(
            String::from_utf8_lossy(&denied.stderr).contains("--deck-output-dir"),
            "{denied:?}"
        );
        assert!(!dir.join(name).exists());
        let path = export.join(name);
        let first = invoke(&["--deck-output-dir", "export"]);
        assert!(first.status.success() && path.exists(), "{card}: {first:?}");
        std::fs::write(&path, "unchanged").unwrap();
        let denied = invoke(&["--deck-output-dir", "export"]);
        assert!(!denied.status.success(), "{denied:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"unchanged");
        let replace = ["--deck-output-dir", "export", "--replace-deck-files"];
        let accepted = invoke(&replace);
        assert!(accepted.status.success(), "{accepted:?}");
        assert_ne!(std::fs::read(&path).unwrap(), b"unchanged");
        std::fs::write(&path, "unchanged").unwrap();
        std::fs::write(&deck, format!("{DIVIDER}.include vendor.inc\n.tran 1m 10m\n.meas tran missing when v(in)=55\n.end\n")).unwrap();
        let rejected = invoke(&replace);
        assert!(!rejected.status.success(), "{rejected:?}");
        assert_eq!(std::fs::read(path).unwrap(), b"unchanged");
    }
}
