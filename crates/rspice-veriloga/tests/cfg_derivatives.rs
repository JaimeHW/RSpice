//! Forward-mode derivatives over the CFG, checked against a finite difference.
//!
//! The derivative pass and the interpreter share no code beyond the value
//! enum: one applies chain rules symbolically, the other re-runs the whole
//! function at a perturbed bias. Agreement between them is the only evidence
//! that carries — a derivative pass checked against itself proves nothing.
//!
//! The step is a Richardson pair rather than a single difference, because a
//! plain difference at any one step cannot distinguish "the rule is wrong" from
//! "the step was badly chosen", and a compact model's exponentials make that a
//! live risk.

use rspice_veriloga::canonical_ir::cfg::CfgFunction;
use rspice_veriloga::canonical_ir::cfg_lower::CfgModel;
use rspice_veriloga::canonical_ir::hir::HirRegion;
use rspice_veriloga::canonical_ir::mir::MirParameterSlot;
use rspice_veriloga::canonical_ir::{
    AdSeed, COMPLEX_STEP, CanonicalIrArtifact, CanonicalValueType, CfgEvalInputs, CfgScalar,
    CfgValueKind, ComplexStep, ValueId, differentiate, evaluate_cfg,
};
use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::rust_backend::{
    VERILOGA_COMPILE_PROFILE_FILE_NAME, VerilogASourceCandidate, discover_veriloga_sources,
    parse_generated_builtin_manifest,
};
use rspice_veriloga::{CompiledModel, CompilerOptions, VerilogACompiler};
use rspice_veriloga_runtime::{
    AnalogAnalysisPhase, AnalogEvaluationPhase, active_analysis_query_names, analysis_query_mask,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

mod support;

use support::{artifact, model_root};

/// Relative agreement demanded between the rule and the difference.
///
/// A fourth-order Richardson extrapolation of a smooth function resolves far
/// more than this; the margin is for the model, not the method.
const TOLERANCE: f64 = 1.0e-7;

/// Entries below this share of the largest entry in the row are not checked.
///
/// A difference of two numbers that nearly cancel carries no significant
/// figures, and demanding agreement there manufactures failures rather than
/// finding them. Learned the hard way on the stamp oracle.
const SIGNIFICANCE: f64 = 1.0e-9;

const COARSE_STEP: f64 = 1.0e-3;

/// What the corpus test demands, and it is the plan's own figure rather than a
/// number chosen to make a run pass.
///
/// `COMPLEX_TOLERANCE` is 1e-11 because the fixtures are a handful of
/// operations and nothing but arithmetic reordering can separate the rule from
/// the oracle. A shipped compact model is tens of thousands of operations, and
/// the same reordering accumulates: L-UTSOI's NQS source agrees to 1.5e-10,
/// which is ten correct digits and not a wrong chain rule. Holding the corpus to
/// the fixture figure would be measuring float associativity.
///
/// Every shipped device meets it. The per-device allowances this census once
/// carried measured entries with no valid oracle, which [`oracle_drifts`] now
/// leaves uncompared, and points the generator never builds: dependent
/// parameter defaults read as zero and the model root's own constants.
const CORPUS_COMPLEX_TOLERANCE: f64 = 1.0e-9;

/// How far above the stamped block an oracle reading may sit before it is read
/// as a diverged measurement rather than a missing derivative.
///
/// Twelve orders is deliberately generous: a real dropped term shows up as an
/// oracle value of ordinary magnitude against a stamped zero, and that still
/// fails. What this excludes is the perturbed evaluation overflowing, which
/// reports as 1e197 and is not a statement about the chain rule at all.
const ORACLE_DIVERGENCE_FACTOR: f64 = 1.0e12;

/// A second complex step, read only for an entry the first reading fails.
///
/// Complex step is exact to rounding, but rounding is not nothing where a
/// derivative is a small difference of large terms: the imaginary parts cancel
/// as the chain rule's products do, and two evaluation orders keep different
/// last bits. PSP 102.5's electrical build at the census's second drawn point is
/// that entry. Equation 31 by node 6 reads -41.0097952091 at a step of 1e-200,
/// -41.0097951590 at 1e-100 and -41.0097951796 at 1e-30, and the rule gives
/// -41.0097951539: the oracle disagrees with itself by 1.2e-9, more than the
/// tolerance, and the rule is 1.3e-10 from its second reading.
///
/// Both steps leave `h^2` far below rounding, so the two readings are equally
/// exact and their difference measures the oracle's own rounding on that entry.
/// A failing entry is allowed that difference beside the tolerance. A missing
/// or wrong chain-rule term is orders above it, and an entry whose second
/// reading has no standing keeps its failure.
const SECOND_COMPLEX_STEP: f64 = 1.0e-100;

/// Neither oracle here is seeded with [`AdSeed::LimiterCorrection`], and neither
/// could be: the correction is a displacement Newton limiting chose, not a
/// partial with respect to anything a difference can perturb. Limiting is
/// damping applied to a step rather than part of the equations, which is also
/// why the interpreter these oracles run on evaluates `$limit` as the value that
/// was proposed. The correction is checked in `cfg_limit.rs`, where it is
/// applied.
const NO_CORRECTION_LANE: &str =
    "a difference oracle has no unknown to perturb for the limiter correction lane";

/// The same argument for the noise-process lanes, and for the same reason: a
/// syntactic noise process is not a solver unknown either. The interpreter these
/// oracles run on evaluates every `CfgValueKind::NoiseProcess` leaf as zero — it
/// is the fluctuation about the operating point, not part of it — so there is no
/// input to displace and no difference to take. The lanes these oracles build
/// hold node potentials and branch unknowns only, which is why reaching this is a
/// bug in the lane list rather than a limitation.
const NO_NOISE_LANE: &str =
    "a difference oracle has no unknown to perturb for a noise-process lane";

#[test]
fn every_jacobian_entry_matches_a_richardson_difference() {
    for (name, source) in fixtures() {
        let artifact = artifact(source);
        let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir)
            .unwrap_or_else(|diagnostics| panic!("{name}: {diagnostics:?}"));

        let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .chain(
                (0..artifact.mir.branch_unknowns.len())
                    .map(|index| AdSeed::BranchUnknownFlow(index.into())),
            )
            .collect();

        let mut differentiated = differentiate(&cfg.function, &lanes)
            .unwrap_or_else(|error| panic!("{name}: differentiation produced {error}"));

        // Every read-out first: taking one appends an instruction, so a
        // snapshot taken before them would not have run the later ones.
        let rows: Vec<Vec<Option<ValueId>>> = cfg
            .residuals
            .iter()
            .map(|residual| differentiated.derivative_row(*residual))
            .collect();
        let evaluated = numerical_only(&differentiated.function);
        let bias = bias_point(&artifact);
        let snapshot = evaluate_cfg(&evaluated, &inputs(&bias))
            .unwrap_or_else(|error| panic!("{name}: evaluation failed: {error}"));

        for (equation, residual) in cfg.residuals.iter().enumerate() {
            let row: Vec<f64> = rows[equation]
                .iter()
                .map(|entry| entry.and_then(|value| snapshot.value(value)).unwrap_or(0.0))
                .collect();
            let scale = row
                .iter()
                .fold(0.0f64, |scale, entry| scale.max(entry.abs()));

            for (lane, seed) in lanes.iter().enumerate() {
                let numeric = difference(&evaluated, &bias, *seed, *residual);
                let stamped = row[lane];
                let floor = (scale * SIGNIFICANCE).max(f64::MIN_POSITIVE);
                if stamped.abs() < floor && numeric.abs() < floor {
                    continue;
                }
                let allowed = TOLERANCE * stamped.abs().max(numeric.abs()).max(floor);
                assert!(
                    (stamped - numeric).abs() <= allowed,
                    "{name}: d(equation {equation})/d({seed:?}) is {stamped} by rule and \
                     {numeric} by difference"
                );
            }
        }
    }
}

/// Fourth-order central difference from two step sizes.
fn difference(function: &CfgFunction, bias: &BiasPoint, seed: AdSeed, residual: ValueId) -> f64 {
    let step = match seed {
        AdSeed::NodePotential(_) => COARSE_STEP,
        // Branch unknowns are currents; perturbing them by a volt-sized step
        // would leave the model's operating point entirely.
        AdSeed::BranchUnknownFlow(_) => COARSE_STEP * 1.0e-3,
        AdSeed::NoiseProcess(_) => unreachable!("{NO_NOISE_LANE}"),
        AdSeed::LimiterCorrection => unreachable!("{NO_CORRECTION_LANE}"),
    };
    let coarse = central(function, bias, seed, residual, step);
    let fine = central(function, bias, seed, residual, step / 2.0);
    (4.0 * fine - coarse) / 3.0
}

fn central(
    function: &CfgFunction,
    bias: &BiasPoint,
    seed: AdSeed,
    residual: ValueId,
    step: f64,
) -> f64 {
    let up = at(function, bias, seed, residual, step);
    let down = at(function, bias, seed, residual, -step);
    (up - down) / (2.0 * step)
}

fn at(
    function: &CfgFunction,
    bias: &BiasPoint,
    seed: AdSeed,
    residual: ValueId,
    delta: f64,
) -> f64 {
    let mut perturbed = bias.clone();
    match seed {
        AdSeed::NodePotential(node) => perturbed.node_potentials[usize::from(node)] += delta,
        AdSeed::BranchUnknownFlow(unknown) => {
            perturbed.branch_unknown_flows[usize::from(unknown)] += delta;
        }
        AdSeed::NoiseProcess(_) => unreachable!("{NO_NOISE_LANE}"),
        AdSeed::LimiterCorrection => unreachable!("{NO_CORRECTION_LANE}"),
    }
    evaluate_cfg(function, &inputs(&perturbed))
        .expect("the perturbed bias must still evaluate")
        .value(residual)
        .expect("the residual is defined on every path")
}

#[derive(Clone)]
struct BiasPoint {
    parameters: Vec<f64>,
    /// One flag per declared port, all connected, as a card that names every
    /// terminal has them. A shorter vector would read as *unconnected* and
    /// state something the fixtures do not mean.
    port_connected: Vec<bool>,
    node_potentials: Vec<f64>,
    branch_flows: Vec<f64>,
    branch_unknown_flows: Vec<f64>,
    /// The accepted event state the point is evaluated from; see
    /// [`initial_event_state`].
    event_state: Vec<f64>,
}

fn bias_point(artifact: &CanonicalIrArtifact) -> BiasPoint {
    let mut bias = BiasPoint {
        // Declared defaults, deliberately: this is the reproducible fixture
        // point. Drawing belongs to `random_bias_point`, which is seeded.
        parameters: artifact
            .mir
            .parameters
            .iter()
            .map(|parameter| parameter.default.unwrap_or(0.0))
            .collect(),
        port_connected: vec![true; artifact.hir.ports.len()],
        // Asymmetric, and away from zero: a symmetric point hides sign errors
        // and the origin hides everything that is odd about a diode.
        node_potentials: (0..artifact.mir.nodes.len())
            .map(|index| 0.41 - 0.13 * index as f64)
            .collect(),
        branch_flows: (0..artifact.mir.branches.len())
            .map(|index| 1.0e-4 * (index as f64 + 1.0))
            .collect(),
        branch_unknown_flows: (0..artifact.mir.branch_unknowns.len())
            .map(|index| 1.0e-4 * (index as f64 + 1.0))
            .collect(),
        event_state: Vec::new(),
    };
    assert_no_dependent_defaults(artifact);
    bias.event_state = initial_event_state(artifact, &bias)
        .unwrap_or_else(|reason| panic!("the declared defaults do not initialize: {reason}"));
    bias
}

/// The accepted event state the generated runtime holds when the first DC
/// evaluation at `bias` runs.
///
/// A generated instance starts every slot at zero, then its
/// `initialize_analysis` evaluates the declaration-initializer phase and the
/// `analog initial` phase, in that order, and stores each phase's final
/// event-state values as accepted state. Every Newton evaluation of the first
/// point reads that vector, so an isolated evaluation must read it too. An
/// empty vector is not a neutral stand-in: it is a state no instance occupies,
/// and the interpreter refuses it at the first event-state leaf, which every
/// model with a variable read before it is assigned has.
///
/// A phase that does not evaluate, or leaves a slot non-finite, refuses the
/// point, as the runtime's initialization refuses it.
fn initial_event_state(
    artifact: &CanonicalIrArtifact,
    bias: &BiasPoint,
) -> Result<Vec<f64>, String> {
    let slots = artifact
        .hir
        .variables
        .iter()
        .filter(|variable| variable.is_state)
        .count();
    let mut state = BiasPoint {
        event_state: vec![0.0; slots],
        ..bias.clone()
    };
    for phase in [
        AnalogEvaluationPhase::Declarations,
        AnalogEvaluationPhase::Initialization,
    ] {
        if !artifact.hir.body.iter().any(|region| {
            matches!(region, HirRegion::Initialization { phase: found, .. } if *found == phase)
        }) {
            continue;
        }
        let cfg = CfgModel::from_hir_for_initialization(&artifact.hir, &artifact.mir, phase)
            .map_err(|diagnostics| format!("the {phase:?} phase did not lower: {diagnostics:?}"))?;
        let snapshot = evaluate_cfg(&numerical_only(&cfg.function), &inputs(&state))
            .map_err(|error| format!("the {phase:?} phase did not evaluate: {error}"))?;
        for (slot, value) in cfg.event_state_candidates.iter().enumerate() {
            match snapshot.value(*value) {
                Some(value) if value.is_finite() => state.event_state[slot] = value,
                other => {
                    return Err(format!(
                        "the {phase:?} phase leaves event state {slot} at {other:?}"
                    ));
                }
            }
        }
    }
    Ok(state.event_state)
}

/// `function` as a numerical-only pass runs it, with every ordered analog task
/// a no-op.
///
/// A generated device journals `$strobe`, `$finish` and their kin only while
/// `ctx.analog_tasks_enabled()`, which a numerical-only pass turns off: the
/// operands are evaluated and nothing else happens. A task has no numerical
/// result and no derivative, so silencing it moves no residual and no Jacobian
/// entry; the interpreter refuses one only because it has no journal to put it
/// in. Applied to the differentiated function rather than before
/// differentiation, so the rule under test is the one the derivative pass made
/// from the model as written.
fn numerical_only(function: &CfgFunction) -> CfgFunction {
    let mut function = function.clone();
    for value in &mut function.values {
        if matches!(value.kind, CfgValueKind::AnalogTask(_)) {
            value.kind = CfgValueKind::RealConstant(0.0);
        }
    }
    function
}

/// The generator's front end, so a census differentiates the model the product
/// ships rather than a near relative of it: the profile's defines, the
/// `$strobe` family discarded as the shipped models' print calls are, and no
/// model-root include path. The generator resolves includes beside the
/// including file and then through the built-in headers; the root's own
/// `constants.vams` carries different physical constants
/// (`rust_backend::builtins`).
fn shipped_options(candidate: &VerilogASourceCandidate) -> CompilerOptions {
    CompilerOptions {
        defines: candidate.compile_profile.defines.clone(),
        undefines: candidate.compile_profile.undefines.clone(),
        discard_output_tasks: true,
        ..CompilerOptions::default()
    }
}

fn inputs(bias: &BiasPoint) -> CfgEvalInputs<f64> {
    CfgEvalInputs {
        parameters: bias.parameters.clone(),
        parameter_given: vec![false; bias.parameters.len()],
        port_connected: bias.port_connected.clone(),
        event_state: bias.event_state.clone(),
        event_controls: HashMap::new(),
        node_potentials: bias.node_potentials.clone(),
        branch_flows: bias.branch_flows.clone(),
        branch_unknown_flows: bias.branch_unknown_flows.clone(),
        temperature: 300.15,
        thermal_voltage: 300.15 * 8.617_333_262e-5,
        thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
        multiplicity: 1.0,
        time: 0.0,
        analyses: initial_dc_analyses(),
        simparams: Default::default(),
        ddt: 0.0,
        ddt_scale: 0.0,
        idt: 0.0,
        idt_scale: 0.0,
        integral_derivatives: Default::default(),
        staged: Vec::new(),
    }
}

/// The analysis state an isolated evaluation at a drawn bias actually is: the
/// initial step of a DC point.
///
/// An empty set is not the neutral choice it looks like — it is a state no
/// solver occupies, in which every query answers false, including the ones a
/// model uses to decide whether it has been set up. `vbic_1p3` puts its whole
/// model-parameter preprocessing behind `@(initial_step)` and HiSIM-SOI does the
/// same in its top module, so an empty set had the corpus census differentiate
/// those models with their derived quantities never computed. `hicumL0` and
/// `hicumL2` gate their operating-point block on `analysis("static")`, which the
/// same mask turns on.
///
/// The initial-step flag is unconditional rather than set for the first
/// evaluation only, because the interpreter these oracles run on carries no
/// history between calls: every `evaluate_cfg` starts from nothing, so every
/// evaluation *is* an initial step. All six corpus consumers gate idempotent
/// parameter preprocessing, so running it on each call computes the same
/// derived quantities it would have computed once.
fn initial_dc_analyses() -> HashSet<smol_str::SmolStr> {
    active_analysis_query_names(analysis_query_mask(
        0,
        AnalogAnalysisPhase::Point,
        true,
        false,
    ))
    .map(Into::into)
    .collect()
}

fn fixtures() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "resistor",
            r#"
module resistor(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 250.0;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#,
        ),
        // Reading back a current the model itself contributed, in both forms:
        // `I(di, si)` for a branch nothing solves for, and `I(<d>)` for the
        // terminal. Seven of the nine models that would not lower were one of
        // these, and both are read-backs whose derivative has to agree with the
        // contribution it reads — which is exactly what the oracles check here
        // and what no amount of inspecting the emitted text would.
        (
            "probed contributions",
            r#"
module probed(d, s, b);
    inout d, s, b;
    electrical d, s, b;
    electrical di;
    parameter real beta = 1.0e-3;
    parameter real rd = 20.0;
    real ids, terminal;
    analog begin
        I(d, di) <+ V(d, di) / rd;
        I(di, s) <+ beta * V(di, s) * V(di, s);
        ids = I(di, s);
        terminal = I(<d>);
        I(b, s) <+ 1.0e-6 * ids + 1.0e-6 * terminal;
    end
endmodule
"#,
        ),
        (
            "diode",
            r#"
module diode(a, c);
    inout a, c;
    electrical a, c;
    parameter real is = 1.0e-14;
    parameter real vt = 0.02585;
    analog I(a, c) <+ is * (exp(V(a, c) / vt) - 1.0);
endmodule
"#,
        ),
        // One limexp on its exponential and one driven past its threshold, to
        // an argument near 130, where it is a straight line: its slope there is
        // exp(80), not the value the line has reached.
        (
            "limexp on both sides of its threshold",
            r#"
module limexp_knee(a, c);
    inout a, c;
    electrical a, c;
    parameter real is = 1.0e-40;
    parameter real vt = 0.02585;
    analog I(a, c) <+ is * limexp(1000.0 * V(a, c)) + 1.0e-14 * limexp(V(a, c) / vt);
endmodule
"#,
        ),
        (
            "guarded transconductor",
            r#"
module guarded(g, d, s);
    inout g, d, s;
    electrical g, d, s;
    parameter real beta = 1.0e-3;
    parameter real vth = 0.4;
    real vov;
    analog begin
        vov = V(g, s) - vth;
        if (vov > 0.0) begin
            I(d, s) <+ beta * vov * vov * (1.0 + 0.02 * V(d, s));
        end else begin
            I(d, s) <+ 0.0;
        end
    end
endmodule
"#,
        ),
        (
            "internal node",
            r#"
module series(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    parameter real r1 = 100.0;
    parameter real r2 = 220.0;
    analog begin
        I(p, mid) <+ V(p, mid) / r1;
        I(mid, n) <+ V(mid, n) / r2;
    end
endmodule
"#,
        ),
        (
            "transcendentals",
            r#"
module mixed(p, n);
    inout p, n;
    electrical p, n;
    parameter real a = 1.0e-3;
    analog begin
        I(p, n) <+ a * tanh(V(p, n))
                 + a * sqrt(abs(V(p, n)) + 1.0e-6)
                 + a * atan(V(p, n))
                 + a * ln(1.0 + exp(V(p, n)));
    end
endmodule
"#,
        ),
        (
            "min and max",
            r#"
module clamped(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog I(p, n) <+ g * max(min(V(p, n), 0.7), -0.7) + g * V(p, n);
endmodule
"#,
        ),
        (
            "potential contribution",
            r#"
module source(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 50.0;
    analog V(p, n) <+ r * I(p, n);
endmodule
"#,
        ),
        // The intrinsics whose derivative rules the CFG level gained last, each
        // written so the fixture bias lands inside its domain: the inverse
        // circular functions need |x| < 1, and `acosh` needs the other side of
        // one. Their rules are all quotients by a root, which is the family a
        // sign error hides in longest.
        (
            "inverse elementary functions",
            r#"
module inverses(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog begin
        I(p, n) <+ g * asin(0.5 * V(p, n))
                 + g * acos(0.5 * V(p, n))
                 + g * atanh(0.5 * V(p, n))
                 + g * acosh(1.5 + V(p, n) * V(p, n))
                 + g * log10(2.0 + V(p, n));
    end
endmodule
"#,
        ),
        (
            "two-argument intrinsics",
            r#"
module planar(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog begin
        I(p, n) <+ g * hypot(V(p, n), 0.25 + V(p, n))
                 + g * atan2(V(p, n), 0.75 - V(p, n));
    end
endmodule
"#,
        ),
        // The stateful operators, at the only bias where an oracle without
        // history can check them: equilibrium.
        //
        // This is a real check rather than a formality. `absdelay` and `slew`
        // reproduce their input exactly when nothing is moving, so the rule has
        // to produce the input's own derivative and the oracle measures whether
        // it did — a rule that dropped the input, or scaled it by a timing
        // operand, fails here. `idtmod` has to take the *unwrapped* integral's
        // companion rule, which at `idt_scale = 0` means contributing nothing
        // rather than contributing the modulus. And the whole point of a
        // difference oracle over the interpreter is that both sides walk the
        // same nodes: if one of these had no interpreter arm, this fixture
        // would not run at all.
        (
            "stateful operators at equilibrium",
            r#"
module stateful(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    parameter real td = 1.0e-9;
    analog begin
        I(p, n) <+ g * absdelay(V(p, n) * V(p, n), td)
                 + g * slew(2.0 * V(p, n), 1.0e6, -2.0e6)
                 + g * idtmod(V(p, n), 0.0, 1.0, -0.5);
    end
endmodule
"#,
        ),
        // A delay that depends on the bias, which is the one dynamic operator
        // whose *timing* operand is not primal-only: the derivative node carries
        // `d(delay)` as well as `d(input)`, and at equilibrium that term
        // multiplies a `dx/dt` of zero. Checking it here is what proves the
        // extra operand does not leak into the answer.
        (
            "bias-dependent transport delay",
            r#"
module delayed(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog I(p, n) <+ g * absdelay(V(p, n), 1.0e-9 * (1.0 + 0.1 * V(p, n)), 1.0e-6);
endmodule
"#,
        ),
        // The piecewise-constant family, whose Jacobian rows must be structural
        // zeros rather than a difference of two nearby evaluations. Both oracles
        // read the operators' real parts only, so a rule that invented a slope
        // here would disagree immediately.
        (
            "piecewise-constant analog integer and crossing operators",
            r#"
module piecewise(p, n);
    inout p, n;
    electrical p, n;
    parameter integer mask = 12;
    parameter real g = 1.0e-3;
    integer bits;
    analog begin
        bits = (mask & 6) | (mask ^ 5) | (mask << 1) | (mask >> 1) | (~mask);
        I(p, n) <+ g * V(p, n) + 1.0e-9 * bits + 1.0e-9 * last_crossing(V(p, n) - 0.5, 1);
    end
endmodule
"#,
        ),
        // The linear filters, which are the one dynamic family whose local
        // coefficient at equilibrium is *not* one: a filter passes its input
        // through its zero-frequency gain, so the oracles measure that gain and
        // a rule that treated a filter as a passthrough fails here.
        //
        // Every spelling appears, because the four reduce to two realizable
        // forms and the reduction is arithmetic that can be got wrong: the
        // `laplace_zd` numerator below expands `(s + 1)(s + 2)` and the
        // `laplace_np` denominator expands a conjugate pair, and both DC gains
        // come out of the same expansion the runtime realization uses.
        (
            "continuous filters at equilibrium",
            r#"
module filters(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    real zp, zd, np, nd;
    analog begin
        zp = laplace_zp(V(p, n), '{-1.0, 0.0}, '{-2.0, 0.0});
        zd = laplace_zd(V(p, n) * V(p, n), '{-1.0, 0.0, -2.0, 0.0}, '{1.0, 0.5});
        np = laplace_np(V(p, n), '{2.0, 0.25}, '{-1.0, 1.0, -1.0, -1.0});
        nd = laplace_nd(1.0 + V(p, n), '{3.0}, '{1.5, 1.0e-9});
        I(p, n) <+ g * (zp + zd + np + nd);
    end
endmodule
"#,
        ),
        // The sampled filters, whose gain is H(1) and comes from operands
        // rather than constants. The `zi_zp` fixture's roots are a conjugate
        // pair, so the product form the interpreter evaluates has to cancel its
        // imaginary part exactly — a gain read off the real parts alone would
        // be a different number.
        (
            "sampled filters at equilibrium",
            r#"
module sampled(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    parameter real b1 = 0.25;
    real nd, zp;
    analog begin
        nd = zi_nd(V(p, n), '{0.5, b1}, '{1.0, -0.5}, 1.0e-6, 0.0);
        zp = zi_zp(V(p, n) * V(p, n), '{0.25, 0.5, 0.25, -0.5}, '{0.5, 0.0}, 1.0e-6, 0.0);
        I(p, n) <+ g * (nd + zp);
    end
endmodule
"#,
        ),
        // A model that sets itself up, the way every CMC model does: a
        // declaration initializer, model setup behind `@(initial_step)`, a
        // report task on that path, and a variable read before it is assigned.
        // All three are event state, which an isolated evaluation has to be
        // given the way the runtime initializes it.
        (
            "model set up at the initial step",
            r#"
module initialized(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1.0e3 from (0:inf);
    parameter real vt = 0.5 from (0:inf);
    real scale = 2.0;
    real g, last;
    analog begin
        @(initial_step) begin
            g = scale / r;
            $strobe("initialized: g = %g", g);
        end
        I(p, n) <+ g * V(p, n) + 1.0e-3 * last + 1.0e-6 * exp(V(p, n) / vt);
        last = V(p, n);
    end
endmodule
"#,
        ),
    ]
}

/// The same check against complex step, which uses no derivative rule at all.
///
/// A finite difference can only confirm a derivative to a handful of figures,
/// and the ones it cannot confirm are exactly the ones a subtly wrong chain
/// rule produces. Complex step subtracts nothing, so its step can be taken
/// small enough that truncation error disappears entirely and agreement is
/// demanded to machine precision.
#[test]
fn every_jacobian_entry_matches_complex_step() {
    for (name, source) in fixtures() {
        let artifact = artifact(source);
        let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir)
            .unwrap_or_else(|diagnostics| panic!("{name}: {diagnostics:?}"));

        let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .chain(
                (0..artifact.mir.branch_unknowns.len())
                    .map(|index| AdSeed::BranchUnknownFlow(index.into())),
            )
            .collect();
        let mut differentiated = differentiate(&cfg.function, &lanes)
            .unwrap_or_else(|error| panic!("{name}: differentiation produced {error}"));

        let rows: Vec<Vec<Option<ValueId>>> = cfg
            .residuals
            .iter()
            .map(|residual| differentiated.derivative_row(*residual))
            .collect();
        let evaluated = numerical_only(&differentiated.function);
        let bias = bias_point(&artifact);
        let snapshot = evaluate_cfg(&evaluated, &inputs(&bias))
            .unwrap_or_else(|error| panic!("{name}: evaluation failed: {error}"));

        for (equation, residual) in cfg.residuals.iter().enumerate() {
            for (lane, seed) in lanes.iter().enumerate() {
                let stamped = rows[equation][lane]
                    .and_then(|value| snapshot.value(value))
                    .unwrap_or(0.0);
                let exact = complex_step(&evaluated, &bias, *seed, *residual);
                let scale = stamped.abs().max(exact.abs());
                assert!(
                    (stamped - exact).abs() <= COMPLEX_TOLERANCE * scale.max(f64::MIN_POSITIVE),
                    "{name}: d(equation {equation})/d({seed:?}) is {stamped} by rule and \
                     {exact} by complex step"
                );
            }
        }
    }
}

/// Complex step resolves to the last bit, so the margin is for the arithmetic
/// alone — the rule and the oracle evaluate the same operations in a different
/// order, and nothing else should separate them.
const COMPLEX_TOLERANCE: f64 = 1.0e-11;

fn complex_step(function: &CfgFunction, bias: &BiasPoint, seed: AdSeed, residual: ValueId) -> f64 {
    complex_step_column(function, bias, seed, &[residual])[0]
}

/// One perturbed evaluation produces every equation in a Jacobian column.
fn complex_step_column(
    function: &CfgFunction,
    bias: &BiasPoint,
    seed: AdSeed,
    residuals: &[ValueId],
) -> Vec<f64> {
    complex_step_values(function, bias, seed, residuals, COMPLEX_STEP)
        .into_iter()
        .map(|value| value.derivative())
        .collect()
}

/// The perturbed residuals themselves, whose real parts say whether the
/// oracle is valid; see [`oracle_drifts`].
fn complex_step_values(
    function: &CfgFunction,
    bias: &BiasPoint,
    seed: AdSeed,
    residuals: &[ValueId],
    step: f64,
) -> Vec<ComplexStep> {
    let mut inputs = complex_inputs(bias);
    match seed {
        AdSeed::NodePotential(node) => {
            let index = usize::from(node);
            inputs.node_potentials[index] = ComplexStep::new(bias.node_potentials[index], step);
        }
        AdSeed::BranchUnknownFlow(unknown) => {
            let index = usize::from(unknown);
            inputs.branch_unknown_flows[index] =
                ComplexStep::new(bias.branch_unknown_flows[index], step);
        }
        AdSeed::NoiseProcess(_) => unreachable!("{NO_NOISE_LANE}"),
        AdSeed::LimiterCorrection => unreachable!("{NO_CORRECTION_LANE}"),
    }
    let snapshot =
        evaluate_cfg(function, &inputs).expect("the complex evaluation follows the same path");
    residuals
        .iter()
        .map(|residual| {
            snapshot
                .value(*residual)
                .expect("the residual is defined on every path")
        })
        .collect()
}

/// Whether an imaginary perturbation moved a residual's real part, which takes
/// away the oracle's standing for that entry.
///
/// `f(x + ih) = f(x) + i h f'(x) + O(h^2)` holds where `f` is analytic. Where
/// it is not (a `floor`, a selection on the real part, a `pow` at its branch
/// cut, or arithmetic that has left the number range, such as EKV with a drawn
/// `TEMP` off its `1e21` "not given" sentinel, whose residuals are exactly zero
/// for real and 4.3e6 under the perturbation), the real part moves and the
/// imaginary part stops being a derivative of anything. Such an entry is a
/// coverage gap, not evidence against the chain rule.
fn oracle_drifts(real: f64, perturbed: f64) -> bool {
    let scale = real.abs().max(perturbed.abs());
    scale > 0.0 && (real - perturbed).abs() / scale > 1.0e-12
}

fn complex_inputs(bias: &BiasPoint) -> CfgEvalInputs<ComplexStep> {
    let lift = |values: &[f64]| values.iter().copied().map(ComplexStep::from_f64).collect();
    CfgEvalInputs {
        parameters: lift(&bias.parameters),
        parameter_given: vec![false; bias.parameters.len()],
        port_connected: bias.port_connected.clone(),
        // Accepted state is a number the runtime holds, not a function of the
        // unknowns, so it carries no perturbation.
        event_state: lift(&bias.event_state),
        event_controls: HashMap::new(),
        node_potentials: lift(&bias.node_potentials),
        branch_flows: lift(&bias.branch_flows),
        branch_unknown_flows: lift(&bias.branch_unknown_flows),
        temperature: ComplexStep::from_f64(300.15),
        thermal_voltage: ComplexStep::from_f64(300.15 * 8.617_333_262e-5),
        thermal_voltage_per_kelvin: ComplexStep::from_f64(
            rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
        ),
        multiplicity: ComplexStep::from_f64(1.0),
        time: ComplexStep::from_f64(0.0),
        analyses: initial_dc_analyses(),
        simparams: Default::default(),
        ddt: ComplexStep::from_f64(0.0),
        ddt_scale: ComplexStep::from_f64(0.0),
        idt: ComplexStep::from_f64(0.0),
        idt_scale: ComplexStep::from_f64(0.0),
        integral_derivatives: Default::default(),
        staged: Vec::new(),
    }
}

#[test]
fn a_purely_imaginary_ddt_weight_is_active() {
    let artifact =
        artifact("module cap(p); inout p; electrical p; analog I(p) <+ ddt(3.0 * V(p)); endmodule");
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).unwrap();
    let mut ad = differentiate(&cfg.function, &[AdSeed::NodePotential(0usize.into())]).unwrap();
    let entry = ad.derivative_row(cfg.residuals[0])[0].unwrap();
    let mut point = complex_inputs(&bias_point(&artifact));
    point.ddt_scale = ComplexStep::seed(0.0);
    let snapshot = evaluate_cfg(&ad.function, &point).unwrap();
    assert_eq!(
        snapshot.value(entry),
        Some(ComplexStep::new(0.0, 3.0 * COMPLEX_STEP))
    );
}

/// Rule and oracle read the same inputs, so their agreement cannot show that
/// the inputs are the runtime's: fed the wrong event state, a census
/// differentiates a different model and agrees with itself. So the state is
/// pinned directly, on the fixture that needs every part of the
/// initialization. `g` is `scale / r` only if the declaration initializer
/// reached the evaluation; from an all-zero state it is zero.
#[test]
fn the_oracle_evaluates_from_the_state_the_runtime_initializes() {
    let (_, source) = fixtures()
        .into_iter()
        .find(|(name, _)| *name == "model set up at the initial step")
        .expect("the self-initializing fixture");
    let artifact = artifact(source);
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("the fixture lowers");
    let slot = |name: &str| {
        artifact
            .hir
            .variables
            .iter()
            .filter(|variable| variable.is_state)
            .position(|variable| variable.name == name)
            .unwrap_or_else(|| panic!("`{name}` is event state"))
    };

    let bias = bias_point(&artifact);
    assert_eq!(bias.event_state[slot("scale")], 2.0);
    let snapshot = evaluate_cfg(&numerical_only(&cfg.function), &inputs(&bias))
        .expect("the fixture evaluates at its declared defaults");
    assert_eq!(
        snapshot.value(cfg.event_state_candidates[slot("g")]),
        Some(2.0 / 1.0e3)
    );
}

/// `ddx` reads back a first derivative, and an equation that consumes it must
/// stamp the corresponding second derivative. Both the value and its Jacobian
/// are checked: treating the readback as a constant produces the right current
/// here and a dangerously plausible zero matrix entry.
#[test]
fn ddx_reads_back_the_jacobian_entry_it_names() {
    let artifact = artifact(
        r#"
module readback(g, d, s);
    inout g, d, s;
    electrical g, d, s;
    parameter real beta = 1.0e-3;
    real ids;
    analog begin
        ids = beta * V(g, s) * V(g, s);
        I(d, s) <+ ids;
        I(g, s) <+ 1.0e-3 * ddx(ids, V(g));
    end
endmodule
"#,
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    let mut differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let readback_row = differentiated.derivative_row(cfg.residuals[1]);

    let bias = bias_point(&artifact);
    let snapshot = evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate");

    // Ports are numbered in declaration order: g, d, s.
    let beta = 1.0e-3;
    let v_gs = bias.node_potentials[0] - bias.node_potentials[2];
    let expected = 1.0e-3 * 2.0 * beta * v_gs;
    let actual = snapshot
        .value(cfg.residuals[1])
        .expect("the readback contribution is on every path");
    assert!(
        (actual - expected).abs() <= 1.0e-12 * expected.abs(),
        "ddx read back {actual}, but d(ids)/d(V(g)) is {expected}"
    );
    let expected_second = 1.0e-3 * 2.0 * beta;
    let stamped_second = readback_row[0]
        .and_then(|value| snapshot.value(value))
        .unwrap_or(0.0);
    assert!(
        (stamped_second - expected_second).abs() <= 1.0e-12 * expected_second.abs(),
        "ddx Jacobian is {stamped_second}, expected the analytic second derivative {expected_second}"
    );
    let numeric_second = difference(
        &differentiated.function,
        &bias,
        AdSeed::NodePotential(0usize.into()),
        cfg.residuals[1],
    );
    assert!(
        (stamped_second - numeric_second).abs()
            <= 1.0e-7 * stamped_second.abs().max(numeric_second.abs()),
        "ddx Jacobian is {stamped_second} by rule and {numeric_second} by finite difference"
    );
}

#[test]
fn differential_voltage_ddx_holds_common_mode_fixed() {
    let artifact = artifact(
        r#"
module differential_readback(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(V(p, n) * V(p, n), V(p, n));
endmodule
"#,
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    let differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let mut bias = bias_point(&artifact);
    bias.node_potentials[0] = 1.7;
    bias.node_potentials[1] = -0.4;
    let snapshot =
        evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate readback");

    let expected = 2.0 * (bias.node_potentials[0] - bias.node_potentials[1]);
    let actual = snapshot
        .value(cfg.residuals[0])
        .expect("the contribution is defined");
    assert!(
        (actual - expected).abs() <= 1.0e-12 * expected.abs().max(1.0),
        "d/dV(p,n) must move p and n symmetrically: actual={actual} expected={expected}"
    );
}

#[test]
fn ground_first_ddx_keeps_its_sign_through_a_cfg_merge() {
    let artifact = artifact(
        r#"
module ground_first_merge(p);
    inout p;
    electrical p;
    real x;
    analog begin
        if (V(p) > 0.0)
            x = V(0, p) * V(0, p) * V(0, p);
        else
            x = 2.0 * V(0, p) * V(0, p) * V(0, p);
        I(p) <+ ddx(x, V(0, p));
    end
endmodule
"#,
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes = [AdSeed::NodePotential(0usize.into())];
    let mut differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let row = differentiated.derivative_row(cfg.residuals[0]);
    let mut bias = bias_point(&artifact);
    bias.node_potentials[0] = 0.7;
    let snapshot =
        evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate merged ddx");

    let value = snapshot.value(cfg.residuals[0]).expect("ddx is defined");
    let jacobian = row[0]
        .and_then(|entry| snapshot.value(entry))
        .unwrap_or(0.0);
    assert!((value - 3.0 * 0.7_f64.powi(2)).abs() <= 1.0e-12, "{value}");
    assert!((jacobian - 6.0 * 0.7).abs() <= 1.0e-12, "{jacobian}");
    let numeric = difference(
        &differentiated.function,
        &bias,
        AdSeed::NodePotential(0usize.into()),
        cfg.residuals[0],
    );
    assert!(
        (jacobian - numeric).abs() <= 1.0e-7,
        "{jacobian} vs {numeric}"
    );
}

#[test]
fn flow_ddx_matches_a_branch_unknown_finite_difference_with_voltage_coupling() {
    let artifact = artifact(
        r#"
module flow_readback(p, n, ctrl, out, reverse, monitor);
    inout p, n, ctrl, out, reverse, monitor;
    electrical p, n, ctrl, out, reverse, monitor;
    analog begin
        V(p,n) <+ 0.25;
        I(out, n) <+ ddx(I(p,n) * I(p,n) + V(ctrl, n) * I(p,n), I(p,n));
        I(reverse, n) <+ ddx(I(p,n) * I(p,n) + V(ctrl, n) * I(p,n), I(n, p));
        I(monitor, n) <+ I(p,n) * I(p,n) + V(ctrl, n) * I(p,n);
    end
endmodule
"#,
    );
    assert_eq!(artifact.mir.branch_unknowns.len(), 1);
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .chain(
            (0..artifact.mir.branch_unknowns.len())
                .map(|index| AdSeed::BranchUnknownFlow(index.into())),
        )
        .collect();
    let mut differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let forward_row = differentiated.derivative_row(cfg.residuals[1]);
    let reversed_row = differentiated.derivative_row(cfg.residuals[2]);
    let mut bias = bias_point(&artifact);
    bias.node_potentials[1] = -0.2;
    bias.node_potentials[2] = 0.9;
    bias.branch_unknown_flows[0] = 0.37;

    let nominal =
        evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate readback");
    let ddx_value = nominal
        .value(cfg.residuals[1])
        .expect("ddx contribution is defined");
    let reversed_ddx_value = nominal
        .value(cfg.residuals[2])
        .expect("reversed ddx contribution is defined");

    let step = 1.0e-6;
    let mut plus = bias.clone();
    plus.branch_unknown_flows[0] += step;
    let plus = evaluate_cfg(&differentiated.function, &inputs(&plus))
        .expect("positive perturbation evaluates")
        .value(cfg.residuals[3])
        .expect("monitor contribution is defined");
    let mut minus = bias.clone();
    minus.branch_unknown_flows[0] -= step;
    let minus = evaluate_cfg(&differentiated.function, &inputs(&minus))
        .expect("negative perturbation evaluates")
        .value(cfg.residuals[3])
        .expect("monitor contribution is defined");
    let finite_difference = (plus - minus) / (2.0 * step);

    assert!(
        (ddx_value - finite_difference).abs() <= 1.0e-9 * finite_difference.abs().max(1.0),
        "flow ddx={ddx_value} finite_difference={finite_difference}"
    );
    assert!(
        (reversed_ddx_value + finite_difference).abs() <= 1.0e-9 * finite_difference.abs().max(1.0),
        "reversed flow ddx={reversed_ddx_value} finite_difference={finite_difference}"
    );

    let branch_lane = lanes.len() - 1;
    let ctrl_lane = 2;
    let forward_branch = forward_row[branch_lane]
        .and_then(|value| nominal.value(value))
        .unwrap_or(0.0);
    let forward_ctrl = forward_row[ctrl_lane]
        .and_then(|value| nominal.value(value))
        .unwrap_or(0.0);
    let reversed_branch = reversed_row[branch_lane]
        .and_then(|value| nominal.value(value))
        .unwrap_or(0.0);
    let reversed_ctrl = reversed_row[ctrl_lane]
        .and_then(|value| nominal.value(value))
        .unwrap_or(0.0);
    assert!((forward_branch - 2.0).abs() <= 1.0e-12, "{forward_branch}");
    assert!((forward_ctrl - 1.0).abs() <= 1.0e-12, "{forward_ctrl}");
    assert!(
        (reversed_branch + 2.0).abs() <= 1.0e-12,
        "{reversed_branch}"
    );
    assert!((reversed_ctrl + 1.0).abs() <= 1.0e-12, "{reversed_ctrl}");
}

#[test]
fn magnetic_phi_ddx_matches_flow_and_mmf_potential_derivatives() {
    let artifact = artifact(
        r#"
`include "disciplines.vams"
module magnetic_readback(p, n, out, monitor);
    inout p, n, out, monitor;
    magnetic p, n;
    electrical out, monitor;
    branch (p, n) sense;
    analog begin
        MMF(sense) <+ 0.25;
        I(out) <+ ddx(Phi(sense) * Phi(sense) + MMF(sense) * Phi(sense), Phi(sense));
        I(monitor) <+ Phi(sense) * Phi(sense) + MMF(sense) * Phi(sense);
    end
endmodule
"#,
    );
    assert_eq!(artifact.mir.branch_unknowns.len(), 1);
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .chain(
            (0..artifact.mir.branch_unknowns.len())
                .map(|index| AdSeed::BranchUnknownFlow(index.into())),
        )
        .collect();
    let mut differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let row = differentiated.derivative_row(cfg.residuals[1]);
    let mut bias = bias_point(&artifact);
    bias.node_potentials[0] = 0.8;
    bias.node_potentials[1] = -0.1;
    bias.branch_unknown_flows[0] = 0.37;
    let snapshot =
        evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate magnetic ddx");

    let mmf = bias.node_potentials[0] - bias.node_potentials[1];
    let phi = bias.branch_unknown_flows[0];
    let value = snapshot.value(cfg.residuals[1]).expect("ddx is defined");
    assert!((value - (2.0 * phi + mmf)).abs() <= 1.0e-12, "{value}");
    let branch_lane = lanes.len() - 1;
    let d_phi = row[branch_lane]
        .and_then(|entry| snapshot.value(entry))
        .unwrap_or(0.0);
    let d_mmf_pos = row[0]
        .and_then(|entry| snapshot.value(entry))
        .unwrap_or(0.0);
    let d_mmf_neg = row[1]
        .and_then(|entry| snapshot.value(entry))
        .unwrap_or(0.0);
    assert!((d_phi - 2.0).abs() <= 1.0e-12, "d/dPhi={d_phi}");
    assert!((d_mmf_pos - 1.0).abs() <= 1.0e-12, "d/dMMF(p)={d_mmf_pos}");
    assert!((d_mmf_neg + 1.0).abs() <= 1.0e-12, "d/dMMF(n)={d_mmf_neg}");

    for (lane, seed) in lanes.iter().copied().enumerate() {
        let stamped = row[lane]
            .and_then(|entry| snapshot.value(entry))
            .unwrap_or(0.0);
        let numeric = difference(&differentiated.function, &bias, seed, cfg.residuals[1]);
        assert!(
            (stamped - numeric).abs() <= 1.0e-7 * stamped.abs().max(numeric.abs()).max(1.0),
            "magnetic ddx derivative for {seed:?}: stamped={stamped} numeric={numeric}"
        );
    }
}

#[test]
fn flow_ddx_allocates_a_private_solver_axis() {
    let artifact = artifact(
        r#"
module dependent_flow_axis(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(V(p, n) * V(p, n), I(p, n));
endmodule
"#,
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("flow axis lowers");
    assert_eq!(artifact.mir.nodes.len(), 3);
    let lanes: Vec<_> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    let mut ad = differentiate(&cfg.function, &lanes).expect("flow axis differentiates");
    let row = ad.derivative_row(cfg.residuals[0]);
    let mut bias = bias_point(&artifact);
    bias.node_potentials = vec![2.0, 0.0, -3.0];
    let snapshot = evaluate_cfg(&ad.function, &inputs(&bias)).expect("flow axis evaluates");
    // Voltage is independent of the solver current: this partial is zero.
    assert_eq!(snapshot.value(cfg.residuals[0]), Some(0.0));
    for value in row.into_iter().flatten() {
        assert_eq!(snapshot.value(value), Some(0.0));
    }
}

#[test]
fn derivative_domains_share_scalar_and_packed_cfg_rules() {
    for (expr, x, current, gain) in [
        (
            "1e16*ddx(tanh(V(p,n)),V(p,n))",
            20.0,
            0.16993417021166356,
            -0.3398683404233271,
        ),
        ("pow(abs(V(p,n)),exponent)", 0.0, 0.0, 0.0),
        ("sqrt(V(p,n)>1.0?V(p,n)-1.0:0.0)", 0.0, 0.0, 0.0),
        ("sqrt(V(p,n)<2.0?max(0,V(p,n)-1.0):1.0)", 0.0, 0.0, 0.0),
        (
            "ddx(sqrt(V(p,n)<2.0?max(0,V(p,n)-1.0):1.0),V(p,n))",
            0.0,
            0.0,
            0.0,
        ),
        (
            "ddx(sqrt(V(p,n)<2.0?max(0,V(p,n)-1.0):1.0),V(p,n))",
            1.25,
            1.0,
            -2.0,
        ),
        ("ddx(sqrt(max(V(p,n)-1.0,0.0)),V(p,n))", 0.0, 0.0, 0.0),
        ("ddx(sqrt(max(V(p,n)-1.0,0.0)),V(p,n))", 1.25, 1.0, -2.0),
        (
            "ddx(log((1.25+V(p,n))*1e308),V(p,n))",
            0.0,
            0.34743558552260145,
            -0.27794846841808113,
        ),
        ("ddx(ln((1.25+V(p,n))*1e-309),V(p,n))", 0.0, 0.8, -0.64),
        (
            "ddx(pow((1.25+V(p,n))*1e307,0.5)/sqrt(1e307),V(p,n))",
            0.0,
            0.4472135954999579,
            -0.17888543819998318,
        ),
        (
            "ddx(pow((1.25+V(p,n))*1e307,fraction)/pow(1e307,fraction),V(p,n))",
            0.0,
            0.21147425268811282,
            -0.1268845516128677,
        ),
    ] {
        let artifact = artifact(&format!(
            "module domains(p,n); inout p,n; electrical p,n; parameter real exponent=1.001; parameter real fraction=0.25; analog I(p,n)<+{expr}; endmodule"
        ));
        let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).unwrap();
        let lanes = [
            AdSeed::NodePotential(0usize.into()),
            AdSeed::NodePotential(1usize.into()),
        ];
        let mut ad = differentiate(&cfg.function, &lanes).unwrap();
        let row = ad.derivative_row(cfg.residuals[0]);
        let mut bias = bias_point(&artifact);
        bias.node_potentials[0] = x;
        bias.node_potentials[1] = 0.0;
        let snapshot = evaluate_cfg(&ad.function, &inputs(&bias)).unwrap();
        let value = snapshot.value(cfg.residuals[0]).unwrap();
        assert!((value - current).abs() < 1e-10, "{expr}: {value}");
        for (lane, expected) in [gain, -gain].into_iter().enumerate() {
            let actual = row[lane]
                .and_then(|entry| snapshot.value(entry))
                .unwrap_or(0.0);
            assert!(
                (actual - expected).abs() < 1e-10,
                "{expr}, lane {lane}: {actual}"
            );
        }
    }
}

#[test]
fn nested_ddx_preserves_the_readback_and_its_jacobian() {
    for body in [
        "analog I(p,n)<+ddx(ddx(V(p,n)*V(p,n)*V(p,n),V(p,n)),V(p,n));",
        "analog I(p,n)<+ddx(ddx(absdelay(V(p,n)*V(p,n)*V(p,n),1e-9),V(p,n)),V(p,n));",
        "parameter real td=1e-9; analog I(p,n)<+ddx(ddx(absdelay(V(p,n)*V(p,n)*V(p,n),td,2e-9),V(p,n)),V(p,n));",
        "real x,y; analog begin x=V(p,n)*V(p,n)*V(p,n); y=ddx(x,V(p,n)); I(p,n)<+ddx(y,V(p,n)); end",
        "parameter integer count=3; real x; integer k; analog begin x=0; for(k=0;k<count;k=k+1) x=x+V(p,n)*V(p,n)*V(p,n); I(p,n)<+ddx(ddx(x,V(p,n)),V(p,n))/3; end",
    ] {
        let artifact = artifact(&format!(
            "module nested_ddx(p,n); inout p,n; electrical p,n; {body} endmodule"
        ));
        let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
        let lanes: Vec<_> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .collect();
        let mut ad =
            differentiate(&cfg.function, &lanes).expect("finite nesting must differentiate");
        for value in &ad.function.values {
            if let rspice_veriloga::canonical_ir::cfg::CfgValueKind::AbsDelayDerivative {
                order,
                ..
            } = value.kind
            {
                assert_eq!(order, 1, "fixed timing must reuse the local input action");
            }
        }
        let row = ad.derivative_row(cfg.residuals[0]);
        let mut bias = bias_point(&artifact);
        for voltage in [-0.8, 0.0, 1.3] {
            bias.node_potentials[0] = voltage;
            bias.node_potentials[1] = 0.2;
            let snapshot = evaluate_cfg(&ad.function, &inputs(&bias)).unwrap();
            let value = snapshot.value(cfg.residuals[0]).unwrap();
            assert!(
                (value - 6.0 * (voltage - 0.2)).abs() < 1e-11,
                "{body}: {value}"
            );
            for (lane, expected) in [6.0, -6.0].into_iter().enumerate() {
                let derivative = row[lane]
                    .and_then(|entry| snapshot.value(entry))
                    .unwrap_or(0.0);
                assert!(
                    (derivative - expected).abs() < 1e-11,
                    "{body}: lane {lane}: {derivative}"
                );
            }
        }
    }
}

#[test]
fn nested_ddx_moving_delay_preserves_dc_readback_and_jacobian() {
    let artifact = artifact(
        "module nested_delay(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddx(ddx(absdelay(V(p,n)*V(p,n)*V(p,n),0.25+0.01*V(p,n)*V(p,n),1.0),V(p,n)),V(p,n)); endmodule",
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).unwrap();
    let lanes: Vec<_> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    let mut ad = differentiate(&cfg.function, &lanes).unwrap();
    assert!(ad.function.values.iter().any(|v| matches!(
        v.kind,
        rspice_veriloga::canonical_ir::cfg::CfgValueKind::AbsDelayDerivative { order: 2, .. }
    )));
    let row = ad.derivative_row(cfg.residuals[0]);
    let mut bias = bias_point(&artifact);
    for voltage in [-0.8, 0.0, 1.3] {
        bias.node_potentials[0] = voltage;
        bias.node_potentials[1] = 0.2;
        let snapshot = evaluate_cfg(&ad.function, &inputs(&bias)).unwrap();
        let actual = snapshot.value(cfg.residuals[0]).unwrap();
        assert!((actual - 6.0 * (voltage - 0.2)).abs() < 1e-11, "{actual}");
        for (lane, expected) in [6.0, -6.0].into_iter().enumerate() {
            let actual = row[lane].and_then(|v| snapshot.value(v)).unwrap_or(0.0);
            assert!((actual - expected).abs() < 1e-11, "lane {lane}: {actual}");
        }
    }
}

#[test]
fn recursive_ddx_reports_unbounded_derivative_order() {
    let artifact = artifact(
        "module recursive_ddx(p,n); inout p,n; electrical p,n; real x; integer k; analog begin x=exp(V(p,n)); for(k=0;k<V(p,n);k=k+1) x=ddx(x,V(p,n)); I(p,n)<+x; end endmodule",
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).unwrap();
    let error = differentiate(&cfg.function, &[AdSeed::NodePotential(0.into())])
        .expect_err("recursive readbacks need a loop-aware higher-order representation")
        .to_string();
    assert!(error.contains("unbounded derivative order"), "{error}");
}

/// Packing keeps the sparsity rather than trading it away.
///
/// The alternative design — one width per model, every derivative laid out over
/// every unknown — is simpler and emits the same number of lines. It is not what
/// this pass does, because the corpus's live sets are a small fraction of its
/// unknown counts and a uniform width would multiply the arithmetic by that
/// ratio. Nothing else in the suite would notice the difference: a dense layout
/// computes the same numbers, just far more of them. So it is pinned here.
///
/// The fixture has two independent halves over five nodes. No value in it
/// depends on more than two potentials, so no packed value may be wider than
/// two — and the residuals, which is where a dense layout would show first, must
/// name only the potentials their own half is built from.
#[test]
fn a_packed_derivative_carries_only_the_lanes_it_can_reach() {
    let artifact = artifact(
        r#"
module split(a, b, c, d, e);
    inout a, b, c, d, e;
    electrical a, b, c, d, e;
    parameter real g = 1.0e-3;
    analog begin
        I(a, b) <+ g * V(a, b) * V(a, b);
        I(c, d) <+ g * V(c, d);
        I(d, e) <+ g * V(d, e);
    end
endmodule
"#,
    );
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    assert_eq!(lanes.len(), 5, "the fixture is meant to have five unknowns");
    let differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");

    let widest = differentiated
        .function
        .values
        .iter()
        .filter_map(|value| differentiated.function.lanes_of(value.id))
        .map(<[u32]>::len)
        .max()
        .expect("a differentiated model carries packed values");
    assert_eq!(
        widest, 2,
        "no value in this fixture depends on more than two potentials, so a \
         packed value {widest} wide means the layout is denser than liveness"
    );

    // Ports are numbered in declaration order, so the first contribution is
    // between lanes 0 and 1 and cannot mention the other three.
    let residual = differentiated
        .packed(cfg.residuals[0])
        .expect("the first contribution depends on a potential");
    assert_eq!(
        differentiated.function.lanes_of(residual),
        Some([0, 1].as_slice()),
        "I(a, b) is built from V(a) and V(b) alone"
    );
}

/// A `max` whose losing arm has a derivative seventeen orders above the
/// winner's.
///
/// At the fixture bias `V(p, n)` is `0.13`, so `gentle` is `0.13`, `steep` is
/// `1.0e17 * (0.13 - 1.0)`, and `max` selects `gentle`. The derivative of the
/// selection is therefore `d(gentle)/d V(p) = 1`, exactly, and the losing arm's
/// `1.0e17` contributes nothing to it.
const MAX_WITH_A_STEEP_LOSING_ARM: &str = r#"
module max_selection(p, n);
    inout p, n;
    electrical p, n;
    parameter real steepness = 1.0e17;
    real gentle, steep;
    analog begin
        gentle = V(p, n);
        steep = steepness * (V(p, n) - 1.0);
        I(p, n) <+ max(gentle, steep);
    end
endmodule
"#;

/// `max` and `min` differentiate to the *selected* arm's derivative, and a rule
/// that reaches it by arithmetic does not return that number.
///
/// The rule this pins used to be written `db + (da - db) * takes_left`, which
/// is algebraically the selection and numerically is not: with `da = 1` and
/// `db = 1.0e17`, `da - db` rounds to `-1.0e17` — one is eight ulp below half
/// the spacing at that magnitude — and the sum is `0`. The derivative of a
/// `max` that plainly selects its first argument came back as zero.
///
/// That is the shape of the deviation `l_utsoi` carries into the cfg/mir
/// census: the selection sits deep in a compact model's cone, the two arms'
/// derivatives differ by orders rather than by everything, and the blend's
/// error is `2 * u * |db| / |result|` rather than the whole entry. The bound
/// this fixture asserts is exact equality, because a selection has no rounding
/// to budget for.
#[test]
fn min_and_max_differentiate_to_the_selected_arm_exactly() {
    let artifact = artifact(MAX_WITH_A_STEEP_LOSING_ARM);
    let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("fixture must lower");
    let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .collect();
    let mut differentiated = differentiate(&cfg.function, &lanes).expect("must differentiate");
    let residual = cfg.residuals[0];
    let row = differentiated.derivative_row(residual);
    let bias = bias_point(&artifact);
    let snapshot = evaluate_cfg(&differentiated.function, &inputs(&bias)).expect("must evaluate");

    let value = snapshot
        .value(residual)
        .expect("the residual is defined on every path");
    assert!(
        (value - 0.13).abs() < 1.0e-12,
        "the fixture must select the gentle arm, not {value}"
    );

    let entry = row[0]
        .and_then(|lane| snapshot.value(lane))
        .expect("the residual depends on V(p)");
    assert_eq!(
        entry, 1.0,
        "max selected its first argument, whose derivative is exactly one; a blended \
         rule reads {entry}"
    );
    let other = row[1]
        .and_then(|lane| snapshot.value(lane))
        .expect("the residual depends on V(n)");
    assert_eq!(
        other, -1.0,
        "and the same selection through the other terminal, which is -1"
    );
}

/// A counter-based generator, so a failure is reproducible from its model name.
///
/// SplitMix64, written out rather than taken from `DefaultHasher`, whose output
/// is explicitly not stable across Rust releases — a bias point keyed to it
/// would silently re-randomize on a toolchain bump and a regression would look
/// like flakiness.
fn seed_for(name: &str) -> u64 {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for byte in name.as_bytes() {
        state = state
            .wrapping_add(u64::from(*byte))
            .wrapping_mul(0xff51_afd7_ed55_8ccd);
        state ^= state >> 33;
    }
    state
}

fn next_unit(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// A parameter drawn around its default and kept inside its declared range.
///
/// Deliberately a perturbation rather than a uniform draw across the range. A
/// compact model's parameters are not independent — an oxide thickness drawn
/// from one end of its range against a doping from the other describes no
/// device, and a model that then refuses to evaluate is not evidence about the
/// derivative rule. Scaling the default by a half-to-double factor moves every
/// parameter off the value the fixtures pin without leaving the neighbourhood
/// the model was written for.
///
/// Bounds are respected including their exclusivity, excluded points are stepped
/// off, and an integer parameter stays integral.
fn draw_parameter(slot: &MirParameterSlot, state: &mut u64) -> f64 {
    let default = slot.default.unwrap_or(0.0);
    let mut value = default * (0.5 + 1.5 * next_unit(state));
    if !value.is_finite() {
        return default;
    }

    if let Some(range) = &slot.range {
        if let Some(min) = range.min {
            // An exclusive bound is stepped off by a share of the span rather
            // than by an epsilon: a parameter sitting one ulp inside `> 0` is
            // inside the range and useless as a bias.
            let span = range
                .max
                .map_or(min.abs().max(1.0), |max| (max - min).abs());
            let floor = if range.min_exclusive {
                min + 1.0e-3 * span.max(f64::MIN_POSITIVE)
            } else {
                min
            };
            value = value.max(floor);
        }
        if let Some(max) = range.max {
            let span = range
                .min
                .map_or(max.abs().max(1.0), |min| (max - min).abs());
            let ceiling = if range.max_exclusive {
                max - 1.0e-3 * span.max(f64::MIN_POSITIVE)
            } else {
                max
            };
            value = value.min(ceiling);
        }
        if range.exclude.contains(&value) {
            return default;
        }
    }

    if slot.value_type == CanonicalValueType::Integer {
        value = value.round();
    }
    if value.is_finite() { value } else { default }
}

/// A bias *and a parameter vector* drawn from `seed`, spanning both sides of
/// junction turn-on.
///
/// Parameters were previously pinned at their declared defaults here, because an
/// earlier attempt to draw them crashed the corpus run with
/// `STATUS_HEAP_CORRUPTION`. **That no longer reproduces**: the whole corpus now
/// runs drawn, 42 models and 1321 entries, with peak RSS at 0.13 GB and no
/// crash. The crash belonged to a tree this one has replaced, and the note that
/// replaced it was outliving its evidence.
///
/// The caution it recorded is still worth keeping, because it bounds what this
/// tests. A declared range constrains one parameter; a compact model's real
/// constraints are between them, and they live in the model's own validation,
/// which nothing on this path calls — this path evaluates a CFG rather than
/// instantiating a device. So a drawn vector can be a combination the model
/// would have rejected. That is tolerable *here* precisely because the property
/// under test is the chain rule, which does not care whether the operating point
/// is physical: the emitted derivative must agree with complex step wherever
/// both are defined. It would not be tolerable for a test that asserted anything
/// about the model's answers.
///
/// The draw is a perturbation rather than a uniform sweep for the same reason —
/// see [`draw_parameter`], which respects exclusive bounds, excluded points and
/// integer parameters.
///
/// A dependent parameter default is not drawn either: given the model's
/// runtime, it is evaluated from the drawn parameters around it (see
/// [`resolve_dependent_defaults`]). Nor is the event state: it is what the
/// runtime's initialization makes of the parameters (see
/// [`initial_event_state`]). A point either refuses is an error naming why.
///
/// `draw_parameters` false keeps the declared parameters and draws the bias
/// alone, which is the model as it ships at a bias nobody chose.
fn random_bias_point(
    artifact: &CanonicalIrArtifact,
    runtime: Option<&Arc<CompiledModel>>,
    draw_parameters: bool,
    state: &mut u64,
) -> Result<BiasPoint, String> {
    let mut bias = BiasPoint {
        parameters: artifact
            .mir
            .parameters
            .iter()
            .map(|parameter| {
                if draw_parameters {
                    draw_parameter(parameter, state)
                } else {
                    parameter.default.unwrap_or(0.0)
                }
            })
            .collect(),
        // Not drawn: connection state is structural, not a bias coordinate.
        port_connected: vec![true; artifact.hir.ports.len()],
        node_potentials: (0..artifact.mir.nodes.len())
            .map(|_| -0.55 + next_unit(state) * 1.4)
            .collect(),
        branch_flows: (0..artifact.mir.branches.len())
            .map(|_| 1.0e-3 * (2.0 * next_unit(state) - 1.0))
            .collect(),
        branch_unknown_flows: (0..artifact.mir.branch_unknowns.len())
            .map(|_| 1.0e-3 * (2.0 * next_unit(state) - 1.0))
            .collect(),
        event_state: Vec::new(),
    };
    match runtime {
        Some(model) => resolve_dependent_defaults(model, artifact, &mut bias)?,
        None => assert_no_dependent_defaults(artifact),
    }
    bias.event_state = initial_event_state(artifact, &bias)?;
    Ok(bias)
}

/// `bias` with each dependent parameter default (`parameter real TOXP = TOXE`)
/// evaluated from the parameters around it, as the runtime's parameter
/// finalization evaluates it.
///
/// The canonical IR carries a dependent default as an expression only, so
/// reading [`MirParameterSlot::default`] gives such a parameter zero. BSIM-IMG
/// then has a zero `TOXP` and a zero `WELLTYPE` and is not finite at its own
/// declared defaults. The runtime model compiled from the same source resolves
/// them, so it is asked: every literal parameter the point moved off its
/// declared default is set to the point's value, and the rest are evaluated in
/// declaration order. The CFG is still told that no parameter was given, so
/// the point is the model with these literal defaults rather than an instance
/// card that sets them.
///
/// A parameter left at its declared default is not set, because setting one
/// gives it, and `$param_given` is part of what a model computes. BSIM-CMG
/// 108 and 110 declare `NVTM = 0` and take `nVtm = NVTM` only when it is given
/// (`bsimcmg_body.include:2525`), computing it otherwise; giving the default
/// divides by a zero `nVtm` while the runtime discovers which contributions
/// are active.
fn resolve_dependent_defaults(
    model: &Arc<CompiledModel>,
    artifact: &CanonicalIrArtifact,
    bias: &mut BiasPoint,
) -> Result<(), String> {
    let nodes: Vec<usize> = (1..=artifact.hir.ports.len()).collect();
    let mut device = VerilogADevice::try_new("census", Arc::clone(model), &nodes)
        .map_err(|error| format!("the runtime model does not instantiate: {error}"))?;
    let scalars = || {
        artifact
            .mir
            .parameters
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.dimensions.is_empty())
    };
    for (index, slot) in scalars() {
        if slot
            .default
            .is_some_and(|default| default.to_bits() != bias.parameters[index].to_bits())
        {
            device.set_parameter(&slot.name, bias.parameters[index]);
        }
    }
    device
        .try_resolve_parameter_defaults()
        .map_err(|error| format!("dependent parameter defaults do not resolve: {error}"))?;
    for (index, slot) in scalars() {
        if let Some((value, _)) = device.parameter_state(&slot.name) {
            bias.parameters[index] = value;
        }
    }
    Ok(())
}

/// A fixture is compiled to canonical IR alone, which cannot evaluate a
/// dependent default; one that declared any would be measured with zeros.
fn assert_no_dependent_defaults(artifact: &CanonicalIrArtifact) {
    let dependent = artifact
        .mir
        .parameters
        .iter()
        .find(|slot| slot.default.is_none() && slot.default_expr.is_some());
    assert!(
        dependent.is_none(),
        "`{}` has a dependent default, which only a runtime model evaluates",
        dependent.map_or("", |slot| slot.name.as_str())
    );
}

/// Every lane of every equation, against complex step, at bias points nobody
/// chose.
///
/// [`every_jacobian_entry_matches_complex_step`] pins the same property at one
/// hand-picked bias per fixture. One point is enough to catch a rule that is
/// wrong everywhere and useless against one that is wrong on a branch the
/// chosen point does not take — which is the failure mode this rebuild exists
/// to fix. Drawing the point instead reaches the guarded paths.
///
/// Complex step is what makes this worth asserting to machine precision: it
/// subtracts nothing, so there is no cancellation and no step-size argument.
#[test]
fn every_jacobian_entry_matches_complex_step_at_drawn_bias_points() {
    const POINTS: usize = 8;

    let mut violations = Vec::new();
    let mut compared = 0usize;

    for (name, source) in fixtures() {
        let artifact = artifact(source);
        let cfg = CfgModel::from_hir(&artifact.hir, &artifact.mir)
            .unwrap_or_else(|diagnostics| panic!("{name}: {diagnostics:?}"));

        let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .chain(
                (0..artifact.mir.branch_unknowns.len())
                    .map(|index| AdSeed::BranchUnknownFlow(index.into())),
            )
            .collect();
        let mut differentiated = differentiate(&cfg.function, &lanes)
            .unwrap_or_else(|error| panic!("{name}: differentiation produced {error}"));
        let rows: Vec<Vec<Option<ValueId>>> = cfg
            .residuals
            .iter()
            .map(|residual| differentiated.derivative_row(*residual))
            .collect();
        let evaluated = numerical_only(&differentiated.function);

        let mut state = seed_for(name);
        let mut fixture_entries = 0usize;
        for point in 0..POINTS {
            // A drawn point may sit where the model itself refuses to
            // initialize or evaluate. That is the model's business, not the
            // rule's.
            let Ok(bias) = random_bias_point(&artifact, None, true, &mut state) else {
                continue;
            };
            let Ok(snapshot) = evaluate_cfg(&evaluated, &inputs(&bias)) else {
                continue;
            };

            let columns: Vec<_> = lanes
                .iter()
                .map(|seed| complex_step_column(&evaluated, &bias, *seed, &cfg.residuals))
                .collect();
            let block: Vec<(Vec<f64>, Vec<f64>)> = (0..cfg.residuals.len())
                .map(|equation| {
                    let stamped = (0..lanes.len())
                        .map(|lane| {
                            rows[equation][lane]
                                .and_then(|value| snapshot.value(value))
                                .unwrap_or(0.0)
                        })
                        .collect();
                    let exact = columns.iter().map(|column| column[equation]).collect();
                    (stamped, exact)
                })
                .collect();
            fixture_entries += compare_block(
                &format!("{name}: point {point}"),
                &lanes,
                &block,
                COMPLEX_TOLERANCE,
                None,
                &mut violations,
            );
        }
        // A fixture that compares nothing asserts nothing. Every fixture here
        // is a hand-written model with a Jacobian that is deliberately not
        // zero, so a zero count means the drawn points never reached the rule
        // rather than that the rule agreed.
        assert!(
            fixture_entries > 0,
            "{name}: no finite, significant derivative was compared"
        );
        compared += fixture_entries;
    }

    assert!(
        violations.is_empty(),
        "the rule and complex step disagree:
{}",
        violations.join(
            "
"
        )
    );
    eprintln!("compared {compared} entries across {POINTS} drawn points per fixture");
}

/// How many points each corpus census evaluates a shipped device at: one at
/// the declared parameters, then three drawn ones (see
/// [`the_whole_corpus_matches_complex_step_at_drawn_bias_points`]). Shared, so
/// the value census measures the points the derivative census compares.
const CORPUS_POINTS: usize = 4;

/// The same property, over every shipped model rather than the fixtures.
///
/// This is what the plan asks for by name — every model, every lane, against
/// complex step at bias points nobody chose. It is `#[ignore]` for the same
/// reason the noise census is: it compiles the whole CMC corpus, which is
/// minutes of front-end work rather than milliseconds. Run it when the
/// derivative pass changes.
///
/// A model that will not compile or will not lower is *counted*, not skipped
/// silently. A census that says nothing about a model reads as coverage it does
/// not have, and the point of this test is to know which models the rule has
/// actually been checked on.
///
/// For a *shipped* device that is an assertion rather than a note. Reporting
/// catches a device that has never been compared; it cannot catch one that
/// compared three hundred entries yesterday and none today, because a model
/// whose evaluation now fails at every drawn point, or whose entries have all
/// fallen under the significance floor, leaves the aggregate counts healthy and
/// the run green. So every device the profile declares must reach the rule and
/// compare at least one entry, and a device that never compiled, never lowered
/// or never differentiated compares zero — exempting those is the same hole
/// reached from the other side.
///
/// Deliberately not a pinned count and deliberately not a ratchet. The number
/// of entries a device yields moves with the seeded draw, the significance
/// floor, the divergence ceiling and the model's own node and branch layout,
/// none of which are the property under test; a threshold built from them
/// re-creates the 47-discovered/43-shipped/42-checked confusion that made an
/// earlier attempt at this assertion wrong on its first run. One entry is the
/// smallest claim that cannot be satisfied by measuring nothing.
#[test]
#[ignore = "compiles the whole shipped corpus"]
fn the_whole_corpus_matches_complex_step_at_drawn_bias_points() {
    const POINTS: usize = CORPUS_POINTS;

    let root = model_root();
    let candidates = discover_veriloga_sources(&root).expect("model tree");
    let (mut checked, mut entries, mut uncompiled, mut unlowered, mut undifferentiated) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut violations = Vec::new();
    let mut outcomes: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut shipped: Vec<(String, String)> = Vec::new();

    for (candidate, module) in candidates.iter().flat_map(|candidate| {
        candidate
            .modules
            .iter()
            .map(move |module| (candidate, module.to_string()))
    }) {
        // `(source, module)`, in the profile's own spelling. A bare module name
        // is not an identity here: `hisimsoi_va` names three sources and
        // `l_utsoi` and `bsimsoi` two each, so keying on it makes those devices
        // share a seed, a tolerance and a row in the report.
        let relative = relative_source(&root, &candidate.path);
        let key = format!("{relative}::{module}");
        if let Some(id) = candidate.compile_profile.namespaces.get(&module) {
            shipped.push((key.clone(), format!("{module} ({relative}, {id})")));
        }

        let compiled = match VerilogACompiler::new(shipped_options(candidate))
            .compile_file_canonical_ir_with_metadata(&candidate.path, Some(&module))
        {
            Ok(compiled) => compiled,
            Err(error) => {
                uncompiled += 1;
                outcomes.insert(key, (0, format!("did not compile: {error}")));
                continue;
            }
        };
        let artifact = compiled.artifact;
        // The same source's runtime model, for the dependent parameter
        // defaults the canonical IR carries only as expressions.
        let runtime = match VerilogACompiler::new(shipped_options(candidate))
            .compile_file_runtime_with_metadata_and_control(
                &candidate.path,
                Some(&module),
                &rspice_veriloga::NoPipelineControl,
            ) {
            Ok(runtime) => Arc::new(runtime.model),
            Err(error) => {
                uncompiled += 1;
                outcomes.insert(
                    key,
                    (0, format!("did not compile a runtime model: {error}")),
                );
                continue;
            }
        };
        let cfg = match CfgModel::from_hir(&artifact.hir, &artifact.mir) {
            Ok(cfg) => cfg,
            Err(diagnostics) => {
                unlowered += 1;
                outcomes.insert(key, (0, format!("did not lower: {diagnostics:?}")));
                continue;
            }
        };

        let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .chain(
                (0..artifact.mir.branch_unknowns.len())
                    .map(|index| AdSeed::BranchUnknownFlow(index.into())),
            )
            .collect();
        let mut differentiated = match differentiate(&cfg.function, &lanes) {
            Ok(differentiated) => differentiated,
            Err(error) => {
                undifferentiated += 1;
                outcomes.insert(key, (0, format!("did not differentiate: {error}")));
                continue;
            }
        };
        let rows: Vec<Vec<Option<ValueId>>> = cfg
            .residuals
            .iter()
            .map(|residual| differentiated.derivative_row(*residual))
            .collect();
        let rule = numerical_only(&differentiated.function);

        let mut state = seed_for(&key);
        let mut model_entries = 0usize;
        let mut evaluated = 0usize;
        let mut skipped = Vec::new();
        let mut without_oracle = 0usize;
        for point in 0..POINTS {
            // A drawn point may sit where the model itself refuses to
            // initialize or evaluate, and which point and why is the
            // difference between a model that is hard to bias and one that
            // stopped evaluating at all.
            //
            // Point 0 keeps the declared parameters. Drawing every parameter
            // independently often yields a vector the runtime itself refuses:
            // VBIC bounds `nen` below by `nei`, and ASM-HEMT and HiSIM-SOI
            // reach a non-finite `ddx` operand while their defaults resolve.
            // Four devices compare at point 0 alone, because the runtime
            // refuses all three of their draws: `asmhemt` and the three
            // `hisimsoi_va` sources. The model as it ships is compared
            // whatever the draws do; a draw that respected each range's
            // dependence on other parameters would reach further.
            let draw_parameters = point > 0;
            let bias =
                match random_bias_point(&artifact, Some(&runtime), draw_parameters, &mut state) {
                    Ok(bias) => bias,
                    Err(reason) => {
                        skipped.push(format!("point {point}: {reason}"));
                        continue;
                    }
                };
            let snapshot = match evaluate_cfg(&rule, &inputs(&bias)) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    skipped.push(format!("point {point}: {error}"));
                    continue;
                }
            };
            evaluated += 1;
            let columns: Vec<_> = lanes
                .iter()
                .map(|seed| complex_step_values(&rule, &bias, *seed, &cfg.residuals, COMPLEX_STEP))
                .collect();
            let block: Vec<(Vec<f64>, Vec<f64>)> = (0..cfg.residuals.len())
                .map(|equation| {
                    let stamped = (0..lanes.len())
                        .map(|lane| {
                            rows[equation][lane]
                                .and_then(|value| snapshot.value(value))
                                .unwrap_or(0.0)
                        })
                        .collect();
                    let real = snapshot.value(cfg.residuals[equation]);
                    // An entry without a valid oracle is not compared, which
                    // `compare_block` reads from a non-finite oracle value.
                    let exact = columns
                        .iter()
                        .map(|column| {
                            let perturbed = column[equation];
                            if real.is_some_and(|real| oracle_drifts(real, perturbed.real())) {
                                without_oracle += 1;
                                f64::NAN
                            } else {
                                perturbed.derivative()
                            }
                        })
                        .collect();
                    (stamped, exact)
                })
                .collect();
            let mut second_reading = |lane: usize| -> Vec<f64> {
                let step = SECOND_COMPLEX_STEP;
                complex_step_values(&rule, &bias, lanes[lane], &cfg.residuals, step)
                    .into_iter()
                    .zip(&cfg.residuals)
                    .map(|(perturbed, residual)| {
                        let real = snapshot.value(*residual);
                        if real.is_some_and(|real| oracle_drifts(real, perturbed.re)) {
                            f64::NAN
                        } else {
                            perturbed.im / step
                        }
                    })
                    .collect()
            };
            model_entries += compare_block(
                &format!("{key}: point {point}"),
                &lanes,
                &block,
                CORPUS_COMPLEX_TOLERANCE,
                Some(&mut second_reading),
                &mut violations,
            );
        }
        checked += 1;
        entries += model_entries;
        let mut outcome = format!(
            "evaluated at {evaluated} of {POINTS} points, compared {model_entries} entries,              {without_oracle} without a valid oracle"
        );
        for reason in &skipped {
            outcome.push_str("\n      skipped ");
            outcome.push_str(reason);
        }
        outcomes.insert(key.clone(), (model_entries, outcome));
        eprintln!("{key}  {model_entries} entries");
    }

    let discovered: usize = candidates
        .iter()
        .map(|candidate| candidate.modules.len())
        .sum();
    eprintln!(
        "checked {checked} of {discovered} models, {} shipped, {entries} entries; \
         {uncompiled} uncompiled, {unlowered} unlowered, {undifferentiated} undifferentiated",
        shipped.len()
    );

    // How far short of the whole discovered set the census got is reported: a
    // helper module that stops compiling is the front end's business, not the
    // chain rule's, and this is the only run that compiles the corpus at all.
    // A *shipped* device is different — see this test's own documentation.
    let short: Vec<String> = shipped
        .iter()
        .filter_map(|(key, identity)| match outcomes.get(key) {
            Some((entries, _)) if *entries > 0 => None,
            Some((_, outcome)) => Some(format!("  {identity}\n      {outcome}")),
            None => Some(format!(
                "  {identity}\n      was never reached by the census"
            )),
        })
        .collect();
    assert!(
        !shipped.is_empty(),
        "the profile declared no shipped devices, so this census asserts nothing"
    );
    assert!(
        short.is_empty(),
        "{} of {} shipped devices compared no derivative entry:
{}",
        short.len(),
        shipped.len(),
        short.join(
            "
"
        )
    );
    assert!(discovered > 0, "no shipped models discovered");
    assert!(entries > 0, "no entry was compared");
    assert!(
        violations.is_empty(),
        "{} of {entries} compared entries disagree with complex step:
{}",
        violations.len(),
        violations.join(
            "
"
        )
    );
}

/// A shipped device is `(source, module)`, and the generated manifest agrees.
///
/// [`the_whole_corpus_matches_complex_step_at_drawn_bias_points`] keys its
/// seed, its report row and its per-device assertion on that pair. Keying is only correct if the pair is unique, and it is only
/// *necessary* if the bare module name is not — three sources publish
/// `hisimsoi_va`, and the manifest says so itself in the folder names
/// `hisimsoi__hisimsoi_va__5be18005`, `hisimsoi_n4__hisimsoi_va__242bc21d` and
/// `hisimsoi_n5__hisimsoi_va__38074d06`.
///
/// This is the runnable half of that census. It compiles nothing, so it runs in
/// every `cargo test`, and it fails if the key set drifts or if a source in the
/// profile disappears.
#[test]
fn every_shipped_device_has_one_identity() {
    let root = model_root();
    let profile = std::fs::read_to_string(root.join(VERILOGA_COMPILE_PROFILE_FILE_NAME))
        .expect("the model root declares a compile profile");

    let mut declared: BTreeMap<String, (String, String)> = BTreeMap::new();
    for line in profile.lines() {
        let Some(arguments) = line.trim().strip_prefix("namespace ") else {
            continue;
        };
        let (selector, id) = arguments
            .trim()
            .split_once('=')
            .expect("a namespace reads SOURCE::MODULE=HEX_ID");
        let (source, module) = selector
            .rsplit_once("::")
            .expect("a namespace selector names SOURCE::MODULE");
        assert!(
            root.join(source).is_file(),
            "{selector} names a source that is not in the tree"
        );
        let clash = declared.insert(
            selector.to_string(),
            (module.to_string(), id.to_ascii_lowercase()),
        );
        assert!(
            clash.is_none(),
            "{selector} is declared twice, so the census would key two devices the same"
        );
    }

    let manifest_text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("rspice-veriloga-models")
            .join("manifest.txt"),
    )
    .expect("the generated built-in manifest is checked in");
    let manifest = parse_generated_builtin_manifest(&manifest_text)
        .expect("the checked-in manifest parses at the current schema version");

    assert_eq!(
        declared.len(),
        manifest.device_count,
        "the profile declares {} devices and the manifest generated {}",
        declared.len(),
        manifest.device_count
    );

    // `folder_name` is `<source stem>__<module>__<hex id>`, so the manifest
    // carries the same identity the profile declares and the two can disagree.
    let published: BTreeSet<(String, String)> = manifest
        .devices
        .iter()
        .map(|device| {
            let (_, id) = device
                .folder_name
                .rsplit_once("__")
                .expect("a generated folder name ends in its namespace id");
            (device.module_name.clone(), id.to_ascii_lowercase())
        })
        .collect();
    let profiled: BTreeSet<(String, String)> = declared.values().cloned().collect();
    assert_eq!(
        profiled, published,
        "the profile's (module, id) pairs and the manifest's disagree"
    );

    let bare: BTreeSet<&str> = declared
        .values()
        .map(|(module, _)| module.as_str())
        .collect();
    let shared: Vec<&str> = bare
        .iter()
        .copied()
        .filter(|name| {
            declared
                .values()
                .filter(|(module, _)| module == name)
                .count()
                > 1
        })
        .collect();
    assert!(
        bare.len() < declared.len(),
        "no module name is shared by two sources any more, so the census's \
         (source, module) key is no longer load-bearing — check whether the \
         corpus changed before simplifying it back to a bare name"
    );
    assert_eq!(
        declared.len() - bare.len(),
        7,
        "shared module names {shared:?} cost {} of {} keys; a bare-name key \
         would merge exactly those devices",
        declared.len() - bare.len(),
        declared.len()
    );
}

/// A source in the profile's own spelling: forward slashes, relative to the
/// model root, so the key a census builds is the selector the profile declares
/// and comparing the two is a string comparison rather than a path dance.
fn relative_source(root: &Path, path: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    path.strip_prefix(&root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Compare one equation's row against complex step, and report how many entries
/// carried enough magnitude to be worth comparing.
///
/// The floor is the point. A compact model's row spans thirty orders — a
/// junction conductance beside a 1e-31 partial that exists only because some
/// chain rule multiplied two small things — and demanding relative agreement on
/// the 1e-31 entry manufactures failures out of the last bits of two different
/// evaluation orders. `bjt505_va` is the case that proved it: -3.6226e-31 by
/// rule against -3.6206e-31 by complex step, a 5.6e-4 relative disagreement over
/// an absolute difference of 2e-34, which no solve can observe.
///
/// `second_reading`, where given, reads one lane's column again at
/// [`SECOND_COMPLEX_STEP`], and only for a lane with an entry that fails.
fn compare_block(
    label: &str,
    lanes: &[AdSeed],
    rows: &[(Vec<f64>, Vec<f64>)],
    tolerance: f64,
    mut second_reading: Option<&mut dyn FnMut(usize) -> Vec<f64>>,
    violations: &mut Vec<String>,
) -> usize {
    // Against the largest entry in the whole Jacobian, not the largest in the
    // row. A row-relative floor was the first attempt and it does not work: when
    // an entire equation sits at 1e-31 it is its own scale, so every entry in it
    // clears a floor derived from itself and the comparison is exactly as
    // meaningless as before. `bjt505_va` equation 21 is that row.
    // Scaled by what the *device stamps*, not by the larger of the two sides.
    // The oracle can diverge, and when it does it takes the scale with it:
    // `EPFL_HEMT_10a` at a drawn bias returns 1.3e197 from complex step against
    // a stamped 0, because the perturbed evaluation overflowed an exponential.
    // A floor computed from that number puts every honest entry below itself and
    // compares only the overflow — 132 "disagreements" that are all one broken
    // measurement.
    let scale = rows
        .iter()
        .flat_map(|(stamped, _)| stamped.iter())
        .filter(|value| value.is_finite())
        .fold(0.0_f64, |worst, value| worst.max(value.abs()));
    let floor = scale * SIGNIFICANCE;
    // And an oracle reading orders above anything the device stamps has not
    // found a missing derivative, it has left the number range the model is
    // defined on. Bounded rather than unbounded so a genuinely absent term —
    // rule 0 against an oracle of ordinary magnitude — still fails.
    let oracle_ceiling = scale * ORACLE_DIVERGENCE_FACTOR;

    let mut second: Vec<Option<Vec<f64>>> = vec![None; lanes.len()];
    let mut compared = 0usize;
    for (equation, (stamped_row, exact_row)) in rows.iter().enumerate() {
        for (lane, seed) in lanes.iter().enumerate() {
            let (stamped, exact) = (stamped_row[lane], exact_row[lane]);
            if !stamped.is_finite() || !exact.is_finite() {
                continue;
            }
            if scale > 0.0 && exact.abs() > oracle_ceiling {
                continue;
            }
            let magnitude = stamped.abs().max(exact.abs());
            if magnitude <= floor {
                continue;
            }
            let relative = (stamped - exact).abs() / magnitude;
            if relative > tolerance {
                let again = second_reading
                    .as_mut()
                    .map(|read| second[lane].get_or_insert_with(|| read(lane))[equation]);
                // No second reading, or one without standing, allows nothing.
                let spread = again.map_or(f64::NAN, |again| (again - exact).abs());
                let within_spread =
                    spread.is_finite() && (stamped - exact).abs() <= tolerance * magnitude + spread;
                if !within_spread {
                    violations.push(format!(
                        "{label}: d(equation {equation})/d({seed:?}) is {stamped} by rule and \
                         {exact} by complex step ({relative:.3e}; {} at the second step)",
                        again.map_or_else(|| "not read".to_owned(), |again| again.to_string())
                    ));
                }
            }
            compared += 1;
        }
    }
    compared
}

/// The oracle's own validity check, which the derivative census applies to each
/// entry through [`oracle_drifts`].
///
/// Complex step is only a derivative if the imaginary perturbation left the
/// value alone. `f(x + ih) = f(x) + i h f'(x) + O(h^2)` holds when `f` is
/// analytic at `x`; where it is not — a `floor`, a `min` selecting on the real
/// part, a `pow` reaching the branch cut — the real part of the complex
/// evaluation drifts away from the real evaluation, and the imaginary part
/// stops being the derivative of anything.
///
/// So the test is direct: evaluate the residual for real, evaluate it complex
/// with the perturbation, and compare the *values*. Where they disagree the
/// oracle has no standing to accuse the chain rule, and the entry is a coverage
/// gap rather than a failure.
#[test]
#[ignore = "compiles the whole shipped corpus"]
fn the_complex_oracle_preserves_the_value_it_perturbs() {
    let root = model_root();
    let candidates = discover_veriloga_sources(&root).expect("model tree");
    let (mut checked, mut drifted) = (0usize, Vec::new());

    for (candidate, module) in candidates.iter().flat_map(|candidate| {
        candidate
            .modules
            .iter()
            .map(move |module| (candidate, module.to_string()))
    }) {
        let Ok(compiled) = VerilogACompiler::new(shipped_options(candidate))
            .compile_file_canonical_ir_with_metadata(&candidate.path, Some(&module))
        else {
            continue;
        };
        let artifact = compiled.artifact;
        let Ok(runtime) = VerilogACompiler::new(shipped_options(candidate))
            .compile_file_runtime_with_metadata_and_control(
                &candidate.path,
                Some(&module),
                &rspice_veriloga::NoPipelineControl,
            )
            .map(|runtime| Arc::new(runtime.model))
        else {
            continue;
        };
        let Ok(cfg) = CfgModel::from_hir(&artifact.hir, &artifact.mir) else {
            continue;
        };
        let lanes: Vec<AdSeed> = (0..artifact.mir.nodes.len())
            .map(|index| AdSeed::NodePotential(index.into()))
            .collect();
        let Ok(function) = differentiate(&cfg.function, &lanes) else {
            continue;
        };
        let function = numerical_only(&function.function);

        // The derivative census's own key and point schedule, so the points
        // measured here are the points compared there.
        let key = format!("{}::{module}", relative_source(&root, &candidate.path));
        let mut state = seed_for(&key);
        for point in 0..CORPUS_POINTS {
            let Ok(bias) = random_bias_point(&artifact, Some(&runtime), point > 0, &mut state)
            else {
                continue;
            };
            let Ok(snapshot) = evaluate_cfg(&function, &inputs(&bias)) else {
                continue;
            };
            // One perturbed evaluation per lane carries every equation.
            for seed in &lanes {
                let mut complex = complex_inputs(&bias);
                match seed {
                    AdSeed::NodePotential(node) => {
                        let index = usize::from(*node);
                        complex.node_potentials[index] =
                            ComplexStep::seed(bias.node_potentials[index]);
                    }
                    _ => continue,
                }
                let Ok(perturbed) = evaluate_cfg(&function, &complex) else {
                    continue;
                };
                for (equation, residual) in cfg.residuals.iter().enumerate() {
                    let (Some(real), Some(value)) =
                        (snapshot.value(*residual), perturbed.value(*residual))
                    else {
                        continue;
                    };
                    checked += 1;
                    if oracle_drifts(real, value.real()) {
                        drifted.push(format!(
                            "{key}: point {point}: equation {equation} under {seed:?} is \
                             {real} for real and {} under an imaginary perturbation",
                            value.real()
                        ));
                    }
                }
            }
        }
    }

    eprintln!("checked {checked} evaluations, {} drifted", drifted.len());
    assert!(checked > 0, "no evaluation was checked");
    // Reported rather than asserted empty: a model that is not analytic
    // everywhere is a fact about the model, and the list is the evidence for
    // which entries the derivative census leaves uncompared.
    let mut per_model: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for line in &drifted {
        let model = line.split(": point").next().unwrap_or("?");
        *per_model.entry(model).or_default() += 1;
    }
    for (model, count) in &per_model {
        eprintln!("{model:>24}  {count} non-analytic evaluations");
    }
}
