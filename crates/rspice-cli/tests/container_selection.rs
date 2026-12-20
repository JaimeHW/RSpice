//! Selecting a result must never hide malformed data elsewhere in its container.
mod common;

use common::{quiet_json_errors as cli, test_dir};
use std::path::Path;

fn raw_plot(name: &str, value: f64) -> String {
    format!(
        "Title: fixture\nPlotname: {name}\nFlags: real\nNo. Variables: 2\nNo. Points: 2\nVariables:\n0 time time\n1 V(out) voltage\nValues:\n0 0 {value}\n1 1 {value}\n"
    )
}

#[test]
fn a_selected_container_can_be_compared_against_an_extracted_table_in_either_order() {
    let dir = test_dir("selected_against_flat");
    let container = dir.join("plots.raw");
    let flat = dir.join("golden.csv");
    std::fs::write(
        &container,
        raw_plot("first", 1.0) + &raw_plot("second", 2.0),
    )
    .unwrap();
    std::fs::write(&flat, "time,V(out)\n0,2\n1,2\n").unwrap();
    for (left, right) in [(&container, &flat), (&flat, &container)] {
        let selected = cli(&[
            "compare",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--section",
            "second",
        ]);
        assert!(selected.status.success(), "{selected:?}");
        let missing = cli(&[
            "compare",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--section",
            "missing",
        ]);
        assert!(!missing.status.success(), "{missing:?}");
    }
}

#[test]
fn section_selection_cannot_be_silently_ignored_by_single_document_formats() {
    let dir = test_dir("unsupported_selection");
    for (extension, source) in [
        ("csv", "time,V(out)\n0,1\n1,2\n"),
        ("tsv", "time\tV(out)\n0\t1\n1\t2\n"),
        (
            "json",
            r#"{"analysis":"transient","plot_name":"waveform","scale":{"name":"time","type":"time","values":[0,1]},"signals":[{"name":"V(out)","type":"voltage","values":[1,2]}]}"#,
        ),
        (
            "vcd",
            "$timescale 1 s $end\n$var wire 1 ! d $end\n$enddefinitions $end\n#0\n0!\n#1\n1!\n",
        ),
    ] {
        let input = dir.join(format!("input.{extension}"));
        let output = dir.join("output.csv");
        std::fs::write(&input, source).unwrap();
        std::fs::write(&output, "original bytes").unwrap();
        for selector in ["1", "nonexistent"] {
            let result = cli(&[
                "convert",
                input.to_str().unwrap(),
                output.to_str().unwrap(),
                "--to",
                "csv",
                "--section",
                selector,
            ]);
            assert_eq!(
                result.status.code(),
                Some(2),
                "{extension} {selector}: {result:?}"
            );
            assert!(String::from_utf8_lossy(&result.stderr).contains("--section"));
            assert_eq!(std::fs::read_to_string(&output).unwrap(), "original bytes");
            let result = cli(&[
                "compare",
                input.to_str().unwrap(),
                input.to_str().unwrap(),
                "--section",
                selector,
            ]);
            assert_eq!(
                result.status.code(),
                Some(2),
                "{extension} {selector}: {result:?}"
            );
        }
    }
}

fn hdf5(path: &Path, second_family: &str, second: &[f64]) {
    use rustyhdf5::{AttrValue, FileBuilder};
    let mut file = FileBuilder::new();
    file.set_attr("schema_version", AttrValue::String("1".into()));
    for (name, family, values) in [
        ("first", "transient", &[1.0, 1.0][..]),
        ("second", second_family, second),
    ] {
        let mut group = file.create_group(name);
        group.set_attr("section_type", AttrValue::String(family.into()));
        group.set_attr("independent_name", AttrValue::String("time".into()));
        group.set_attr("signal_count", AttrValue::I64(1));
        group.set_attr("signal_0000_name", AttrValue::String("V(out)".into()));
        group.set_attr("signal_0000_type", AttrValue::String("voltage".into()));
        group
            .create_dataset("independent")
            .with_f64_data(&[0.0, 1.0]);
        group.create_dataset("signal_0000").with_f64_data(values);
        file.add_group(group.finish());
    }
    std::fs::write(path, file.finish().unwrap()).unwrap();
}

#[test]
fn raw_compares_matching_sections_and_validates_the_unselected_tail() {
    let dir = test_dir("raw_sections");
    let left = dir.join("left.raw");
    let right = dir.join("right.raw");
    std::fs::write(&left, raw_plot("first", 1.0) + &raw_plot("second", 2.0)).unwrap();
    std::fs::write(&right, raw_plot("first", 1.0) + &raw_plot("second", 99.0)).unwrap();
    let compare = |flags: &[&str]| {
        let mut args = vec![
            "compare",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--json",
        ];
        args.extend_from_slice(flags);
        cli(&args)
    };
    let all = compare(&[]);
    assert_eq!(all.status.code(), Some(3), "{all:?}");
    let report: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(report["sections"]["matched"]["count"], 2);
    assert_eq!(report["differences"][0]["section"], "second");
    let selected = compare(&["--section", "first"]);
    assert!(selected.status.success());
    let report: serde_json::Value = serde_json::from_slice(&selected.stdout).unwrap();
    assert_eq!(report["sections"]["matched"]["names"][0], "first");
    assert_eq!(report["sections"]["excluded_result"]["names"][0], "second");
    assert_eq!(compare(&["--section", "2"]).status.code(), Some(3));
    std::fs::write(&right, raw_plot("second", 2.0) + &raw_plot("first", 1.0)).unwrap();
    assert!(compare(&[]).status.success());
    let original = std::fs::read(&right).unwrap();
    std::fs::write(&left, raw_plot("first", 1.0)).unwrap();
    for flags in [
        &["--ignore-missing"][..],
        &["--bless", "--ignore-missing"][..],
    ] {
        assert_eq!(compare(flags).status.code(), Some(3));
        assert_eq!(std::fs::read(&right).unwrap(), original);
    }
    std::fs::write(
        &right,
        raw_plot("first", 1.0) + "Title: truncated second plot\n",
    )
    .unwrap();
    assert!(!compare(&["--section", "first"]).status.success());
    let destination = dir.join("selected.csv");
    std::fs::write(&destination, "predecessor").unwrap();
    let result = cli(&[
        "convert",
        right.to_str().unwrap(),
        destination.to_str().unwrap(),
        "--to",
        "csv",
        "--section",
        "1",
    ]);
    assert!(!result.status.success());
    assert_eq!(std::fs::read_to_string(destination).unwrap(), "predecessor");
}

#[test]
fn equal_numbers_from_different_named_sections_cannot_satisfy_a_selector() {
    let dir = test_dir("section_identity");
    let result = dir.join("result.raw");
    let golden = dir.join("golden.raw");
    std::fs::write(&result, raw_plot("cold", 1.0)).unwrap();
    std::fs::write(&golden, raw_plot("hot", 1.0)).unwrap();
    for flags in [&[][..], &["--section", "1"][..], &["--bless"][..]] {
        let output = common::compare(&result, &golden, flags);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
    }
    assert_eq!(
        std::fs::read_to_string(&golden).unwrap(),
        raw_plot("hot", 1.0)
    );
    std::fs::write(&result, raw_plot("cold", 1.0) + &raw_plot("hot", 1.0)).unwrap();
    std::fs::write(&golden, raw_plot("hot", 1.0) + &raw_plot("cold", 1.0)).unwrap();
    assert!(common::compare(&result, &golden, &[]).status.success());
    let output = common::compare(&result, &golden, &["--section", "1"]);
    assert_eq!(output.status.code(), Some(3));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["sections"]["missing"]["names"][0], "hot");
    assert_eq!(report["sections"]["untested"]["names"][0], "cold");
    std::fs::write(
        &result,
        raw_plot("repeated", 1.0) + &raw_plot("repeated", 2.0),
    )
    .unwrap();
    assert!(
        !common::compare(&result, &result, &["--section", "repeated"])
            .status
            .success()
    );
    assert!(
        common::compare(&result, &result, &["--section", "2"])
            .status
            .success()
    );
}

#[test]
fn direct_and_typed_plot_titles_match_only_the_same_analysis_instance() {
    let dir = test_dir("generated_identity");
    let left = dir.join("left.raw");
    let right = dir.join("right.raw");
    for (direct, typed, expected) in [
        ("STB Loop Gain", "stb (stb-001)", 0),
        ("Transient Analysis", "tran (tran-001)", 0),
        ("AC Analysis", "ac (ac-002)", 3),
        ("AC Analysis", "tran (ac-001)", 3),
        ("AC Analysis", "tran (tran-001)", 3),
        ("STB Loop Gain", "PSTB Loop Gain", 3),
    ] {
        std::fs::write(&left, raw_plot(direct, 1.0)).unwrap();
        std::fs::write(&right, raw_plot(typed, 1.0)).unwrap();
        let result = common::compare(&left, &right, &["--section", "1"]);
        assert_eq!(
            result.status.code(),
            Some(expected),
            "{direct} vs {typed}: {result:?}"
        );
    }
}

#[test]
fn default_noise_comparison_verifies_integrated_totals_on_their_own_axis() {
    let dir = test_dir("noise_totals");
    let deck = dir.join("noise.cir");
    let raw = dir.join("noise.raw");
    let changed = dir.join("changed.raw");
    std::fs::write(
        &deck,
        "* noise\niin out 0 ac 1\nr1 out 0 1k\n.noise v(out) iin dec 1 10 1k\n.end\n",
    )
    .unwrap();
    let run = cli(&[
        "run",
        deck.to_str().unwrap(),
        "-f",
        "ascii",
        "-o",
        raw.to_str().unwrap(),
    ]);
    assert!(run.status.success(), "{run:?}");
    let data = std::fs::read_to_string(&raw).unwrap();
    let (header, row) = data.trim_end().rsplit_once('\n').unwrap();
    let mut fields: Vec<_> = row.split_whitespace().collect();
    fields[1] = "9.0e-7";
    std::fs::write(&changed, format!("{header}\n{}\n", fields.join("\t"))).unwrap();
    for (flags, status) in [
        (&[][..], 3),
        (&["--section", "2"][..], 3),
        (&["--section", "1"][..], 0),
    ] {
        let mut args = vec![
            "compare",
            changed.to_str().unwrap(),
            raw.to_str().unwrap(),
            "--abstol",
            "0",
            "--reltol",
            "0",
            "--json",
        ];
        args.extend_from_slice(flags);
        let compared = cli(&args);
        assert_eq!(compared.status.code(), Some(status), "{compared:?}");
        let report: serde_json::Value = serde_json::from_slice(&compared.stdout).unwrap();
        if status == 3 {
            assert_eq!(report["differences"][0]["section"], "Integrated Noise");
            assert_eq!(report["differences"][0]["variable"], "v(onoise_total)");
        }
        if flags.is_empty() {
            assert_eq!(report["sections"]["details"][0]["num_points"], 3);
            assert_eq!(report["sections"]["details"][1]["num_points"], 1);
        }
    }
}

#[test]
fn repeated_hdf5_families_are_selected_by_group_and_all_sections_are_validated() {
    let dir = test_dir("hdf5_sections");
    let left = dir.join("left.h5");
    let right = dir.join("right.h5");
    let csv = dir.join("selected.csv");
    for family in ["transient", "dc_sweep"] {
        hdf5(&left, family, &[2.0, 2.0]);
        hdf5(&right, family, &[99.0, 99.0]);
        assert_eq!(
            cli(&["compare", left.to_str().unwrap(), right.to_str().unwrap()])
                .status
                .code(),
            Some(3)
        );
        assert!(
            cli(&["compare", left.to_str().unwrap(), left.to_str().unwrap()])
                .status
                .success()
        );
        assert_eq!(
            cli(&[
                "compare",
                left.to_str().unwrap(),
                right.to_str().unwrap(),
                "--section",
                "second"
            ])
            .status
            .code(),
            Some(3)
        );
        let converted = cli(&[
            "convert",
            left.to_str().unwrap(),
            csv.to_str().unwrap(),
            "--to",
            "csv",
            "--section",
            "second",
        ]);
        assert!(converted.status.success(), "{converted:?}");
        let content = std::fs::read_to_string(&csv).unwrap();
        for line in common::delimited_data_text(&content, b',').lines().skip(1) {
            assert_eq!(line.split(',').nth(1).unwrap().parse::<f64>().unwrap(), 2.0);
        }
        hdf5(&right, family, &[99.0]);
        assert!(
            !cli(&[
                "compare",
                left.to_str().unwrap(),
                right.to_str().unwrap(),
                "--section",
                "first"
            ])
            .status
            .success()
        );
        hdf5(&right, family, &[f64::NAN, f64::NAN]);
        let result = cli(&[
            "compare",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--section",
            "first",
        ]);
        assert!(!result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("non-finite"));
    }
}

#[test]
fn raw_container_resource_limits_cover_all_plots_before_selection() {
    let dir = test_dir("raw_container_budget");
    let input = dir.join("multi.raw");
    let config = dir.join("config.toml");
    let output = dir.join("selected.csv");
    std::fs::write(&input, raw_plot("first", 1.0) + &raw_plot("second", 2.0)).unwrap();
    for (resource, limit) in [("max_external_data_values", 7), ("max_result_values", 15)] {
        std::fs::write(&config, format!("[resources]\n{resource}={limit}\n")).unwrap();
        let result = cli(&[
            "--config",
            config.to_str().unwrap(),
            "convert",
            input.to_str().unwrap(),
            output.to_str().unwrap(),
            "--to",
            "csv",
            "--section",
            "1",
        ]);
        assert_eq!(result.status.code(), Some(75), "{result:?}");
        assert!(!output.exists());
    }
}
