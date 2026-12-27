//! C7 open-drain bus. Run with `cargo test -p rspice-cli --test hdl_run -- i2c --include-ignored`.
use super::{Command, Path, Value, common, fs, run_logged};
use std::env;

fn corpus(file: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mixed-corpus/c07-i2c");
    fs::read_to_string(root.join(file))
        .unwrap()
        .replace("\r\n", "\n")
}

fn controller(variant: &str) -> &'static str {
    if variant == "tasks" {
        "i2c_ctrl_tasks"
    } else {
        "i2c_ctrl"
    }
}

// Reuse the C7 scripts verbatim. Type the nets and storage, then tap each
// pre-resolution driver so a release cannot be mistaken for an active high.
fn stage(dir: &Path, variant: &str) {
    for (name, taps) in [
        (
            controller(variant),
            r#"
  assign scl = clock;
  assign sda = data;
  always @(data) $display("DATA 0 %0t %b", $realtime, data);
  always @(clock) $display("CLOCK %0t %b", $realtime, clock);
  always @(posedge scl) $display("UP %0t %b", $realtime, scl);
  always @(negedge scl) $display("DOWN %0t %b", $realtime, scl);
endmodule"#,
        ),
        (
            "i2c_dev",
            r#"
  assign sda = data;
  always @(data) $display("DATA %0d %0t %b", ADDR, $realtime, data);
endmodule"#,
        ),
    ] {
        let src = corpus(&format!("net/{name}.v"));
        let typed = src
            .replace("inout ", "inout wire logic ")
            .replace("input scl;", "input wire logic scl;")
            .replace("reg ", "logic ")
            .replace("input [7:0]", "input logic [7:0]")
            .replace("assign sda =", "wire logic data =")
            .replace("assign scl =", "wire logic clock =")
            .replace("endmodule", taps);
        fs::write(dir.join(format!("{name}.v")), src).unwrap();
        fs::write(dir.join(format!("{name}.sv")), typed).unwrap();
    }
    fs::write(dir.join("bus.cir"), corpus("net/bus.cir")).unwrap();
    let deck = corpus(&format!("deck/{variant}.tran.cir"))
        .replace("../net/", "")
        .replace(".v\"", ".sv\"");
    fs::write(dir.join("test.cir"), deck).unwrap();
}

type Trace = Vec<(f64, char)>; // ns, state after transition (omit initial value)

// Absolute controller changes, quarter-period slots. SDA goes low on each
// START, hands off during ACK and read slots, then releases on STOP.
const CTRL: &[u32] = &[
    10000, 27500, 37500, 47500, 57500, 67500, 77500, 97500, // 54
    127500, 157500, 167500, 177500, 197500, 205000, // C5, stop
    215000, 232500, 242500, 252500, 262500, 272500, 282500, 292500, 402500,
    410000, // 55, read, NACK, stop
    420000, 437500, 457500, 477500, 497500, 507500, 517500, 525000, // 66, stop
];
// Target at 0x2a, three ACKs then C5. Each change is on a falling SCL.
const DEV: &[u32] = &[
    95000, 105000, 185000, 195000, 300000, 310000, 330000, 360000, 370000, 380000,
];
const VOL: f64 = 3.3 * 20. / 2220.;
const TAU: f64 = 2200. * 0.2; // 2.2 kOhm, 200 pF, ns

fn delay(rise: bool, v: f64) -> f64 {
    if rise {
        TAU * ((3.3 - VOL) / (3.3 - v)).ln()
    } else {
        TAU * 20. / 2220. * ((3.3 - VOL) / (v - VOL)).ln()
    }
}

fn alternating(times: &[u32], delay: f64) -> Trace {
    times
        .iter()
        .enumerate()
        .map(|(i, &t)| (f64::from(t) + delay, if i % 2 == 0 { '0' } else { '1' }))
        .collect()
}

fn clock() -> Trace {
    // Two 18-bit transfers, one 9-bit transfer and one clock per STOP.
    [(15000, 19), (220000, 19), (425000, 10)]
        .into_iter()
        .flat_map(|(start, n)| {
            (0..n).flat_map(move |i| {
                let fall = f64::from(start + 10000 * i);
                [(fall, '0'), (fall + 5000., '1')]
            })
        })
        .collect()
}

fn data(target: bool, lag: f64) -> Trace {
    let mut line = alternating(CTRL, 0.);
    if target {
        // 54 ends low. The first ACK overlaps this bit, masking both the
        // target assertion at 95 us and controller release at 97.5 us.
        line.retain(|&(t, _)| t != 97500.);
        line.extend_from_slice(&alternating(DEV, lag)[1..]);
        line.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    line
}

// SDA on each rising SCL, including the low bit on each STOP clock.
const CODES: &str = concat!(
    "0101010001100010100", // 54 ACK, C5 ACK, STOP
    "0101010101100010110", // 55 ACK, C5 NACK, STOP
    "0110011010",          // 66 NACK, STOP
);

fn bits(scl: &Trace, sda: &Trace) -> String {
    scl.iter()
        .filter(|&&(_, v)| v == '1')
        .map(|&(t, _)| {
            let i = sda.partition_point(|&(td, _)| td < t);
            if i == 0 { '1' } else { sda[i - 1].1 }
        })
        .collect()
}

fn logged(log: &str, prefix: &str) -> Trace {
    log.lines()
        .filter_map(|line| line.strip_prefix(prefix))
        .filter_map(|pair| {
            let (time, value) = pair.split_once(' ').unwrap();
            let ps = time.parse::<u64>().unwrap();
            assert_eq!(value.len(), 1);
            if ps == 0 {
                let initial = if prefix.starts_with("DATA ") || matches!(prefix, "CLOCK " | "BUS ")
                {
                    "z"
                } else {
                    "1"
                };
                assert_eq!(value, initial, "{prefix} startup");
                return None;
            }
            Some((ps as f64 / 1000., value.chars().next().unwrap()))
        })
        .collect()
}

fn digital(doc: &Value, name: &str) -> Trace {
    let all = doc["payload"]["digitalTraces"].as_array().unwrap();
    let mut found = all.iter().filter(|t| t["nodeName"] == name);
    let trace = found.next().unwrap_or_else(|| panic!("missing {name}"));
    assert!(found.next().is_none(), "duplicate {name}");
    let points = trace["points"].as_array().unwrap();
    assert_eq!(points[0]["time"].as_f64(), Some(0.));
    assert_eq!(points[0]["state"], "one");
    points[1..]
        .iter()
        .map(|p| {
            (
                1e9 * p["time"].as_f64().unwrap(),
                match p["state"].as_str() {
                    Some("one") => '1',
                    Some("zero") => '0',
                    Some("unknown") => 'x',
                    _ => panic!("{p:?}"),
                },
            )
        })
        .collect()
}

fn check(name: &str, got: &Trace, want: &Trace) {
    assert_eq!(got.len(), want.len(), "{name} {got:?}");
    for (&(t, v), &(time, value)) in got.iter().zip(want) {
        assert!(
            (t - time).abs() <= 0.00101 && v == value,
            "{name} {t} ns = {v}, wanted {time} ns = {value}"
        );
    }
}

fn drives(log: &str, target: bool, lag: f64) {
    for (name, mut want) in [
        ("CLOCK ", clock()),
        ("DATA 0 ", alternating(CTRL, 0.)),
        (
            "DATA 42 ",
            if target {
                alternating(DEV, lag)
            } else {
                vec![]
            },
        ),
        ("DATA 81 ", vec![]),
    ] {
        for (_, v) in &mut want {
            if *v == '1' {
                *v = 'z';
            }
        }
        let got = logged(log, name);
        // Only the target sees the physical SCL delay. Allow 0.5 ns of
        // solver tolerance there, consistent with C7's falling-edge budget.
        if name == "DATA 42 " && lag > 0. {
            assert!(within(&got, &want, 0.5, 0.5), "{name} {got:?}");
        } else {
            check(name, &got, &want);
        }
    }
}

fn within(got: &Trace, want: &Trace, rise: f64, fall: f64) -> bool {
    got.len() == want.len()
        && got.iter().zip(want).all(|(&(t, v), &(time, value))| {
            v == value && (t - time).abs() <= if v == '1' { rise } else { fall }
        })
}

fn samples(doc: &Value, name: &str, stop: f64) -> Vec<(f64, f64)> {
    let times = doc["axes"][0]["values"]["values"].as_array().unwrap();
    let signal = doc["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["descriptor"]["canonicalName"] == name)
        .unwrap();
    let volts = signal["values"]["samples"].as_array().unwrap();
    assert_eq!(times.len(), volts.len());
    let pairs: Vec<_> = times
        .iter()
        .zip(volts)
        .map(|(t, v)| (t.as_f64().unwrap() * 1e9, v.as_f64().unwrap()))
        .collect();
    assert_eq!(pairs[0].0, 0.);
    assert!((pairs.last().unwrap().0 - stop).abs() < 0.001);
    assert!(pairs.windows(2).all(|w| w[0].0 <= w[1].0));
    pairs
}

fn crossing(wave: &[(f64, f64)], v: f64) -> Trace {
    wave.windows(2)
        .filter_map(|pair| {
            let (t0, a) = pair[0];
            let (t1, b) = pair[1];
            ((a < v) != (b < v)).then(|| {
                (
                    t0 + (t1 - t0) * (v - a) / (b - a),
                    if b > a { '1' } else { '0' },
                )
            })
        })
        .collect()
}

fn expected(edges: &Trace, v: f64, extra: f64) -> Trace {
    edges
        .iter()
        .map(|&(t, state)| (t + delay(state == '1', v) + extra, state))
        .collect()
}

// The observer follows the 50% crossing after its 1 ns propagation delay.
fn accepts(adc: &Trace, edges: &Trace) -> bool {
    within(
        adc,
        &expected(edges, 1.65, 1.),
        0.02 * delay(true, 1.65),
        0.5,
    )
}

fn line(doc: &Value, name: &str, edges: &Trace, fast: bool) -> Trace {
    let wave = samples(doc, &format!("v({})", name.to_lowercase()), 540000.);
    let [low, mid, high] = [0.99, 1.65, 2.31].map(|level| {
        let found = crossing(&wave, level);
        let want = expected(edges, level, 0.);
        assert!(
            within(&found, &want, 0.02 * delay(true, level), 0.5),
            "{name} {level} V: {found:?} expected {want:?}"
        );
        found
    });
    let obs = format!("{name}_D");
    let adc = mid.iter().map(|&(t, x)| (t + 1., x)).collect();
    let observed = digital(doc, &obs);
    check(&obs, &observed, &adc);
    assert!(accepts(&observed, edges), "{obs}");
    // The finite-timeout rule enters X 1 ns after crossing into the band.
    // A rising signal triggers both 0->X and X->1 (likewise on a fall).
    let rx = if fast {
        low.iter()
            .zip(high)
            .flat_map(|(&(l, v), (h, _))| [(l.min(h) + 1., 'x'), (l.max(h), v)])
            .collect()
    } else {
        mid
    };
    for dev in ["XCTRL", "XDEV2A", "XDEV51"] {
        let net = format!("{dev}.{name}__EVENT_0");
        check(&net, &digital(doc, &net), &rx);
    }
    rx
}

fn external(dir: &Path, tool: &str, args: &[&str]) -> String {
    let name = format!("RSPICE_{}_EXE", tool.to_uppercase());
    let program =
        env::var_os(&name).unwrap_or_else(|| format!("{tool}{}", env::consts::EXE_SUFFIX).into());
    let out = Command::new(program)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{tool} is required (set {name}): {e}"));
    common::passed(&out);
    String::from_utf8(out.stdout).unwrap()
}

fn twin(dir: &Path, variant: &str) {
    fs::write(
        dir.join("tb.v"),
        corpus(&format!("oracle/{variant}.o3/tb.v")),
    )
    .unwrap();
    fs::write(
        dir.join("probe.v"),
        r#"`timescale 1ns/1ps
module probe;
  always @(tb.sda_d) $display("SDA %0t %b", $realtime, tb.sda_d);
  always @(tb.scl_d) $display("SCL %0t %b", $realtime, tb.scl_d);
endmodule"#,
    )
    .unwrap();
    let base = controller(variant);
    for ext in ["v", "sv"] {
        let binary = format!("{ext}.vvp");
        external(
            dir,
            "iverilog",
            &[
                "-g2012",
                "-s",
                "tb",
                "-s",
                "probe",
                "-o",
                &binary,
                "probe.v",
                "tb.v",
                &format!("{base}.{ext}"),
                &format!("i2c_dev.{ext}"),
            ],
        );
        let log = external(dir, "vvp", &[&binary]);
        let (scl, sda) = (logged(&log, "SCL "), logged(&log, "SDA "));
        check("Icarus SCL", &scl, &clock());
        check("Icarus SDA", &sda, &data(true, 0.));
        assert_eq!(bits(&scl, &sda), CODES);
        if ext == "sv" {
            drives(&log, true, 0.);
        }
    }
}

#[test]
#[ignore = "C7 protocol and RC transient with mandatory live Icarus twins"]
fn flat_and_tasks_match_all_bus_edges() {
    for variant in ["flat", "tasks"] {
        let dir = common::test_dir("i2c");
        stage(&dir, variant);
        twin(&dir, variant);
        let (doc, log) = run_logged(&dir, &[], "tran.json");
        let lag = delay(false, 1.65);
        drives(&log, true, lag);
        line(&doc, "SCL", &clock(), false);
        line(&doc, "SDA", &data(true, lag), false);
        assert_eq!(
            bits(&digital(&doc, "SCL_D"), &digital(&doc, "SDA_D")),
            CODES
        );
    }
}

#[test]
#[ignore = "C7 finite X timeout on a 440 ns pull-up"]
fn finite_timeout_triggers_both_edges_of_the_unknown_band() {
    let dir = common::test_dir("i2c");
    stage(&dir, "set");
    let (doc, log) = run_logged(&dir, &[], "tran.json");
    // Two device edges per transition prevent a valid address decode.
    // The controller still runs its complete script, with no target drives.
    drives(&log, false, 0.);
    line(&doc, "SDA", &data(false, 0.), true);
    let scl = line(&doc, "SCL", &clock(), true);
    for (i, prefix) in ["DOWN ", "UP "].into_iter().enumerate() {
        let want = scl
            .chunks_exact(2)
            .skip(i)
            .step_by(2)
            .flatten()
            .copied()
            .collect();
        check(prefix, &logged(&log, prefix), &want);
    }
}

#[test]
#[ignore = "C7 missing and displaced ACK, late release, surplus clock"]
fn faults_are_rejected_even_after_return_to_idle() {
    let lag = delay(false, 1.65);
    const ACK: &str = "mem = shift;\n          sda_oe = matched;";
    const RELEASE: &str = "phase = 2'd2;\n          sda_oe";
    const STOP: &str = "send_byte(8'h66);\n    stop_condition;";
    enum Fault {
        OmitAck,
        ShiftAck,
        LateRelease,
        Clock,
    }
    use Fault::*;
    for fault in [OmitAck, ShiftAck, LateRelease, Clock] {
        let mut bad_clock = clock();
        let mut bad_data = data(true, lag);
        let (file, from, to) = match fault {
            OmitAck | ShiftAck => {
                let i = bad_data
                    .iter()
                    .position(|&(t, _)| t == 185000. + lag)
                    .unwrap();
                let change = if matches!(fault, OmitAck) {
                    bad_data.drain(i..i + 2);
                    ACK.replace("matched", "0")
                } else {
                    bad_data[i].0 += 1000.;
                    ACK.replace("sda_oe", "#1000 sda_oe")
                };
                ("i2c_dev.sv", ACK, change)
            }
            LateRelease => {
                bad_data
                    .iter_mut()
                    .find(|(t, _)| *t == 105000. + lag)
                    .unwrap()
                    .0 += 1000.;
                (
                    "i2c_dev.sv",
                    RELEASE,
                    RELEASE.replace("sda_oe", "#1000 sda_oe"),
                )
            }
            Clock => {
                bad_clock.extend([(526000., '0'), (528000., '1')]);
                (
                    "i2c_ctrl_tasks.sv",
                    STOP,
                    format!("{STOP}\n    #1000 scl_oe = 1; #2000 scl_oe = 0;"),
                )
            }
        };
        let dir = common::test_dir("i2c");
        stage(&dir, "tasks");
        let src = fs::read_to_string(dir.join(file)).unwrap();
        assert_eq!(src.matches(from).count(), 1);
        fs::write(dir.join(file), src.replace(from, &to)).unwrap();
        let (doc, _) = run_logged(&dir, &[], "tran.json");
        let (scl, sda) = (digital(&doc, "SCL_D"), digital(&doc, "SDA_D"));
        for events in [&scl, &sda] {
            assert_eq!(events.last().unwrap().1, '1');
        }
        assert!(
            accepts(&scl, &bad_clock) && accepts(&sda, &bad_data),
            "fault did not run as specified: {to}"
        );
        assert_eq!(accepts(&scl, &clock()), !matches!(fault, Clock), "{to}");
        assert_eq!(
            accepts(&sda, &data(true, lag)),
            matches!(fault, Clock),
            "{to}"
        );
        assert_eq!(
            bits(&scl, &sda) != CODES,
            matches!(fault, OmitAck | Clock),
            "{to}"
        );
    }
}

#[test]
fn conflict_on_one_resolved_net_recovers_to_z() {
    let dir = common::test_dir("i2c");
    stage(&dir, "cont");
    fs::write(
        dir.join("tb.sv"),
        r#"`timescale 1ns/1ps
module tb;
  wire logic scl, sda;
  i2c_ctrl #(.MODE(1)) ctrl(scl,sda);
  i2c_dev #(.ADDR(81),.CONTEND(1)) dev(scl,sda);
  always @(sda) $display("BUS %0t %b", $realtime, sda);
  initial begin
    #1 $display("IDLE %b", sda);
    #319999 $finish;
  end
endmodule
"#,
    )
    .unwrap();
    let out = super::super::invoke(
        &dir,
        &[
            "--isolated",
            "--top",
            "tb",
            "tb.sv",
            "i2c_ctrl.sv",
            "i2c_dev.sv",
        ],
        0,
    );
    let log = String::from_utf8(out.stdout).unwrap();
    assert!(log.lines().any(|l| l == "IDLE z"));
    assert_eq!(
        logged(&log, "BUS "),
        [
            (295000., '0'),
            (300000., 'x'),
            (310000., '0'),
            (315000., 'z')
        ]
    );
}

#[test]
#[ignore = "C7 analog contention and receiver segregation"]
fn opposed_drivers_recover_through_the_pull_up() {
    let dir = common::test_dir("i2c");
    stage(&dir, "cont");
    let (doc, log) = run_logged(&dir, &[], "tran.json");
    assert_eq!(logged(&log, "DATA 0 "), [(295000., '0'), (315000., 'z')]);
    assert_eq!(logged(&log, "DATA 81 "), [(300000., '1'), (310000., 'z')]);
    assert!(logged(&log, "DATA 42 ").is_empty());
    assert!(digital(&doc, "SCL_D").is_empty());

    let sda = samples(&doc, "v(sda)", 320000.);
    let rx = samples(&doc, "v(rx)", 320000.);
    let cont = 3.3 * (1. / 20. + 1. / 2200.) / (2. / 20. + 1. / 2200.);
    for (start, end, level) in [
        (296000., 299000., VOL),
        (302000., 308000., cont),
        (311000., 314000., VOL),
        (319000., 320000., 3.3),
    ] {
        for (wave, want) in [(&sda, level), (&rx, if level > 1.65 { 1. } else { 0. })] {
            let mut count = 0;
            for &(t, v) in wave {
                if (start..=end).contains(&t) {
                    assert!((v - want).abs() < 0.001, "{t} ns: {v} V expected {want} V");
                    count += 1;
                }
            }
            assert!(count > 0);
        }
    }
    let at = crossing(&sda, 1.65);
    let want = vec![
        (295000. + delay(false, 1.65), '0'),
        (
            300000. + TAU * 10. / 2210. * ((cont - VOL) / (cont - 1.65)).ln(),
            '1',
        ),
        (
            310000. + TAU * 20. / 2220. * ((cont - VOL) / (1.65 - VOL)).ln(),
            '0',
        ),
        (315000. + delay(true, 1.65), '1'),
    ];
    assert!(within(&at, &want, 6.1, 0.5), "{at:?}");
    for (node, extra) in [("XCTRL.SDA__EVENT_0", 0.), ("SDA_D", 1.), ("SDA_RX", 2.)] {
        let expected = at.iter().map(|&(t, v)| (t + extra, v)).collect();
        check(node, &digital(&doc, node), &expected);
    }
}
