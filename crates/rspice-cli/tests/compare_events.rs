//! Native VCD evidence, including four-state values and same-tick changes.
mod common;
use common::{compare, test_dir};

fn dump(declarations: &str, changes: &str) -> String {
    format!(
        "$timescale 1 ns $end\n$scope module top $end\n{declarations}\n$upscope $end\n$enddefinitions $end\n{changes}\n"
    )
}

const CLOCK: &str = "$var wire 1 ! clk $end";

#[test]
fn native_states_report_the_original_bits_and_never_use_analog_tolerance() {
    let dir = test_dir("logic_states");
    let result = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    for (a, b) in [('x', 'x'), ('x', 'z'), ('0', '1'), ('z', 'z')] {
        for (file, value) in [(&result, a), (&golden, b)] {
            std::fs::write(file, dump(CLOCK, &format!("#0\n0!\n#1\n{value}!\n#2\n1!"))).unwrap();
        }
        let output = compare(&result, &golden, &["--abstol", "100", "--reltol", "100"]);
        assert_eq!(
            output.status.code(),
            Some(if a == b { 0 } else { 3 }),
            "{output:?}"
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["projection"], "native_events");
        assert_eq!(report["num_signals"], 1);
        assert_eq!(report["num_differences"], usize::from(a != b));
        if a != b {
            let difference = &report["differences"][0];
            assert_eq!(difference["tick"], 1);
            assert_eq!(difference["femtoseconds"], "1000000");
            assert_eq!(difference["result"], a.to_string());
            assert_eq!(difference["golden"], b.to_string());
        }
    }
}

#[test]
fn native_order_is_per_signal_and_ticks_are_normalized_without_sampling() {
    let dir = test_dir("logic_order");
    let result = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    let declarations = format!("{CLOCK}\n$var wire 1 @ en $end");
    let expected = dump(&declarations, "#0\n0!\n1@\n#1\n1!\nx!\n0@\n0!");
    std::fs::write(&golden, &expected).unwrap();
    let observed =
        dump(&declarations, "#0\n1@\n0!\n#1000\n0@\n1!\n1!\nx!\n0!").replace("1 ns", "1 ps");
    std::fs::write(&result, &observed).unwrap();
    let same = compare(&result, &golden, &[]);
    assert!(same.status.success(), "{same:?}");
    for mutation in [
        observed.replace("x!", "z!"),
        observed.replace("x!\n", ""),
        observed.replace("#1000", "#1001"),
        observed.replace("0!\n#1000", "x!\n#1000"),
    ] {
        std::fs::write(&result, mutation).unwrap();
        let different = compare(&result, &golden, &[]);
        assert_eq!(different.status.code(), Some(3), "{different:?}");
    }
}

#[test]
fn scoped_aliases_and_vector_ranges_identify_one_timeline() {
    let dir = test_dir("logic_identity");
    let result = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    let values = "#0\nb01xz !\n#2\nb1110 !";
    let a = "$var wire 4 ! data [3:0] $end";
    let b = "$var reg 4 ! alias [3:0] $end";
    let expected = dump(&format!("{a}\n{b}"), values);
    std::fs::write(&golden, &expected).unwrap();
    let observed = dump(&format!("{b}\n{a}"), values).replace('!', "@");
    std::fs::write(&result, &observed).unwrap();
    for selector in ["data", "alias", "D(top.data[3:0])", "top.alias"] {
        let selected = compare(&result, &golden, &["--variables", selector]);
        assert!(selected.status.success(), "{selector}: {selected:?}");
    }
    for mutation in [
        observed.replace("data", "DATA"),
        observed.replace("top", "other"),
        observed.replace("[3:0]", "[0:3]"),
        observed.replace("[3:0]", "[4:0]").replace(" 4 @", " 5 @"),
        observed.replace("01xz", "01zx"),
    ] {
        std::fs::write(&result, mutation).unwrap();
        let different = compare(&result, &golden, &[]);
        assert_eq!(different.status.code(), Some(3), "{different:?}");
    }
}

#[test]
fn selection_excludes_unrelated_alias_conflicts_but_cannot_approve_them() {
    let dir = test_dir("unselected_alias");
    let result = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    let declarations = format!("{CLOCK}\n$var wire 1 @ a $end\n$var wire 1 @ b $end");
    let original = dump(&declarations, "#0\n0!\n0@\n#2\n1!");
    std::fs::write(&golden, &original).unwrap();
    std::fs::write(
        &result,
        dump(
            &declarations.replace("@ b", "% b"),
            "#0\n0!\n0@\n1%\n#2\n1!",
        ),
    )
    .unwrap();
    let selected = compare(&result, &golden, &["--variables", "clk"]);
    assert!(selected.status.success(), "{selected:?}");
    for args in [&[][..], &["--variables", "clk", "--bless"][..]] {
        let output = compare(&result, &golden, args);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert_eq!(std::fs::read_to_string(&golden).unwrap(), original);
    }
}

#[test]
fn missing_event_assignment_diagnostics_are_bounded() {
    let dir = test_dir("missing_events");
    let result = dir.join("result.vcd");
    let mut declarations = CLOCK.to_string();
    for index in 0..300 {
        declarations.push_str(&format!("\n$var wire 1 i{index} a{index} $end"));
    }
    std::fs::write(&result, dump(&declarations, "#0\n1!")).unwrap();
    let output = compare(&result, &result, &[]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["problems"].as_array().unwrap().len(), 100);
    assert_eq!(report["coverage"]["untested"]["count"], 300);
}

#[test]
fn many_scoped_selectors_and_aliases_reuse_the_same_timeline() {
    let dir = test_dir("indexed_selectors");
    let source = dir.join("source.vcd");
    let mut declarations = String::new();
    let mut values = String::from("#0\n");
    let mut selectors = Vec::new();
    for i in 0..200 {
        declarations.push_str(&format!(
            "$var wire 1 id{i} pin{i} $end\n$var wire 1 id{i} alias{i} $end\n"
        ));
        values.push_str(&format!("1id{i}\n"));
        selectors.push(format!("D(top.pin{i})"));
        selectors.push(format!("alias{i}"));
    }
    std::fs::write(&source, dump(&declarations, &values)).unwrap();
    let flags = selectors
        .iter()
        .flat_map(|name| ["--variables", name.as_str()])
        .collect::<Vec<_>>();
    let output = compare(&source, &source, &flags);
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["num_signals"], 200);
}

#[test]
fn approval_preserves_missing_or_shorter_reference_timelines() {
    let dir = test_dir("event_approval");
    let candidate = dir.join("candidate.vcd");
    let golden = dir.join("golden.vcd");
    let original = dump(CLOCK, "#0\n0!\n#2\n1!");
    std::fs::write(&golden, &original).unwrap();
    for text in [original.replace("#2", "#1"), original.replace("clk", "CLK")] {
        std::fs::write(&candidate, text).unwrap();
        let rejected = compare(&candidate, &golden, &["--bless", "--ignore-missing"]);
        assert_eq!(rejected.status.code(), Some(3), "{rejected:?}");
        assert_eq!(std::fs::read_to_string(&golden).unwrap(), original);
    }
}

#[test]
fn approving_a_clock_checks_every_event_channel_in_the_new_reference() {
    let dir = test_dir("whole_vcd");
    let candidate = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    let declarations = format!("{CLOCK}\n$var wire 2 @ bus [1:0] $end");
    let original = dump(&declarations, "#0\n0!\nb00 @\n#2\n1!");
    for invalid in [
        dump(&declarations, "#0\n1!\n#2\n0!"),
        dump(
            &declarations,
            "#0\n1!\nb00 @\n#1\n$dumpoff\nx!\n$end\n#2\n0!",
        ),
        dump(
            &declarations.replace("2 @ bus [1:0]", "3 @ bus [2:0]"),
            "#0\n1!\nb000 @\n#2\n0!",
        ),
        dump(
            &declarations.replace("[1:0]", "[0:1]"),
            "#0\n1!\nb00 @\n#2\n0!",
        ),
    ] {
        std::fs::write(&candidate, invalid).unwrap();
        std::fs::write(&golden, &original).unwrap();
        let refused = compare(&candidate, &golden, &["--bless", "--variables", "clk"]);
        assert_eq!(refused.status.code(), Some(3), "{refused:?}");
        assert_eq!(std::fs::read_to_string(&golden).unwrap(), original);
    }
    std::fs::write(&candidate, dump(&declarations, "#0\n1!\nb11 @\n#2\n0!")).unwrap();
    let accepted = compare(&candidate, &golden, &["--bless", "--variables", "clk"]);
    assert!(accepted.status.success(), "{accepted:?}");
    let report: serde_json::Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert_eq!(report["num_signals"], 1);
    assert_eq!(report["approval"]["num_signals"], 2);
    assert_eq!(
        report["approval"]["timeline"]["golden_ticks"],
        serde_json::json!([0, 2])
    );
    assert!(compare(&candidate, &golden, &[]).status.success());
}

#[test]
fn native_reals_use_tolerance_and_missing_evidence_still_fails() {
    let dir = test_dir("real_events");
    let result = dir.join("result.vcd");
    let golden = dir.join("golden.vcd");
    let decl = "$var real 64 ! level $end";
    std::fs::write(&result, dump(decl, "#0\nr1.5 !")).unwrap();
    std::fs::write(&golden, dump(decl, "#0\nr1 !")).unwrap();
    assert_eq!(compare(&result, &golden, &[]).status.code(), Some(3));
    assert!(
        compare(&result, &golden, &["--abstol", "0.5"])
            .status
            .success()
    );
    std::fs::write(&result, dump(CLOCK, "#0")).unwrap();
    assert!(
        !compare(&result, &result, &["--ignore-missing"])
            .status
            .success()
    );
    std::fs::write(&result, dump(CLOCK, "#0\n1!\n#2\n$dumpoff\nx!\n$end")).unwrap();
    assert!(!compare(&result, &result, &[]).status.success());
}

#[test]
fn mixed_tables_require_explicit_lossy_projection_and_cannot_be_blessed() {
    let dir = test_dir("event_projection");
    let dump_file = dir.join("source.vcd");
    let table = dir.join("source.csv");
    std::fs::write(&dump_file, dump(CLOCK, "#0\nx!\n#1\n1!\nz!")).unwrap();
    common::convert(&dump_file, &table, "csv");
    let bytes = std::fs::read(&table).unwrap();
    for (left, right) in [(&table, &dump_file), (&dump_file, &table)] {
        let refused = compare(left, right, &[]);
        assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        let projected = compare(left, right, &["--lossy-table"]);
        assert!(projected.status.success(), "{projected:?}");
        let report: serde_json::Value = serde_json::from_slice(&projected.stdout).unwrap();
        assert_eq!(report["projection"], "lossy_table");
        assert!(report["losses"].as_array().unwrap().len() >= 2);
    }
    let refused = compare(&dump_file, &table, &["--lossy-table", "--bless"]);
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(std::fs::read(&table).unwrap(), bytes);
}
