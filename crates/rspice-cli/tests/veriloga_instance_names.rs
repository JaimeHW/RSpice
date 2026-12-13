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

struct Run {
    _dir: TestDirectory,
    output: Output,
    csv: String,
}

fn run(tag: &str, module: &str, deck: &str) -> Run {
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
            "`X1:nope` names nothing inside the Verilog-A instance 'X1' of 'vavis'. It has the \
             port currents X1:d, X1:g and X1:s, the internal node X1.di, the branch current \
             X1:br_rd and the variables X1:ids and X1:gm. Any other variable of the module is \
             read by its own name."
        ),
        "{nothing}"
    );
    let port = run("va_names_port_node", VAVIS, &deck("v(X1.d)")).refused();
    assert!(
        port.contains("names the port 'd' of the Verilog-A instance 'X1' of 'vavis'"),
        "{port}"
    );
    let parameter = run("va_names_parameter", VAVIS, &deck("@X1[kp]")).refused();
    assert!(
        parameter.contains("names the parameter 'kp' of 'vavis'"),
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
