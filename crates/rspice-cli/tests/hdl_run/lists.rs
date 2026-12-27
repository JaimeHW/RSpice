//! Standalone single-unit file lists. The list author determines each
//! entry's base directory, order and number of occurrences.
use super::{common, fs, invoke, summary};

#[test]
fn nested_lists_replay_repeated_roots_in_order_after_relocation() {
    let dir = common::test_dir("nested HDL file list");
    let project = dir.join("project");
    let ip = project.join("my ip");
    fs::create_dir_all(&ip).unwrap();
    fs::write(project.join("first.v"), "`define FIRST\n").unwrap();
    fs::write(
        project.join("tb.sv"),
        r#"`timescale 1ns/1ns
module tb;
`ifdef FIRST
    `ifdef TWICE
        initial #2 $finish;
    `elsif SEEN
        initial #1 $finish;
    `else
        initial $fatal;
    `endif
`else
    initial $fatal;
`endif
endmodule"#,
    )
    .unwrap();
    fs::write(ip.join("defs.sv"), "`include \"flags.sv\"\n").unwrap();
    fs::write(
        ip.join("flags.sv"),
        "`ifdef SEEN\n`define TWICE\n`endif\n`define SEEN\n",
    )
    .unwrap();
    fs::write(ip.join("part.f"), "\u{feff}# comment\r\n\"defs.sv\"\r\n").unwrap();
    fs::write(project.join("a.f"), "-f \"my ip/part.f\" // header\n").unwrap();
    fs::write(project.join("b.f"), "-f a.f\nmy ip/flags.sv\n").unwrap();
    fs::write(
        project.join("c.f"),
        "--file-list a.f\n--file-list=\"my ip/part.f\"\n",
    )
    .unwrap();
    for name in ["project", "moved"] {
        let cwd = dir.join(name);
        for (list, time, expected) in [
            ("a.f", 1, &["first.v", "my ip/defs.sv", "tb.sv"][..]),
            (
                "b.f",
                2,
                &["first.v", "my ip/defs.sv", "my ip/flags.sv", "tb.sv"],
            ),
            (
                "c.f",
                2,
                &["first.v", "my ip/defs.sv", "my ip/defs.sv", "tb.sv"],
            ),
            ("a.f", 1, &["first.v", "my ip/defs.sv", "tb.sv"]),
        ] {
            let doc = summary(
                &cwd,
                &["--isolated", "--top", "tb", "first.v", "-f", list, "tb.sv"],
                0,
            );
            assert_eq!(doc["end_tick"], time);
            let sources: Vec<_> = doc["sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap().replace('\\', "/"))
                .collect();
            assert_eq!(sources, expected);
        }
        if name == "project" {
            fs::rename(&project, dir.join("moved")).unwrap();
        }
    }
}

#[test]
fn reject_bad_nested_entries_with_list_and_line_and_protect_every_list() {
    let dir = common::test_dir("invalid nested HDL entry");
    fs::create_dir(dir.join("lists")).unwrap();
    fs::write(dir.join("top.f"), "-f lists/nested.f\n").unwrap();
    let nested = dir.join("lists/nested.f");
    let args = ["--top", "tb", "-f", "top.f"];
    for (entry, detail) in [
        ("+define+BAD=1", "+define+BAD=1"),
        ("-I path", "-I"),
        ("--top other", "--top"),
        ("-DSECRET=abc", "-DSECRET=abc"),
        ("--output=overwritten", "--output=overwritten"),
        ("-f", "expected a path"),
        ("-f \"oops", "unterminated"),
        ("\"a.v\" \"b.v\"", "one path"),
        ("-f ../top.f", "cycle"),
    ] {
        fs::write(&nested, format!("// comment\n\n{entry}\n")).unwrap();
        let doc = summary(&dir, &args, 65);
        let err = doc["error"].as_str().unwrap();
        assert!(err.contains("nested.f:3") && err.contains(detail), "{err}");
    }
    fs::write(&nested, "-f child.f\n").unwrap();
    fs::write(dir.join("lists/child.f"), "tb.sv\n").unwrap();
    fs::write(dir.join("lists/tb.sv"), "module tb; endmodule\n").unwrap();
    fs::write(dir.join("limit.toml"), "[resources]\nmax_include_depth=1\n").unwrap();
    let doc = summary(&dir, &[&args[..], &["--config", "limit.toml"]].concat(), 75);
    assert_eq!(doc["error_details"]["resource"], "include_depth", "{doc}");
    invoke(
        &dir,
        &[&args[..], &["--summary", "lists/nested.f"]].concat(),
        2,
    );
    assert_eq!(fs::read_to_string(nested).unwrap(), "-f child.f\n");
}
