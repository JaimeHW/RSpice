//! SystemVerilog pin directions, edge effects and resistively loaded outputs.
use super::{Command, Path, Value, common, fs};

fn cli(dir: &Path, args: &[&str], out: &str) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(["--isolated", "--quiet"])
        .args(args)
        .args(["-o", out])
        .output()
        .unwrap();
    common::passed(&result);
    common::read_json(&dir.join(out))
}

fn run(dir: &Path, args: &[&str], out: &str) -> Value {
    let mut options = vec!["run", "test.cir", "--no-store", "-f", "json"];
    options.extend_from_slice(args);
    cli(dir, &options, out)
}

type Event = (u32, &'static str); // ps, level

fn events(doc: &Value, name: &str, expected: &[Event]) {
    let mut found = doc["payload"]["digitalTraces"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|trace| trace["nodeName"] == name);
    let trace = found.next().unwrap_or_else(|| panic!("missing {name}"));
    assert!(found.next().is_none(), "duplicate {name}");
    let points = trace["points"].as_array().unwrap();
    assert_eq!(points.len(), expected.len(), "{name}: {points:?}");
    for (point, &(time, level)) in points.iter().zip(expected) {
        let ps = point["time"].as_f64().unwrap() * 1e12;
        assert!(
            (ps - f64::from(time)).abs() < 0.01,
            "{name} at {ps} ps, expected {time}"
        );
        assert_eq!(point["state"], level, "{name} at {ps} ps");
    }
}

// The built-in 1.8 V bridge drives through 20 ohms, X at midrail, Z open.
// Each load is 1k to a fixed reference. Check the entire accepted waveform,
// independently of the reported digital points, including each edge time.
fn loaded(doc: &Value, name: &str, reference: f64, expected: &[Event], stop: u32) {
    events(doc, name, expected);
    let time = doc["axes"][0]["values"]["values"].as_array().unwrap();
    let node = format!("v({})", name.to_ascii_lowercase());
    let signal = doc["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["descriptor"]["canonicalName"] == node)
        .unwrap();
    let volts = signal["values"]["samples"].as_array().unwrap();
    assert_eq!(time.len(), volts.len());
    let mut index = 0;
    let mut prev = -1.0;
    for (t, v) in time.iter().zip(volts) {
        let ps = t.as_f64().unwrap() * 1e12;
        assert!(ps >= prev);
        if prev < 0.0 {
            assert!((ps - f64::from(expected[0].0)).abs() < 0.01);
        }
        prev = ps;
        // At a discontinuity the recorded voltage is the left limit.
        if let Some(&(edge, _)) = expected.get(index + 1) {
            let dt = ps - f64::from(edge);
            if dt > 1e-4 {
                assert!(dt <= 2.0, "{name} missing right limit at {edge} ps");
                index += 1;
            }
        }
        let drive = match expected[index].1 {
            "zero" => 0.0,
            "one" => 1.8,
            "unknown" => 0.9,
            "high_z" => reference,
            other => panic!("{other}"),
        };
        let want = (drive * 1000.0 + reference * 20.0) / 1020.0;
        let actual = v.as_f64().unwrap();
        assert!(
            (actual - want).abs() < 1e-6,
            "{name} at {ps} ps: {actual} V, expected {want}"
        );
    }
    assert_eq!(index + 1, expected.len());
    assert!((prev - f64::from(stop)).abs() < 0.01);
}

#[test]
fn typed_dff_pin_directions_and_loaded_waveform() {
    for (ports, two_state) in [
        ("input logic clk, d, output logic q", false),
        ("input logic clk, input var bit d, output bit q", true),
    ] {
        let dir = common::test_dir("typed_dff");
        fs::write(
            dir.join("dff.sv"),
            format!(
                "`timescale 1ns/1ps\nmodule dff({ports}); always @(posedge clk) q <= d; endmodule\n"
            ),
        )
        .unwrap();
        let interface = cli(&dir, &["compile-va", "dff.sv"], "interface.json");
        let ports = interface["ports"].as_array().unwrap();
        assert_eq!(ports.len(), 3);
        for (port, (name, direction)) in
            ports
                .iter()
                .zip([("clk", "input"), ("d", "input"), ("q", "output")])
        {
            assert_eq!(port["name"], name);
            assert_eq!(port["direction"], direction);
            assert_eq!(port["domain"], "discrete");
        }
        fs::write(
            dir.join("test.cir"),
            r#"* typed flip-flop
.hdl "dff.sv"
.param vcc=1.8
Vclk clk 0 PULSE(0 1.8 2n 1n 1n 4n 10n)
Vd d 0 PULSE(0 1.8 6n 1n 1n 9n 30n)
Xff clk d q dff
Rload q 0 1k
.tran 250p 25n
.end
"#,
        )
        .unwrap();
        let doc = run(&dir, &[], "all.json");
        events(
            &doc,
            "CLK",
            &[
                (0, "zero"),
                (2500, "one"),
                (7500, "zero"),
                (12500, "one"),
                (17500, "zero"),
                (22500, "one"),
            ],
        );
        events(&doc, "D", &[(0, "zero"), (6500, "one"), (16500, "zero")]);
        let q: &[Event] = if two_state {
            &[(0, "zero"), (12500, "one"), (22500, "zero")]
        } else {
            &[
                (0, "unknown"),
                (2500, "zero"),
                (12500, "one"),
                (22500, "zero"),
            ]
        };
        loaded(&doc, "Q", 0.0, q, 25000);
    }
}

#[test]
fn two_state_mixed_observers_survive_restore_before_first_conversion() {
    let dir = common::test_dir("typed_mirror");
    fs::write(
        dir.join("m.sv"),
        r#"`timescale 1ns/1ps
module mirror(output logic src, output bit dst, raw_seen, raw_rise, raw_fall, seen, rise, fall);
    initial begin
        src=0;
        #5 src=1'bx;
        #5 src=1;
        #5 src=1'bz;
        #5 src=0;
    end
    always @(src) dst <= src;
    always @(src) if ($time>0) raw_seen <= ~raw_seen;
    always @(posedge src) if ($time>0) raw_rise <= ~raw_rise;
    always @(negedge src) if ($time>0) raw_fall <= ~raw_fall;
    always @(dst) seen <= ~seen;
    always @(posedge dst) rise <= ~rise;
    always @(negedge dst) fall <= ~fall;
endmodule
"#,
    )
    .unwrap();
    fs::write(
        dir.join("test.cir"),
        r#"* mixed observer
.hdl "m.sv"
.param vcc=1.8
Xm src dst raw_seen raw_rise raw_fall seen rise fall mirror
Vref ref 0 0.4
Rsrc src ref 1k
Rdst dst 0 1k
.tran 250p 25n
.end
"#,
    )
    .unwrap();
    let prefix = run(
        &dir,
        &["--tran-stop", "4.999n", "--checkpoint", "mid.chk"],
        "first.json",
    );
    loaded(&prefix, "SRC", 0.4, &[(0, "zero")], 4999);
    loaded(&prefix, "DST", 0.0, &[(0, "zero")], 4999);
    for name in ["RAW_SEEN", "RAW_RISE", "RAW_FALL", "SEEN", "RISE", "FALL"] {
        events(&prefix, name, &[(0, "zero")]);
    }
    for (doc, start) in [
        (run(&dir, &[], "all.json"), 0),
        (run(&dir, &["--resume", "mid.chk"], "last.json"), 4999),
    ] {
        let low = (start, "zero");
        loaded(
            &doc,
            "SRC",
            0.4,
            &[
                low,
                (5000, "unknown"),
                (10000, "one"),
                (15000, "high_z"),
                (20000, "zero"),
            ],
            25000,
        );
        let dst = &[low, (10000, "one"), (15000, "zero")];
        loaded(&doc, "DST", 0.0, dst, 25000);
        events(
            &doc,
            "RAW_SEEN",
            &[
                low,
                (5000, "one"),
                (10000, "zero"),
                (15000, "one"),
                (20000, "zero"),
            ],
        );
        events(&doc, "RAW_RISE", &[low, (5000, "one"), (10000, "zero")]);
        events(&doc, "RAW_FALL", &[low, (15000, "one"), (20000, "zero")]);
        events(&doc, "SEEN", dst);
        events(&doc, "RISE", &[low, (10000, "one")]);
        events(&doc, "FALL", &[low, (15000, "one")]);
    }
}
