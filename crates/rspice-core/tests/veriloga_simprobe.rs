//! `$simprobe` (Verilog-AMS LRM 2.4 section 9.16): a module reads what another
//! instance of the design reports.

#![cfg(feature = "veriloga")]

use rspice_core::config::{HdlOutputCollector, HdlStream};
use rspice_core::{Engine, Netlist, NoAbort};
use std::path::PathBuf;
use std::sync::Arc;

/// A deck and its module file, in a directory of their own.
struct Bench {
    directory: PathBuf,
    netlist: Netlist,
}

impl Bench {
    fn new(name: &str, modules: &str, deck: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("rspice_va_simprobe_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("m.va"),
            format!("`include \"disciplines.vams\"\n{modules}"),
        )
        .unwrap();
        let path = directory.join("deck.cir");
        std::fs::write(&path, format!("* probe\n.hdl \"m.va\"\n{deck}.end\n")).unwrap();
        let netlist = Netlist::parse_file(&path).unwrap();
        Self { directory, netlist }
    }

    /// Run `run`, and return what the modules printed, line by line.
    fn printed<T>(
        &self,
        run: impl FnOnce(&Engine, &Netlist) -> Result<T, rspice_core::SimulationError>,
    ) -> Result<(T, Vec<String>), String> {
        let collector = Arc::new(HdlOutputCollector::new());
        let mut config = rspice_core::SimulationConfig::default();
        config.hdl.output = Some(collector.clone());
        config.hdl.deck_directory = Some(self.directory.clone());
        let result = run(&Engine::new(config), &self.netlist).map_err(|error| error.to_string())?;
        let lines = collector
            .take()
            .into_iter()
            .filter(|record| record.stream == HdlStream::Stdout)
            .map(|record| record.text.trim_end().to_owned())
            .collect();
        Ok((result, lines))
    }

    fn operating_point(&self) -> Result<Vec<String>, String> {
        self.printed(|engine, netlist| engine.run_dc_op(netlist))
            .map(|(_, lines)| lines)
    }
}

/// The numbers of each printed line.
fn numbers(lines: &[String]) -> Vec<Vec<f64>> {
    lines
        .iter()
        .map(|line| {
            line.split_whitespace()
                .map(|word| word.parse().unwrap_or_else(|_| panic!("{line}")))
                .collect()
        })
        .collect()
}

fn close(found: f64, expected: f64) {
    assert!(
        (found - expected).abs() <= 1e-6 * expected.abs().max(1e-12),
        "{found} is not {expected}"
    );
}

/// A module that prints what each of `calls` returns.
fn reader(name: &str, calls: &[&str]) -> String {
    let format = vec!["%.12g"; calls.len()].join(" ");
    format!(
        "module {name}(p, n); inout p, n; electrical p, n;\nanalog begin\n\
         I(p, n) <+ V(p, n) / 1k;\n$strobe(\"{format}\", {});\nend\nendmodule\n",
        calls.join(", ")
    )
}

/// The value is the operating point's own, whether the instance comes before
/// or after the module that reads it, and the module prints it once.
#[test]
fn an_operating_point_reads_devices_and_modules_at_that_point() {
    // 1 V across 2k is 0.5 mA and 0.5 mW. Three copies of 1k take 3 mA more
    // from the source. The other module's variable is 2 * V(a), and its port
    // takes V(a) / 4k.
    let modules = reader(
        "watch",
        &[
            "$simprobe(\"r1\", \"i\")",
            "$simprobe(\"r1\", \"p\")",
            "$simprobe(\"R1\", \"r\")",
            "$simprobe(\"v1\", \"i\", -7.0)",
            "$simprobe(\"x2\", \"twice\")",
            "$simprobe(\"x2\", \"p\")",
            "$simprobe(\"x2\", \"i\")",
            "$simprobe(\"r9\", \"i\", -7.0)",
            "$simprobe(\"r1\", \"gm\", -8.0)",
        ],
    ) + "module other(p, n); inout p, n; electrical p, n; real twice;\n\
         analog begin twice = 2 * V(p, n); I(p, n) <+ V(p, n) / 4k; end\nendmodule\n";
    for deck in [
        "v1 a 0 1\nr1 a 0 2k\nx1 a 0 watch m=3\nx2 a 0 other\n",
        "x1 a 0 watch m=3\nx2 a 0 other\nr1 a 0 2k\nv1 a 0 1\n",
    ] {
        let lines = Bench::new("point", &modules, deck)
            .operating_point()
            .unwrap();
        let [values] = &numbers(&lines)[..] else {
            panic!("{lines:?}");
        };
        let source = -(0.5e-3 + 3e-3 + 0.25e-3);
        for (found, expected) in values.iter().zip([
            0.5e-3, 0.5e-3, 2e3, source, 2.0, 0.25e-3, 0.25e-3, -7.0, -8.0,
        ]) {
            close(*found, expected);
        }
        assert_eq!(values.len(), 9);
    }
}

/// A module inside a subcircuit reads the instance beside it before one of the
/// same name at the top, a module of its own before the top too, and the top
/// when it asks for it.
#[test]
fn a_name_is_looked_for_beside_the_module_then_inside_it_then_from_the_top() {
    let modules = "module leaf(p, n); inout p, n; electrical p, n; parameter real k = 1; real v;\n\
         analog begin v = k * V(p, n); I(p, n) <+ V(p, n) / 1k; end\nendmodule\n\
         module watch(p, n); inout p, n; electrical p, n;\n\
         leaf #(.k(5)) own(p, n); eye look(p, n);\n\
         analog $strobe(\"%.12g %.12g %.12g %.12g %.12g\", $simprobe(\"r1\", \"i\"),\n\
         $simprobe(\"$root.r1\", \"i\"), $simprobe(\"xs.r1\", \"i\"), $simprobe(\"own\", \"v\"),\n\
         $simprobe(\"r2\", \"i\"));\nendmodule\n\
         module eye(p, n); inout p, n; electrical p, n;\n\
         analog $strobe(\"%.12g\", $simprobe(\"own\", \"v\"));\nendmodule\n";
    let deck = "v1 a 0 1\nr1 a 0 1k\nr2 a 0 4k\nxs a pack\n\
                .subckt pack a\nr1 a 0 2k\nxw a 0 watch\n.ends\n";
    let mut lines = Bench::new("order", modules, deck)
        .operating_point()
        .unwrap();
    lines.sort_by_key(String::len);
    let values = numbers(&lines);
    assert_eq!(values.len(), 2, "{lines:?}");
    // The module beside `own` inside the same module finds it there.
    close(values[0][0], 5.0);
    for (found, expected) in values[1].iter().zip([0.5e-3, 1e-3, 0.5e-3, 5.0, 0.25e-3]) {
        close(*found, expected);
    }
}

/// The standard's own example: a module of SPICE transistors with a monitor
/// that stops the run when one of them carries more than a limit.
#[test]
fn a_monitor_reads_the_transistor_beside_it() {
    let modules = "module monitor; parameter string inst = \"mn\"; parameter string quant = \"id\";\n\
         parameter real threshold = 1; real probed;\n\
         analog begin probed = $simprobe(inst, quant);\n\
         $strobe(\"%.12g %.12g %0d\", probed, $simprobe(inst, \"gm\"), probed > threshold); end\nendmodule\n\
         module top(d, g, s); inout d, g, s; electrical d, g, s;\n\
         mos #(.w(10u), .l(1u)) mn(d, g, s, s);\n\
         monitor #(.inst(\"mn\"), .quant(\"id\"), .threshold(4.0e-3)) amonitor();\nendmodule\n";
    // Level 1 without channel-length modulation: kp/2 * W/L * (vgs - vt)^2
    // = 1e-4 / 2 * 10 * 2^2 = 2 mA, and gm = kp * W/L * (vgs - vt) = 2 mS.
    let deck = "vd d 0 5\nvg g 0 3\nx1 d g 0 top\n.model mos nmos(level=1 vto=1 kp=1e-4)\n";
    let lines = Bench::new("monitor", modules, deck)
        .operating_point()
        .unwrap();
    let values = numbers(&lines);
    assert_eq!(values.len(), 1, "{lines:?}");
    close(values[0][0], 2e-3);
    close(values[0][1], 2e-3);
    assert_eq!(values[0][2], 0.0);
}

/// A module that feeds back what it reads is solved until the two agree, and
/// one that has no such point is refused by the name of its call.
#[test]
fn a_value_that_feeds_back_settles_or_is_refused() {
    let modules = "module back(a); inout a; electrical a; parameter real k = 0.5;\n\
         analog begin I(a) <+ k * $simprobe(\"r1\", \"i\");\n\
         $strobe(\"%.12g %.12g\", $simprobe(\"r1\", \"i\"), V(a)); end\nendmodule\n";
    // 1 mA = i + k * i.
    for k in [0.5, -0.9] {
        let deck = format!("i1 0 a 1m\nr1 a 0 1k\nx1 a back k={k}\n");
        let lines = Bench::new("feedback", modules, &deck)
            .operating_point()
            .unwrap();
        let values = numbers(&lines);
        assert_eq!(values.len(), 1, "{lines:?}");
        let expected = 1e-3 / (1.0 + k);
        for found in [values[0][0], values[0][1] / 1e3] {
            assert!((found / expected - 1.0).abs() < 2e-3, "{found} {expected}");
        }
    }
    let deck = "i1 0 a 1m\nr1 a 0 1k\nx1 a back k=2\n";
    let error = Bench::new("runaway", modules, deck)
        .operating_point()
        .unwrap_err();
    assert!(error.contains("$simprobe(\"r1\", \"i\")"), "{error}");
    assert!(error.contains("feeds back on itself"), "{error}");
}

/// Two modules that read each other: x = 1 + y / 2 and y = 2 + x / 4 meet at
/// x = 16/7 and y = 18/7.
#[test]
fn two_modules_read_each_other() {
    let modules = "module one(p); inout p; electrical p; real v; parameter string other = \"\";\n\
         parameter real c = 1, k = 0.5;\n\
         analog begin v = c + k * $simprobe(other, \"v\"); I(p) <+ V(p) / 1k;\n\
         $strobe(\"%.12g\", v); end\nendmodule\n";
    let deck = "v1 a 0 1\nx1 a one other=\"x2\"\nx2 a one other=\"x1\" c=2 k=0.25\n";
    let lines = Bench::new("pair", modules, deck).operating_point().unwrap();
    let values = numbers(&lines);
    assert_eq!(values.len(), 2, "{lines:?}");
    for (found, expected) in values.iter().zip([16.0 / 7.0, 18.0 / 7.0]) {
        assert!((found[0] / expected - 1.0).abs() < 1e-3, "{lines:?}");
    }
}

/// Every point of a sweep reads its own value.
#[test]
fn a_sweep_reads_each_points_own_value() {
    let modules = reader("watch", &["V(p, n)", "$simprobe(\"r1\", \"i\")"]);
    let deck = "v1 a 0 0\nr1 a 0 2k\nx1 a 0 watch\n";
    let (_, lines) = Bench::new("sweep", &modules, deck)
        .printed(|engine, netlist| engine.run_dc_sweep(netlist, "v1", -1.0, 1.0, 0.5))
        .unwrap();
    let values = numbers(&lines);
    assert_eq!(values.len(), 5, "{lines:?}");
    for (index, point) in values.iter().enumerate() {
        let voltage = -1.0 + 0.5 * index as f64;
        close(point[0], voltage);
        close(point[1], voltage / 2e3);
    }
}

/// During a transient the value is that of the accepted point before, a
/// charge current and a module's variable included, and the operating point's
/// at time zero.
#[test]
fn a_transient_reads_the_last_accepted_point() {
    let modules = "module other(p); inout p; electrical p; real seen;\n\
         analog begin seen = 3 * V(p); I(p) <+ V(p) / 1k; end\nendmodule\n\
         module watch(p, c); inout p, c; electrical p, c; real i, q, v;\n\
         analog begin i = $simprobe(\"r1\", \"i\"); q = $simprobe(\"c1\", \"i\");\n\
         v = $simprobe(\"x2\", \"seen\"); I(p) <+ V(p) / 1k;\n\
         $strobe(\"%.15g %.15g %.15g %.15g %.15g\", $abstime, V(p), i, q, v); end\nendmodule\n";
    let deck = "v1 a 0 pwl(0 1 1u 2 2u 2)\nr1 a 0 2k\nc1 a 0 1n\nx2 a other\nx1 a 0 watch\n";
    let bench = Bench::new("transient", modules, deck);
    let (_, lines) = bench
        .printed(|engine, netlist| engine.run_tran(netlist, 2e-6, 5e-8))
        .unwrap();
    let values = numbers(&lines);
    assert!(values.len() > 20, "{lines:?}");
    close(values[0][2], 0.5e-3);
    close(values[0][4], 3.0);
    for pair in values.windows(2) {
        let ([before, voltage, ..], now) = (&pair[0][..], &pair[1]) else {
            panic!("{lines:?}");
        };
        close(now[2], voltage / 2e3);
        close(now[4], 3.0 * voltage);
        // 1 V per microsecond into 1 nF is 1 mA, until the ramp ends.
        if *before > 1e-7 && *before < 0.95e-6 {
            assert!((now[3] / 1e-3 - 1.0).abs() < 1e-3, "{now:?}");
        }
    }

    // A run resumed from its middle reads what the run that went through does.
    let step = 5e-8;
    let (saved, first) = bench
        .printed(|engine, netlist| {
            engine.run_tran_checkpointed_with_abort(netlist, 5e-7, step, &NoAbort)
        })
        .unwrap();
    let saved = saved.1.into_checkpoint().unwrap();
    let saved = rspice_core::engine::TransientCheckpoint::from_text(&saved.to_text()).unwrap();
    let (_, rest) = bench
        .printed(|engine, netlist| {
            engine.run_tran_resume_with_abort(netlist, &saved, 2e-6, step, &NoAbort)
        })
        .unwrap();
    let (first, rest) = (numbers(&first), numbers(&rest));
    let last = first.last().unwrap();
    let next = rest.iter().find(|line| line[0] > last[0]).unwrap();
    close(next[2], last[1] / 2e3);
    close(next[4], 3.0 * last[1]);
}

/// A module with digital parts reads other instances as one without does.
#[test]
fn a_module_with_digital_parts_reads_the_last_accepted_point() {
    let modules = "module watch(p); inout p; electrical p; reg q; integer n;\n\
         initial begin q = 0; n = 0; end\nalways @(posedge q) n = n + 1;\n\
         analog begin I(p) <+ V(p) / 1k;\n\
         $strobe(\"%.15g %.15g\", V(p), $simprobe(\"r1\", \"i\")); end\nendmodule\n";
    let deck = "v1 a 0 pwl(0 1 1u 2)\nr1 a 0 2k\nx1 a watch\n";
    let (_, lines) = Bench::new("digital", modules, deck)
        .printed(|engine, netlist| engine.run_tran(netlist, 1e-6, 5e-8))
        .unwrap();
    let values = numbers(&lines);
    assert!(values.len() > 10, "{lines:?}");
    close(values[0][1], 0.5e-3);
    for pair in values.windows(2) {
        close(pair[1][1], pair[0][0] / 2e3);
    }
}

/// A device whose model card names a built-in module is read like the
/// others: 1 V across 1k.
#[cfg(feature = "veriloga-model-r2-cmc")]
#[test]
fn a_probe_reads_a_built_in_module() {
    let modules = reader(
        "watch",
        &[
            "$simprobe(\"r1\", \"i\")",
            "$simprobe(\"x2\", \"in2\")",
            "$simprobe(\"x2\", \"wrong\", -7.0)",
        ],
    );
    let deck = "v1 a 0 1\nr1 a 0 rmod 1k\nx2 a 0 r2_cmc r=1k\nx1 a 0 watch\n.model rmod r2_cmc\n";
    let lines = Bench::new("built_in", &modules, deck)
        .operating_point()
        .unwrap();
    let values = numbers(&lines);
    assert_eq!(values.len(), 1, "{lines:?}");
    for (found, expected) in values[0].iter().zip([1e-3, -1e-3, -7.0]) {
        assert!((found / expected - 1.0).abs() < 1e-5, "{lines:?}");
    }
}

/// Without an operating point there is no earlier value at time zero, so the
/// first point reads zero and the next what time zero recorded.
#[test]
fn a_run_without_an_operating_point_starts_from_zero() {
    let modules = "module watch(p); inout p; electrical p;\n\
         analog begin I(p) <+ V(p) / 1k;\n\
         $strobe(\"%.15g %.15g %.15g\", $abstime, V(p), $simprobe(\"r1\", \"r\") * $simprobe(\"r1\", \"i\")); end\n\
         endmodule\n";
    let deck = "c1 a 0 1u ic=2\nr1 a 0 1k\nx1 a watch\n.tran 1u 20u uic\n";
    let (_, lines) = Bench::new("uic", modules, deck)
        .printed(|engine, netlist| engine.run_tran(netlist, 2e-5, 1e-6))
        .unwrap();
    let values = numbers(&lines);
    assert_eq!(values[0][2], 0.0, "{lines:?}");
    for pair in values.windows(2) {
        assert!((pair[1][2] - pair[0][1]).abs() < 1e-3, "{pair:?}");
    }
}

/// A small-signal run starts from the settled operating point, and what a call
/// returns does not follow the signal.
#[test]
fn a_small_signal_run_holds_the_operating_points_value() {
    let modules = "module gain(p, o); inout p, o; electrical p, o;\n\
         analog I(o) <+ -$simprobe(\"r1\", \"i\") * V(p);\nendmodule\n";
    // The gain into 1 Ohm is i(r1) = 3 V / 1k at the point: 3 mV for 1 V.
    let deck = "v1 a 0 dc 3 ac 1\nr1 a 0 1k\nx1 a o gain\nro o 0 1\n";
    let (result, _) = Bench::new("ac", modules, deck)
        .printed(|engine, netlist| engine.run_ac(netlist, &[1e3]))
        .unwrap();
    let out = result[0]
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("o"))
        .unwrap();
    close(result[0].voltages[out].norm(), 3e-3);
}

/// A name that is not there, without a default, stops the run before it
/// solves, and says what there is.
#[test]
fn a_missing_name_without_a_default_says_what_there_is() {
    for (call, expected) in [
        (
            "$simprobe(\"r8\", \"i\")",
            &["m.va:5", "no instance 'r8'", "did you mean 'r1'?"][..],
        ),
        (
            "$simprobe(\"r1\", \"gm\")",
            &["'r1' has no 'gm'. It has i, p and its instance parameters"][..],
        ),
        (
            "$simprobe(\"m1\", \"gmm\")",
            &["'m1' has no 'gmm'", "gm", "vth"][..],
        ),
        (
            "$simprobe(\"x2\", \"wrong\")",
            &["x2:wrong", "'x2'", "x2:p"][..],
        ),
        (
            "$simprobe(\"x2.in\", \"wrong\")",
            &["a module inside 'x2'", "deep"][..],
        ),
    ] {
        let modules = reader("watch", &[call])
            + "module other(p, n); inout p, n; electrical p, n; inner in(p, n);\n\
               analog I(p, n) <+ V(p, n) / 1k;\nendmodule\n\
               module inner(p, n); inout p, n; electrical p, n; real deep;\n\
               analog deep = V(p, n);\nendmodule\n";
        let deck = "v1 a 0 1\nr1 a 0 1k\nm1 a a 0 0 n1\nx1 a 0 watch\nx2 a 0 other\n\
                    .model n1 nmos(level=1 vto=0.5)\n";
        let error = Bench::new("missing", &modules, deck)
            .operating_point()
            .unwrap_err();
        for part in expected {
            assert!(error.contains(part), "{call}: {error}");
        }
    }
}

/// A variable picks among names the compiler knows. One that is not there
/// fails only when it is picked.
#[test]
fn a_variable_picks_the_instance() {
    let watch = |high: &str| {
        format!(
            "module watch(p); inout p; electrical p; string who;\n\
             analog begin who = (V(p) > 0.5) ? \"{high}\" : \"r2\"; I(p) <+ V(p) / 1k;\n\
             $strobe(\"%.12g\", $simprobe(who, \"i\")); end\nendmodule\n"
        )
    };
    let deck = |v: f64| format!("v1 a 0 {v}\nr1 a 0 1k\nr2 a 0 2k\nx1 a watch\n");
    let run = |high: &str, v: f64| Bench::new("variable", &watch(high), &deck(v)).operating_point();
    close(numbers(&run("r1", 1.0).unwrap())[0][0], 1e-3);
    close(numbers(&run("r1", 0.25).unwrap())[0][0], 0.125e-3);
    close(numbers(&run("r7", 0.25).unwrap())[0][0], 0.125e-3);
    let error = run("r7", 1.0).unwrap_err();
    assert!(error.contains("\"r7\""), "{error}");
}

/// A periodic solution has no point before, so these analyses refuse the
/// circuit and say which call is in the way, whatever else the module does.
#[test]
fn periodic_analyses_refuse_the_call() {
    let printing = reader("watch", &["$abstime", "$simprobe(\"r1\", \"i\")"]);
    let silent = "module watch(p, n); inout p, n; electrical p, n;\n\
         analog I(p, n) <+ $simprobe(\"r1\", \"i\");\nendmodule\n";
    for modules in [printing.as_str(), silent] {
        let bench = Bench::new(
            "periodic",
            modules,
            "v1 a 0 sin(0 1 1meg)\nr1 a 0 1k\nx1 a 0 watch\n",
        );
        let pss = bench.printed(|engine, netlist| {
            engine
                .run_pss(netlist, rspice_core::analysis::PssConfig::new(1e6))
                .map(|_| ())
        });
        let hb = bench.printed(|engine, netlist| {
            engine
                .run_hb(netlist, rspice_core::analysis::HbConfig::new(1e6))
                .map(|_| ())
        });
        let qpss = bench.printed(|engine, netlist| {
            let tones = vec![1e6, std::f64::consts::SQRT_2 * 1e6];
            engine
                .run_qpss(
                    netlist,
                    rspice_core::engine::QpssConfig::new(tones, vec![1, 1]),
                )
                .map(|_| ())
        });
        let envelope = bench.printed(|engine, netlist| {
            engine
                .run_hb_envelope_continuation_state_with_abort(
                    netlist,
                    rspice_core::analysis::HbConfig::new(1e6),
                    &[],
                    &NoAbort,
                )
                .map(|_| ())
        });
        for outcome in [pss, hb, qpss, envelope] {
            let error = outcome.unwrap_err();
            assert!(error.contains("$simprobe(\"r1\", \"i\")"), "{error}");
            assert!(error.contains("the point before"), "{error}");
        }
    }
}
