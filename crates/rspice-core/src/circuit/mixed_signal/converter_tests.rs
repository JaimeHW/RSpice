//! The A/D and D/A converters a deck gets, stepped by hand.
//!
//! Each circuit here is built from a deck, so its converters are the ones
//! elaboration inserts at the module's digital ports. The tests then choose
//! the voltages of every candidate instead of solving for them, which fixes
//! what each converter sees and when.

use super::*;
use crate::circuit::scheduler::Trial;
use crate::xspice::verilog::{MAX_CONSECUTIVE_BOUNDARY_FLIPS, MixedSignalHost};

/// The band the decks' A/D converters decide in, and the levels and the
/// resistance their D/A converters drive with.
const RULES: &str = ".connectrules bench\n\
     + connect a2d #(.vsup(1.0), .vthi(0.6), .vtlo(0.4));\n\
     + connect d2a #(.vsup(5.0), .rlo(100.0), .rhi(100.0));\n";

/// An input a rounding past the converters' 0.6 V upper threshold. A sample
/// exactly on a threshold has not crossed it; this one has.
const PAST_HIGH: f64 = 0.6f64.next_up();

/// The analog step floor of a run whose crossings are landed on.
const FLOOR: f64 = 1.0e-20;

/// The circuit elaboration builds from a deck of `cards` with `source` as its
/// Verilog-A/AMS file, and the engine that built it. Nothing has started.
pub(crate) fn elaborated(source: &str, cards: &str) -> (crate::Engine, crate::CircuitData) {
    static FOLDERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let folder = std::env::temp_dir().join(format!(
        "rspice_converter_bench_{}_{}",
        std::process::id(),
        FOLDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&folder).expect("scratch folder");
    let path = folder.join("module.va");
    std::fs::write(
        &path,
        format!("`timescale 1ns/1ns\n`include \"disciplines.vams\"\n{source}"),
    )
    .expect("write the module");
    let deck = format!(
        "* converter bench\n.va \"{}\"\n{RULES}{cards}\n.end\n",
        path.display().to_string().replace('\\', "/")
    );
    let netlist = crate::Netlist::parse(&deck).expect("deck parses");
    let engine = crate::engine::Engine::default().resolved_for_netlist(&netlist);
    let built = engine.build_circuit(&netlist);
    let _ = std::fs::remove_dir_all(&folder);
    let circuit = built.unwrap_or_else(|error| panic!("circuit builds: {error}"));
    (engine, circuit)
}

/// The D/A converter elaboration puts between the event node `event` and the
/// electrical node `node`: 0 V for a 0 and `high` for a 1, behind `ohms`.
pub(crate) fn output_converter(
    name: &str,
    event: usize,
    node: usize,
    high: f64,
    ohms: f64,
) -> crate::xspice::XspiceInstance {
    use crate::xspice::PortConnection;
    let mut instance = crate::xspice::XspiceInstance::new(
        name,
        std::sync::Arc::new(crate::xspice::models::ConnectDac { tracking: false }),
        vec![
            PortConnection::DigitalVector(vec![event]),
            PortConnection::AnalogVector(vec![node]),
        ],
        &[
            ("vlo".into(), 0.0),
            ("vhi".into(), high),
            ("rlo".into(), ohms),
            ("rhi".into(), ohms),
        ],
        &[],
        &[],
        &[],
    )
    .expect("the converter is built");
    instance.init().expect("the converter starts");
    instance
}

/// A deck's circuit and the solution the next candidate is opened with.
pub(super) struct Bench {
    pub(super) circuit: crate::CircuitData,
    solution: Vec<f64>,
    accepted: f64,
    accepted_solution: Vec<f64>,
}

impl Bench {
    /// `source` as the deck's module, with `cards` beside it.
    pub(super) fn new(source: &str, cards: &str) -> Self {
        let (_, mut circuit) = elaborated(source, cards);
        circuit.begin_veriloga_analysis(2).expect("analysis begins");
        circuit
            .start_mixed_digital_execution()
            .expect("the digital half starts");
        let size = circuit.matrix_size();
        let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
        let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
        circuit.link_indices(&matrix);
        circuit.set_analog_step_floor(FLOOR);
        Self {
            circuit,
            solution: vec![0.0; size],
            accepted: 0.0,
            accepted_solution: vec![0.0; size],
        }
    }

    fn row(&self, node: &str) -> usize {
        self.circuit
            .get_node_by_name(node)
            .unwrap_or_else(|| panic!("no node {node}"))
            - 1
    }

    /// The voltage the next candidate has at `node`.
    pub(super) fn set(&mut self, node: &str, volts: f64) {
        let row = self.row(node);
        self.solution[row] = volts;
    }

    /// Open a candidate at `time`, not settled yet.
    fn open(&mut self, kind: TrialKind, time: f64) -> Result<Trial<'_>, SimulationError> {
        self.circuit.open_trial(
            Candidate {
                time,
                dt: time - self.accepted,
                analysis_step: Some((time == 0.0, false)),
            },
            kind,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
        )
    }

    /// Open a candidate at `time`, settle it, and give it to `read` before it
    /// is rolled back.
    pub(super) fn at<T>(
        &mut self,
        kind: TrialKind,
        time: f64,
        read: impl FnOnce(&mut Trial<'_>, &mut [f64]) -> T,
    ) -> T {
        let mut solution = std::mem::take(&mut self.solution);
        let mut trial = self.open(kind, time).expect("the candidate opens");
        trial
            .settle(&crate::abort_signal::NoAbort, &solution)
            .expect("the candidate settles");
        let answer = read(&mut trial, &mut solution);
        drop(trial);
        self.solution = solution;
        answer
    }

    /// Where the solver is sent back to from a candidate at `time`.
    fn root(&mut self, time: f64) -> Option<f64> {
        let stepped = self.circuit.boundary_converter_stepped_at_accepted_point();
        self.at(TrialKind::Inspection, time, |trial, _| {
            trial
                .interior_root(FLOOR, stepped)
                .expect("the inspection succeeds")
        })
    }

    /// Accept the candidate at `time`.
    fn accept(&mut self, time: f64) -> Result<(), SimulationError> {
        let rollback = self.circuit.capture_xspice_acceptance();
        let accepted = self.circuit.accept_mixed_transient_with(
            &crate::abort_signal::NoAbort,
            time,
            time - self.accepted,
            &mut self.solution,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
            time == 0.0,
            false,
            false,
            &mut Vec::new(),
            |_, _, _, _| Ok(()),
        );
        match accepted {
            Ok(_) => {
                self.circuit.commit_xspice_acceptance(rollback);
                self.accepted = time;
                self.accepted_solution.clone_from(&self.solution);
                Ok(())
            }
            Err(error) => {
                self.circuit.restore_xspice_acceptance(rollback);
                Err(error)
            }
        }
    }

    pub(super) fn step_to(&mut self, time: f64) {
        self.accept(time)
            .unwrap_or_else(|error| panic!("{time:e} s is accepted: {error}"));
    }

    /// Move the candidate at `time` to `root`, on the straight line from the
    /// accepted solution to the one it has.
    fn move_to(&mut self, root: f64, time: f64) {
        let share = (root - self.accepted) / (time - self.accepted);
        for (value, start) in self.solution.iter_mut().zip(&self.accepted_solution) {
            *value = start + (*value - start) * share;
        }
    }

    /// Accept `root`, where the circuit sent the candidate at `time` back to.
    fn land(&mut self, root: f64, time: f64) {
        let candidate = self.solution.clone();
        self.move_to(root, time);
        self.step_to(root);
        self.solution = candidate;
    }

    /// Step to `time` as the stepper does, landing on every root on the way.
    fn solve_to(&mut self, time: f64) {
        let mut landings = 0;
        while let Some(root) = self.root(time) {
            self.land(root, time);
            landings += 1;
            assert!(landings < 16, "the roots before {time:e} s run out");
        }
        self.step_to(time);
    }

    /// Accept every activation due before `time`.
    fn run_before(&mut self, time: f64) {
        while let Some(next) = self.next_event().filter(|next| *next < time) {
            self.step_to(next);
        }
    }

    fn read(&self, signal: &str) -> String {
        self.circuit.mixed_signal_hosts[0]
            .read_digital(signal)
            .expect("the signal is the module's")
    }

    /// A real the module recorded with `$realtobits`.
    fn read_real(&self, signal: &str) -> f64 {
        real(&self.circuit.mixed_signal_hosts[0], signal)
    }

    /// When the module's next activation is due.
    fn next_event(&self) -> Option<f64> {
        self.circuit
            .next_hdl_activation()
            .expect("the wheel is readable")
            .map(|activation| activation.seconds())
    }

    /// The conductance and the current the modules and their converters stamp
    /// into `node`'s own row in a Newton evaluation at `time`.
    fn loads(&mut self, node: &str, time: f64) -> (f64, f64) {
        let row = self.row(node);
        let size = self.solution.len();
        let entries: Vec<_> = (0..size)
            .flat_map(|i| (0..size).map(move |j| (i, j, 0.0)))
            .collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
        let mut rhs = vec![0.0; size];
        self.circuit.link_indices(&matrix);
        self.at(TrialKind::Probe, time, |trial, solution| {
            trial
                .circuit_mut()
                .stamp_xspice(&mut matrix, &mut rhs)
                .expect("the converters stamp");
            trial
                .stamp(&mut matrix, &mut rhs, solution, 1.0)
                .expect("the modules stamp");
        });
        let slot = matrix.get_index(row, row).unwrap().offset();
        (matrix.values_mut()[slot], rhs[row])
    }
}

/// A real `host` recorded with `$realtobits`.
fn real(host: &MixedSignalHost, signal: &str) -> f64 {
    let bits = host
        .read_digital(signal)
        .expect("the signal is the module's");
    f64::from_bits(u64::from_str_radix(&bits, 2).unwrap_or_else(|_| panic!("`{signal}` is {bits}")))
}

/// `p` loaded by the module's own analog block, an A/D input `sense`, and `q`
/// through the module's `dac` onto `drive`. The edge process suspends on a
/// `#2`, which is what makes the tick an edge was published into readable from
/// the wheel.
const MIXED: &str = r#"
module mixed_runtime(p, n, adc, clk, q, dac);
  inout p, n;
  electrical p, n;
  input adc, clk;
  output q, dac;
  wire adc, clk, dac;
  reg q;
  reg [63:0] woke;
  initial begin q = 1'b0; woke = 64'd0; end
  always @(posedge adc or posedge clk) begin
    woke = $realtobits($abstime);
    q <= ~q;
    #2 q <= 1'b0;
  end
  assign dac = q;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

/// Ticks of [`MIXED`]'s `#2`.
const EDGE_PROCESS_DELAY_TICKS: u64 = 2;

fn mixed() -> Bench {
    Bench::new(
        MIXED,
        "x1 p 0 sense clk q drive mixed_runtime\nrp p 0 1k\nrs sense 0 1k\nrd drive 0 1k",
    )
}

/// The seconds of a tick of the one-nanosecond grid, as a deck spells them.
fn tick_seconds(ticks: u64) -> f64 {
    format!("{ticks}e-9").parse().expect("a time")
}

/// The tick of the one-nanosecond grid nearest `seconds`.
fn nearest_tick(seconds: f64) -> u64 {
    (seconds / 1.0e-9).round() as u64
}

#[test]
fn continuous_stamp_and_bridge_delta_cycles_interleave_at_one_timepoint() {
    let mut bench = mixed();
    bench.set("p", 1.0);
    let (conductance, _) = bench.loads("p", 0.0);
    assert!(
        (conductance - 0.001).abs() < 1e-15,
        "the analog equation stamps every evaluation: {conductance}"
    );
    bench.step_to(0.0);

    bench.set("sense", 1.0);
    // The converter the crossing moved drives the analog solution from the
    // first instant after this timepoint: the timepoint itself is solved with
    // the level the trial opened with.
    assert_eq!(bench.loads("drive", 1.0e-9).1, 0.0);
    bench.at(TrialKind::Probe, 1.0e-9, |trial, _| {
        let host = &trial.hosts_mut()[0];
        assert_eq!(host.read_digital("q").unwrap(), "1");
        assert_eq!(host.read_digital("dac").unwrap(), "1");
    });
    bench.step_to(1.0e-9);

    // 5 V behind 100 ohms.
    let (conductance, current) = bench.loads("drive", 2.0e-9);
    assert!((conductance - 0.01).abs() < 1e-15, "{conductance}");
    assert!((current - 0.05).abs() < 1e-15, "{current}");
    // Ground has no row of its own, so the converter's drive reaches only the
    // row of the node it drives, never the module's own terminal.
    let (conductance, current) = bench.loads("p", 2.0e-9);
    assert!((conductance - 0.001).abs() < 1e-15, "{conductance}");
    assert!(current.abs() < 1e-15, "{current}");
}

#[test]
fn an_ad_transition_is_dated_by_its_interpolated_crossing() {
    let mut bench = mixed();
    // The first sample of each input decides a 0. There is no step to
    // interpolate inside at time zero, so it is dated there.
    let (_, roots) = bench.at(TrialKind::Probe, 0.0, |trial, _| trial.settle_record());
    assert_eq!(roots, [[(true, Some(0.0)); 2]]);
    bench.step_to(0.0);

    // The input ramps 0 V to 1 V across the nanosecond ending at 1 ns, and
    // the converter's upper threshold is 0.6 V. The crossing is six tenths of
    // the way through the step, not at its end.
    bench.set("sense", 1.0);
    bench.solve_to(1.0e-9);
    let crossing = bench.read_real("woke");
    assert!(
        (crossing - 0.6e-9).abs() < 1.0e-21,
        "expected the interpolated crossing at 0.6 ns, got {crossing:e}"
    );
}

/// A step a D/A converter moved in carries no interior A/D root.
///
/// The voltage moved because the converter moved it, at the tick it moved on,
/// so there is nothing for the analog solver to go back and find: the
/// interval's own solution never passed through the threshold. Asking for one
/// is the refinement storm: the solver rejects the step, halves it, lands on
/// the same event again, and repeats until it reaches its floor.
#[test]
fn a_step_a_boundary_moved_in_has_no_interior_root() {
    let mut bench = mixed();
    bench.step_to(0.0);
    bench.step_to(1.0e-9);
    assert_eq!(
        bench.next_event(),
        None,
        "this interval has to start with an empty wheel to be a control"
    );

    // A rising crossing inside (1 ns, 2 ns] with no drive moving: an interior
    // root, and the solver is asked to land on it.
    bench.set("sense", 1.0);
    let target = bench
        .root(2.0e-9)
        .expect("a crossing with no D/A movement is an interior root");
    assert!(
        target > 1.0e-9 && target < 2.0e-9,
        "the root must be inside the step, got {target:e}"
    );

    // The same crossing in a trial the circuit reports a D/A movement for is
    // that movement's own transition, not a root inside the interval.
    let stepped = bench.circuit.boundary_converter_stepped_at_accepted_point();
    let solution = bench.solution.clone();
    let mut trial = bench
        .open(TrialKind::Inspection, 2.0e-9)
        .expect("the candidate opens");
    trial.hosts_mut()[0].note_shared_digital_feedback();
    trial
        .settle(&crate::abort_signal::NoAbort, &solution)
        .expect("the candidate settles");
    assert_eq!(
        trial.interior_root(FLOOR, stepped).unwrap(),
        None,
        "a drive that moved inside the step leaves no interior root"
    );
    drop(trial);

    // Publish the crossing for real. The edge process drives `dac` from `q`,
    // so this step moves the D/A converter and the wheel is left due at tick 4
    // by the `#2`.
    bench.step_to(2.0e-9);
    let resume = bench
        .next_event()
        .expect("the crossing woke the edge process onto its `#2`");
    assert_eq!(
        (resume / 1.0e-9).round() as u64,
        2 + EDGE_PROCESS_DELAY_TICKS,
        "the resume must be the `#2` after the publication tick, got {resume:e}"
    );
}

/// The other half of the same rule: a step the discrete half moved an
/// *analog-read variable* in carries no interior root towards the crossing
/// that movement caused either.
///
/// The feedback path here is a variable rather than a D/A converter, which is
/// exactly what a rule watching only the converters misses. `ca`'s own
/// crossing is interior and stays interior: nothing digital had moved when the
/// first iterate found it. `cb`'s is found on the re-solve `gain` caused, and
/// interpolating it over the whole step would ask the controller to land at
/// 1.2 ns, *before* the 1.6 ns edge that caused it, on a solution that never
/// existed. The root the controller is given is `ca`'s, and only `ca`'s.
#[test]
fn a_step_a_discrete_read_moved_in_has_no_interior_root() {
    // `gain` is the analog-read discrete quantity. Every digital write here
    // reaches the continuous problem.
    let mut bench = Bench::new(
        r#"
module discrete_feedback(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  initial gain = 1;
  always @(posedge ca) gain = 2;
  analog I(p, n) <+ gain * V(p, n) / 1000.0;
endmodule
"#,
        "x1 p 0 a b discrete_feedback\nrp p 0 1k\nra a 0 1k\nrb b 0 1k",
    );
    bench.step_to(0.0);
    bench.step_to(1.0e-9);

    // The control: the same `cb` ramp with nothing digital moving ahead of it.
    // 0 V to 3 V across (1 ns, 2 ns] puts the 0.6 V threshold a fifth of the
    // way in, and the controller is asked to land there.
    bench.set("b", 3.0);
    let control = bench
        .root(2.0e-9)
        .expect("a crossing with no feedback before it is an interior root");
    assert!(
        (control - 1.2e-9).abs() < 1.0e-12,
        "the control must be the interpolated crossing at 1.2 ns, got {control:e}"
    );

    // The first iterate: `ca` crosses six tenths of the way through the step,
    // and the process it wakes writes `gain`. Then the re-solve that feedback
    // caused, over the same interval: `cb` crosses on it, and a plain
    // interpolation would date that at 1.2 ns.
    bench.set("a", 1.0);
    bench.set("b", 0.0);
    let b = bench.row("b");
    let target = bench
        .at(TrialKind::Inspection, 2.0e-9, |trial, solution| {
            solution[b] = 3.0;
            trial
                .settle(&crate::abort_signal::NoAbort, solution)
                .expect("the re-solve settles");
            trial
                .interior_root(FLOOR, false)
                .expect("the inspection succeeds")
        })
        .expect("`ca`'s own crossing is still an interior root");
    assert!(
        (target - 1.6e-9).abs() < 1.0e-12,
        "the only interior root is `ca`'s own crossing at 1.6 ns, got {target:e}"
    );
    assert!(
        target > control,
        "the controller must not be sent back to the {control:e} s artefact the \
         re-solve produced, and was sent to {target:e} s"
    );
}

/// The same module twice: once with the analog block reading what the discrete
/// half writes, once without.
///
/// `gain` is written on `posedge ca` either way, so the discrete halves are
/// identical and only the feedback path differs.
///
/// The analog block takes `gain` in an event body on the same edge: a
/// continuous read of it would see its left limit at the edge's own timepoint
/// and move nothing there, and an event body is the path that feeds a write
/// back into the timepoint it was made at.
const LANDING_FEEDBACK: &str = r#"
module landing(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  reg [63:0] at_a, at_b;
  real g;
  initial begin gain = 1; at_a = 64'd0; at_b = 64'd0; end
  always @(posedge ca) begin gain = 2; at_a = $realtobits($abstime); end
  always @(posedge cb) at_b = $realtobits($abstime);
  analog begin
    @(initial_step) g = gain;
    @(posedge ca) g = gain;
    I(p, n) <+ g * V(p, n) / 1000.0;
  end
endmodule
"#;

/// [`LANDING_FEEDBACK`] with the analog block's read of `gain` deleted and
/// nothing else changed.
const LANDING_NO_FEEDBACK: &str = r#"
module landing(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  initial gain = 1;
  always @(posedge ca) gain = 2;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

/// `source`'s module accepted at 0 and 1 ns with both inputs low.
fn landing(source: &str) -> Bench {
    let mut bench = Bench::new(
        source,
        "x1 p 0 a b landing\nrp p 0 1k\nra a 0 1k\nrb b 0 1k",
    );
    bench.step_to(0.0);
    bench.step_to(1.0e-9);
    bench
}

/// The rule of `a_step_a_discrete_read_moved_in_has_no_interior_root` seen
/// across the boundary the engine actually re-solves over: the write is in a
/// Newton probe the solver has already rolled back.
///
/// The case above hands one trial two iterates, so the store still shows
/// `gain` moved when the second crossing is dated. The engine never does that.
/// It opens, settles, stamps and rolls back a probe trial per Newton
/// evaluation, and the inspection that decides the candidate opens a fresh
/// trial from the accepted store. The write lands in one probe; the solution
/// it moved is what the *next* evaluation solves; and the trial that dates the
/// resulting crossing was opened after the write was undone. No reading of the
/// store can see it.
///
/// So the fact is latched per candidate instead. What that has to get right is
/// both halves: the converter that crossed *before* the write keeps the
/// instant the circuit gave it and is still offered to the controller as a
/// root, and the one that only appears *after* it is dated where its cause is.
#[test]
fn a_crossing_a_rolled_back_probe_fed_back_into_is_dated_where_its_cause_is() {
    let mut bench = landing(LANDING_FEEDBACK);

    // Newton probe *k* at 2 ns. `ca` reaches a rounding past its threshold at
    // the endpoint, where the refinement puts a step it is resolving a root
    // on, and the process it wakes writes `gain`. `cb` is still low: the
    // solver has not yet re-solved with what that write moved. The probe then
    // rolls back, taking the write with it.
    bench.set("a", PAST_HIGH);
    bench.at(TrialKind::Probe, 2.0e-9, |_, _| ());

    // The inspection, over the same interval: the candidate carries what the
    // write moved, so `cb` crosses on it, while the store this trial opened
    // from shows `gain = 1`. Interpolated over the whole step, `cb` would date
    // a fifth of the way in and the refinement would send the controller to a
    // root *behind* the landing it just reached: the bisection ladder.
    bench.set("b", 3.0);
    assert_eq!(
        bench.root(2.0e-9),
        None,
        "`cb` moved on what the rolled-back probe wrote, so there is no root \
         behind this landing for the controller to be sent back to"
    );

    // The other half, on the same latch: `ca` crosses a fifth short of the
    // endpoint this time, which is the circuit's own root and was published
    // before the write. It keeps its interpolated instant and is still the
    // root the controller is given: 1.6 ns, never `cb`'s 1.2 ns artefact, and
    // never the endpoint.
    bench.set("a", 1.0);
    let root = bench
        .root(2.0e-9)
        .expect("the crossing that happened before the write is still a root");
    assert!(
        (root - 1.6e-9).abs() < 1.0e-12,
        "the root must be `ca`'s own crossing at 1.6 ns, not the 1.2 ns instant \
         interpolating `cb` would invent, and not the endpoint a positional rule \
         would raise `ca` onto: got {root:e}"
    );

    // And the instants say the same thing: the carried crossing is dated where
    // its cause is rather than a fifth of a step ahead of it.
    bench.set("a", PAST_HIGH);
    bench.step_to(2.0e-9);
    let (cause, carried) = (bench.read_real("at_a"), bench.read_real("at_b"));
    assert!(
        (carried - 2.0e-9).abs() < 1.0e-21,
        "the carried crossing belongs at the endpoint its cause is on, 2 ns: it \
         was dated {carried:e} s, and interpolating it over the step would have \
         said 1.2e-9 s"
    );
    assert!(
        (cause - 2.0e-9).abs() < 1.0e-21,
        "the trial ended on `ca`'s own crossing at 2 ns, got {cause:e}"
    );
}

/// The control the pin above is worth nothing without: the same two trials on
/// a module whose analog block does not read what the discrete half writes.
///
/// `posedge ca` still fires and still writes `gain`, and the trial still ends
/// on `ca`'s crossing. Nothing continuous moved, so `cb`'s crossing is the
/// circuit's own: an interior root at 1.2 ns that the controller is sent to
/// land on. A rule that dated `cb` at the endpoint here would be dating it by
/// where it fell relative to the landing, and this deck has no feedback path
/// at all for it to have fallen behind.
#[test]
fn a_probe_that_moved_nothing_the_analog_block_reads_leaves_the_interior_root() {
    let mut bench = landing(LANDING_NO_FEEDBACK);
    bench.set("a", PAST_HIGH);
    bench.at(TrialKind::Probe, 2.0e-9, |trial, _| {
        assert_eq!(trial.hosts_mut()[0].read_digital("ca").unwrap(), "1");
    });
    bench.set("b", 3.0);
    let root = bench
        .root(2.0e-9)
        .expect("a crossing nothing carried is an interior root");
    assert!(
        (root - 1.2e-9).abs() < 1.0e-12,
        "`cb`'s own crossing at 1.2 ns is the root, even though the trial ends on \
         `ca`'s: got {root:e}"
    );
}

/// The control the whole distinction rests on: the discrete half runs inside
/// the interval and moves no drive, while the circuit carries an analog input
/// across a threshold.
///
/// A divider, a counter or a state machine ticking is not a reason to stop
/// interpolating. That crossing is the circuit's own, it keeps its
/// interpolated instant and its interior root, and dating it at the endpoint
/// instead would be a setup/hold-class error on a sampling edge.
#[test]
fn a_wheel_that_moves_no_boundary_leaves_the_circuits_own_crossing_interior() {
    // `spin` schedules an activation at tick 3 that assigns a variable no
    // converter reads. `dac` is written once, in `initial`, so the D/A
    // converter's level is fixed for the whole run.
    let mut bench = Bench::new(
        r#"
module spin(p, n, adc, dac);
  inout p, n;
  electrical p, n;
  input adc; wire adc;
  output dac; reg dac;
  reg spun;
  initial begin dac = 1'b0; spun = 1'b0; #3 spun = 1'b1; end
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#,
        "x1 p 0 sense drive spin\nrp p 0 1k\nrs sense 0 1k\nrd drive 0 1k",
    );
    bench.step_to(0.0);
    let due = bench
        .next_event()
        .expect("the module scheduled its tick-3 activation");
    assert_eq!(
        (due / 1.0e-9).round() as u64,
        3,
        "the control needs an activation inside the step, got {due:e}"
    );

    // One step from zero that ends ON the activation, which is where the step
    // controller has to put it: a trial ending past a scheduled activation is
    // a missed breakpoint. The endpoint is the wheel's own instant rather than
    // the `3.0e-9` that spells it, because `3.0e-9` parses a hair below three
    // ticks and would floor into tick 2.
    bench.set("sense", 1.0);
    bench.at(TrialKind::Inspection, due, |trial, _| {
        assert_eq!(
            trial.hosts_mut()[0].read_digital("spun").unwrap(),
            "1",
            "the tick-3 activation must run inside this trial for it to be a control"
        );
    });
    let target = bench.root(due).expect(
        "a wheel that ticks without moving a drive must leave the circuit's own \
         crossing an interior root",
    );
    // It is the interpolated crossing, not the endpoint: 0 V to 1 V across the
    // step puts the 0.6 V threshold at 1.8 ns.
    assert!(
        (target - 1.8e-9).abs() < 1.0e-12,
        "the root must be the interpolated crossing at 1.8 ns, got {target:e}"
    );
}

/// **The accepted-flip ceiling, kept.** A boundary that moves at every
/// accepted timepoint with nothing scheduled to explain it is still refused at
/// the ceiling, with the count in the message.
///
/// The deck-level fixtures for cross-domain feedback all refuse at *startup*,
/// from the rejected-probe diagnostic, so none of them reaches this path at
/// all: an accepted-history refusal needs a loop that settles inside each
/// timepoint and moves again at the next one. The module here has no schedule
/// of its own: its D/A output moves only because the analog side moved its
/// A/D input.
#[test]
fn a_boundary_flip_run_refuses_a_move_no_schedule_explains() {
    let mut bench = Bench::new(
        r#"
module unscheduled_flip(p, n, adc, dac);
  inout p, n;
  electrical p, n;
  input adc; wire adc;
  output dac; reg dac;
  initial dac = 1'b0;
  always @(adc) dac = ~dac;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#,
        "x1 p 0 sense drive unscheduled_flip\nrp p 0 1k\nrs sense 0 1k\nrd drive 0 1k",
    );
    let mut refusal = None;
    for tick in 0..(u64::from(MAX_CONSECUTIVE_BOUNDARY_FLIPS) + 16) {
        bench.set("sense", if tick % 2 == 1 { 1.0 } else { 0.0 });
        if let Err(error) = bench.accept(tick_seconds(tick)) {
            refusal = Some(error.to_string());
            break;
        }
    }
    let error = refusal
        .expect("a boundary the analog side moves at every accepted timepoint must be refused");
    assert_eq!(
        bench.next_event(),
        None,
        "the module must have nothing scheduled, or the refusal proves nothing about \
         an unexplained move"
    );
    let moves = MAX_CONSECUTIVE_BOUNDARY_FLIPS + 1;
    assert!(
        error.contains(&format!("moved {moves} times")) && error.contains("driven by the module"),
        "the refusal must report the run that tripped the ceiling: {error}"
    );
    assert!(
        error.contains("consecutive accepted timepoints"),
        "this is the accepted-history ceiling, not the settle one: {error}"
    );
}

/// **The schedule's own tick, not counted.** A clock that moves its D/A
/// converter at every accepted timepoint runs past the ceiling.
///
/// One activation per tick and one accepted timepoint per activation is what a
/// stepper does with a clock whose period is a few minimum steps, and it used
/// to be refused here as a zero-delay loop at the 129th point, the analog side
/// having taken no part in any of them. The vacuity guard is the move count:
/// the boundary has to actually move at more accepted points than the ceiling
/// for the run to say anything.
#[test]
fn a_boundary_flip_run_does_not_count_a_scheduled_clocks_own_tick() {
    let mut bench = Bench::new(
        r#"
module scheduled_flip(p, n, dac);
  inout p, n;
  electrical p, n;
  output dac; reg dac;
  initial dac = 1'b0;
  always #1 dac = ~dac;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#,
        "x1 p 0 drive scheduled_flip\nrp p 0 1k\nrd drive 0 1k",
    );
    bench.step_to(0.0);
    let mut previous = bench.read("dac");
    let mut moves = 0_u32;
    for tick in 1..(u64::from(MAX_CONSECUTIVE_BOUNDARY_FLIPS) + 40) {
        bench.step_to(tick_seconds(tick));
        let now = bench.read("dac");
        if now != previous {
            moves += 1;
        }
        previous = now;
    }
    assert!(
        moves > MAX_CONSECUTIVE_BOUNDARY_FLIPS,
        "the clock has to move the boundary at more accepted timepoints than the \
         ceiling for this to be the case it is about, saw {moves}"
    );
}

/// Drive one A/D crossing inside a chosen step and report the tick its
/// transition was published into.
///
/// The tick is read back through the design: [`MIXED`]'s edge process suspends
/// on `#2` immediately after the edge, so the resume it leaves behind sits
/// exactly two ticks after the slot the transition was published into.
///
/// The step runs from `previous_time` at `previous_voltage`, still under the
/// 0.6 V threshold, to `time` at 1 V, so the crossing is at
/// `time - (time - previous_time) * (1.0 - 0.6) / (1.0 - previous_voltage)`.
fn published_tick_of_one_crossing(previous_time: f64, previous_voltage: f64, time: f64) -> u64 {
    let mut bench = mixed();
    bench.step_to(0.0);
    assert_eq!(
        bench.next_event(),
        None,
        "deciding a 0 must not have woken the edge process"
    );
    bench.set("sense", previous_voltage);
    bench.step_to(previous_time);
    assert_eq!(bench.read("adc"), "0", "the far end is below the threshold");
    bench.set("sense", 1.0);
    bench.solve_to(time);
    assert_eq!(bench.read("adc"), "1", "the input crossed the threshold");
    let resume = bench
        .next_event()
        .expect("the edge process suspended on its `#2`");
    nearest_tick(resume) - EDGE_PROCESS_DELAY_TICKS
}

/// **Verilog-AMS LRM 2.4 section 7.3.6.1**, upper half: an A/D transition
/// whose interpolated crossing is past the middle of its tick belongs to the
/// *next* tick, because that is the nearest one.
///
/// The crossing is at 2.86 ns and the stepper lands on it, so the tick of the
/// landing itself, the floored one, is 2. The nearest tick is 3.
#[test]
fn a_crossing_past_the_middle_of_its_tick_publishes_into_the_next_one() {
    assert_eq!(
        published_tick_of_one_crossing(2.8e-9, 0.0, 2.9e-9),
        3,
        "a crossing at 2.86 ns is nearest tick 3, not tick 2"
    );
}

/// **Section 7.3.6.1**, lower half: a crossing before the middle of its tick
/// belongs to that tick, however far into later ones the step that found it
/// reached.
///
/// The step runs to 3.4 ns, past tick 3, and the crossing is at 2.4 ns. The
/// candidate that found it is solved again at the crossing, so tick 2 is still
/// ahead of the digital half when the transition is published. The same step
/// started later crosses at 2.6 ns, past the middle, and goes to tick 3: the
/// tick is the nearest one, not the floor.
#[test]
fn a_crossing_before_the_middle_of_its_tick_publishes_into_that_tick() {
    assert_eq!(
        published_tick_of_one_crossing(0.9e-9, 0.0, 3.4e-9),
        2,
        "a crossing at 2.4 ns is nearest tick 2, not the tick 3 its step ends in"
    );
    assert_eq!(
        published_tick_of_one_crossing(1.4e-9, 0.0, 3.4e-9),
        3,
        "a crossing at 2.6 ns is nearest tick 3, not the tick 2 it is in"
    );
}

/// **Section 7.3.6.1**, the tie. A crossing landing exactly on a half tick is
/// equidistant from two ticks, and `f64::round` is half-away-from-zero, so it
/// goes to the later one.
///
/// The step runs from 2.1 ns at 0.2 V to 2.9 ns at 1.0 V, so the 0.6 V
/// threshold is crossed exactly half way, at 2.5 ns. The direction of the tie
/// is pinned rather than left to be discovered, because it decides which slot
/// a dead-centre transition is published into.
#[test]
fn a_crossing_exactly_on_the_half_tick_publishes_into_the_later_one() {
    assert_eq!(
        published_tick_of_one_crossing(2.1e-9, 0.2, 2.9e-9),
        3,
        "a crossing at exactly 2.5 ns ties, and the tie goes to tick 3"
    );
}

/// The delay [`reaction`]'s process waits, in ticks.
const REACTION_DELAY_TICKS: u64 = 3;

/// A module that reacts to a change of its input after a declared delay, so
/// the tick the change was published into is readable from the wheel. Its
/// input is settled low, and its reaction to that is over.
fn reaction() -> Bench {
    let mut bench = Bench::new(
        r#"
module delayed_reaction(p, n, c, y);
  inout p, n;
  electrical p, n;
  input c;
  output y;
  wire c;
  reg y;
  initial y = 1'b0;
  always @(c) #3 y = ~y;
  analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#,
        "x1 p 0 sense drive delayed_reaction\nrp p 0 1k\nrs sense 0 1k\nrd drive 0 1k",
    );
    bench.step_to(0.0);
    bench.run_before(tick_seconds(REACTION_DELAY_TICKS + 1));
    bench
}

/// Move the input to `volts` on the step that ends at `time`, and report where
/// it crossed its threshold and the tick that change was published into.
fn publish_change(bench: &mut Bench, time: f64, volts: f64) -> (f64, u64) {
    bench.run_before(time);
    bench.set("sense", volts);
    let before = bench.read("c");
    while bench.read("c") == before {
        let root = bench
            .root(time)
            .expect("the input crosses its threshold inside the step");
        bench.land(root, time);
    }
    let woken = bench
        .next_event()
        .expect("a change of the input schedules the module's reaction");
    let published = nearest_tick(woken)
        .checked_sub(REACTION_DELAY_TICKS)
        .expect("an activation is at least the reaction delay past its cause");
    assert_eq!(
        woken.to_bits(),
        tick_seconds(published + REACTION_DELAY_TICKS).to_bits(),
        "an activation is on the grid"
    );
    (bench.accepted, published)
}

/// The tick grid the mixed route runs on is one nanosecond.
///
/// Every bound below is stated against this number, so it is checked through a
/// module actually running.
#[test]
fn the_tick_grid_is_one_nanosecond() {
    let mut bench = reaction();
    bench.step_to(7.0e-9);
    // A crossing published into tick 7 wakes the process 3 ticks later, at
    // 10 ns exactly.
    bench.set("sense", 3.3);
    bench.solve_to(7.5e-9);
    let woken = bench.next_event().expect("the reaction is due");
    assert_eq!(
        woken.to_bits(),
        1.0e-8f64.to_bits(),
        "a crossing at 7.09 ns must wake a 3-tick delay at 10 ns, got {woken:e}"
    );
}

/// **Bound 1.** A converter's edge is published into the tick nearest the
/// crossing that caused it (Verilog-AMS LRM 2.4 section 7.3.6.1), so the two
/// are never more than half a tick apart.
///
/// The publication instant is read back through the schedule: the module waits
/// `REACTION_DELAY_TICKS` after the change.
///
/// The times are deliberately off-grid, spaced by an increment whose
/// fractional nanosecond part does not repeat, so the bound is exercised at
/// many different distances from a tick rather than at one.
#[test]
fn a_published_edge_lands_within_half_a_tick_of_the_crossing_that_caused_it() {
    const MEASUREMENTS: usize = 200;
    /// Irrational enough in nanoseconds that the fractional part walks the
    /// whole tick rather than cycling through a few values.
    const SPACING: f64 = 7.271_828_182_845_9e-9;
    const START: f64 = 3.318_309_886e-9;

    let delta = tick_seconds(1);
    let mut bench = reaction();
    let (mut early, mut late) = (0.0f64, 0.0f64);
    let mut total = 0.0f64;
    let mut deep = 0usize;
    for index in 0..MEASUREMENTS {
        let time = START + SPACING * index as f64;
        // Alternate the input, so every step publishes a change.
        let volts = if index % 2 == 0 { 3.3 } else { 0.0 };
        let (crossing, published) = publish_change(&mut bench, time, volts);
        assert_eq!(
            published,
            nearest_tick(crossing),
            "edge {index}: the publication tick must be the one nearest {crossing:e} s"
        );
        let error = crossing - tick_seconds(published);
        assert!(
            error.abs() <= 0.5 * delta,
            "edge {index}: the quantization error {error:e} s is more than half a tick"
        );
        early = early.min(error);
        late = late.max(error);
        total += error.abs();
        if error.abs() > 0.25 * delta {
            deep += 1;
        }
    }

    // Vacuity: the grid has to be doing something, or a bound on its error is
    // a bound on nothing.
    assert!(
        deep >= MEASUREMENTS / 4,
        "at least a quarter of the edges must land more than a quarter of a tick from one, or \
         the times chosen are not exercising the grid: {deep} of {MEASUREMENTS}"
    );
    assert!(
        late > 0.45 * delta && early < -0.45 * delta,
        "the worst errors must approach half a tick both ways, saw {early:e} s and {late:e} s"
    );
    // And the sum is what an accumulating mapping would have produced by the
    // end. Stating it here is what makes the per-edge bound above a no-drift
    // claim rather than a per-edge one.
    assert!(
        total > 25.0 * delta,
        "the errors must sum to many ticks, or 'they do not accumulate' says nothing: \
         {total:e} s"
    );
}

/// **Bound 2.** The error does not accumulate: the last edge of a long run is
/// bounded by half a tick, not by the number of edges before it.
///
/// Asserted as a comparison rather than as a repeat of bound 1: the errors of
/// the first ten edges and of the last ten are drawn from the same interval,
/// and the run between them is long enough that a mapping carrying even a
/// single ulp of residue per edge would separate them.
#[test]
fn a_long_chain_of_crossings_accumulates_no_quantization_drift() {
    const MEASUREMENTS: usize = 400;
    const SPACING: f64 = 5.772_156_649e-9;
    const START: f64 = 3.577e-9;

    let half = 0.5 * tick_seconds(1);
    let mut bench = reaction();
    let mut errors = Vec::with_capacity(MEASUREMENTS);
    for index in 0..MEASUREMENTS {
        let time = START + SPACING * index as f64;
        let volts = if index % 2 == 0 { 3.3 } else { 0.0 };
        let (crossing, published) = publish_change(&mut bench, time, volts);
        errors.push((crossing - tick_seconds(published)).abs());
    }

    let last = errors.last().copied().expect("the run produced edges");
    assert!(
        last <= half,
        "the {MEASUREMENTS}th edge's error {last:e} s must still be under half a tick, not \
         {MEASUREMENTS} of them"
    );
    let worst_early = errors[..10].iter().copied().fold(0.0, f64::max);
    let worst_late = errors[MEASUREMENTS - 10..]
        .iter()
        .copied()
        .fold(0.0, f64::max);
    assert!(
        worst_late <= half && worst_early <= half,
        "both ends of the run must be inside half a tick: {worst_early:e} then {worst_late:e}"
    );
    // The simulated span is what makes the claim worth making.
    let span = START + SPACING * (MEASUREMENTS - 1) as f64;
    assert!(
        span > 2.0e-6,
        "the run must span microseconds for a per-edge residue to have shown, saw {span:e} s"
    );
}

/// The accepted point the crossing tests below step from, and the step.
const START: f64 = 10.0e-9;
const STEP: f64 = 0.9e-9;

/// The voltage whose ramp from 0 V crosses the 0.6 V threshold `fraction` of
/// the way through a step.
fn ramp_reaching_threshold_at(fraction: f64) -> f64 {
    0.6 / fraction
}

/// Where a linear ramp from 0 V to `volts` over [`STEP`] passes 0.6 V.
fn analytic_crossing(volts: f64) -> f64 {
    (START + STEP) - STEP * (volts - 0.6) / volts
}

/// `$abstime` inside a process woken by an A/D crossing is the crossing, not
/// the endpoint of the step that found it.
///
/// The ramp is linear and starts at the accepted point, so the crossing has a
/// closed form. Two fractions are measured because the tick the transition is
/// published into is the *nearest* one to the crossing and the two fall either
/// side of a half tick: at 0.4 of a tick past the accepted point the crossing
/// rounds back onto the tick it is in, at 0.8 it rounds forward onto the next
/// one. `$abstime` is the same quantity in both, and `$realtime` follows it
/// rather than the endpoint.
#[test]
fn an_a_d_woken_process_reads_the_crossing_as_its_absolute_time() {
    for fraction in [0.4 / 0.9, 0.8 / 0.9] {
        let mut bench = mixed();
        bench.step_to(0.0);
        bench.step_to(START);
        let volts = ramp_reaching_threshold_at(fraction);
        bench.set("sense", volts);
        bench.solve_to(START + STEP);

        let expected = analytic_crossing(volts);
        let woke = bench.read_real("woke");
        assert!(
            (woke - expected).abs() <= 1.0e-21,
            "a process woken by the crossing at {expected:.16e} s read $abstime {woke:.16e} s"
        );
        let resume = bench.next_event().expect("the process waits on its `#2`");
        assert_eq!(
            nearest_tick(resume) - EDGE_PROCESS_DELAY_TICKS,
            nearest_tick(expected),
            "$realtime must name the tick the crossing at {expected:.16e} s belongs to"
        );
    }
}

/// Two A/D inputs on one module whose processes record the instant and the
/// tick they ran at. `gain` is what the first crossing's process writes and
/// the analog half reads back: the feedback that makes the solver re-solve the
/// same candidate and find the second crossing on a later Newton iteration.
fn two_inputs(feedback: bool) -> Bench {
    let mut bench = Bench::new(
        &format!(
            r#"
module crossings(p, n, ca, cb, ya, yb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  output ya, yb;
  wire ca, cb;
  reg ya, yb;
  reg [63:0] at_a, at_b, rt_a, rt_b;
  integer gain;
  initial begin
    ya = 1'b0; yb = 1'b0; gain = 1;
    at_a = 64'd0; at_b = 64'd0; rt_a = 64'd0; rt_b = 64'd0;
  end
  always @(posedge ca) begin
    gain = 2;
    at_a = $realtobits($abstime);
    rt_a = $realtobits($realtime);
    #1 ya = ~ya;
  end
  always @(posedge cb) begin
    at_b = $realtobits($abstime);
    rt_b = $realtobits($realtime);
    #1 yb = ~yb;
  end
  analog I(p, n) <+ {} V(p, n) / 1000000.0;
endmodule
"#,
            if feedback { "gain *" } else { "" }
        ),
        "x1 p 0 a b ya yb crossings\nrp p 0 1k\nra a 0 1k\nrb b 0 1k",
    );
    bench.step_to(0.0);
    bench.step_to(START);
    bench
}

/// Two inputs that crossed at two instants inside one step publish at two
/// ticks, earliest first.
///
/// The crossings are placed 0.4 and 0.6 of a tick past the accepted point, so
/// they round to two different ticks. Each reaction is a single tick, which
/// turns the two publication ticks into two activations: one process flips at
/// the first, the other only at the second.
#[test]
fn two_crossings_in_one_step_publish_at_their_own_ticks_in_order() {
    let mut bench = two_inputs(false);
    let early = ramp_reaching_threshold_at(0.4 / 0.9);
    let late = ramp_reaching_threshold_at(0.6 / 0.9);
    bench.set("a", early);
    bench.set("b", late);
    bench.solve_to(START + STEP);

    let (expected_early, expected_late) = (analytic_crossing(early), analytic_crossing(late));
    assert!(expected_early < expected_late);
    for (signal, expected) in [("at_a", expected_early), ("at_b", expected_late)] {
        let woke = bench.read_real(signal);
        assert!(
            (woke - expected).abs() <= 1.0e-21,
            "`{signal}` must read its own crossing {expected:.16e} s, read {woke:.16e} s"
        );
    }

    let first = bench.next_event().expect("the earlier reaction is due");
    assert_eq!(
        first.to_bits(),
        tick_seconds(nearest_tick(expected_early) + 1).to_bits(),
        "the earlier crossing's reaction is one tick after its own tick, saw {first:.16e} s"
    );
    bench.step_to(first);
    assert_eq!(
        bench.read("ya"),
        "1",
        "the earlier crossing woke its own process first"
    );
    assert_eq!(
        bench.read("yb"),
        "0",
        "the later crossing must not have been dragged onto the earlier one's tick"
    );

    let second = bench
        .next_event()
        .expect("the later crossing owes an activation of its own");
    assert_eq!(
        second.to_bits(),
        tick_seconds(nearest_tick(expected_late) + 1).to_bits(),
        "the later crossing's reaction is one tick after *its* tick, saw {second:.16e} s"
    );
    bench.step_to(second);
    assert_eq!(
        bench.read("yb"),
        "1",
        "the later crossing must still reach its own process"
    );
}

/// A candidate on the crossing of `a`, 0.6 of a tick past the accepted point,
/// and the re-solve that carries `b` across too.
///
/// The process `a` wakes writes `gain`, which the analog block reads. `b` ends
/// the re-solve at 1.8 V, so a line over the whole step puts its crossing 0.2
/// of a tick past the accepted point, before the edge that caused it.
struct LaterIteration {
    /// Where the candidate is.
    landing: f64,
    /// `$abstime` and `$realtime` of the process each crossing woke.
    first: (f64, f64),
    second: (f64, f64),
    /// Where the solver is sent back to after the re-solve.
    root: Option<f64>,
}

fn found_on_a_later_iteration(bench: &mut Bench) -> LaterIteration {
    const RESOLVED_B: f64 = 1.8;
    bench.set("a", ramp_reaching_threshold_at(0.6 / 0.9));
    let candidate = START + STEP;
    let landing = bench
        .root(candidate)
        .expect("the crossing of `a` is a root");
    bench.move_to(landing, candidate);
    let row = bench.row("b");
    let found = bench.at(TrialKind::Probe, landing, |trial, solution| {
        let before = real(&trial.hosts_mut()[0], "at_a");
        solution[row] = RESOLVED_B;
        trial
            .settle(&crate::abort_signal::NoAbort, solution)
            .expect("the re-solve settles");
        let root = trial
            .interior_root(FLOOR, false)
            .expect("the inspection succeeds");
        let host = &trial.hosts_mut()[0];
        assert_eq!(
            before,
            real(host, "at_a"),
            "the re-solve leaves the crossing already published alone"
        );
        LaterIteration {
            landing,
            first: (real(host, "at_a"), real(host, "rt_a")),
            second: (real(host, "at_b"), real(host, "rt_b")),
            root,
        }
    });
    bench.set("b", RESOLVED_B);
    found
}

/// A crossing a later Newton iteration of the same trial finds is never
/// published at a tick the trial has already left.
///
/// `ca` crosses 0.6 of a tick into the step and publishes at the tick after
/// the one it is in; its process writes `gain`, the analog half reads it, and
/// the re-solve carries `cb` across its threshold. The digital clock may not
/// run backwards inside one trial, so the second publication is on the tick of
/// the first or after it.
#[test]
fn a_crossing_found_on_a_later_iteration_publishes_no_earlier_than_one_already_published() {
    let mut bench = two_inputs(true);
    let LaterIteration {
        landing,
        first: (_, first_tick),
        second: (_, second_tick),
        ..
    } = found_on_a_later_iteration(&mut bench);

    // `$realtime` is in module units, which are ticks here.
    let nearest = nearest_tick(landing);
    assert_eq!(nearest, 11, "the landing is in tick 10");
    assert_eq!(
        first_tick, nearest as f64,
        "the fixture needs the first publication past the landing's own tick"
    );
    assert!(
        second_tick >= first_tick,
        "a crossing published after another one in the same trial may not be dated \
         before it: $realtime was {second_tick} after {first_tick}"
    );

    // And the wheel agrees: nothing the second publication scheduled comes due
    // before the reaction of the publication it followed.
    bench.step_to(landing);
    let due = bench.next_event().expect("both reactions are pending");
    let earliest = tick_seconds(nearest + 1);
    assert!(
        due >= earliest,
        "the first reaction due after the trial is at {due:.16e} s, before the \
         {earliest:.16e} s one tick after the first publication"
    );
}

/// A crossing the discrete half's own feedback caused is dated at the trial's
/// endpoint, not interpolated as an interior root.
///
/// The same two iterates as the case above, read for their *instants* rather
/// than their ticks. Nothing digital has moved the analog solution when `ca`
/// crosses, so it keeps the crossing's instant. Its process then writes
/// `gain`, which the analog block reads, so the re-solve is a *different*
/// continuous problem over the same interval, and `cb`'s threshold is crossed
/// on that re-solve.
///
/// Interpolating that crossing over the whole step dates it before the edge
/// that caused it, and would send the solver back to a root behind the landing
/// it just reached. An effect cannot precede its cause, so the crossing is
/// that movement's own and belongs at the endpoint.
#[test]
fn a_feedback_caused_crossing_is_dated_at_the_trial_endpoint() {
    let mut bench = two_inputs(true);
    let found = found_on_a_later_iteration(&mut bench);
    let crossing = analytic_crossing(ramp_reaching_threshold_at(0.6 / 0.9));
    let (woke_a, woke_b) = (found.first.0, found.second.0);
    assert!(
        (woke_a - crossing).abs() <= 1.0e-21,
        "a crossing with no digital feedback before it keeps its interpolated instant \
         {crossing:.16e} s, read {woke_a:.16e} s"
    );
    assert!(
        (woke_b - found.landing).abs() <= 1.0e-21,
        "a crossing the discrete half's feedback caused is dated at the trial's endpoint \
         {:.16e} s, read {woke_b:.16e} s",
        found.landing
    );
    assert_eq!(
        found.root, None,
        "the solver must not be sent back to where a line over the whole step puts it"
    );
    // The tick follows the instant.
    assert_eq!(found.second.1, nearest_tick(found.landing) as f64);

    // The control: the same input crossing on the circuit's own account is a
    // root at 0.2 of a tick.
    let mut bench = two_inputs(true);
    bench.set("b", 1.8);
    let root = bench
        .root(found.landing)
        .expect("a crossing nothing digital caused is an interior root");
    assert!((root - (START + 0.2e-9)).abs() < 1.0e-12, "{root:e}");
}

/// An `absdelta` threshold inside a step sends the solver back before the step
/// is accepted, and the drive its handler moves acts only after the point
/// landed on the root.
#[test]
fn absdelta_feedback_reports_a_refinement_before_acceptance() {
    let mut bench = Bench::new(
        r#"
`timescale 1ps/1ps
module observer(a, q);
  input a; electrical a; output q; reg q = 0;
  always @(absdelta(V(a), 0.125, 1p, 1u)) if ($abstime > 0) q = ~q;
endmodule
"#,
        "x1 a drive observer\nra a 0 1k\nrd drive 0 1k",
    );
    bench.step_to(0.0);
    bench.set("a", 1.0);
    let root = bench
        .root(1.0e-9)
        .expect("the threshold is inside the step");
    assert!((root - 125e-12).abs() < 1e-18, "{root}");
    assert!(
        bench.accept(1.0e-9).is_err(),
        "an interior analog change requires a new solve"
    );
    assert_eq!(bench.read("q"), "0");
    bench.set("a", 0.125);
    assert_eq!(bench.root(root), None);
    // The handler's `q` drives the converter from the first instant after the
    // root it ran at: the root itself is solved with the level from before.
    assert_eq!(bench.loads("drive", root).1, 0.0);
    bench.step_to(root);
    assert_eq!(bench.read("q"), "1");
    let (_, current) = bench.loads("drive", root + 2e-12);
    assert!((current - 0.05).abs() < 1e-15, "{current}");
}
