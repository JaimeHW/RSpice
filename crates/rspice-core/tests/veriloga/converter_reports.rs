//! What a run says about the converters on its mixed boundaries, by the names
//! the deck and its modules give them: the noise each adds, an input on a
//! decision threshold, and an output that is x.

use std::path::PathBuf;

use rspice_core::NoAbort;
use rspice_core::analysis::NoiseResult;
use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

use super::log_capture;

struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new(label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock follows Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rspice-converter-reports-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&path).expect("create isolated test directory");
        Self(path)
    }

    fn write(&self, name: &str, source: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, source).expect("write the test source");
        path.display().to_string().replace('\\', "/")
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `body` with the warnings it logs collected, those about the built-in
/// default converters aside.
fn warnings_of<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
    let (value, lines) = log_capture::lines_logged(log::LevelFilter::Warn, body);
    let lines = lines
        .into_iter()
        .filter(|line| !line.contains("built-in default"))
        .collect();
    (value, lines)
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn noise(deck: &str, output: &str, input: &str) -> (Vec<NoiseResult>, Vec<String>) {
    let netlist = parse(deck);
    let (result, warnings) = warnings_of(|| {
        Engine::default().run_noise_named_with_input_source_and_abort(
            &netlist,
            output,
            None,
            input,
            &[1.0e3],
            300.15,
            &NoAbort,
        )
    });
    (
        result.unwrap_or_else(|error| panic!(".noise runs: {error}\n{deck}")),
        warnings,
    )
}

/// The device and mechanism of every contributor whose device is not one of
/// the deck's resistors, sorted.
fn converters(result: &[NoiseResult]) -> Vec<(String, String)> {
    let mut names: Vec<_> = result[0]
        .contributions
        .iter()
        .filter(|contribution| !contribution.identity.device.starts_with(['r', 'R']))
        .map(|contribution| {
            (
                contribution.identity.device.clone(),
                contribution.identity.mechanism.clone().unwrap_or_default(),
            )
        })
        .collect();
    names.sort();
    names
}

fn name(device: &str, mechanism: &str) -> (String, String) {
    (device.to_owned(), mechanism.to_owned())
}

/// The thermal noise of an inserted converter's output resistance is under
/// the port it serves, one bit of a bus by the index its module declares and
/// one element of a code model's vector port by its place. A released bit
/// has no output resistance.
#[test]
fn converter_noise_is_named_by_the_port_it_serves() {
    let directory = TempDirectory::new("noise-names");
    let bus = directory.write(
        "bus.v",
        "`timescale 1ns/1ps\n\
         module bus(d, q, io);\n  input d; output [7:4] q; inout io;\n  reg [7:4] q;\n  \
         initial q = 4'b0x1z;\n  assign io = 1'b1;\nendmodule\n",
    );
    let (result, warnings) = noise(
        &format!(
            "* bus outputs\n.param vcc=2\n.hdl \"{bus}\"\n\
             v0 d 0 0.4 ac 1\nxb d q7 q6 q5 q4 io bus\n\
             r7 q7 o 1k\nr6 q6 o 1k\nr5 q5 o 1k\nr4 q4 o 1k\nri io o 1k\nrl o 0 1k\n\
             .print noise onoise dno(xb.q[7]) dno(xb.q[7],d2a) dni(xb.io)\n\
             .measure noise share integ dno(xb.q[7]) from=1k to=10k\n.end\n"
        ),
        "o",
        "v0",
    );
    assert_eq!(
        converters(&result),
        [
            name("xb.io", "bidir"),
            name("xb.q[5]", "d2a"),
            name("xb.q[6]", "d2a"),
            name("xb.q[7]", "d2a"),
        ]
    );
    assert!(
        !warnings.iter().any(|line| line.contains("noise of")),
        "nothing is left out: {warnings:?}"
    );

    let (result, _) = noise(
        "* one connect rule on code-model outputs\n\
         .param vcc=2\n\
         .connectrules levels\n+ connect d2a #(.vsup(2.0));\n+ connect a2d #(.vsup(2.0));\n\
         v0 a 0 0.4 ac 1\n\
         ainv a [p] inv\n.model inv d_buffer\n\
         alut [a] [p2 p3] lut\n.model lut d_genlut(table_values=\"0110\")\n\
         rp p o 1k\nrq p2 o 1k\nrr p3 o 1k\nrl o 0 1k\n\
         .print noise onoise dno(ainv.out) dno(alut.out[1])\n.end\n",
        "o",
        "v0",
    );
    assert_eq!(
        converters(&result),
        [
            name("AINV.out", "d2a"),
            name("ALUT.out[0]", "d2a"),
            name("ALUT.out[1]", "d2a"),
        ]
    );
}

/// A code model that stands for a noisy part and describes no noise is named
/// once; an ideal block has no noise to leave out.
#[test]
fn a_noise_run_names_the_code_models_whose_noise_it_leaves_out() {
    let deck = |card: &str| {
        format!(
            "* a placed code model\nv1 in 0 dc 1 ac 1\nvc c 0 0.8\nrc c 0 1k\n{card}\n\
             ra a 0 1k\n.end\n"
        )
    };
    let (_, warnings) = noise(
        &deck("asw c %gd(in a) sw\n.model sw aswitch(cntl_off=0 cntl_on=1 r_off=1e6 r_on=1e3)"),
        "a",
        "v1",
    );
    assert_eq!(
        warnings,
        [
            "Noise analysis: the result leaves out the noise of ASW (aswitch), because this code \
          model describes no noise. The part it stands for makes noise of its own, so the result \
          is too low. If that noise matters, use a part that describes it instead: a resistor, a \
          voltage switch, a diode, or an S-parameter block for a line."
        ]
    );
    let (_, warnings) = noise(&deck("ag in a amp\n.model amp gain(gain=2)"), "a", "v1");
    assert_eq!(warnings, [""; 0]);
}

/// An input the solver cannot tell from a threshold is reported with the net
/// and the port, what the run read, and the statement that moves the
/// threshold. A sweep says it once with the first point it was at, and a
/// converter the deck places is named as the deck names it.
#[test]
fn an_input_on_its_threshold_is_reported_by_net_and_port() {
    let directory = TempDirectory::new("threshold");
    let follow = directory.write(
        "follow.v",
        "`timescale 1ns/1ps\nmodule follow(d, q);\n  input d; output q; reg q;\n  \
         initial q = 1'b0;\n  always @(d) q = d;\nendmodule\n",
    );
    let deck = |level: &str| {
        format!(
            "* converter input\n.param vcc=1\n.hdl \"{follow}\"\nvin in 0 {level}\n\
             x1 in q follow\nrq q 0 1k\n.end\n"
        )
    };
    let netlist = parse(&deck("0.5"));
    let (solved, warnings) = warnings_of(|| Engine::default().run_dc_op(&netlist));
    solved.expect("the operating point solves");
    assert_eq!(
        warnings,
        [
            "Operating point: net IN is at 500 mV, too close to the 500 mV threshold of the a2d \
          converter at port x1.d for the solver to tell them apart. The run read it as 0; the \
          opposite reading is just as consistent and can give a different result. Move the net \
          away from the threshold, or set other thresholds in a connect rule with `connect a2d \
          #(.vtlo(<volts>), .vthi(<volts>));`."
        ]
    );

    let netlist = parse(&deck("0"));
    let (swept, warnings) =
        warnings_of(|| Engine::default().run_dc_sweep(&netlist, "vin", 0.0, 1.0, 0.25));
    swept.expect("the sweep solves");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("DC sweep, at sweep value 0.5: net IN is at 500 mV, too close"),
        "{warnings:?}"
    );

    let placed = parse(
        "* the deck's own converter\nva a 0 0.5\naadc [a] [d] adc\n\
         .model adc adc_bridge(in_low=0.4 in_high=0.6)\nadac [d] [y] dac\n\
         .model dac dac_bridge(out_low=0 out_high=1)\nry y 0 1k\n.end\n",
    );
    let (solved, warnings) = warnings_of(|| Engine::default().run_dc_op(&placed));
    solved.expect("the operating point solves");
    assert_eq!(
        warnings,
        [
            "Operating point: net A is at 500 mV, between the 400 mV and 600 mV thresholds of \
             converter AADC, and nothing before this point decided its value, so the run read it \
             as x. Drive the net below 400 mV or above 600 mV, or set other thresholds on its \
             .model line.",
            "Operating point: 1 digital output is x, so its converter drives its level for x \
             instead of a logic 0 or 1. Net Y is driven at 500 mV because AADC outputs x. If this \
             is not intended, check the inputs and the initial state of AADC.",
        ]
    );
}

/// A run says once which nets its converters drive at their level for x, and
/// why: no statement assigns the port, or none has yet. A transient reports
/// only the ports that were x throughout, and a released port is not x.
#[test]
fn a_run_says_once_which_outputs_are_x() {
    let directory = TempDirectory::new("unknown");
    let parts = directory.write(
        "parts.v",
        "`timescale 1ns/1ps\n\
         module parts(d, never, late, stuck, free);\n  input d;\n  \
         output never, late, stuck, free;\n  reg never, late, stuck;\n  wire free;\n  \
         assign free = 1'bz;\n  initial begin #5 late = 1'b1; end\n  \
         initial begin #5 stuck = 1'bx; end\nendmodule\n",
    );
    let netlist = parse(&format!(
        "* outputs without a value\n.param vcc=1\n.hdl \"{parts}\"\nvin in 0 0\n\
         x1 in never late stuck free parts\n\
         r1 never 0 1k\nr2 late 0 1k\nr3 stuck 0 1k\nr4 free 0 1k\n.end\n"
    ));
    let (solved, warnings) = warnings_of(|| Engine::default().run_dc_op(&netlist));
    solved.expect("the operating point solves");
    assert_eq!(
        warnings,
        [
            "Operating point: 3 digital outputs are x, so their converters drive their level for x \
          instead of a logic 0 or 1. Net NEVER is driven at 500 mV because no statement assigns \
          port x1.never; net LATE is driven at 500 mV because port x1.late has no 0 or 1 yet; \
          net STUCK is driven at 500 mV because port x1.stuck has no 0 or 1 yet. If this is not \
          intended, give each port a value, for example with `initial never = 0;`."
        ]
    );

    let (ran, warnings) = warnings_of(|| Engine::default().run_tran(&netlist, 10e-9, 1e-9));
    ran.expect("the transient runs");
    assert_eq!(
        warnings,
        [
            "Transient analysis: 2 digital outputs were x for the whole run, so their converters \
          drove their level for x and never a logic 0 or 1. Net NEVER was driven at 500 mV \
          because no statement assigns port x1.never; net STUCK was driven at 500 mV because \
          port x1.stuck never got a 0 or 1. If this is not intended, give each port a value, for example with `initial \
          never = 0;`."
        ]
    );

    let (swept, warnings) =
        warnings_of(|| Engine::default().run_dc_sweep(&netlist, "vin", 0.0, 0.2, 0.1));
    swept.expect("the sweep solves");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("DC sweep: 3 digital outputs are x at every point, so"),
        "{warnings:?}"
    );
}
