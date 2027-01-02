//! What is inside a Verilog-A instance, read by the names Spectre reads it
//! by: `X1.di` an internal node, `X1:br_rd` a named branch's current, `X1:d`
//! a port's current and `X1:gm` a module variable, with `@X1[gm]` the same
//! variable. Each name is a column in every analysis that can answer it, and
//! one that names nothing is refused before the solve.

mod common;

use common::{TestDirectory, test_dir};

use std::process::{Command, Output};

/// A drain resistor on a named branch the module solves for, a channel
/// whose current is only contributed, and variables both described and not.
const VAVIS: &str = r#"`include "disciplines.vams"
module vavis(d, g, s);
  inout d, g, s; electrical d, g, s;
  electrical di;
  branch (d, di) br_rd;
  branch (di, s) br_ch;
  parameter real kp = 1m from (0:inf);
  parameter real vth = 0.5;
  parameter real rd = 100 from (0:inf);
  (* desc = "Drain current", units = "A" *) real ids;
  (* desc = "Transconductance", units = "S" *) real gm;
  real hidden;
  analog begin
    hidden = 2 * (V(g, s) - vth);
    if (V(g, s) > vth) begin
      ids = 0.5 * kp * (V(g, s) - vth) * (V(g, s) - vth) * tanh(V(br_ch) * 10);
      gm = kp * (V(g, s) - vth);
    end else begin
      ids = 0;
      gm = 0;
    end
    I(br_ch) <+ ids;
    V(br_rd) <+ rd * I(br_rd);
  end
endmodule
"#;

/// A charge whose derivative is a variable, so a transient's variable
/// carries the integration's history.
const VACAP: &str = r#"`include "disciplines.vams"
module vacap(p, n);
  inout p, n; electrical p, n;
  parameter real c = 1n;
  real q, iq;
  analog begin
    q = c * V(p, n);
    iq = ddt(q);
    I(p, n) <+ iq;
  end
endmodule
"#;

/// An internal node and a variable spelled alike but for case.
const VACASE: &str = r#"`include "disciplines.vams"
module vacase(d, s);
  inout d, s; electrical d, s;
  electrical gm;
  real GM;
  analog begin
    GM = 1m;
    I(d, gm) <+ GM * V(d, gm);
    I(gm, s) <+ GM * V(gm, s);
  end
endmodule
"#;

/// A variable that takes the label `iout` the port `out`'s current would
/// otherwise be read by.
const GMCELL: &str = r#"`include "disciplines.vams"
module gmcell(inp, out);
  inout inp, out; electrical inp, out;
  parameter real gm = 1m;
  (* desc = "Output current", units = "A" *) real iout;
  analog begin
    iout = 42;
    I(out) <+ -gm * V(inp);
  end
endmodule
"#;

/// A resistor between its ports, whose current `I(X1:p)` is also read by
/// its label `X1:ip`.
const VARES: &str = r#"`include "disciplines.vams"
module vares(p, n);
  inout p, n; electrical p, n;
  parameter real r = 1k;
  analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

/// A named branch the module solves a current for, in series with a
/// potential the module contributes on a branch it never names.
const VASHUNT: &str = r#"`include "disciplines.vams"
module vashunt(p, n);
  inout p, n; electrical p, n;
  electrical m;
  branch (p, m) br_r;
  parameter real r = 1k;
  analog begin
    V(br_r) <+ r * I(br_r);
    V(m, n) <+ 0.5 * V(p, n);
  end
endmodule
"#;

/// The shunt, with a variable that follows its port's voltage.
const VASHUNTV: &str = r#"`include "disciplines.vams"
module vashuntv(p, n);
  inout p, n; electrical p, n;
  electrical m;
  branch (p, m) br_r;
  parameter real r = 1k;
  real g;
  analog begin
    g = 2 * V(p, n);
    V(br_r) <+ r * I(br_r);
    V(m, n) <+ 0.5 * V(p, n);
  end
endmodule
"#;

struct Run {
    _dir: TestDirectory,
    output: Output,
    csv: String,
}

fn run(tag: &str, module: &str, deck: &str) -> Run {
    run_with(&[], tag, module, deck)
}

/// [`run`] with these further options of `rspice run`.
fn run_with(options: &[&str], tag: &str, module: &str, deck: &str) -> Run {
    let dir = test_dir(tag);
    std::fs::write(dir.join("module.va"), module).expect("write module");
    let deck_path = dir.join("input.cir");
    std::fs::write(&deck_path, deck).expect("write deck");
    let result = dir.join("result.csv");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "--quiet",
            "run",
            deck_path.to_str().expect("UTF-8 deck path"),
            "-o",
            result.to_str().expect("UTF-8 output path"),
            "-f",
            "csv",
            "--no-store",
        ])
        .args(options)
        .output()
        .expect("run rspice");
    let csv = std::fs::read_to_string(&result).unwrap_or_default();
    Run {
        _dir: dir,
        output,
        csv,
    }
}

impl Run {
    fn succeeded(&self) -> &Self {
        assert!(
            self.output.status.success(),
            "stdout: {}; stderr: {}",
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr)
        );
        self
    }

    fn header(&self) -> Vec<&str> {
        common::delimited_data_text(&self.csv, b',')
            .lines()
            .next()
            .expect("CSV header")
            .split(',')
            .collect()
    }

    /// The column headed exactly `name`.
    fn column(&self, name: &str) -> Vec<f64> {
        let header = self.header();
        let index = header
            .iter()
            .position(|column| *column == name)
            .unwrap_or_else(|| panic!("no column {name} in {header:?}"));
        common::delimited_data_text(&self.csv, b',')
            .lines()
            .skip(1)
            .map(|line| {
                line.split(',')
                    .nth(index)
                    .expect("CSV cell")
                    .parse()
                    .expect("numeric cell")
            })
            .collect()
    }

    fn refused(&self) -> String {
        assert!(
            !self.output.status.success(),
            "the run was expected to be refused: {}",
            String::from_utf8_lossy(&self.output.stdout)
        );
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }
}

/// Run `deck` and read back each measure it reports, by name.
fn measures(tag: &str, module: &str, deck: &str) -> std::collections::HashMap<String, f64> {
    let dir = test_dir(tag);
    std::fs::write(dir.join("module.va"), module).expect("write module");
    let deck_path = dir.join("input.cir");
    std::fs::write(&deck_path, deck).expect("write deck");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args([
            "run",
            deck_path.to_str().expect("UTF-8 deck path"),
            "-o",
            dir.join("result.csv").to_str().expect("UTF-8 output path"),
            "--no-store",
        ])
        .output()
        .expect("run rspice");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout: {stdout}; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once(" = ")?;
            Some((name.to_owned(), value.parse().ok()?))
        })
        .collect()
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 1e-9 * expected.abs().max(1e-6)
}

#[test]
fn every_name_inside_an_instance_is_a_transient_column() {
    let run = run(
        "va_names_tran",
        VAVIS,
        "* names inside an instance\n.hdl \"module.va\"\n\
         Vd d 0 1\nVg g 0 pwl(0 0 1u 1.5)\n\
         X1 d g 0 vavis kp=1m vth=0.5 rd=100\n\
         .tran 10n 1u\n\
         .print tran v(g) V(X1.di) X1:br_rd I(X1:d) X1:gm @X1[ids] X1:hidden\n.end\n",
    );
    run.succeeded();
    assert_eq!(
        run.header(),
        [
            "time",
            "v(g)",
            "V(X1.di)",
            "X1:br_rd",
            "I(X1:d)",
            "X1:gm",
            "@X1[ids]",
            "X1:hidden"
        ]
    );
    let vg = run.column("v(g)");
    let di = run.column("V(X1.di)");
    let branch = run.column("X1:br_rd");
    let drain = run.column("I(X1:d)");
    let gm = run.column("X1:gm");
    let hidden = run.column("X1:hidden");
    assert!(vg.len() > 10, "{}", run.csv);
    for row in 0..vg.len() {
        // The drain resistor drops its branch's current.
        assert!(close(1.0 - di[row], 100.0 * branch[row]), "row {row}");
        // All of it enters at the drain.
        assert!(close(drain[row], branch[row]), "row {row}");
        let overdrive = vg[row] - 0.5;
        assert!(close(hidden[row], 2.0 * overdrive), "row {row}");
        assert!(close(gm[row], 1e-3 * overdrive.max(0.0)), "row {row}");
    }
    assert!(
        branch.last().copied().unwrap_or_default() > 1e-6,
        "the channel conducts by the end: {branch:?}"
    );
}

#[test]
fn module_variables_are_dc_sweep_columns() {
    let run = run(
        "va_names_dc",
        VAVIS,
        "* variables over a sweep\n.hdl \"module.va\"\n\
         Vd d 0 1\nVg g 0 0\nX1 d g 0 vavis\n\
         .dc Vg 0 1.5 0.5\n.print dc X1:gm @X1[hidden] X1:d\n.end\n",
    );
    run.succeeded();
    assert_eq!(
        run.column("X1:gm"),
        [0.0, 0.0, 0.5e-3, 1.0e-3].map(|gm: f64| gm).to_vec()
    );
    assert_eq!(run.column("@X1[hidden]"), [-1.0, 0.0, 1.0, 2.0]);
    assert_eq!(run.column("X1:d").len(), 4);
}

/// A deck that keeps everything keeps each instance's described variables
/// beside its nodes, in a transient and over a DC sweep, as a deck with no
/// save list does; a variable no description names is kept only when the
/// deck names it.
#[test]
fn keeping_everything_keeps_the_described_variables() {
    for (tag, save) in [("va_names_all", ".save all\n"), ("va_names_none", "")] {
        let tran = run(
            &format!("{tag}_tran"),
            VAVIS,
            &format!(
                "* everything kept\n.hdl \"module.va\"\n\
                 Vd d 0 1\nVg g 0 pwl(0 0 1u 1.5)\nX1 d g 0 vavis\n\
                 .tran 10n 1u\n{save}.end\n"
            ),
        );
        tran.succeeded();
        let header = tran.header();
        assert!(
            header.contains(&"X1:ids") && header.contains(&"X1:gm"),
            "{tag}: {header:?}"
        );
        assert!(
            !header.iter().any(|column| column.contains("hidden")),
            "{tag}: {header:?}"
        );
        let vg = tran.column("V(G)");
        let gm = tran.column("X1:gm");
        assert!(vg.len() > 10, "{}", tran.csv);
        for row in 0..vg.len() {
            assert!(
                close(gm[row], 1e-3 * (vg[row] - 0.5).max(0.0)),
                "{tag} row {row}"
            );
        }

        let dc = run(
            &format!("{tag}_dc"),
            VAVIS,
            &format!(
                "* everything kept\n.hdl \"module.va\"\n\
                 Vd d 0 1\nVg g 0 0\nX1 d g 0 vavis\n\
                 .dc Vg 0 1.5 0.5\n{save}.end\n"
            ),
        );
        dc.succeeded();
        assert_eq!(dc.column("X1:gm"), [0.0, 0.0, 0.5e-3, 1.0e-3], "{tag}");
        assert_eq!(dc.column("X1:ids").len(), 4, "{tag}");
        assert!(
            !dc.header().iter().any(|column| column.contains("hidden")),
            "{tag}: {:?}",
            dc.header()
        );
    }
}

/// A deck that keeps everything keeps each instance's described variables
/// at every point of a periodic steady state, as at every point of a
/// transient; an undescribed one stays out.
#[test]
fn a_periodic_steady_state_keeps_the_described_variables() {
    let run = run(
        "va_names_pss_all",
        VAVIS,
        "* everything kept\n.hdl \"module.va\"\n\
         Vd d 0 1\nVg g 0 sin(1 0.75 1meg)\nX1 d g 0 vavis\n\
         .pss fund=1meg\n.save all\n.end\n",
    );
    run.succeeded();
    let header = run.header();
    assert!(
        header.contains(&"X1:ids") && header.contains(&"X1:gm"),
        "{header:?}"
    );
    assert!(
        !header.iter().any(|column| column.contains("hidden")),
        "{header:?}"
    );
    let vg = run.column("V(G)");
    let gm = run.column("X1:gm");
    assert!(vg.len() > 10, "{}", run.csv);
    assert!(gm.iter().any(|gm| *gm > 1e-4), "{gm:?}");
    for row in 0..vg.len() {
        assert!(
            close(gm[row], 1e-3 * (vg[row] - 0.5).max(0.0)),
            "row {row}: {} against V(G) {}",
            gm[row],
            vg[row]
        );
    }
}

#[test]
fn a_variable_carries_its_integration_history_in_transient_and_pss() {
    let deck = |analysis: &str| {
        format!(
            "* ddt of a variable\n.hdl \"module.va\"\n\
             V1 in 0 sin(0 1 1meg)\nR1 in a 1k\nX1 a 0 vacap c=1n\n{analysis}\n.end\n"
        )
    };
    for (tag, analysis) in [
        (
            "va_names_ddt_tran",
            ".tran 10n 2u\n.print tran X1:iq I(X1:p)",
        ),
        (
            "va_names_ddt_pss",
            ".pss fund=1meg\n.print pss X1:iq I(X1:p)",
        ),
    ] {
        let run = run(tag, VACAP, &deck(analysis));
        run.succeeded();
        let variable = run.column("X1:iq");
        let current = run.column("I(X1:p)");
        assert!(variable.len() > 10, "{tag}: {}", run.csv);
        let peak = current.iter().fold(0.0_f64, |peak, i| peak.max(i.abs()));
        assert!(peak > 1e-4, "{tag}: the capacitor conducts: {peak}");
        for (row, (variable, current)) in variable.iter().zip(&current).enumerate() {
            assert!(
                (variable - current).abs() <= 1e-9 * peak,
                "{tag} row {row}: ddt(q) {variable} against the current {current}"
            );
        }
    }
}

#[test]
fn a_name_is_matched_exactly_before_case_is_ignored() {
    let run = run(
        "va_names_case",
        VACASE,
        "* a node and a variable alike but for case\n.hdl \"module.va\"\n\
         V1 d 0 1\nX1 d 0 vacase\n\
         .dc V1 0 1 0.5\n.print dc v(X1.gm) X1:GM @X1[GM]\n.end\n",
    );
    run.succeeded();
    assert_eq!(run.column("v(X1.gm)"), [0.0, 0.25, 0.5]);
    assert_eq!(run.column("X1:GM"), [1e-3; 3]);
    assert_eq!(run.column("@X1[GM]"), [1e-3; 3]);
}

/// Verilog-A tells `gm` from `GM`, so a module may declare both.
const TWOCASE: &str = r#"`include "disciplines.vams"
module twocase(a, b);
  inout a, b; electrical a, b;
  (* desc = "Rises with the voltage" *) real gm;
  (* desc = "Falls with the voltage" *) real GM;
  analog begin
    gm = 1m * V(a, b);
    GM = 5m - 2m * V(a, b);
    I(a, b) <+ gm;
  end
endmodule
"#;

/// Each of the two variables has its own values at every one of the points.
fn assert_two_cases(label: &str, voltage: &[f64], rising: &[f64], falling: &[f64]) {
    assert!(voltage.len() > 1, "{label}: {} points", voltage.len());
    assert_eq!(
        (rising.len(), falling.len()),
        (voltage.len(), voltage.len())
    );
    for (row, volts) in voltage.iter().enumerate() {
        let (gm, other) = (rising[row], falling[row]);
        assert!(close(gm, 1e-3 * volts), "{label} gm row {row}: {gm:e}");
        assert!(
            close(other, 5e-3 - 2e-3 * volts),
            "{label} GM row {row}: {other:e}"
        );
    }
}

/// The values of `name` in a result written as `format`: the CSV column, the
/// JSON signal or the raw file's variable of that exact name, `v(a)` in any
/// case.
fn values_in(path: &std::path::Path, format: &str, name: &str) -> Vec<f64> {
    let named = |known: &str| known == name || (name == "v(a)" && known.eq_ignore_ascii_case(name));
    let missing = || -> ! { panic!("no {name} in {}", path.display()) };
    match format {
        "csv" => {
            let (header, rows) = common::read_numeric_csv(path);
            let column = header.iter().position(|known| named(known));
            let column = column.unwrap_or_else(|| missing());
            rows.iter()
                .map(|row| row[column].expect("a numeric cell"))
                .collect()
        }
        "json" => common::read_json(path)["signals"]
            .as_array()
            .expect("signals")
            .iter()
            .find(|signal| {
                signal["descriptor"]["displayName"]
                    .as_str()
                    .is_some_and(named)
            })
            .unwrap_or_else(|| missing())["values"]["samples"]
            .as_array()
            .expect("samples")
            .iter()
            .map(|sample| sample.as_f64().expect("a number"))
            .collect(),
        _ => {
            let bytes = std::fs::read(path).expect("read the raw file");
            let marker = b"Binary:\n";
            let data = bytes
                .windows(marker.len())
                .position(|window| window == marker)
                .expect("a binary section");
            let header = String::from_utf8_lossy(&bytes[..data]).into_owned();
            let variables: Vec<_> = header
                .lines()
                .skip_while(|line| !line.starts_with("Variables:"))
                .skip(1)
                .filter_map(|line| line.split_whitespace().nth(1))
                .collect();
            let column = variables.iter().position(|known| named(known));
            let column = column.unwrap_or_else(|| missing());
            bytes[data + marker.len()..]
                .chunks_exact(8 * variables.len())
                .map(|row| {
                    let cell = row[8 * column..8 * (column + 1)].try_into();
                    f64::from_le_bytes(cell.expect("eight bytes"))
                })
                .collect()
        }
    }
}

/// A transient keeps each of the two in a column of its own, in every output
/// it is written to, whether the run is whole, thinned or resumed.
#[test]
fn variables_alike_but_for_case_are_two_transient_columns() {
    for (tag, save) in [
        ("va_names_two_cases_all", ""),
        ("va_names_two_cases_all_named", ".save all\n"),
        ("va_names_two_cases_saved", ".save v(a) X1:gm X1:GM\n"),
    ] {
        let dir = test_dir(tag);
        std::fs::write(dir.join("module.va"), TWOCASE).expect("write module");
        let deck = dir.join("input.cir");
        std::fs::write(
            &deck,
            format!(
                "* two variables alike but for case\n.hdl \"module.va\"\n\
                 V1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n.tran 100n 1u\n{save}.end\n"
            ),
        )
        .expect("write deck");
        let checkpoint = dir.join("half.ckpt");
        let checkpoint = checkpoint.to_str().expect("UTF-8 checkpoint path");
        for (form, extra) in [
            ("whole", &[][..]),
            ("thinned", &["--compress"][..]),
            (
                "half",
                &["--tran-stop", "0.5u", "--checkpoint", checkpoint][..],
            ),
            ("resumed", &["--resume", checkpoint][..]),
        ] {
            for format in ["csv", "json", "raw"] {
                let path = dir.join(format!("{form}.{format}"));
                let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                    .args(["--quiet", "run", deck.to_str().expect("UTF-8 deck path")])
                    .args(["-o", path.to_str().expect("UTF-8 output path")])
                    .args(["-f", format, "--no-store"])
                    .args(extra)
                    .output()
                    .expect("run rspice");
                let label = format!("{tag} {form} {format}");
                assert!(
                    output.status.success(),
                    "{label}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_two_cases(
                    &label,
                    &values_in(&path, format, "v(a)"),
                    &values_in(&path, format, "X1:gm"),
                    &values_in(&path, format, "X1:GM"),
                );
            }
        }
    }
}

/// A `.save` or `.print` of both keeps both in every analysis, one of a
/// single variable that one alone, whatever case the instance is written in.
#[test]
fn variables_alike_but_for_case_are_saved_by_their_exact_names() {
    let dir = test_dir("va_names_two_cases_outputs");
    std::fs::write(dir.join("module.va"), TWOCASE).expect("write module");
    let (rising, falling) = ("X1:gm", "X1:GM");
    for (kind, analysis, source) in [
        ("tran", ".tran 100n 1u", "pwl(0 0 1u 1)"),
        ("dc", ".dc V1 0 1 0.25", "0"),
        ("ac", ".ac dec 2 1 100", "dc 0.5 ac 0.5"),
        ("pss", ".pss fund=1meg", "sin(0 1 1meg)"),
    ] {
        for (request, columns) in [
            (".save v(a) X1:gm X1:GM", &[rising, falling][..]),
            (".save v(a) x1:GM X1:gm", &[falling, rising]),
            (".save v(a) X1:gm", &[rising]),
            (".save v(a) X1:GM", &[falling]),
            (".print KIND v(a) X1:GM X1:gm", &[falling, rising]),
            (".print KIND v(a) X1:gm\n.save X1:GM", &[rising, falling]),
        ] {
            let request = request.replace("KIND", kind);
            let deck = dir.join("input.cir");
            std::fs::write(
                &deck,
                format!(
                    "* one or both of two variables\n.hdl \"module.va\"\n\
                     V1 a 0 {source}\nX1 a 0 twocase\n{analysis}\n{request}\n.end\n"
                ),
            )
            .expect("write deck");
            let label = format!("{kind} {request:?}");
            let path = dir.join("result.csv");
            let output = common::run_to(&deck, &path, "csv");
            assert!(
                output.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let (header, _) = common::read_numeric_csv(&path);
            let recorded: Vec<_> = header
                .iter()
                .filter(|name| name.contains(':'))
                .map(|name| name.replace("x1:", "X1:"))
                .collect();
            assert_eq!(recorded, columns, "{label}");
            let voltage = match kind {
                "ac" => values_in(&path, "csv", "Re(V(A))"),
                _ => values_in(&path, "csv", "v(a)"),
            };
            for (name, column) in header.iter().filter(|name| name.contains(':')).zip(columns) {
                for (volts, value) in voltage.iter().zip(values_in(&path, "csv", name)) {
                    let expected = match *column == rising {
                        true => 1e-3 * volts,
                        false => 5e-3 - 2e-3 * volts,
                    };
                    assert!(close(value, expected), "{label} {name}: {value:e}");
                }
            }
        }
    }
}

/// A `.meas` reads each of the two by its own name, however the deck writes
/// the instance and the variable.
#[test]
fn variables_alike_but_for_case_are_measured_by_their_exact_names() {
    for (kind, analysis) in [("tran", ".tran 100n 1u"), ("dc", ".dc V1 0 1 0.25")] {
        let measured = measures(
            &format!("va_names_two_cases_{kind}_measured"),
            TWOCASE,
            &format!(
                "* one measure of each\n.hdl \"module.va\"\n\
                 V1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n{analysis}\n\
                 .meas {kind} rising max X1:gm\n\
                 .meas {kind} falling max X1:GM\n\
                 .meas {kind} rising_at max @x1[gm]\n\
                 .meas {kind} falling_at max @X1[GM]\n\
                 .meas {kind} rising_n max N(x1:gm)\n\
                 .meas {kind} falling_n max N(X1:GM)\n.end\n"
            ),
        );
        for form in ["", "_AT", "_N"] {
            let (rising, falling) = (
                measured[&format!("RISING{form}")],
                measured[&format!("FALLING{form}")],
            );
            assert!(close(rising, 1e-3), "{kind}{form}: {measured:?}");
            assert!(close(falling, 5e-3), "{kind}{form}: {measured:?}");
        }
    }
}

/// An expression reads each of the two by its own name, printed or measured,
/// and through a function.
#[test]
fn variables_alike_but_for_case_are_read_by_expressions() {
    for (tag, options, rising, falling) in [
        ("own", &[][..], "@X1[gm]", "@x1[GM]"),
        ("own_n", &[][..], "N(X1:gm)", "N(x1:GM)"),
        (
            "xyce",
            &["--spice-dialect", "xyce"][..],
            "X1:gm",
            "N(X1:GM)",
        ),
        (
            "xyce_bare",
            &["--spice-dialect", "xyce"][..],
            "@X1[gm]",
            "X1:GM",
        ),
    ] {
        for (kind, analysis) in [("tran", ".tran 100n 1u"), ("dc", ".dc V1 0 1 0.25")] {
            let run = run_with(
                options,
                &format!("va_names_two_cases_{tag}_{kind}_expressions"),
                TWOCASE,
                &format!(
                    "* expressions of both\n.hdl \"module.va\"\n\
                     .func own(x) {{x*{rising}}}\nV1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n\
                     {analysis}\n\
                     .print {kind} {{1*v(a)}} {{1*{rising}}} {{1*{falling}}} \
                     {{{falling}+2*{rising}}} {{own(3)}}\n.end\n"
                ),
            );
            run.succeeded();
            let voltage = run.column("{1*v(a)}");
            let (first, second) = (format!("{{1*{rising}}}"), format!("{{1*{falling}}}"));
            assert_two_cases(
                &format!("{tag} {kind}"),
                &voltage,
                &run.column(&first),
                &run.column(&second),
            );
            let sum = run.column(&format!("{{{falling}+2*{rising}}}"));
            assert!(sum.iter().all(|sum| close(*sum, 5e-3)), "{sum:?}");
            for (own, volts) in run.column("{own(3)}").iter().zip(&voltage) {
                assert!(close(*own, 3e-3 * volts), "{tag} {kind}: {own:e}");
            }
        }
    }

    for (kind, analysis) in [("tran", ".tran 100n 1u"), ("dc", ".dc V1 0 1 0.25")] {
        let measured = measures(
            &format!("va_names_two_cases_{kind}_expressions_measured"),
            TWOCASE,
            &format!(
                "* expressions of both\n.hdl \"module.va\"\n\
                 V1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n{analysis}\n\
                 .meas {kind} rising max {{@X1[gm]}}\n\
                 .meas {kind} falling max par('@X1[GM]')\n\
                 .meas {kind} both max {{@X1[gm]*2+N(X1:GM)}}\n.end\n"
            ),
        );
        for (name, value) in [("RISING", 1e-3), ("FALLING", 5e-3), ("BOTH", 5e-3)] {
            assert!(close(measured[name], value), "{kind}: {measured:?}");
        }
    }
}

/// An assertion and a control script read each of the two by its own name.
#[test]
fn variables_alike_but_for_case_are_read_by_assertions_and_scripts() {
    let module = "* both\n.hdl \"module.va\"\nV1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n";
    let asserted = |rising: &str, falling: &str| {
        run(
            "va_names_two_cases_asserted",
            TWOCASE,
            &format!(
                "{module}.tran 100n 1u\n\
                 .assert low expr='@X1[gm]' max={rising} level=error\n\
                 .assert high expr='@X1[GM]' max={falling} level=error\n.end\n"
            ),
        )
        .output
        .status
        .success()
    };
    assert!(asserted("1.1m", "5.1m"));
    assert!(!asserted("0.9m", "5.1m"));
    assert!(!asserted("1.1m", "4.9m"));

    let measured = run(
        "va_names_two_cases_scripted",
        TWOCASE,
        &format!(
            "{module}.save @X1[gm] @X1[GM]\n.control\ntran 100n 1u\n\
             let first = @X1[gm][0]\nlet other = @X1[GM][0]\nprint first other\n.endc\n.end\n"
        ),
    );
    let printed = String::from_utf8_lossy(&measured.succeeded().output.stdout).into_owned();
    let values = printed
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().nth(2)?.parse::<f64>().ok())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 2, "{printed}");
    assert!(close(values[0], 0.0) && close(values[1], 5e-3), "{printed}");
}

/// A spelling that is neither of the two names both, and is refused before
/// the solve wherever a deck writes it.
#[test]
fn a_spelling_between_two_variables_is_refused_before_the_solve() {
    for (kind, analysis) in [
        ("tran", ".tran 100n 1u"),
        ("dc", ".dc V1 0 1 0.25"),
        ("ac", ".ac dec 2 1 100"),
    ] {
        for request in [
            ".save X1:Gm",
            ".print KIND @X1[Gm]",
            ".meas KIND m max X1:Gm",
            ".meas KIND m max N(X1:Gm)",
            ".print KIND {2*@X1[Gm]}",
            ".print KIND {2*N(X1:Gm)}",
            ".meas KIND m max {2*@X1[Gm]}",
        ] {
            let request = request.replace("KIND", kind);
            let run = run(
                "va_names_two_cases_neither",
                TWOCASE,
                &format!(
                    "* neither of the two\n.hdl \"module.va\"\nV1 a 0 dc 1 ac 1\n\
                     X1 a 0 twocase\n{analysis}\n{request}\n.end\n"
                ),
            );
            let refusal = run.refused();
            assert!(
                refusal.contains("names both 'gm' and 'GM' inside the Verilog-A instance 'X1'")
                    && refusal.contains("spell the one meant exactly")
                    && refusal.contains("Gm"),
                "{request}: {refusal}"
            );
        }
    }
}

/// A result file with both converts, one is chosen by its exact name, and a
/// comparison holds each against the column of its own name.
#[test]
fn variables_alike_but_for_case_are_two_columns_of_a_file() {
    let dir = test_dir("va_names_two_cases_files");
    let table = |name: &str, falling: &str| {
        let path = dir.join(name);
        let text =
            format!("time,V(A),X1:gm,X1:GM\n0,0,0,5e-3\n1e-6,1,1e-3,{falling}\n2e-6,2,2e-3,1e-3\n");
        std::fs::write(&path, text).expect("write table");
        path
    };
    let result = table("result.csv", "3e-3");
    let raw = dir.join("result.raw");
    common::passed(&common::convert_with_flags(&result, &raw, "raw", &[]));
    assert_eq!(values_in(&raw, "raw", "X1:gm"), [0.0, 1e-3, 2e-3]);
    assert_eq!(values_in(&raw, "raw", "X1:GM"), [5e-3, 3e-3, 1e-3]);
    for (name, values) in [("X1:gm", [0.0, 1e-3, 2e-3]), ("x1:GM", [5e-3, 3e-3, 1e-3])] {
        let one = dir.join(if name == "X1:gm" {
            "rising.csv"
        } else {
            "falling.csv"
        });
        let flags = ["--variables", name];
        common::passed(&common::convert_with_flags(&raw, &one, "csv", &flags));
        let (header, _) = common::read_numeric_csv(&one);
        assert_eq!(header.len(), 2, "{name}: {header:?}");
        assert_eq!(values_in(&one, "csv", &header[1]), values, "{name}");
        assert_eq!(header[1], name.replace("x1", "X1"));
    }

    let compare = |golden: &std::path::Path, flags: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .arg("compare")
            .args([&result, golden])
            .args(flags)
            .output()
            .expect("run rspice");
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        (output.status.code(), text)
    };
    let (code, text) = compare(&table("same.csv", "3e-3"), &[]);
    assert_eq!(code, Some(0), "{text}");
    let other = table("other.csv", "4e-3");
    let (code, text) = compare(&other, &[]);
    assert_eq!(code, Some(3), "{text}");
    assert!(text.contains("X1:GM") && !text.contains("X1:gm"), "{text}");
    assert_eq!(compare(&other, &["--variables", "X1:gm"]).0, Some(0));
    assert_eq!(compare(&other, &["--variables", "X1:GM"]).0, Some(3));
}

/// A stored run opened again measures and derives each of the two by its own
/// name.
#[test]
fn variables_alike_but_for_case_are_read_from_a_stored_run() {
    let dir = test_dir("va_names_two_cases_opened");
    std::fs::write(dir.join("module.va"), TWOCASE).expect("write module");
    std::fs::write(
        dir.join("input.cir"),
        "* stored\n.hdl \"module.va\"\nV1 a 0 pwl(0 0 1u 1)\nX1 a 0 twocase\n\
         .tran 100n 1u\n.end\n",
    )
    .expect("write deck");
    let rspice = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&*dir)
            .arg("--quiet")
            .args(arguments)
            .output()
            .expect("run rspice");
        common::passed(&output);
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    rspice(&["run", "input.cir", "-o", "result.csv", "-f", "csv"]);
    let measured = rspice(&[
        "results",
        "measure",
        "result.rsr",
        "--meas",
        "rising MAX X1:gm",
        "--meas",
        "falling MAX @X1[GM]",
        "--json",
    ]);
    let measured: serde_json::Value = serde_json::from_str(&measured).expect("one document");
    let value = |name: &str| {
        measured["measurements"]
            .as_array()
            .expect("measurements")
            .iter()
            .find(|entry| {
                entry["name"]
                    .as_str()
                    .is_some_and(|known| known.eq_ignore_ascii_case(name))
            })
            .and_then(|entry| entry["value"].as_f64())
            .unwrap_or_else(|| panic!("no {name} in {measured}"))
    };
    assert!(close(value("rising"), 1e-3) && close(value("falling"), 5e-3));

    rspice(&[
        "results",
        "derive",
        "result.rsr",
        "--expression",
        "V(a)",
        "--expression",
        "@X1[gm]",
        "--expression",
        "@X1[GM]",
        "-o",
        "derived.csv",
    ]);
    let derived = dir.join("derived.csv");
    let column = |name: &str| values_in(&derived, "csv", name);
    assert_two_cases(
        "derived",
        &column("V(a)"),
        &column("@X1[gm]"),
        &column("@X1[GM]"),
    );
}

/// Every point of a `.step` keeps both, each with its own values.
#[test]
fn variables_alike_but_for_case_are_two_columns_of_every_step() {
    let dir = test_dir("va_names_two_cases_step");
    std::fs::write(dir.join("module.va"), TWOCASE).expect("write module");
    let deck = dir.join("input.cir");
    std::fs::write(
        &deck,
        "* two variables over a step\n.hdl \"module.va\"\n.param top=1\n\
         V1 a 0 pwl(0 0 1u {top})\nX1 a 0 twocase\n.tran 100n 1u\n.step param top list 1 2\n.end\n",
    )
    .expect("write deck");
    common::passed(&common::run_to(&deck, &dir.join("result.csv"), "csv"));
    let mut points = 0;
    for entry in std::fs::read_dir(dir.path()).expect("list the outputs") {
        let path = entry.expect("an entry").path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !name.starts_with("result.") || !name.ends_with(".csv") {
            continue;
        }
        points += 1;
        assert_two_cases(
            &name,
            &values_in(&path, "csv", "v(a)"),
            &values_in(&path, "csv", "X1:gm"),
            &values_in(&path, "csv", "X1:GM"),
        );
    }
    assert_eq!(points, 2, "one table per step");
}

#[test]
fn a_variable_keeps_the_label_a_port_current_would_take() {
    let run = run(
        "va_names_clash",
        GMCELL,
        "* a variable named like a port current\n.hdl \"module.va\"\n\
         V1 in 0 1\nXU2 in out gmcell gm=2m\nR1 out 0 1k\n\
         .op\n.print op @XU2[iout] I(XU2:out)\n.end\n",
    );
    run.succeeded();
    let value = |name: &str| {
        common::delimited_data_text(&run.csv, b',')
            .lines()
            .find_map(|line| {
                let (signal, value) = line.split_once(',')?;
                (signal == name).then(|| value.parse::<f64>().expect("numeric value"))
            })
            .unwrap_or_else(|| panic!("no {name} in {}", run.csv))
    };
    assert_eq!(value("@XU2[iout]"), 42.0);
    // The module contributes -2 mS x 1 V into `out`: it drives 2 mA out of
    // the port, into the load.
    assert!(close(value("I(XU2:out)"), -2e-3), "{}", value("I(XU2:out)"));
}

#[test]
fn a_name_that_names_nothing_inside_is_refused_before_the_solve() {
    let deck = |print: &str| {
        format!(
            "* a misspelled name\n.hdl \"module.va\"\n\
             Vd d 0 1\nVg g 0 1\nX1 d g 0 vavis\n.tran 10n 100n\n.print tran {print}\n.end\n"
        )
    };
    let nothing = run("va_names_nothing", VAVIS, &deck("X1:nope")).refused();
    assert!(
        nothing.contains(
            ":7: `X1:nope` names nothing inside the Verilog-A instance 'X1' of 'vavis'. It has the \
             port currents X1:d, X1:g and X1:s, the internal node X1.di, the branch current \
             X1:br_rd and the variables X1:ids and X1:gm. Any other variable of the module is \
             read by its own name."
        ),
        "{nothing}"
    );
    let measured = deck("v(d)\n.meas tran peak max @X1[nope]");
    let measured = run("va_measures_nothing", VAVIS, &measured).refused();
    assert!(
        measured.contains(":8: `@X1[NOPE]` names nothing inside"),
        "{measured}"
    );
    let port = run("va_names_port_node", VAVIS, &deck("v(X1.d)")).refused();
    assert!(
        port.contains(":7: `V(X1.d)` names the port 'd' of the Verilog-A instance 'X1' of 'vavis'"),
        "{port}"
    );
    let parameter = run("va_names_parameter", VAVIS, &deck("@X1[kp]")).refused();
    assert!(
        parameter.contains(":7: `@X1[kp]` names the parameter 'kp' of 'vavis'"),
        "{parameter}"
    );
    let contributed = run("va_names_contributed", VAVIS, &deck("X1:br_ch")).refused();
    assert!(
        contributed.contains("Only a current is contributed to that branch"),
        "{contributed}"
    );
    for refusal in [nothing, port, parameter, contributed] {
        assert!(
            !refusal.contains("row 0"),
            "refused after the solve: {refusal}"
        );
    }
}

#[test]
fn a_refused_name_is_its_sentence_and_only_json_carries_the_capability() {
    let dir = test_dir("va_refusal_sentence");
    std::fs::write(dir.join("module.va"), VAVIS).expect("write module");
    let deck_path = dir.join("input.cir");
    std::fs::write(
        &deck_path,
        "* one current of three terminals\n.hdl \"module.va\"\n\
         Vd d 0 1\nVg g 0 1\nX1 d g 0 vavis\n.op\n.print op I(X1)\n.end\n",
    )
    .expect("write deck");
    let refuse = |format: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args([
                "--quiet",
                "--error-format",
                format,
                "run",
                deck_path.to_str().expect("UTF-8 deck path"),
                "--no-store",
            ])
            .output()
            .expect("run rspice");
        assert!(
            !output.status.success(),
            "the run was expected to be refused"
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let sentence = "`I(X1)` names the Verilog-A instance 'X1' of 'vavis', which has 3 \
                    terminals and so no single current; save one terminal's current instead: \
                    X1:d, X1:g or X1:s.";
    let text = refuse("text");
    assert!(text.contains(&format!("Error: {sentence}")), "{text}");
    assert!(!text.contains("unsupported capability"), "{text}");
    let json: serde_json::Value = serde_json::from_str(
        refuse("json")
            .lines()
            .find(|line| line.trim_start().starts_with('{'))
            .expect("a JSON error document"),
    )
    .expect("the error is JSON");
    assert_eq!(json["error"]["message"], sentence, "{json}");
    assert_eq!(
        json["error"]["capability"], "output.veriloga.terminal_current",
        "{json}"
    );
}

#[test]
fn a_module_variable_is_in_the_units_its_module_states_in_every_output() {
    let dir = test_dir("va_variable_units");
    std::fs::write(dir.join("module.va"), VAVIS).expect("write module");
    let deck_path = dir.join("input.cir");
    std::fs::write(
        &deck_path,
        "* a described and an undescribed variable\n.hdl \"module.va\"\n\
         Vd d 0 1\nVg g 0 1.5\nX1 d g 0 vavis\n.tran 1n 10n\n\
         .save v(d) X1:gm X1:hidden\n.end\n",
    )
    .expect("write deck");
    let write = |format: &str| {
        let path = dir.join(format!("result.{format}"));
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args([
                "--quiet",
                "run",
                deck_path.to_str().expect("UTF-8 deck path"),
                "-o",
                path.to_str().expect("UTF-8 output path"),
                "-f",
                format,
                "--no-store",
            ])
            .output()
            .expect("run rspice");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read(&path).expect("read the output")
    };
    // `gm` states siemens; `hidden` states nothing, so it is a plain number.
    let expected = [
        ("X1:gm", "conductance", "S", "siemens"),
        ("X1:hidden", "dimensionless", "1", "dimensionless"),
    ];

    let csv = String::from_utf8(write("csv")).expect("UTF-8 CSV");
    let layout_line = csv
        .lines()
        .find(|line| line.starts_with("# RSpiceTableLayoutV2,"))
        .expect("a table layout record");
    let record = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(layout_line.as_bytes())
        .records()
        .next()
        .expect("one record")
        .expect("a CSV record");
    let layout: serde_json::Value = serde_json::from_str(&record[1]).expect("the layout is JSON");
    for (name, quantity, unit, _) in expected {
        let column = layout["columns"]
            .as_array()
            .expect("layout columns")
            .iter()
            .find(|column| column["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {layout}"));
        assert_eq!(column["quantity"], quantity, "{column}");
        assert_eq!(column["unit"], unit, "{column}");
    }

    let raw = write("raw");
    let header_end = raw
        .windows(7)
        .position(|window| window == b"Binary:" || window == b"Values:")
        .expect("a rawfile data section");
    let header = String::from_utf8_lossy(&raw[..header_end]);
    for (name, quantity, _, _) in expected {
        let variable = header
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|fields| fields.get(1) == Some(&name))
            .unwrap_or_else(|| panic!("no {name} in {header}"));
        assert_eq!(variable.get(2), Some(&quantity), "{header}");
    }

    let json: serde_json::Value =
        serde_json::from_slice(&write("json")).expect("the result is JSON");
    for (name, _, _, unit) in expected {
        let signal = json["signals"]
            .as_array()
            .expect("signals")
            .iter()
            .find(|signal| signal["descriptor"]["displayName"] == name)
            .unwrap_or_else(|| panic!("no {name} among the signals"));
        assert_eq!(signal["descriptor"]["unit"]["unit"], unit, "{signal}");
    }
}

#[test]
fn ac_lists_no_unknown_the_build_or_the_compiler_made() {
    let run = run(
        "va_names_ac_unknowns",
        VASHUNT,
        "* everything an AC sweep lists\n.hdl \"module.va\"\n\
         V1 in 0 dc 0 ac 1\nX1 in 0 vashunt r=1k\n\
         .ac dec 1 1k 10k\n.meas ac m1 find i(X1:p) at=1k\n.end\n",
    );
    run.succeeded();
    // Neither the meter's node `X1:p#meter` nor the unnamed branch's
    // `X1:__br2` is listed, and the named branch is a current, as the
    // transient lists them.
    assert_eq!(
        run.header(),
        [
            "frequency",
            "Re(V(IN))",
            "Im(V(IN))",
            "Re(V(X1.m))",
            "Im(V(X1.m))",
            "Re(I(V1))",
            "Im(I(V1))",
            "Re(I(X1:p))",
            "Im(I(X1:p))",
            "Re(I(X1:br_r))",
            "Im(I(X1:br_r))"
        ]
    );
    // Half the source's volt across 1 kOhm.
    assert_eq!(run.column("Re(I(X1:br_r))"), [5e-4, 5e-4]);
    assert_eq!(run.column("Re(I(X1:p))"), [5e-4, 5e-4]);
}

#[test]
fn ac_lists_a_terminal_current_once_under_the_meters_name() {
    let deck = |reads: &str| {
        format!(
            "* a terminal current and its label\n.hdl \"module.va\"\n\
             V1 in 0 dc 0 ac 1\nX1 in 0 vares r=1k\n.ac dec 1 1k 10k\n{reads}\n.end\n"
        )
    };
    let listed = [
        "frequency",
        "Re(V(IN))",
        "Im(V(IN))",
        "Re(I(V1))",
        "Im(I(V1))",
        "Re(I(X1:p))",
        "Im(I(X1:p))",
    ];
    let blanket = run(
        "va_names_ac_label_blanket",
        VARES,
        &deck(".meas ac m1 find i(X1:p) at=1k"),
    );
    blanket.succeeded();
    assert_eq!(blanket.header(), listed);
    // A deck that reads the label as a current publishes it.
    let read = run(
        "va_names_ac_label_read",
        VARES,
        &deck(".meas ac m1 find i(X1:ip) at=1k"),
    );
    read.succeeded();
    assert_eq!(
        read.header(),
        [&listed[..], &["Re(I(X1:ip))", "Im(I(X1:ip))"]].concat()
    );
    assert_eq!(read.column("Re(I(X1:ip))"), read.column("Re(I(X1:p))"));
    let saved = run(
        "va_names_ac_label_saved",
        VARES,
        &deck(".save I(X1:ip) I(X1:p)"),
    );
    saved.succeeded();
    assert_eq!(
        saved.header(),
        [
            "frequency",
            "Re(I(X1:ip))",
            "Im(I(X1:ip))",
            "Re(I(X1:p))",
            "Im(I(X1:p))"
        ]
    );
    assert_eq!(saved.column("Re(I(X1:ip))"), [1e-3, 1e-3]);
    assert_eq!(saved.column("Re(I(X1:ip))"), saved.column("Re(I(X1:p))"));
}

#[test]
fn a_label_inside_i_reads_the_port_current_in_every_analysis() {
    let deck = |module: &str, analysis: &str| {
        let name = module
            .split("module ")
            .nth(1)
            .and_then(|rest| rest.split('(').next())
            .expect("module name");
        format!(
            "* a label read as a current\n.hdl \"module.va\"\n\
             V1 in 0 sin(0.5 0.5 1meg) ac 1\nR1 in a 1k\nX1 a 0 {name} r=1k\n{analysis}\n.end\n"
        )
    };
    let op = run(
        "va_names_label_op",
        VARES,
        &deck(VARES, ".op\n.print op I(X1:ip) I(X1:p)"),
    );
    op.succeeded();
    let scalar = |name: &str| {
        common::delimited_data_text(&op.csv, b',')
            .lines()
            .find_map(|line| {
                let (signal, value) = line.split_once(',')?;
                (signal == name).then(|| value.parse::<f64>().expect("numeric value"))
            })
            .unwrap_or_else(|| panic!("no {name} in {}", op.csv))
    };
    // 0.5 V across 2 kOhm.
    assert!(close(scalar("I(X1:ip)"), 2.5e-4), "{}", op.csv);
    assert_eq!(scalar("I(X1:ip)"), scalar("I(X1:p)"));
    for (tag, module, analysis, label, port) in [
        (
            "va_names_label_dc",
            VARES,
            ".dc V1 0 1 0.5\n.print dc I(X1:ip) I(X1:p)",
            "I(X1:ip)",
            "I(X1:p)",
        ),
        (
            "va_names_label_ac",
            VARES,
            ".ac dec 1 1k 10k\n.print ac I(X1:ip) I(X1:p)",
            "Re(I(X1:ip))",
            "Re(I(X1:p))",
        ),
        (
            "va_names_label_tran",
            VARES,
            ".tran 10n 2u\n.print tran I(X1:ip) I(X1:p)",
            "I(X1:ip)",
            "I(X1:p)",
        ),
        (
            "va_names_label_pss",
            VARES,
            ".pss fund=1meg\n.print pss I(X1:ip) I(X1:p)",
            "I(X1:ip)",
            "I(X1:p)",
        ),
        // A module native shooting refuses takes event shooting.
        (
            "va_names_label_pss_event",
            VASHUNT,
            ".pss fund=1meg\n.print pss I(X1:ip) I(X1:p)",
            "I(X1:ip)",
            "I(X1:p)",
        ),
    ] {
        let run = run(tag, module, &deck(module, analysis));
        run.succeeded();
        let label = run.column(label);
        assert!(!label.is_empty(), "{tag}: {}", run.csv);
        assert!(
            label.iter().any(|current| current.abs() > 1e-4),
            "{tag}: the module conducts: {label:?}"
        );
        assert_eq!(label, run.column(port), "{tag}");
    }
}

#[test]
fn pss_lists_no_unknown_the_build_or_the_compiler_made() {
    let deck = |name: &str| {
        format!(
            "* everything a PSS lists\n.hdl \"module.va\"\n\
             V1 in 0 sin(0 1 1meg)\nR1 in a 1k\nX1 a 0 {name} r=1k\n\
             .pss fund=1meg\n.save all I(X1:p)\n.end\n"
        )
    };
    // Event shooting, which a named branch takes. Neither the meter's node
    // `X1:p#meter` nor the unnamed branch's `X1:__br2` is listed, and the
    // named branch is a current, as AC and the transient list them.
    let event = run("va_names_pss_unknowns_event", VASHUNT, &deck("vashunt"));
    event.succeeded();
    assert_eq!(
        event.header(),
        [
            "time",
            "V(IN)",
            "V(A)",
            "V(X1.m)",
            "I(V1)",
            "I(X1:p)",
            "I(R1)",
            "I(X1:br_r)"
        ]
    );
    let branch = event.column("I(X1:br_r)");
    assert!(
        branch.iter().any(|current| current.abs() > 1e-4),
        "{branch:?}"
    );
    // All of the port's current runs through the named branch.
    assert_eq!(branch, event.column("I(X1:p)"));
    // Native shooting lists its orbit the same way.
    let native = run("va_names_pss_unknowns_native", VARES, &deck("vares"));
    native.succeeded();
    assert_eq!(
        native.header(),
        ["time", "V(IN)", "V(A)", "I(V1)", "I(X1:p)"]
    );
}

#[test]
fn an_event_orbit_carries_what_the_deck_reads_inside_an_instance() {
    // A named branch sends the orbit to event shooting.
    let run = run(
        "va_names_pss_event_values",
        VASHUNTV,
        "* what event shooting reads inside an instance\n.hdl \"module.va\"\n\
         V1 in 0 sin(0 1 1meg)\nR1 in a 1k\nX1 a 0 vashuntv r=1k\n\
         .pss fund=1meg\n.print pss V(a) X1:g @X1[g] X1:ip I(X1:p)\n.end\n",
    );
    run.succeeded();
    let node = run.column("V(A)");
    assert!(node.iter().any(|volts| volts.abs() > 0.1), "{node:?}");
    let variable = run.column("X1:g");
    assert_eq!(variable.len(), node.len());
    for (variable, volts) in variable.iter().zip(&node) {
        assert!(close(*variable, 2.0 * volts), "{variable} for {volts} V");
    }
    assert_eq!(run.column("@X1[g]"), variable);
    // The bare label reads the terminal's current.
    assert_eq!(run.column("X1:ip"), run.column("I(X1:p)"));
}

#[test]
fn an_ac_measure_reads_a_terminal_label_bare_and_as_a_device_value() {
    let measured = measures(
        "va_names_ac_label_measures",
        VARES,
        "* a label read three ways\n.hdl \"module.va\"\n\
         V1 in 0 dc 0 ac 1\nX1 in 0 vares r=1k\n.ac dec 1 1k 10k\n\
         .meas ac by_current find i(X1:ip) at=1k\n\
         .meas ac by_value find @X1[ip] at=1k\n\
         .meas ac bare find X1:ip at=1k\n.end\n",
    );
    // 1 V across 1 kOhm.
    assert!(close(measured["BY_CURRENT"], 1e-3), "{measured:?}");
    assert_eq!(measured["BY_VALUE"], measured["BY_CURRENT"]);
    assert_eq!(measured["BARE"], measured["BY_CURRENT"]);
}

#[test]
fn a_measure_alone_reads_a_terminal_label_in_every_analysis() {
    // No save, print or I() names the label: the measures alone ask for it.
    for (analysis, card, at) in [
        ("tran", ".tran 1n 10n", " at=5n"),
        ("dc", ".dc V1 0 1 0.5", " at=1"),
        ("op", ".op", ""),
        ("ac", ".ac dec 1 1k 10k", " at=1k"),
    ] {
        let measured = measures(
            &format!("va_names_{analysis}_label_measured_alone"),
            VARES,
            &format!(
                "* a label only a measure reads\n.hdl \"module.va\"\n\
                 V1 in 0 dc 1 ac 1\nX1 in 0 vares r=1k\n{card}\n\
                 .meas {analysis} bare find X1:ip{at}\n\
                 .meas {analysis} by_value find @X1[ip]{at}\n.end\n"
            ),
        );
        // 1 V across 1 kOhm.
        assert!(close(measured["BARE"], 1e-3), "{analysis}: {measured:?}");
        assert_eq!(measured["BY_VALUE"], measured["BARE"], "{analysis}");
    }
}

/// A step or an `.alter` that gives an instance another size runs it as
/// another compiled module, and its described variables are that module's.
#[test]
fn a_stepped_or_altered_module_size_records_that_sizes_variables() {
    for (tag, sizes) in [
        (
            "va_names_step",
            "X1 in 0 sized n={size}\n.param size=2\n.step param size list 2 7 1\n",
        ),
        (
            "va_names_alter",
            "X1 in 0 sized n=2\n.alter seven\nX1 in 0 sized n=7\n.alter one\nX1 in 0 sized\n",
        ),
    ] {
        let dir = test_dir(tag);
        std::fs::write(
            dir.join("module.va"),
            r#"`include "disciplines.vams"
module sized(a, b);
  inout a, b; electrical a, b;
  parameter integer n = 1 from [1:16];
  real weighted[0:n-1];
  integer k;
  (* desc = "Weighted sum", units = "V" *) real total;
  analog begin
    for (k = 0; k < n; k = k + 1) weighted[k] = (k + 1) * V(a, b);
    total = 0;
    for (k = 0; k < n; k = k + 1) total = total + weighted[k];
    I(a, b) <+ V(a, b) / 1k;
  end
endmodule
"#,
        )
        .expect("write module");
        let deck = dir.join("input.cir");
        std::fs::write(
            &deck,
            format!(
                "* sizes\n.hdl \"module.va\"\nV1 in 0 PWL(0 0 1u 1)\n.tran 50n 1u\n{sizes}.end\n"
            ),
        )
        .expect("write deck");
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "run"])
            .arg(&deck)
            .args(["-f", "csv", "--no-store", "-o"])
            .arg(dir.join("result.csv"))
            .output()
            .expect("run rspice");
        assert!(output.status.success(), "{tag}: {output:?}");
        let mut totals: Vec<f64> = std::fs::read_dir(&*dir)
            .expect("list results")
            .map(|entry| entry.expect("result entry").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "csv"))
            .map(|path| {
                let table = std::fs::read_to_string(path).expect("read result");
                let mut lines = common::delimited_data_text(&table, b',').lines();
                let header: Vec<_> = lines.next().expect("header").split(',').collect();
                let last: Vec<_> = lines.last().expect("a row").split(',').collect();
                let cell = |name: &str| -> f64 {
                    let index = header.iter().position(|column| *column == name);
                    last[index.unwrap_or_else(|| panic!("{tag}: no {name} in {header:?}"))]
                        .parse()
                        .expect("numeric cell")
                };
                assert!((cell("V(IN)") - 1.0).abs() < 1e-9, "{tag}");
                cell("X1:total")
            })
            .collect();
        totals.sort_by(f64::total_cmp);
        assert_eq!(totals.len(), 3, "{tag}: {totals:?}");
        for (actual, expected) in totals.iter().zip([1.0, 3.0, 28.0]) {
            assert!((actual - expected).abs() < 1e-9, "{tag}: {totals:?}");
        }
    }
}
