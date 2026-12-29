//! Agreement census between the shipped select lowering of a conditional and
//! the branch lowering the block model makes possible.
//!
//! Every value program of every shipped Verilog-A module is compiled twice:
//! once from the postfix lift the backends ship, and once after
//! [`Program::with_branching_conditionals`] re-expresses each `IfElse` as a
//! real diamond. Both go through the same register allocator, emitter and
//! independent x64 decoder, so the census answers two questions at corpus
//! scale: does the branch form always compile and verify, and does it produce
//! the same number when both arms are pure.
//!
//! Programs whose operands read storage this harness cannot size — analog
//! operator state, filter banks, noise — are compiled and verified but not
//! executed; the census reports how many it ran. The two lowerings are
//! *expected* to diverge in exactly one way: an operand that fails only
//! because the select form evaluates the arm it does not choose. Those are
//! counted rather than treated as disagreements, because avoiding them is the
//! point of the branch form.
//!
//! `#[ignore]`d: this is release-qualification work. Run it with
//! `--release --features native -- --ignored --nocapture`.

use super::census_models::{CensusModel, SHIPPED_CENSUS_MODELS, shipped_census_models};

/// The corpus this census covers, pinned.
///
/// Zero disagreements is only half of what the census claims; the other half is
/// how much it looked at. A change that stopped enumerating a plan field, or
/// that made `is_executable_here` reject an operation family, would still
/// report zero failures — over a smaller corpus, silently. These two counts are
/// what makes the zero mean something.
///
/// `programs` is every value program of every shipped module's plan, and
/// `executions` is every (program, operating point) pair actually run. Both are
/// deterministic: the corpus, the plan lowering and the three fills are fixed.
///
/// Re-baselined the way [`super::code_identity`]'s digest is: with evidence
/// naming what changed the count. A count that *rises* because a plan field was
/// added is as much a change as one that falls.
///
/// # What these count, and what would move them
///
/// One thing this census does *not* do is compare two backends, or a VM
/// against a JIT. It takes one postfix program, lifts it to SSA once, and
/// compares that lift's **select** form of each conditional against its
/// **branch** form — `Program::with_branching_conditionals` re-expressed as a
/// real diamond — with both compiled through the same x64 emitter and executed
/// against the same three fills. The MIR route is on both sides of every
/// comparison; the CFG route is on neither.
///
/// That is why the corpus is built with [`build_model_plan_with_canonical_ir`]
/// by name rather than with whatever
/// [`crate::jit::cfg_plan_builder::build_default_model_plan`] returns. An entry
/// that was never a postfix stream has no select form to compare against, so
/// it does not belong here at all — which is exactly what `value_programs`'s
/// block-entry refusal says.
///
/// So the flip to the CFG plan does not enter into these two numbers, and did
/// not move them. What moves them is a change to the postfix lowering itself,
/// or to which plan fields this census enumerates. The CFG route's own entries
/// are measured against MIR's by [`super::cfg_mir_census`], which is the census
/// that answers for them.
///
/// # The sixty-model census, measured uncached on 2026-12-16
///
/// Since the 43-model pin at `c2ae3da5f`, derivative shadows are emitted
/// only at writes that need them (`ecff61b544`) and contributions on the
/// same branch can share an equation. The old plan fields now account for
/// 1,218,450 programs on those 43 models. The four BSIM-CMG, nine PSP and
/// four Mextram releases added since then contribute another 249,434.
///
/// Two runs over all 60 models isolated the missing plan fields. Including
/// limiter corrections (`58545e7a07`), noise replay and injection gains
/// (`a4c89a32ec`) adds 376,324 programs and 785,688 executions. The complete
/// set has 1,596,636 conditional programs and 1,374,875 executable ones,
/// each exercised with three fills. Both runs had zero disagreements and
/// zero select-only failures.
///
/// # Re-measured on Win64 in release mode at `2f03fd2234`
///
/// Preserving the source `lexp` function and tracking derivatives through
/// guarded assignments and loops changed the lowered programs. The same 60
/// rows grew by 91,715 programs and 260,556 executions from the 1,844,208
/// and 4,124,625 above. The largest program increases were `asmhemt`
/// (+38,642) and `bsimsoi` (+23,638).
///
/// The new plan has 1,700,341 conditional programs. Splitting 1,883,450
/// conditionals sank 19,628 potentially failing operands. All 1,461,727
/// executable programs agreed on three fills, with no select-only failures.
///
/// # Re-measured on Win64 with the model plans at `7fc5a7c5be`
///
/// The Linux run at `d6da84d774` generated 1,936,287 programs but ran
/// only 4,336,884 comparisons. The harness skipped range-protected
/// derivative arithmetic. Executing ProductRatio and SumProductsDiv adds
/// 738,066 comparisons across all 60 models. Each model retains exactly
/// the same program and operation counts as in that Linux run.
///
/// Of 1,700,542 conditional programs, 1,691,650 ran with three fills.
/// All agreed, with zero select-only failures. Stateful operands still
/// require model storage the bare context does not provide.
///
/// By 603797045b the 60 models already had 1,942,750 programs and
/// 5,119,821 eligible comparisons. The derivative changes at f01de7be8e
/// add 48 comparisons across four BSIM-CMG versions and 18 across
/// three HiSIM-HV versions, and remove 12 in EKV3. The Win64 release
/// run split 2,932,219 conditionals and ran 1,706,625 programs with
/// three fills. Both forms agreed with no select-only failures.
///
/// The postfix filter at 6ad3236bd5 skipped 129,498 comparisons on
/// programs with shared values. Filtering the lifted instructions restores
/// them. Checked scalar operations add 4,911 more comparisons. The same
/// 1,942,750 programs then included 1,708,478 run at three operating points.
///
/// At 7065740c9a, removing inactive power guards made 20 BSIM-CMG 108
/// programs unconditional. That removes 60 comparisons at three operating
/// points. The other 59 models retain their counts. All 1,708,458 eligible
/// programs agree with the select form, with zero select-only failures.
const CENSUS_PROGRAMS: usize = 1_942_750;
const CENSUS_EXECUTIONS: usize = 5_125_374;
use crate::jit::expr::{NativeOp, NativeProgram};
use crate::jit::plan_builder::build_model_plan_with_canonical_ir;
use crate::jit::plan_program::PlanProgram;
use crate::jit::ssa::Program;
use crate::native::abi::EvalContext;
use crate::native::assignment::NativeAssignment;
use crate::native::runtime::ExecutableMemory;
use crate::native::x64::codegen::{
    compile_value_function_artifact, compile_value_function_artifact_from_ssa,
};

/// Whether every operand of a program reads storage this harness sizes.
///
/// Analog operator state, filter banks, delay buffers and noise all index
/// runtime structures a bare context cannot stand up, so those programs are
/// compiled and verified but not run.
fn is_executable_here(program: &Program) -> bool {
    // Check the operations that will actually be emitted. SaveTop and
    // Recall become SSA value references and need no runtime storage.
    program.instructions().iter().all(|instruction| {
        matches!(
            instruction.op(),
            NativeOp::Const(_)
                | NativeOp::LoadParam(_)
                | NativeOp::LoadParamGiven(_)
                | NativeOp::LoadPortConnected(_)
                | NativeOp::LoadVoltage { .. }
                | NativeOp::LoadCurrent(_)
                | NativeOp::LoadPriorCurrent(_)
                | NativeOp::LoadInternalVoltage(_)
                | NativeOp::LoadVariable(_)
                | NativeOp::LoadFixedGuard(_)
                | NativeOp::LoadVariableDyn { .. }
                | NativeOp::LoadDiscreteVariableDyn { .. }
                | NativeOp::LoadPackedVariableDyn { .. }
                | NativeOp::LoadBranchUnknown(_)
                | NativeOp::LoadTemperature
                | NativeOp::LoadThermalVoltage
                | NativeOp::LoadThermalVoltagePerKelvin
                | NativeOp::LoadTime
                | NativeOp::LoadMfactor
                | NativeOp::LoadSimParamValue(_)
                | NativeOp::LoadSimParamPresent(_)
                | NativeOp::Analysis(_)
                | NativeOp::Add
                | NativeOp::Sub
                | NativeOp::Mul
                | NativeOp::Div
                // Without a small-signal tape these are scalar arithmetic.
                | NativeOp::ProductRatio
                | NativeOp::SumProductsDiv(_)
                | NativeOp::TangentProduct(_)
                | NativeOp::TangentCompare(_)
                | NativeOp::CheckedValue
                | NativeOp::CheckedTangent
                | NativeOp::DiscreteValue
                | NativeOp::CheckedArrayIndex { .. }
                | NativeOp::AddConst(_)
                | NativeOp::SubConst(_)
                | NativeOp::MulConst(_)
                | NativeOp::DivConst(_)
                | NativeOp::SubFromConst(_)
                | NativeOp::DivFromConst(_)
                | NativeOp::Neg
                | NativeOp::Abs
                | NativeOp::Square
                | NativeOp::Sqrt
                | NativeOp::Compare(_)
                | NativeOp::CompareConst(..)
                | NativeOp::Logical(_)
                | NativeOp::LogicalConst(..)
                | NativeOp::IfElse
                | NativeOp::Extremum(_)
                | NativeOp::ExtremumConst(..)
                | NativeOp::ExtremumConstLhs(..)
                | NativeOp::UnaryMath(_)
                | NativeOp::BinaryMath(_)
                | NativeOp::IntegerCast
                | NativeOp::IntegerBinary(_)
                | NativeOp::IntegerShiftConst(..)
                | NativeOp::IntegerBinaryConst(..)
        )
    })
}

/// Storage a value entry may index, sized from the model it came from.
struct HostStorage {
    params: Vec<f64>,
    param_given: Vec<u8>,
    port_connected: Vec<u8>,
    voltages: Vec<f64>,
    internal_voltages: Vec<f64>,
    branch_unknowns: Vec<f64>,
    branch_currents: Vec<f64>,
    currents: Vec<f64>,
    variables: Vec<f64>,
    num_terminals: usize,
    fill: f64,
}

impl HostStorage {
    /// Build once per model. Building it per program is what turned this
    /// census into a memset benchmark: a large compact model has tens of
    /// thousands of variables, and the census walks hundreds of thousands of
    /// programs.
    fn for_model(model: &crate::codegen::CompiledModel, fill: f64) -> Self {
        // Slack past every declared count keeps a stray index inside the
        // allocation: an unchecked indexed load must not decide whether this
        // census process survives.
        const SLACK: usize = 64;
        let terminals = model.num_terminals + SLACK;
        Self {
            params: vec![fill; model.parameters.len() + SLACK],
            param_given: vec![1; model.parameters.len() + SLACK],
            port_connected: vec![1; terminals],
            voltages: vec![fill; terminals],
            internal_voltages: vec![fill; model.internal_nodes + SLACK],
            branch_unknowns: vec![fill; model.branch_sources.len() + SLACK],
            branch_currents: vec![fill; terminals * terminals],
            currents: vec![fill; model.stamp_programs.len() + SLACK],
            variables: vec![fill; model.num_variables + SLACK],
            num_terminals: model.num_terminals,
            fill,
        }
    }

    fn context(&self, analysis_type: u8) -> EvalContext {
        let mut context = EvalContext::empty_for_test();
        context.params = self.params.as_ptr();
        context.param_given = self.param_given.as_ptr();
        context.param_given_len = self.param_given.len();
        context.port_connected = self.port_connected.as_ptr();
        context.port_connected_len = self.port_connected.len();
        context.voltages = self.voltages.as_ptr();
        context.internal_voltages = self.internal_voltages.as_ptr();
        context.branch_unknowns = self.branch_unknowns.as_ptr();
        context.branch_currents = self.branch_currents.as_ptr();
        context.branch_currents_len = self.branch_currents.len();
        context.currents = self.currents.as_ptr();
        context.currents_len = self.currents.len();
        context.num_terminals = self.num_terminals;
        context.temperature = 300.15;
        context.time = 1.0e-9;
        context.timestep = 1.0e-12;
        context.multiplicity = 1.0;
        context.analysis_type = analysis_type;
        context
    }
}

#[derive(Default)]
struct Tally {
    models: usize,
    programs: usize,
    conditional_programs: usize,
    split_conditionals: usize,
    sunk_failing_operands: usize,
    executed: usize,
    executions: usize,
    select_only_failures: usize,
}

fn value_programs(plan: &crate::jit::model_plan::NativeModelPlan) -> Vec<&NativeProgram> {
    fn push_assignments<'a>(assignments: &'a [NativeAssignment], out: &mut Vec<&'a NativeProgram>) {
        for assignment in assignments {
            match assignment {
                NativeAssignment::Direct { program, .. } => out.push(program),
                NativeAssignment::Task(task) => out.extend(task.expressions()),
                NativeAssignment::Indexed { index, value, .. } => {
                    out.push(index);
                    out.push(value);
                }
                NativeAssignment::Loop { condition, body } => {
                    out.push(condition);
                    push_assignments(body, out);
                }
            }
        }
    }

    /// The census is about the postfix lift: it compares the select form of a
    /// conditional against the branch form lowered from the same operation
    /// stream. A plan entry that was never a postfix stream has no select form
    /// to compare against, so it does not belong in the corpus — and today
    /// there are none, which is the assertion.
    fn postfix<'a>(entry: &'a PlanProgram, what: &str) -> &'a NativeProgram {
        match entry {
            PlanProgram::Postfix(program) => program,
            PlanProgram::Blocks(_) => panic!(
                "the shipped census is entirely postfix; {what} arrived in block form, so the \
                 branch-agreement corpus no longer covers every shipped program"
            ),
        }
    }

    let mut programs = Vec::new();
    push_assignments(&plan.assignments, &mut programs);
    push_assignments(&plan.post_assignments, &mut programs);
    programs.extend(
        plan.parameter_defaults
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a parameter default")),
    );
    programs.extend(
        plan.static_conditions
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a static condition")),
    );
    programs.extend(
        plan.stamp_values
            .iter()
            .map(|entry| postfix(entry, "a stamp value")),
    );
    programs.extend(
        plan.jacobians
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a Jacobian entry")),
    );
    programs.extend(
        plan.reactive_jacobians
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a reactive Jacobian entry")),
    );
    programs.extend(
        plan.noise_psd
            .iter()
            .map(|entry| postfix(entry, "a noise PSD")),
    );
    programs.extend(
        plan.noise_exponents
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a noise exponent")),
    );
    programs.extend(
        plan.limiter_corrections
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a limiter correction")),
    );
    push_assignments(&plan.noise.replay, &mut programs);
    programs.extend(
        plan.noise
            .gains
            .iter()
            .flatten()
            .map(|entry| postfix(entry, "a noise injection gain")),
    );
    programs
}

fn compare_program(
    name: &str,
    index: usize,
    program: &NativeProgram,
    storages: &[(HostStorage, u8)],
    tally: &mut Tally,
) {
    let select_ssa = Program::lower(program)
        .unwrap_or_else(|error| panic!("{name} program {index}: postfix lift: {error}"));
    let conditionals = select_ssa
        .instructions()
        .iter()
        .filter(|instruction| matches!(instruction.op(), NativeOp::IfElse))
        .count();
    let branch_ssa = select_ssa
        .with_branching_conditionals()
        .unwrap_or_else(|error| panic!("{name} program {index}: conditional split: {error}"));
    tally.programs += 1;
    if conditionals == 0 {
        assert!(
            branch_ssa.is_single_block(),
            "{name} program {index}: a program with no conditional gains no blocks"
        );
        return;
    }
    tally.conditional_programs += 1;
    tally.split_conditionals += conditionals;
    // The budget that rules out the classic blowup: re-expressing a
    // conditional as a diamond must not duplicate the continuation after it.
    // Every instruction is emitted exactly once and each conditional adds
    // exactly its three blocks, so both counts stay linear in the postfix
    // program however deeply the conditionals nest.
    assert_eq!(
        branch_ssa.blocks().len(),
        1 + 3 * conditionals,
        "{name} program {index}: every conditional lays out exactly one diamond"
    );
    assert_eq!(
        branch_ssa.instructions().len(),
        select_ssa.instructions().len() - conditionals,
        "{name} program {index}: the branch form moves instructions, it does not copy them"
    );
    assert!(
        branch_ssa.blocks().len() <= 1 + 3 * program.ops().len()
            && branch_ssa.instructions().len() <= program.ops().len(),
        "{name} program {index}: block program exceeds its postfix size budget"
    );
    // Operands that only the taken arm reads, and that can fail: these are the
    // evaluations the select form cannot avoid.
    for block in branch_ssa.blocks() {
        if matches!(block.terminator(), crate::jit::ssa::Terminator::Return(_)) {
            continue;
        }
        if block.id().index() == 0 {
            continue;
        }
        tally.sunk_failing_operands += branch_ssa.instructions()
            [block.instruction_start()..block.instruction_end()]
            .iter()
            .filter(|instruction| instruction.effects().may_fail())
            .count();
    }

    let select = compile_value_function_artifact(program)
        .unwrap_or_else(|error| panic!("{name} program {index}: select codegen: {error}"));
    let branch = compile_value_function_artifact_from_ssa(&branch_ssa)
        .unwrap_or_else(|error| panic!("{name} program {index}: branch codegen: {error}"));

    if !is_executable_here(&select_ssa) {
        return;
    }
    tally.executed += 1;
    let select_memory = ExecutableMemory::allocate(select.bytes())
        .unwrap_or_else(|error| panic!("{name} program {index}: publish select: {error}"));
    let branch_memory = ExecutableMemory::allocate(branch.bytes())
        .unwrap_or_else(|error| panic!("{name} program {index}: publish branch: {error}"));
    let entry =
        |memory: &ExecutableMemory| -> extern "C" fn(*const EvalContext, *const f64) -> f64 {
            let pointer = memory.ptr_at(0).expect("entry inside published image");
            unsafe { std::mem::transmute(pointer) }
        };
    let select_entry = entry(&select_memory);
    let branch_entry = entry(&branch_memory);

    for (storage, analysis) in storages {
        let fill = storage.fill;
        let context = storage.context(*analysis);
        context.clear_runtime_error();
        let expected = select_entry(&context, storage.variables.as_ptr());
        let select_error = context.take_runtime_error();
        context.clear_runtime_error();
        let actual = branch_entry(&context, storage.variables.as_ptr());
        let branch_error = context.take_runtime_error();
        tally.executions += 1;
        match (select_error, branch_error) {
            (None, None) => assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{name} program {index}: branch and select disagree at fill={fill}"
            ),
            (Some(_), None) => tally.select_only_failures += 1,
            (Some(select_error), Some(branch_error)) => assert_eq!(
                select_error, branch_error,
                "{name} program {index}: the two lowerings fail differently at fill={fill}"
            ),
            (None, Some(branch_error)) => panic!(
                "{name} program {index}: the branch form fails where the select form does not at fill={fill}: {branch_error}"
            ),
        }
    }
}

#[test]
fn scaled_derivatives_are_executable_in_the_branch_census() {
    // Both arms use range-protected arithmetic from symbolic differentiation.
    // The harness must execute these programs after compiling both forms.
    use NativeOp::{Const, IfElse, LoadTemperature, ProductRatio, SumProductsDiv};
    let program = NativeProgram::from_ops_for_test(
        vec![
            LoadTemperature,
            Const(2.0),
            Const(3.0),
            Const(4.0),
            Const(5.0),
            ProductRatio,
            Const(1.0),
            Const(2.0),
            Const(3.0),
            Const(4.0),
            Const(5.0),
            SumProductsDiv(2),
            IfElse,
        ],
        7,
        vec![],
        vec![],
    );
    assert!(is_executable_here(&Program::lower(&program).unwrap()));
}

#[test]
fn branch_census_runs_shared_checked_values_but_requires_storage_for_history() {
    use NativeOp::*;
    let eligible = |ops, depth| {
        let program = NativeProgram::from_ops_for_test(ops, depth, vec![], vec![]);
        is_executable_here(&Program::lower(&program).unwrap())
    };
    assert!(eligible(
        vec![
            LoadFixedGuard(0),
            SaveTop,
            Const(1.),
            Recall(1),
            CheckedTangent,
            Const(1.),
            Const(0.),
            CheckedArrayIndex { len: 2, lower: 0 },
            DiscreteValue,
            IfElse,
            Const(2.),
            CheckedValue,
        ],
        4
    ));
    assert!(!eligible(
        vec![Const(1.), SaveTop, Recall(1), DdtState(0), Add],
        2
    ));
}

#[test]
fn postfix_census_preserves_two_ddt_sites_on_one_integrated_row() {
    // BSIM-CMG has both the intrinsic and parasitic gate charges on one
    // row. A bias-selected weight makes the runtime integrate their sum.
    let path = std::env::temp_dir().join(format!("rspice-postfix-{}.va", std::process::id()));
    std::fs::write(
        &path,
        r#"`ifdef GATE_CHARGES
        module charges(g,s,d); inout g,s,d; electrical g,s,d;
          analog begin
            I(g,s) <+ (V(d,s)>0 ? 2.0 : 4.0)*ddt(V(g,s)) + ddt(V(g,d));
            I(d,s) <+ V(g)>0 ? 1.0 : 2.0;
          end
        endmodule
        `endif"#,
    )
    .unwrap();
    let compiler = crate::VerilogACompiler::new(crate::CompilerOptions {
        defines: vec![("GATE_CHARGES".into(), None)],
        terminal_charges: true,
        ..Default::default()
    });
    let runtime = compiler
        .compile_file_runtime_with_metadata_and_control(
            &path,
            Some("charges"),
            &crate::NoPipelineControl,
        )
        .unwrap();
    let slots = |model: &crate::codegen::CompiledModel| {
        model.stamp_programs[0]
            .value_program
            .instructions
            .iter()
            .filter_map(|op| match op {
                crate::codegen::Instruction::DdtState(slot) => Some(*slot),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(runtime.model.row_charges.is_some());
    assert_eq!(slots(&runtime.model).len(), 1);
    let reference = CensusModel {
        name: "charges".into(),
        path,
        compiler,
        model: runtime.model,
        canonical_ir: runtime.canonical_ir,
        compile_seconds: 0.0,
        from_cache: false,
    }
    .for_postfix();
    std::fs::remove_file(&reference.path).unwrap();
    let sites = slots(&reference.model);
    assert_eq!(sites.len(), 2);
    assert_ne!(sites[0], sites[1]);
    let plan =
        build_model_plan_with_canonical_ir(&reference.model, &reference.canonical_ir).unwrap();
    let mut tally = Tally::default();
    let storages = [
        (HostStorage::for_model(&reference.model, -0.4), 0),
        (HostStorage::for_model(&reference.model, 0.7), 0),
    ];
    for (index, program) in value_programs(&plan).into_iter().enumerate() {
        compare_program("charges", index, program, &storages, &mut tally);
    }
    assert!(tally.split_conditionals > 0 && tally.executions >= 2);
}

#[test]
#[ignore = "release qualification; run with --release --features native -- --ignored --nocapture"]
fn branch_lowering_agrees_with_the_select_form_across_the_shipped_census() {
    let mut tally = Tally::default();
    let mut total_compile_seconds = 0.0_f64;
    let mut total_census_seconds = 0.0_f64;
    for shipped in shipped_census_models().map(CensusModel::for_postfix) {
        let module = &shipped.name;
        let census_started = std::time::Instant::now();
        let plan = build_model_plan_with_canonical_ir(&shipped.model, &shipped.canonical_ir)
            .unwrap_or_else(|error| panic!("{module}: native plan: {error}"));
        tally.models += 1;
        let before = tally.programs;
        let before_executions = tally.executions;
        let started = std::time::Instant::now();
        let storages = [
            (HostStorage::for_model(&shipped.model, 0.0), 0_u8),
            (HostStorage::for_model(&shipped.model, 0.7), 0),
            (HostStorage::for_model(&shipped.model, -0.4), 2),
        ];
        let programs = value_programs(&plan);
        let ops = programs
            .iter()
            .map(|program| program.ops().len())
            .sum::<usize>();
        for (index, program) in programs.into_iter().enumerate() {
            compare_program(module, index, program, &storages, &mut tally);
        }
        eprintln!(
            "branch-agreement model={module} programs={} ops={ops} executions={} seconds={:.1}",
            tally.programs - before,
            tally.executions - before_executions,
            started.elapsed().as_secs_f64()
        );
        let census_seconds = census_started.elapsed().as_secs_f64();
        eprintln!(
            "branch-agreement model={module} compile_seconds={:.1} census_seconds={census_seconds:.1} cached={}",
            shipped.compile_seconds, shipped.from_cache
        );
        total_compile_seconds += shipped.compile_seconds;
        total_census_seconds += census_seconds;
    }
    eprintln!(
        "branch-agreement total_compile_seconds={total_compile_seconds:.1} total_census_seconds={total_census_seconds:.1}"
    );

    eprintln!(
        "branch-agreement models={} programs={} conditional_programs={} split_conditionals={} sunk_failing_operands={} executed_programs={} executions={} select_only_failures={}",
        tally.models,
        tally.programs,
        tally.conditional_programs,
        tally.split_conditionals,
        tally.sunk_failing_operands,
        tally.executed,
        tally.executions,
        tally.select_only_failures,
    );
    assert_eq!(tally.models, SHIPPED_CENSUS_MODELS);
    assert!(
        tally.split_conditionals > 0 && tally.executions > 0,
        "the census must actually exercise the branch form"
    );
    assert_eq!(
        (tally.programs, tally.executions),
        (CENSUS_PROGRAMS, CENSUS_EXECUTIONS),
        "the branch-agreement corpus changed size; zero disagreements over a corpus that is not \
         the pinned one is not the claim this census makes"
    );
}
