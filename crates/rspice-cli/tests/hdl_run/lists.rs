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
fn named_headers_remain_distinct_and_relocatable_with_relative_entry_paths() {
    let dir = common::test_dir("HDL header identities");
    let project = dir.join("project");
    for (folder, tag) in [("ip", "one"), ("rtl", "two")] {
        let parent = project.join(folder);
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("config.svh"), "`include \"leaf.svh\"\n").unwrap();
        fs::write(
            parent.join("leaf.svh"),
            format!("$display(\"{tag} %s %0d\",`__FILE__,`__LINE__);\n"),
        )
        .unwrap();
    }
    fs::write(
        project.join("tb.sv"),
        "module tb; initial begin\n`include \"ip/config.svh\"\n`include \"rtl/config.svh\"\nend endmodule\n",
    ).unwrap();
    fs::write(project.join("empty.sv"), "// empty\n").unwrap();
    fs::write(project.join("files.f"), "tb.sv\n").unwrap();
    let run = |path: &std::path::Path, inputs: &[&str]| {
        let out = invoke(
            path,
            &[&["--isolated", "--top", "tb"][..], inputs].concat(),
            0,
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .replace('\\', "/")
            .replace("\r\n", "\n")
    };
    let expected = "one ip/leaf.svh 1\ntwo rtl/leaf.svh 1\n";
    assert_eq!(run(&project, &["-f", "files.f"]), expected);
    let absolute = project.join("tb.sv");
    for inputs in [
        vec![absolute.to_str().unwrap()],
        vec!["empty.sv", absolute.to_str().unwrap()],
    ] {
        let output = run(&project, &inputs);
        assert!(output.contains("/project/ip/leaf.svh 1"), "{output}");
        assert!(output.contains("/project/rtl/leaf.svh 1"), "{output}");
    }
    let moved = dir.join("relocated");
    fs::rename(&project, &moved).unwrap();
    assert_eq!(run(&moved, &["-f", "files.f"]), expected);
}

#[test]
fn line_directives_change_reported_sites_without_redirecting_includes() {
    let dir = common::test_dir("presumed HDL locations");
    fs::create_dir(dir.join("authored")).unwrap();
    fs::write(
        dir.join("authored/defs.svh"),
        r#"`ifndef DEFS
`define DEFS
`define JOIN(left,right) left``right
`define TEXT(x) `"x`"
`define MAP(n) `line n "generated/child.sv" 1
`endif
"#,
    )
    .unwrap();
    fs::write(
        dir.join("authored/leaf.svh"),
        "`MAP(71)\n$warning(\"%s %0d\",`__FILE__,`__LINE__);\n",
    )
    .unwrap();
    fs::write(
        dir.join("authored/tb.sv"),
        r#"`include "defs.svh"
`include "defs.svh"
`default_nettype none
module tb;
    logic `JOIN(si,g);
    initial begin
        sig = 1;
`line 4_0 "generated/owner.sv" 0
        $warning("%s %0d %s %b",`__FILE__,`__LINE__,`TEXT(valid),sig);
`include "leaf.svh"
        $warning("%s %0d",`__FILE__,`__LINE__);
`ifdef NEVER
`line bad
`endif
`line 8 "returned.sv" 2
        $warning("%s %0d",`__FILE__,`__LINE__);
    end
endmodule
`default_nettype wire
"#,
    )
    .unwrap();
    fs::write(dir.join("authored/inputs.f"), "tb.sv\n").unwrap();
    let doc = summary(
        &dir,
        &["--isolated", "--top", "tb", "-f", "authored/inputs.f"],
        0,
    );
    let logs = doc["hdl_diagnostics"].as_array().unwrap();
    assert_eq!(logs.len(), 4, "{doc}");
    for (log, (path, line, message)) in logs.iter().zip([
        ("generated/owner.sv", 40, "generated/owner.sv 40 valid 1"),
        ("generated/child.sv", 71, "generated/child.sv 71"),
        ("generated/owner.sv", 42, "generated/owner.sv 42"),
        ("returned.sv", 8, "returned.sv 8"),
    ]) {
        assert_eq!(log["file"], path, "{log}");
        assert_eq!(log["line"], line, "{log}");
        assert!(log.to_string().contains(message), "{log}");
    }
    for marker in [
        "7 \"broken.sv\" 3",
        "1 \"missing.sv\"",
        "99999999999 \"huge\" 0",
    ] {
        fs::write(
            dir.join("invalid.sv"),
            format!("`line {marker}\nmodule tb; endmodule"),
        )
        .unwrap();
        let doc = summary(&dir, &["--top", "tb", "invalid.sv"], 65);
        assert!(doc["error"].as_str().unwrap().contains("`line"), "{doc}");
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
