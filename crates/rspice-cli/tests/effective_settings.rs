//! The parser, device model and verification must see one effective setting.
mod common;

use serde_json::Value;
use std::process::{Command, Output};

#[test]
fn temperature_layers_select_the_same_branch_model_and_measurements() {
    let dir = common::test_dir("temperature_layers");
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();
    let layer = |name: &str, value| {
        std::fs::write(
            dir.join(name),
            format!("[simulation]\ntemperature={value}.0\n"),
        )
        .unwrap();
    };
    let solve = |cards: &str, flags: &[&str], ambient: Option<&str>, expected: &[f64]| {
        let deck = format!(
            "* hot\n{cards}\n.if (TEMP > 50)\nV1 out 0 1.2\n.else\nV1 out 0 1\n.endif\n\
            .model rm R(RSH={{TEMP}})\nR1 out 0 rm L=1 W=1\n.op\n.meas op t param='TEMP'\n\
            .meas op v max V(out)\n.meas op i max I(V1)\n.assert rail expr='V(out)' max=1.1 level=error\n.end\n"
        );
        std::fs::write(dir.join("deck.cir"), deck).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_rspice"));
        child
            .current_dir(&dir)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env_remove("RSPICE_TEMPERATURE")
            .args(["run", "deck.cir", "--summary", "-"])
            .args(flags);
        if let Some(temp) = ambient {
            child.env("RSPICE_TEMPERATURE", temp);
        }
        let output = child.output().unwrap();
        if expected.is_empty() {
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            return;
        }
        let code = if expected.iter().any(|&t| t > 50.) {
            3
        } else {
            0
        };
        assert_eq!(
            output.status.code(),
            Some(code),
            "{cards} {flags:?} {ambient:?}: {output:?}"
        );
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        let runs = summary["runs"].as_array().unwrap();
        assert_eq!(runs.len(), expected.len());
        for (run, &temp) in runs.iter().zip(expected) {
            let data = &run["measurements"];
            let voltage = if temp > 50. { 1.2 } else { 1. };
            assert_eq!(data[0]["value"], temp);
            assert_eq!(data[1]["value"], voltage);
            let current = data[2]["value"].as_f64().unwrap();
            assert!((current + voltage / temp).abs() < 1e-9, "{data}");
        }
    };
    solve("", &[], None, &[27.]);
    layer("home/.rspicerc", 35);
    solve("", &[], None, &[35.]);
    layer(".rspicerc", 55);
    solve("", &[], None, &[55.]);
    std::fs::write(dir.join("empty.toml"), "").unwrap();
    solve("", &["--config", "empty.toml"], None, &[27.]);
    solve("", &["--config", "empty.toml"], Some("125"), &[125.]);
    layer("settings.toml", 45);
    let flags = ["--config", "settings.toml"];
    solve("", &flags, None, &[45.]);
    solve("", &flags, Some("125"), &[125.]);
    solve(".options temp=42", &flags, Some("125"), &[42.]);
    solve(".temp 40", &flags, Some("125"), &[40.]);
    solve(".options temp=42", &["--temp", "125"], Some("30"), &[125.]);
    solve(".temp 35 85", &flags, Some("125"), &[35., 85.]);
    solve(".temp 35 85", &["--temp", "125"], None, &[]);
    solve(
        ".param p=1\n.step param p 1 2 1",
        &flags,
        Some("125"),
        &[125., 125.],
    );
}

fn mixed_run(module: &str, source: &str, options: &str, flags: &[&str]) -> Output {
    let dir = common::test_dir("hdl_settings");
    std::fs::write(dir.join("test.va"), source).unwrap();
    std::fs::write(
        dir.join("deck.cir"),
        format!(
            "* mixed\nX1 p 0 {module}\nRp p 0 1k\n.va \"test.va\" module={module}\n\
        .options {options}\n.tran 1n 6n\n.end\n"
        ),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args(["run", "deck.cir", "-q"])
        .args(flags)
        .output()
        .unwrap()
}

#[test]
fn explicit_typ_selects_the_typical_delay_even_when_the_deck_requests_min() {
    let source = r#"`timescale 1ns/1ns
module talker(p,n);
  inout p,n; electrical p,n;
  initial begin #(1:2:3) $display("t=%0t", $time); end
  analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;
    for (flags, time) in [
        (&[][..], 1),
        (&["--hdl-delay-select", "min"], 1),
        (&["--hdl-delay-select", "typ"], 2),
        (&["--hdl-delay-select", "max"], 3),
    ] {
        let output = mixed_run("talker", source, "hdl_delay_select=min", flags);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("t={time}")
        );
    }
}

#[test]
fn explicit_yes_reenables_path_delays_and_timing_checks() {
    let paths = r#"`timescale 1ns/1ns
module buffer(output y,input a);
  assign y=a;
  specify (a => y) = 3; endspecify
endmodule
module driver(p,n);
  inout p,n; electrical p,n;
  reg a; wire y;
  buffer u(y,a);
  initial begin a=0; #1 a=1; end
  always @(y) $display("y=%b t=%0t",y,$time);
  analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;
    let checks = r#"`timescale 1ns/1ns
module chk(input d,input c);
  reg ntf;
  specify $setup(d, posedge c, 3, ntf); endspecify
  always @(ntf) $error("setup violation");
endmodule
module stamp(p,n);
  inout p,n; electrical p,n;
  reg d,c;
  chk u(d,c);
  initial begin d=0; c=0; #1 d=1; #1 c=1; end
  analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;
    for yes in [false, true] {
        let output = mixed_run(
            "driver",
            paths,
            "hdl_path_delays=0",
            if yes {
                &["--hdl-path-delays", "yes"]
            } else {
                &[]
            },
        );
        assert!(output.status.success(), "{output:?}");
        let event = if yes { "y=1 t=4" } else { "y=1 t=1" };
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(event),
            "{output:?}"
        );
        let output = mixed_run(
            "stamp",
            checks,
            "hdl_timing_checks=0",
            if yes {
                &["--hdl-timing-checks", "yes"]
            } else {
                &[]
            },
        );
        assert_eq!(
            output.status.code(),
            Some(if yes { 3 } else { 0 }),
            "{output:?}"
        );
    }
}
