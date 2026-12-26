//! Emitting the noise evaluation path for a generated device.
//!
//! Noise PSDs are evaluated at the operating point, so most of a device's
//! statements are irrelevant to them. This module works backwards from the
//! noise sources through a liveness index to select only the statements their
//! powers actually depend on, then emits that reduced schedule — merged into
//! the main schedule where the two overlap, so shared work is computed once.
//!
//! Selecting rather than re-running everything is what keeps `.noise` from
//! paying the cost of a full device evaluation per frequency point.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::canonical_ir::ad::{DifferentiationError, differentiate_with_control};
use crate::canonical_ir::frequency::{self, DynamicPower};
use crate::canonical_ir::noise::push_analog_children;
use crate::canonical_ir::noise_operators::noise_dependencies;
use crate::canonical_ir::{
    AdSeed, CanonicalIrArtifact, CanonicalNoiseSourceKind, CfgBinaryOp, CfgFunction, CfgTerminator,
    CfgUnaryOp, CfgValueKind, ExprId, HirAssignment, HirExprKind, HirLoop, HirStatement,
    MirEquationKind, NodeId, ValueId,
};
use crate::metrics::PipelineControl;

use super::emit::{
    EmitBindings, LoopAbortExit, emit_body, lane_runtime_types, math_runtime_imports,
};
use super::expr::{
    BranchCurrentSlot, LoweredVariable, branch_pair_key, lower_noise_value_expr,
    parameter_field_names,
};
use super::{GeneratedRustFile, RustBackendError, RustTranspileOptions};

type StatementKey = (u32, u32, u32, u32);
type LoopKey = (u32, u32, u32);

const MAX_NOISE_HELPER_SOURCE_LINES: usize = 512;

#[derive(Default)]
struct NoiseScheduleSelection {
    assignments: HashSet<StatementKey>,
    loops: HashSet<LoopKey>,
}

#[derive(Default)]
struct MergedNoiseSchedule {
    assignments: HashMap<StatementKey, Vec<usize>>,
    loops: HashMap<LoopKey, Vec<usize>>,
}

struct NoiseLivenessIndex {
    variable_ids: HashMap<String, u32>,
    expr_dependencies: HashMap<ExprId, HashSet<u32>>,
    loop_assignments: HashMap<LoopKey, HashSet<u32>>,
    expression_walks: usize,
}

impl NoiseLivenessIndex {
    fn new(artifact: &CanonicalIrArtifact) -> Self {
        Self {
            variable_ids: artifact
                .hir
                .variables
                .iter()
                .map(|variable| (variable.name.to_string(), variable.id.index()))
                .collect(),
            expr_dependencies: HashMap::new(),
            loop_assignments: HashMap::new(),
            expression_walks: 0,
        }
    }

    fn extend_expr_dependencies(
        &mut self,
        artifact: &CanonicalIrArtifact,
        root: ExprId,
        dependencies: &mut HashSet<u32>,
    ) {
        if let Some(cached) = self.expr_dependencies.get(&root) {
            dependencies.extend(cached.iter().copied());
            return;
        }
        self.expression_walks += 1;
        let mut found = HashSet::new();
        collect_expr_variable_ids(artifact, root, &self.variable_ids, &mut found);
        dependencies.extend(found.iter().copied());
        self.expr_dependencies.insert(root, found);
    }

    fn assigned_variables(&mut self, loop_statement: &HirLoop) -> HashSet<u32> {
        let key = loop_key(loop_statement);
        if let Some(cached) = self.loop_assignments.get(&key) {
            return cached.clone();
        }
        let mut assigned = HashSet::new();
        collect_assigned_variable_ids(&loop_statement.body, &mut assigned);
        self.loop_assignments.insert(key, assigned.clone());
        assigned
    }
}

impl MergedNoiseSchedule {
    fn insert(&mut self, source_index: usize, selection: &NoiseScheduleSelection) {
        for &key in &selection.assignments {
            self.assignments.entry(key).or_default().push(source_index);
        }
        for &key in &selection.loops {
            self.loops.entry(key).or_default().push(source_index);
        }
    }
}

pub(super) fn generate_noise_file(
    artifact: &CanonicalIrArtifact,
    options: &RustTranspileOptions,
    cross_slots: &HashMap<ExprId, usize>,
    periodic_sites: PeriodicSites<'_>,
    control: &dyn PipelineControl,
) -> Result<GeneratedRustFile, RustBackendError> {
    let grouped_noise =
        grouped_noise_extension(artifact, options, cross_slots, periodic_sites, control)?;
    let parameter_fields = parameter_field_names(artifact);
    let variables = noise_variables(artifact);
    let branch_unknowns = noise_branch_unknowns(artifact);
    let guarded_replay_safety = guarded_assignment_replay_safety(artifact);
    let mut liveness = NoiseLivenessIndex::new(artifact);
    let mut helper_methods = String::new();
    let mut out = String::new();
    // Noise schedules conservatively initialize every replayed Verilog-A variable before
    // source-specific control flow. Some source paths provably overwrite those values before
    // reading them, but retaining the initialization is required for the other paths.
    out.push_str(
        "// @generated by rspice-veriloga; do not edit.\n#![allow(dead_code, non_snake_case, unused_assignments, unused_parens, unused_variables)]\n\n",
    );
    out.push_str("use super::state::Instance;\n");
    writeln!(
        out,
        "use {}::GeneratedEvalContext;\npub use {}::{{GeneratedNoiseComplex, GeneratedNoiseDescriptor, GeneratedNoiseEndpoint, GeneratedNoiseEvaluation, GeneratedNoiseEvaluationError, GeneratedNoiseEvaluationRef, GeneratedNoiseInjectionDescriptor, GeneratedNoiseInjectionEvaluation, GeneratedNoiseKind, GeneratedNoiseProcessDescriptor, GeneratedNoiseProcessEvaluationRef, GeneratedNoiseProcessVisitor, GeneratedNoiseVisitor}};\n",
        options.runtime_path, options.runtime_path
    )
    .expect("write generated noise imports");
    let math_support = math_runtime_imports(&[&grouped_noise], []);
    if !math_support.is_empty() {
        writeln!(
            out,
            "use {}::{{{}}};",
            options.runtime_path,
            math_support.join(", ")
        )
        .expect("write grouped noise math imports");
    }
    // Literal text for the same reason as `expr.rs`'s thresholds: these bytes
    // are in the bundle digest. The assertion is what ties them to the ruling.
    const _: () = assert!(rspice_veriloga_runtime::LIMEXP_MAX == 5.54062238439351e34);
    out.push_str("const LIMEXP_MAX: f64 = 5.54062238439351e34;\n");
    out.push('\n');

    out.push_str(&descriptor_table(artifact));
    out.push_str("\nimpl Instance {\n");
    if artifact.noise_sources.sources.is_empty() {
        out.push_str(
            "    pub fn evaluate_noise_sources(&self, _ctx: &GeneratedEvalContext<'_>, _visitor: &mut dyn GeneratedNoiseVisitor) -> Result<(), GeneratedNoiseEvaluationError> {\n\
             \x20       Ok(())\n\
             \x20   }\n\
             }\n",
        );
        out.push_str(&grouped_noise);
        return Ok(GeneratedRustFile {
            relative_path: "noise.rs".to_string(),
            contents: out,
        });
    }
    out.push_str(
        "    pub fn evaluate_noise_sources(&self, ctx: &GeneratedEvalContext<'_>, visitor: &mut dyn GeneratedNoiseVisitor) -> Result<(), GeneratedNoiseEvaluationError> {\n\
         \x20       if !self.multiplicity.is_finite() || self.multiplicity <= 0.0 {\n\
         \x20           return Err(GeneratedNoiseEvaluationError::InvalidMultiplicity { value: self.multiplicity });\n\
         \x20       }\n\
         \x20       let params = &*self.params;\n",
    );
    if artifact.hir.body.iter().any(|region| {
        matches!(
            region,
            crate::canonical_ir::hir::HirRegion::Initialization { .. }
        )
    }) {
        out.push_str("        if !self.initialization_is_ready(ctx) { return Err(GeneratedNoiseEvaluationError::UninitializedAnalogState); }\n");
    }

    writeln!(
        out,
        "        let mut w = [0.0; {}];",
        artifact.hir.variables.len()
    )
    .expect("write noise workspace");
    emit_event_state_seed(&mut out, artifact);
    let mut activation_schedule = MergedNoiseSchedule::default();
    let mut metadata_schedule = MergedNoiseSchedule::default();
    for (index, source) in artifact.noise_sources.sources.iter().enumerate() {
        let activation_roots: Vec<_> = source
            .activation
            .iter()
            .map(|activation| activation.id)
            .collect();
        activation_schedule.insert(
            index,
            &noise_schedule_selection(artifact, &mut liveness, &activation_roots),
        );
        let mut metadata_roots = vec![source.psd.id];
        metadata_roots.extend(source.exponent.iter().map(|exponent| exponent.id));
        if let Some(table) = &source.table {
            metadata_roots.extend(table.operands.iter().map(|operand| operand.id));
        }
        metadata_schedule.insert(
            index,
            &noise_schedule_selection(artifact, &mut liveness, &metadata_roots),
        );
    }
    debug_assert!(liveness.expression_walks <= artifact.hir.expressions.len());
    emit_partitioned_noise_schedule(
        &mut out,
        &mut helper_methods,
        artifact,
        &parameter_fields,
        &variables,
        &branch_unknowns,
        &activation_schedule,
        &guarded_replay_safety,
        "noise_activation_schedule",
        None,
    )?;
    let mut activation_values = Vec::with_capacity(artifact.noise_sources.sources.len());
    for (index, source) in artifact.noise_sources.sources.iter().enumerate() {
        writeln!(out, "        let noise_source_{index}_active = {{")
            .expect("write noise activation");
        if let Some(activation) = &source.activation {
            let activation = lower_noise_value_expr(
                artifact,
                activation.id,
                &format!("noise_{index}_activation"),
                &parameter_fields,
                &variables,
                &branch_unknowns,
            )?;
            emit_lines(&mut out, &activation.lines, 12);
            writeln!(out, "            {} != 0.0", activation.value)
                .expect("write noise activation value");
        } else {
            out.push_str("            true\n");
        }
        out.push_str("        };\n");
        activation_values.push(format!("noise_source_{index}_active"));
    }
    writeln!(
        out,
        "        let noise_source_active = [{}];",
        activation_values.join(", ")
    )
    .expect("write noise activation array");
    let active_mask_chunks = activation_values
        .chunks(128)
        .map(|values| {
            values
                .iter()
                .enumerate()
                .map(|(bit, value)| {
                    if bit == 0 {
                        format!("({value} as u128)")
                    } else {
                        format!("(({value} as u128) << {bit})")
                    }
                })
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect::<Vec<_>>();
    writeln!(
        out,
        "        let noise_source_active_mask = [{}];",
        active_mask_chunks.join(", ")
    )
    .expect("write packed noise activation mask");
    out.push_str("        w.fill(0.0);\n");
    emit_event_state_seed(&mut out, artifact);
    emit_partitioned_noise_schedule(
        &mut out,
        &mut helper_methods,
        artifact,
        &parameter_fields,
        &variables,
        &branch_unknowns,
        &metadata_schedule,
        &guarded_replay_safety,
        "noise_metadata_schedule",
        Some("noise_source_active_mask"),
    )?;
    if uses_checked_runtime(&out) || uses_checked_runtime(&helper_methods) {
        out.push_str("        ctx.check_noise_evaluation()?;\n");
    }
    for (index, source) in artifact.noise_sources.sources.iter().enumerate() {
        writeln!(
            out,
            "        if !noise_source_active[{index}] {{\n\
             \x20           if !visitor.visit({index}, GeneratedNoiseEvaluationRef {{ active: false, psd: 0.0, exponent: None, table_operands: &[] }}) {{ return Ok(()); }}\n\
             \x20       }} else {{"
        )
        .expect("write inactive noise result");
        let psd = lower_noise_value_expr(
            artifact,
            source.psd.id,
            &format!("noise_{index}_psd"),
            &parameter_fields,
            &variables,
            &branch_unknowns,
        )?;
        emit_lines(&mut out, &psd.lines, 12);
        let exponent = if let Some(exponent) = &source.exponent {
            let exponent = lower_noise_value_expr(
                artifact,
                exponent.id,
                &format!("noise_{index}_exponent"),
                &parameter_fields,
                &variables,
                &branch_unknowns,
            )?;
            emit_lines(&mut out, &exponent.lines, 12);
            format!("Some({})", exponent.value)
        } else {
            "None".to_string()
        };
        writeln!(out, "            let psd = {};", psd.value).expect("write noise PSD evaluation");
        emit_finite_check(&mut out, index, "psd", "psd", 12);
        // The magnitude is the spectral density; see the note on the same line in
        // `canonical.rs`. PSP104 contributes `sigVds * ... * S_fl` with `sigVds`
        // at -1.0 in reverse, and rejecting that failed four models outright.
        writeln!(out, "            let psd = psd.abs();").expect("write PSD magnitude");
        writeln!(out, "            let exponent: Option<f64> = {exponent};")
            .expect("write noise exponent evaluation");
        emit_optional_finite_check(&mut out, index, "exponent", "exponent", 12);
        let mut table_values = Vec::new();
        if let Some(table) = &source.table {
            for (operand_index, operand) in table.operands.iter().enumerate() {
                let value = lower_noise_value_expr(
                    artifact,
                    operand.id,
                    &format!("noise_{index}_table_{operand_index}"),
                    &parameter_fields,
                    &variables,
                    &branch_unknowns,
                )?;
                emit_lines(&mut out, &value.lines, 12);
                let local = format!("noise_table_operand_{operand_index}");
                writeln!(out, "            let {local} = {};", value.value)
                    .expect("write noise table operand");
                emit_finite_check(
                    &mut out,
                    index,
                    &format!("table operand {operand_index}"),
                    &local,
                    12,
                );
                table_values.push(local);
            }
        }
        writeln!(
            out,
            "            let table_operands = [{}];",
            table_values.join(", ")
        )
        .expect("write stack noise table operands");
        let scaled_psd = if source.is_current {
            "psd * self.multiplicity"
        } else {
            "psd / self.multiplicity"
        };
        writeln!(out, "            let psd = {scaled_psd};").expect("write multiplicity scaling");
        emit_finite_check(&mut out, index, "scaled psd", "psd", 12);
        if uses_checked_runtime(&out) || uses_checked_runtime(&helper_methods) {
            out.push_str("            ctx.check_noise_evaluation()?;\n");
        }
        writeln!(
            out,
            "            if !visitor.visit({index}, GeneratedNoiseEvaluationRef {{ active: true, psd, exponent, table_operands: &table_operands }}) {{ return Ok(()); }}"
        )
        .expect("write active noise visitor");
        out.push_str("        }\n");
    }
    out.push_str("        Ok(())\n    }\n");
    out.push_str(&helper_methods);
    out.push_str("}\n");
    out.push_str(&grouped_noise);

    Ok(GeneratedRustFile {
        relative_path: "noise.rs".to_string(),
        contents: super::emit::compact_generated_indentation(&out),
    })
}

fn emit_event_state_seed(out: &mut String, artifact: &CanonicalIrArtifact) {
    for (slot, variable) in artifact
        .hir
        .variables
        .iter()
        .filter(|variable| variable.is_state)
        .enumerate()
    {
        writeln!(
            out,
            "        w[{}] = self.event_state_accepted[{slot}];",
            variable.id.index()
        )
        .expect("write accepted event-state noise seed");
    }
}

/// The static descriptor per noise source: where it injects, and how the
/// analysis is to read the magnitudes that come back with it.
///
/// Metadata only — nothing here is evaluated — which is why it is shared with
/// the canonical emitter rather than written twice. Where the magnitudes come
/// from is exactly what the two disagree about.
pub(super) fn descriptor_table(artifact: &CanonicalIrArtifact) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "pub static NOISE_SOURCES: [GeneratedNoiseDescriptor; {}] = [",
        artifact.noise_sources.sources.len()
    )
    .expect("write noise descriptor header");
    for source in &artifact.noise_sources.sources {
        let table = source.table.as_ref();
        let branch_ordinal = source.branch_ordinal.map(|ordinal| ordinal.index());
        writeln!(
            out,
            "    GeneratedNoiseDescriptor {{ mechanism: {:?}, label: {}, kind: GeneratedNoiseKind::{}, equation: {}, is_current: {}, branch_ordinal: {}, pos: {}, neg: {}, table_len: {}, table_log_interp: {} }},",
            source.mechanism.as_str(),
            option_str(source.label.as_deref()),
            noise_kind(source.kind),
            source.equation.index(),
            source.is_current,
            option_usize(branch_ordinal),
            endpoint_literal(source.pos.node, &source.pos.name, source.pos.is_internal),
            endpoint_literal(source.neg.node, &source.neg.name, source.neg.is_internal),
            table.map_or(0, |table| table.operands.len()),
            table.is_some_and(|table| table.log_interp),
        )
        .expect("write noise descriptor");
    }
    out.push_str("];\n");
    out
}

#[derive(Debug)]
struct GroupedNoiseProcessPlan {
    process_id: usize,
    label: Option<String>,
    kind: CanonicalNoiseSourceKind,
    table_log_interp: bool,
    active: usize,
    psd: usize,
    exponent: Option<usize>,
    table: Vec<usize>,
    injections: Vec<GroupedNoiseInjectionPlan>,
}

#[derive(Debug)]
struct GroupedNoiseInjectionPlan {
    descriptor: usize,
    real: Option<usize>,
    reactive: Option<usize>,
    frequency: Vec<(DynamicPower, usize, Option<usize>)>,
}

#[derive(Debug)]
struct GroupedNoisePlan {
    function: CfgFunction,
    outputs: Vec<ValueId>,
    processes: Vec<GroupedNoiseProcessPlan>,
    descriptors: Vec<(usize, usize)>,
    primal_checks: Vec<usize>,
    source_outputs: Vec<ValueId>,
}

/// The operator sites a periodic solver carries as unknowns of their own,
/// each to its index among the model's carried sites as the stamp numbers
/// them: `ddt` sites first, then `idt` sites. The grouped slice reads each
/// one's output from the evaluation's periodic frame, so noise sampled over
/// a periodic orbit is evaluated at the orbit's values of them.
#[derive(Clone, Copy)]
pub(super) struct PeriodicSites<'a> {
    pub(super) ddt: &'a HashMap<ExprId, usize>,
    pub(super) idt: &'a HashMap<ExprId, usize>,
}

#[cfg(test)]
impl PeriodicSites<'static> {
    /// No carried site: every `ddt` and `idt` freezes at its DC value.
    fn none() -> Self {
        static NONE: std::sync::LazyLock<HashMap<ExprId, usize>> =
            std::sync::LazyLock::new(HashMap::new);
        Self {
            ddt: &NONE,
            idt: &NONE,
        }
    }
}

/// Emit the additive grouped-noise ABI implemented by newly generated model
/// crates. The scalar descriptor/evaluator above deliberately remains intact:
/// checked-in artifacts generated before this capability continue to compile,
/// and a registry can select this path only when the new tables are present.
pub(super) fn grouped_noise_extension(
    artifact: &CanonicalIrArtifact,
    options: &RustTranspileOptions,
    cross_slots: &HashMap<ExprId, usize>,
    periodic_sites: PeriodicSites<'_>,
    control: &dyn PipelineControl,
) -> Result<String, RustBackendError> {
    Ok(emit_noise_evaluators(
        artifact,
        options,
        cross_slots,
        periodic_sites,
        control,
        None,
    )?
    .0)
}

pub(super) fn emit_noise_evaluators(
    artifact: &CanonicalIrArtifact,
    options: &RustTranspileOptions,
    cross_slots: &HashMap<ExprId, usize>,
    periodic_sites: PeriodicSites<'_>,
    control: &dyn PipelineControl,
    sources: Option<&super::canonical::NoisePlan>,
) -> Result<(String, bool), RustBackendError> {
    // Generated instances expose noise descriptors but no AC excitation
    // entry. Publishing a unit process here would inject spurious noise.
    if let Some((&process, _)) = artifact.hir.ac_stimuli.first_key_value() {
        let site = artifact.hir.expressions.iter().find(|expr| {
            matches!(expr.kind, HirExprKind::NoiseSource { process_id, .. } if process_id == process)
        });
        let location = site.map_or_else(String::new, |expr| {
            let span = expr.span;
            format!(
                " at preprocessed source {} bytes {}..{}",
                span.source_file_id, span.start, span.end
            )
        });
        return Err(unsupported(
            artifact,
            format!("ac_stim{location} requires a runtime AC excitation entry"),
        ));
    }
    let Some(plan) = plan_evaluators(artifact, periodic_sites, control, sources.is_some())? else {
        return Ok((
            "\npub static GROUPED_NOISE_PROCESSES: [GeneratedNoiseProcessDescriptor; 0] = [];\n\
             pub static GROUPED_NOISE_INJECTIONS: [GeneratedNoiseInjectionDescriptor; 0] = [];\n\n\
             impl Instance {\n\
             \x20   pub fn evaluate_noise_processes_at_frequency(&self, _ctx: &GeneratedEvalContext<'_>, frequency_hz: f64, _visitor: &mut dyn GeneratedNoiseProcessVisitor) -> Result<(), GeneratedNoiseEvaluationError> {\n\
             \x20       if !frequency_hz.is_finite() || frequency_hz < 0.0 { return Err(GeneratedNoiseEvaluationError::InvalidFrequency { value: frequency_hz }); }\n\
             \x20       Ok(())\n\
             \x20   }\n\
             }\n"
                .to_string(), false,
        ));
    };
    let shared = !plan.source_outputs.is_empty();
    let mut out = String::new();
    writeln!(
        out,
        "\npub static GROUPED_NOISE_PROCESSES: [GeneratedNoiseProcessDescriptor; {}] = [",
        plan.processes.len()
    )
    .expect("write grouped noise process header");
    for process in &plan.processes {
        writeln!(
            out,
            "    GeneratedNoiseProcessDescriptor {{ process_id: {}, mechanism: {:?}, label: {}, kind: GeneratedNoiseKind::{}, table_len: {}, table_log_interp: {} }},",
            process.process_id,
            grouped_process_mechanism(artifact, &plan.descriptors, process).as_str(),
            option_str(process.label.as_deref()),
            noise_kind(process.kind),
            process.table.len(),
            process.table_log_interp,
        )
        .expect("write grouped process descriptor");
    }
    out.push_str("];\n");
    writeln!(
        out,
        "pub static GROUPED_NOISE_INJECTIONS: [GeneratedNoiseInjectionDescriptor; {}] = [",
        plan.descriptors.len()
    )
    .expect("write grouped injection header");
    for &(process, equation_index) in &plan.descriptors {
        let equation = &artifact.mir.equations[equation_index];
        let is_current = equation.kind == MirEquationKind::Current;
        let branch_ordinal = equation.branch_unknown.map(|ordinal| ordinal.index());
        let pos = equation.branch.pos_node;
        let neg = equation.branch.neg_node;
        let pos_name = pos.map_or("0", |node| {
            artifact.mir.nodes[usize::from(node)].name.as_str()
        });
        let neg_name = neg.map_or("0", |node| {
            artifact.mir.nodes[usize::from(node)].name.as_str()
        });
        let pos_internal =
            pos.is_some_and(|node| !artifact.mir.nodes[usize::from(node)].is_external);
        let neg_internal =
            neg.is_some_and(|node| !artifact.mir.nodes[usize::from(node)].is_external);
        writeln!(
            out,
            "    GeneratedNoiseInjectionDescriptor {{ process_id: {process}, equation: {equation_index}, is_current: {is_current}, branch_ordinal: {}, pos: {}, neg: {} }},",
            option_usize(branch_ordinal),
            endpoint_literal(pos, pos_name, pos_internal),
            endpoint_literal(neg, neg_name, neg_internal),
        )
        .expect("write grouped injection descriptor");
    }
    out.push_str("];\n");
    if shared {
        out.push_str(
            "enum NoiseVisitor<'a> { Sources(&'a mut dyn GeneratedNoiseVisitor), Processes(&'a mut dyn GeneratedNoiseProcessVisitor) }\n"
        );
    }
    out.push_str("\nimpl Instance {\n");
    if shared {
        out.push_str(
            "    pub fn evaluate_noise_sources(&self, ctx: &GeneratedEvalContext<'_>, visitor: &mut dyn GeneratedNoiseVisitor) -> Result<(), GeneratedNoiseEvaluationError> {\n\
             \x20       self.evaluate_noise(ctx, 0.0, NoiseVisitor::Sources(visitor))\n    }\n"
        );
    }
    out.push_str(
        "    pub fn evaluate_noise_processes_at_frequency(&self, ctx: &GeneratedEvalContext<'_>, frequency_hz: f64, visitor: &mut dyn GeneratedNoiseProcessVisitor) -> Result<(), GeneratedNoiseEvaluationError> {\n\
         \x20       if !frequency_hz.is_finite() || frequency_hz < 0.0 {\n\
         \x20           return Err(GeneratedNoiseEvaluationError::InvalidFrequency { value: frequency_hz });\n\
         \x20       }\n",
    );
    if shared {
        out.push_str(
            "        self.evaluate_noise(ctx, frequency_hz, NoiseVisitor::Processes(visitor))\n    }\n\
             \x20   #[inline(never)]\n\
             \x20   fn evaluate_noise(&self, ctx: &GeneratedEvalContext<'_>, frequency_hz: f64, visitor: NoiseVisitor<'_>) -> Result<(), GeneratedNoiseEvaluationError> {\n"
        );
    }
    out.push_str(
        "\x20       if !self.multiplicity.is_finite() || self.multiplicity <= 0.0 {\n\
         \x20           return Err(GeneratedNoiseEvaluationError::InvalidMultiplicity { value: self.multiplicity });\n\
         \x20       }\n\
         \x20       let parameters = &self.params.values;\n\
         \x20       let parameter_given = &*self.param_given;\n\
         \x20       let temperature = ctx.temperature();\n\
         \x20       let thermal_voltage = ctx.thermal_voltage();\n\
         \x20       let multiplicity = self.multiplicity;\n\
         \x20       let time = self.time;\n",
    );
    if plan
        .function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::ThermalVoltagePerKelvin))
    {
        out.push_str(
            "        let thermal_voltage_per_kelvin = ctx.thermal_voltage_per_kelvin();\n",
        );
    }
    if plan
        .function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::PortConnected(_)))
    {
        out.push_str("        let port_connected = &self.port_connected;\n");
    }
    if artifact.hir.body.iter().any(|region| {
        matches!(
            region,
            crate::canonical_ir::hir::HirRegion::Initialization { .. }
        )
    }) {
        out.push_str("        if !self.initialization_is_ready(ctx) { return Err(GeneratedNoiseEvaluationError::UninitializedAnalogState); }\n");
    }

    if plan.function.values.iter().any(|value| {
        matches!(
            value.kind,
            CfgValueKind::EventState(_)
                | CfgValueKind::EvaluationInput(_)
                | CfgValueKind::EvaluationInputIndexed { .. }
        )
    }) {
        out.push_str("        let event_state = &*self.event_state_accepted;\n");
    }
    writeln!(
        out,
        "        let node_potentials: [f64; {}] = [{}];",
        artifact.mir.nodes.len(),
        (0..artifact.mir.nodes.len())
            .map(|index| format!("ctx.node_voltage(self.nodes[{index}])"))
            .collect::<Vec<_>>()
            .join(", ")
    )
    .expect("write grouped node potentials");
    out.push_str("        let branch_flows: [f64; 0] = [];\n");
    writeln!(
        out,
        "        let branch_unknown_flows: [f64; {}] = [{}];",
        artifact.mir.branch_unknowns.len(),
        (0..artifact.mir.branch_unknowns.len())
            .map(|index| format!("ctx.branch_current(self.branches[{index}])"))
            .collect::<Vec<_>>()
            .join(", ")
    )
    .expect("write grouped branch flows");
    let mut bindings = EmitBindings {
        loop_abort_exit: Some(LoopAbortExit::Noise),
        last_crossing: "rspice_last_crossing!".into(),
        cross_slots: cross_slots.clone(),
        integer_result: "ctx.integer_result".into(),
        array_index: "ctx.checked_array_index".into(),
        checked_value: "ctx.checked_derivative_value".into(),
        discrete_value: "ctx.checked_discrete_value".into(),
        analysis: "ctx.analysis".into(),
        simparam_required: "ctx.simparam_required".into(),
        simparam_present: "ctx.has_simparam".into(),
        ..EmitBindings::default()
    };
    // The grouped slice freezes primal dynamic values below; these names make any
    // accidental omission a generated compile error instead of silently
    // binding transient history during a noise sweep.
    bindings.ddt = "grouped_noise_ddt_is_unsupported".into();
    bindings.idt = "grouped_noise_idt_is_unsupported".into();
    bindings.idtmod = "grouped_noise_idtmod_is_unsupported".into();
    super::canonical::emit_frozen_idtmod_bindings(&plan.function, "        ", &mut out);
    super::canonical::emit_noise_limit_bindings(&plan.function, "        ", &mut out);
    emit_frozen_event_bindings(&mut out, &plan.function, options);
    let mut outputs = plan.outputs;
    let grouped_count = outputs.len();
    outputs.extend_from_slice(&plan.source_outputs);
    let (body, values) = emit_body(&plan.function, &outputs, &bindings)
        .map_err(|error| unsupported(artifact, format!("grouped noise body: {error}")))?;
    if body.contains("integer::") {
        writeln!(out, "        use {}::integer;", options.runtime_path)
            .expect("write grouped integer import");
    }
    // The source-wise evaluator may import the same lane types at module
    // scope. Keep the independently planned grouped evaluator's imports local.
    let lane_types = lane_runtime_types(&plan.function)
        .into_iter()
        .filter(|name| body.contains(&format!("{name}(")))
        .collect::<Vec<_>>();
    if !lane_types.is_empty() {
        writeln!(
            out,
            "        use {}::{{{}}};",
            options.runtime_path,
            lane_types.join(", ")
        )
        .expect("write grouped lane imports");
    }
    emit_lines(
        &mut out,
        &body.lines().map(str::to_owned).collect::<Vec<_>>(),
        8,
    );
    if shared {
        out.push_str("        let visitor = match visitor {\n            NoiseVisitor::Processes(v) => v,\n            NoiseVisitor::Sources(visitor) => {\n");
        if super::canonical::uses_checked_operations(&plan.function) {
            out.push_str("        ctx.check_noise_evaluation()?;\n");
        }
        sources
            .expect("a shared plan has sources")
            .emit_source_visits(
                &mut out,
                &plan.function,
                &plan.source_outputs,
                &values[grouped_count..],
            );
        out.push_str("            return Ok(());\n        }\n        };\n");
    }
    for &position in &plan.primal_checks {
        writeln!(
            out,
            "        ctx.checked_derivative_value({}, 0.0);",
            values[position]
        )
        .expect("write grouped primal validation");
    }
    if super::canonical::uses_checked_operations(&plan.function)
        || uses_checked_runtime(&body)
        || !plan.primal_checks.is_empty()
    {
        out.push_str("        ctx.check_noise_evaluation()?;\n");
    }
    for (process_index, process) in plan.processes.iter().enumerate() {
        let active = &values[process.active];
        let psd = &values[process.psd];
        writeln!(
            out,
            "        let process_{process_index}_active = {active} != 0.0;"
        )
        .expect("write grouped activation");
        writeln!(
            out,
            "        let process_{process_index}_psd = ({psd}).abs();"
        )
        .expect("write grouped psd");
        emit_finite_check(
            &mut out,
            process_index,
            "psd",
            &format!("process_{process_index}_psd"),
            8,
        );
        let exponent = process
            .exponent
            .map(|position| values[position].clone())
            .map_or_else(|| "None".to_string(), |value| format!("Some({value})"));
        writeln!(
            out,
            "        let process_{process_index}_exponent: Option<f64> = {exponent};"
        )
        .expect("write grouped exponent");
        emit_optional_finite_check(
            &mut out,
            process_index,
            "exponent",
            &format!("process_{process_index}_exponent"),
            8,
        );
        let table = process
            .table
            .iter()
            .map(|position| values[*position].clone())
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "        let process_{process_index}_table = [{table}];"
        )
        .expect("write grouped table");
        for (local, injection) in process.injections.iter().enumerate() {
            let real = injection
                .real
                .map(|position| values[position].as_str())
                .unwrap_or("0.0");
            let reactive = injection
                .reactive
                .map(|position| values[position].as_str())
                .unwrap_or("0.0");
            let equation_index = plan.descriptors[injection.descriptor].1;
            let equation_kind = artifact.mir.equations[equation_index].kind;
            let rhs_sign = noise_rhs_sign(equation_kind);
            let multiplicity_scale = if equation_kind == MirEquationKind::Current {
                "self.multiplicity.sqrt()"
            } else {
                "self.multiplicity.sqrt().recip()"
            };
            if injection.frequency.is_empty() {
                writeln!(
                    out,
                    "        let process_{process_index}_gain_{local} = GeneratedNoiseComplex::scaled_transfer({real}, {reactive}, frequency_hz, {rhs_sign:.1} * {multiplicity_scale});"
                )
                .expect("write grouped gain");
            } else {
                let guarded = injection
                    .frequency
                    .iter()
                    .any(|(_, _, active)| active.is_some());
                let method = if guarded {
                    "frequency_transfer_with_activation"
                } else {
                    "frequency_transfer"
                };
                let constant = if guarded {
                    format!("({real}, 0, 0, true)")
                } else {
                    format!("({real}, 0, 0)")
                };
                let coefficients = injection
                    .frequency
                    .iter()
                    .map(|(power, position, active)| {
                        if !guarded {
                            return format!(
                                "({}, {}, {})",
                                values[*position], power.ddt, power.idt
                            );
                        }
                        let active = active.map_or_else(
                            || "true".into(),
                            |position| format!("{} != 0.0", values[position]),
                        );
                        format!(
                            "({}, {}, {}, {active})",
                            values[*position], power.ddt, power.idt
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(out, "        let process_{process_index}_gain_{local} = if process_{process_index}_active {{ GeneratedNoiseComplex::{method}(ctx, &[{constant}, {coefficients}], frequency_hz, {rhs_sign:.1} * {multiplicity_scale}) }} else {{ GeneratedNoiseComplex::default() }};")
                    .expect("write grouped frequency gain");
                out.push_str("        ctx.check_noise_evaluation()?;\n");
            }
            writeln!(
                out,
                "        if !process_{process_index}_gain_{local}.is_finite() {{ return Err(GeneratedNoiseEvaluationError::NonFiniteGain {{ process: {process_index}, injection: {local}, re: process_{process_index}_gain_{local}.re, im: process_{process_index}_gain_{local}.im }}); }}"
            )
            .expect("write grouped gain validation");
        }
        let injections = process
            .injections
            .iter()
            .enumerate()
            .map(|(local, injection)| {
                format!(
                    "GeneratedNoiseInjectionEvaluation {{ descriptor: {}, gain: process_{process_index}_gain_{local} }}",
                    injection.descriptor
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "        let process_{process_index}_injections = [{injections}];"
        )
        .expect("write grouped injections");
        writeln!(
            out,
            "        if !visitor.visit_process({process_index}, GeneratedNoiseProcessEvaluationRef {{ active: process_{process_index}_active, psd: process_{process_index}_psd, exponent: process_{process_index}_exponent, table_operands: &process_{process_index}_table, injections: &process_{process_index}_injections }}) {{ return Ok(()); }}"
        )
        .expect("write grouped visitor");
    }
    out.push_str("        Ok(())\n    }\n}\n");
    Ok((out, shared))
}

/// Noise evaluates static operator values without reading or writing transient
/// history. Keep operand validation inside the binding so it also applies when
/// the result only controls which finite PSD is selected.
pub(super) fn emit_frozen_event_bindings(
    out: &mut String,
    function: &CfgFunction,
    options: &RustTranspileOptions,
) {
    if function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::LastCrossing { .. }))
    {
        writeln!(
            out,
            "        use {}::{{evaluate_generated_last_crossing, GeneratedCrossState}};",
            options.runtime_path
        )
        .expect("write frozen crossing imports");
        out.push_str("        macro_rules! rspice_last_crossing { ($slot:expr, $value:expr, $direction:expr) => {{ match evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, $value, 0.0, $direction) { Ok(_) => -1.0, Err(source) => { ctx.report_event_control_error(\"last_crossing\", $slot, source); ctx.check_noise_evaluation()?; -1.0 } } }}; }\n");
    }
}

fn uses_checked_runtime(body: &str) -> bool {
    [
        "ctx.integer_result(",
        "ctx.checked_derivative_value(",
        "ctx.simparam_required(",
    ]
    .iter()
    .any(|call| body.contains(call))
}

/// A grouped process's Xyce name, `<kind>_<pos>_<neg>_<label>`, taken from
/// the branch its source is written on, or else from the branch of its first
/// injection.
fn grouped_process_mechanism(
    artifact: &CanonicalIrArtifact,
    descriptors: &[(usize, usize)],
    process: &GroupedNoiseProcessPlan,
) -> smol_str::SmolStr {
    if let Some(branch) = u32::try_from(process.process_id)
        .ok()
        .and_then(|process| artifact.hir.noise_branches.get(&process))
    {
        return crate::canonical_ir::noise::authored_branch_mechanism(
            process.kind,
            branch,
            process.label.as_deref(),
        );
    }
    let (pos, neg) = descriptors
        .iter()
        .find(|(process_id, _)| *process_id == process.process_id)
        .map_or((None, None), |&(_, equation)| {
            let branch = &artifact.mir.equations[equation].branch;
            authored_branch(artifact, branch.pos_node, branch.neg_node)
        });
    crate::canonical_ir::noise::branch_mechanism(
        &artifact.mir,
        process.kind,
        pos,
        neg,
        process.label.as_deref(),
    )
}

/// A probed flow source's contributions move onto its private flow unknown,
/// which drives the authored branch through one `I(pos,neg) <+ V(state)`
/// injection (see `semantic::flow_probes`). A noise source written on that
/// branch is named after the branch, not after the unknown. Lowering records
/// the written orientation of a source in the contribution itself; this is
/// for one that reaches the branch through a variable.
fn authored_branch(
    artifact: &CanonicalIrArtifact,
    pos: Option<NodeId>,
    neg: Option<NodeId>,
) -> (Option<NodeId>, Option<NodeId>) {
    let is_state = |node: Option<NodeId>| {
        node.is_some_and(|node| artifact.mir.nodes[usize::from(node)].is_state)
    };
    let Some(state) = pos.filter(|_| is_state(pos) && neg.is_none()) else {
        return (pos, neg);
    };
    let state_name = &artifact.mir.nodes[usize::from(state)].name;
    artifact
        .mir
        .equations
        .iter()
        .find_map(|equation| {
            let (branch_pos, branch_neg) = (equation.branch.pos_node, equation.branch.neg_node);
            if equation.kind != MirEquationKind::Current
                || is_state(branch_pos)
                || is_state(branch_neg)
            {
                return None;
            }
            match &artifact.hir.expressions[usize::from(equation.expression.id)].kind {
                HirExprKind::BranchAccess {
                    pos: probed,
                    neg: probed_neg,
                    ..
                } if probed == state_name
                    && probed_neg.as_deref().is_none_or(|node| node == "0") =>
                {
                    Some((branch_pos, branch_neg))
                }
                _ => None,
            }
        })
        .unwrap_or((pos, neg))
}

#[cfg(test)]
fn plan_grouped_noise(
    artifact: &CanonicalIrArtifact,
    periodic_sites: PeriodicSites<'_>,
    control: &dyn PipelineControl,
) -> Result<Option<GroupedNoisePlan>, RustBackendError> {
    plan_evaluators(artifact, periodic_sites, control, false)
}

fn plan_evaluators(
    artifact: &CanonicalIrArtifact,
    periodic_sites: PeriodicSites<'_>,
    control: &dyn PipelineControl,
    share: bool,
) -> Result<Option<GroupedNoisePlan>, RustBackendError> {
    let mut cfg = crate::canonical_ir::CfgModel::from_hir(&artifact.hir, &artifact.mir).map_err(
        |diagnostics| unsupported(artifact, format!("grouped noise CFG: {diagnostics:?}")),
    )?;
    if cfg.noise_processes.is_empty() {
        return Ok(None);
    }
    if cfg
        .function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::BranchFlow(_)))
    {
        return Err(unsupported(
            artifact,
            "grouped noise depending on an unresolved flow probe",
        ));
    }
    for (expected, process) in cfg.noise_processes.iter().enumerate() {
        if process.process_id as usize != expected {
            return Err(unsupported(
                artifact,
                format!(
                    "grouped noise process IDs are not dense: expected {expected}, found {}",
                    process.process_id
                ),
            ));
        }
    }
    let seeds = cfg
        .noise_processes
        .iter()
        .map(|process| AdSeed::NoiseProcess(process.process_id))
        .collect::<Vec<_>>();
    let residuals = artifact
        .mir
        .equations
        .iter()
        .map(|equation| cfg.residuals[usize::from(equation.contribution)])
        .collect::<Vec<_>>();
    let validation_roots = residuals
        .iter()
        .copied()
        .chain(cfg.noise_processes.iter().flat_map(|process| {
            std::iter::once(process.active)
                .chain(std::iter::once(process.psd))
                .chain(process.exponent)
                .chain(process.table.iter().copied())
        }))
        .collect::<Vec<_>>();
    // A model may compute operating-point report variables after its circuit
    // equations. Noise realization leaves reaching those dead reports must not
    // disqualify the generated backend; only paths that can affect a residual
    // or a process's own metadata are observable by noise analysis.
    let (validation_function, _) =
        crate::canonical_ir::prune_cfg_to_outputs(&cfg.function, &validation_roots);
    let linear = validate_noise_routing(artifact, &validation_function)?;
    let general = !linear;
    // First-order noise needs only the dynamic inputs validated, not a replay
    // of every deterministic circuit equation. Keep those roots before AD and
    // charge recovery append values, preserving the compact shipped path.
    let live_ddt = validation_function
        .values
        .iter()
        .filter_map(|value| {
            if let CfgValueKind::Ddt { operator, .. } = value.kind {
                Some(operator)
            } else {
                None
            }
        })
        .collect::<HashSet<_>>();
    let noise_dependent = noise_dependencies(&cfg.function);
    let primal_roots = if general {
        residuals.clone()
    } else {
        cfg.function
            .values
            .iter()
            .filter_map(|value| {
                (noise_dependent[usize::from(value.id)]
                    && matches!(value.kind, CfgValueKind::Ddt { operator, .. } if live_ddt.contains(&operator)))
                .then_some(value.id)
            })
            .collect()
    };
    let charges = if general {
        vec![None; residuals.len()]
    } else {
        super::canonical::stored_charges(&mut cfg.function, &residuals)
    };
    let mut differentiated = differentiate_with_control(&cfg.function, &seeds, control).map_err(
        |error| match error {
            DifferentiationError::Validation(error) => {
                unsupported(artifact, format!("grouped noise differentiation: {error}"))
            }
            DifferentiationError::Cancelled(error) => RustBackendError::cancelled(
                artifact.metadata.source_package.as_str(),
                artifact.mir.module_name.as_str(),
                error,
            ),
        },
    )?;
    let mut conduction_rows = residuals
        .iter()
        .map(|residual| differentiated.derivative_row(*residual))
        .collect::<Vec<_>>();
    let reactive_rows = charges
        .iter()
        .map(|charge| charge.map_or_else(Vec::new, |charge| differentiated.derivative_row(charge)))
        .collect::<Vec<_>>();
    let mut frequency_rows = vec![vec![Vec::new(); seeds.len()]; residuals.len()];
    if general {
        let roots = conduction_rows
            .iter()
            .enumerate()
            .flat_map(|(equation, row)| {
                row.iter().enumerate().filter_map(move |(process, value)| {
                    value.map(|value| (equation, process, value))
                })
            })
            .collect::<Vec<_>>();
        let coefficients = frequency::expand(
            &mut differentiated.function,
            cfg.function.values.len(),
            &roots.iter().map(|(_, _, value)| *value).collect::<Vec<_>>(),
            control,
        )
        .map_err(|error| match error {
            frequency::FrequencyError::Unsupported(error) => unsupported(
                artifact,
                format!("grouped noise frequency coefficients: {error}"),
            ),
            frequency::FrequencyError::Cancelled(error) => RustBackendError::cancelled(
                artifact.metadata.source_package.as_str(),
                artifact.mir.module_name.as_str(),
                error,
            ),
        })?;
        for ((equation, process, _), mut coefficients) in roots.into_iter().zip(coefficients) {
            if coefficients.values().any(|term| !term.sites.is_empty()) {
                return Err(unsupported(
                    artifact,
                    "grouped noise passing through a stateful filter requires dynamic noise routing",
                ));
            }
            conduction_rows[equation][process] = coefficients
                .remove(&frequency::DynamicPower::default())
                .map(|coefficient| coefficient.value);
            frequency_rows[equation][process] = coefficients.into_iter().collect();
        }
    }

    // The real routing gain is the residual derivative at the DC operating
    // point, even when that same contribution also carries charge. Clear the
    // transient companion only after AD has recovered the reactive lane.
    frequency::freeze_noise_primal(
        &mut differentiated.function,
        Some(frequency::SuppliedOutputs {
            ddt: periodic_sites.ddt,
            idt: periodic_sites.idt,
            idtmod: &HashMap::new(),
        }),
    );

    let mut wanted = Vec::new();
    let mut processes = Vec::with_capacity(cfg.noise_processes.len());
    let mut descriptors = Vec::new();
    let mut place = |value: ValueId| {
        wanted.push(value);
        wanted.len() - 1
    };
    for (process_index, process) in cfg.noise_processes.iter().enumerate() {
        let active = place(process.active);
        let psd = place(process.psd);
        let exponent = process.exponent.map(&mut place);
        let table = process.table.iter().copied().map(&mut place).collect();
        let mut injections = Vec::new();
        for equation in 0..residuals.len() {
            let real = conduction_rows[equation][process_index];
            let reactive = reactive_rows[equation]
                .get(process_index)
                .copied()
                .flatten();
            let nonzero = |value: Option<ValueId>| {
                value.filter(|value| {
                    !matches!(
                        differentiated.function.value(*value).kind,
                        CfgValueKind::RealConstant(constant) if constant == 0.0
                    )
                })
            };
            let real = nonzero(real);
            let reactive = nonzero(reactive);
            let frequency = &frequency_rows[equation][process_index];
            if real.is_none() && reactive.is_none() && frequency.is_empty() {
                continue;
            }
            let descriptor = descriptors.len();
            descriptors.push((process_index, equation));
            injections.push(GroupedNoiseInjectionPlan {
                descriptor,
                real: real.map(&mut place),
                reactive: reactive.map(&mut place),
                frequency: frequency
                    .iter()
                    .map(|(power, value)| {
                        (*power, place(value.value), value.active.map(&mut place))
                    })
                    .collect(),
            });
        }
        processes.push(GroupedNoiseProcessPlan {
            process_id: process.process_id as usize,
            label: process.label.as_ref().map(ToString::to_string),
            kind: process.kind,
            table_log_interp: process.log_interp,
            active,
            psd,
            exponent,
            table,
            injections,
        });
    }
    let primal_checks = primal_roots.into_iter().map(&mut place).collect();
    // Both public APIs require an independent visit order and scaling. Share only
    // the underlying math, and only when evaluating both output sets cannot
    // introduce a new checked operation, callback or history read.
    let mut source_outputs = Vec::new();
    let (function, outputs) =
        if share && let Some(roots) = super::canonical::source_values(artifact, &cfg) {
            let end = wanted.len();
            wanted.extend(roots);
            let (function, mut outputs) =
                crate::canonical_ir::optimize_cfg(&differentiated.function, &wanted);
            let extra = outputs.split_off(end);
            if can_share(&function, &outputs, &extra) {
                source_outputs = extra;
                (function, outputs)
            } else {
                crate::canonical_ir::optimize_cfg(&differentiated.function, &wanted[..end])
            }
        } else {
            crate::canonical_ir::optimize_cfg(&differentiated.function, &wanted)
        };
    Ok(Some(GroupedNoisePlan {
        function,
        outputs,
        processes,
        descriptors,
        primal_checks,
        source_outputs,
    }))
}

fn can_share(function: &CfgFunction, processes: &[ValueId], sources: &[ValueId]) -> bool {
    let grouped = super::emit::emitted_values(function, processes);
    let scalar = super::emit::emitted_values(function, sources);
    let mut different = 0;
    for (i, value) in function.values.iter().enumerate() {
        if matches!(value.kind, CfgValueKind::PeriodicSiteOutput { .. }) {
            return false;
        }
        if grouped[i] == scalar[i] {
            continue;
        }
        match &value.kind {
            CfgValueKind::RealConstant(_)
            | CfgValueKind::BooleanConstant(_)
            | CfgValueKind::LaneSplat(_) => {}
            // A unit injection gain differentiates to a constant lane.
            CfgValueKind::LaneExtract { input, .. }
                if matches!(function.value(*input).kind, CfgValueKind::LaneSplat(_)) => {}
            CfgValueKind::Binary {
                op: CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue,
                ..
            } => return false,
            CfgValueKind::LaneExtract { .. }
            | CfgValueKind::LaneWiden { .. }
            | CfgValueKind::LaneBinary { .. }
            | CfgValueKind::LaneScalar { .. }
            | CfgValueKind::LaneSumProductsDiv { .. }
            | CfgValueKind::SumProductsDiv { .. }
            | CfgValueKind::Parameter(_)
            | CfgValueKind::ParameterGiven(_)
            | CfgValueKind::PortConnected(_)
            | CfgValueKind::NodePotential(_)
            | CfgValueKind::BranchUnknownFlow(_)
            | CfgValueKind::Select { .. }
            | CfgValueKind::BlockParameter
            | CfgValueKind::Unary { .. }
            | CfgValueKind::Binary { .. } => different += 1,
            _ => return false,
        }
    }
    // Extra arithmetic is only worthwhile for nearly identical slices.
    // The HiSIM-HV bodies differ by less than 1%, the SOI bodies by 2%.
    different <= function.values.len() / 20
}

/// Retain the compact affine path when it suffices. General differentiable
/// routing shares AC's frequency expansion; stochastic control remains explicit.
fn validate_noise_routing(
    artifact: &CanonicalIrArtifact,
    function: &CfgFunction,
) -> Result<bool, RustBackendError> {
    let noise_dependent = noise_dependencies(function);
    let dynamic_dependent = super::canonical::values_reaching_a_ddt(function);
    let depends = |value: ValueId| noise_dependent[usize::from(value)];
    for block in &function.blocks {
        if let CfgTerminator::Branch { condition, .. } = block.terminator
            && depends(condition)
        {
            return Err(unsupported(
                artifact,
                "a noise process used as control flow in generated Rust",
            ));
        }
    }
    let mut linear = true;
    for value in &function.values {
        if !depends(value.id) {
            continue;
        }
        let valid = match &value.kind {
            CfgValueKind::Select { condition, .. } => !depends(*condition),
            CfgValueKind::Ddt { input, .. } => !dynamic_dependent[usize::from(*input)],
            CfgValueKind::NoiseProcess(_)
            | CfgValueKind::BlockParameter
            | CfgValueKind::LaneSplat(_)
            | CfgValueKind::LaneWiden { .. }
            | CfgValueKind::LaneBinary { .. }
            | CfgValueKind::LaneScalar { .. }
            | CfgValueKind::LaneExtract { .. } => true,
            CfgValueKind::Unary {
                op: CfgUnaryOp::Neg,
                ..
            } => true,
            CfgValueKind::Binary { op, left, right }
                if matches!(op, CfgBinaryOp::Add | CfgBinaryOp::Sub) =>
            {
                let _ = (left, right);
                true
            }
            CfgValueKind::SumProductsDiv { terms, divisor }
            | CfgValueKind::LaneSumProductsDiv { terms, divisor } => {
                !depends(*divisor) && terms.iter().all(|&(a, b)| !(depends(a) && depends(b)))
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left,
                right,
            } => !(depends(*left) && depends(*right)),
            CfgValueKind::Binary {
                op: CfgBinaryOp::Div,
                right,
                ..
            } => !depends(*right),
            _ => false,
        };
        if !valid {
            let differentiable = matches!(
                value.kind,
                CfgValueKind::Ddt { .. }
                    | CfgValueKind::Idt { .. }
                    | CfgValueKind::IdtMod { .. }
                    | CfgValueKind::Binary {
                        op: CfgBinaryOp::Mul
                            | CfgBinaryOp::Div
                            | CfgBinaryOp::Pow
                            | CfgBinaryOp::Min
                            | CfgBinaryOp::Max
                            | CfgBinaryOp::Hypot
                            | CfgBinaryOp::Atan2
                            | CfgBinaryOp::CheckedValue
                            | CfgBinaryOp::DiscreteValue,
                        ..
                    }
                    | CfgValueKind::SumProductsDiv { .. }
            ) || matches!(value.kind, CfgValueKind::Unary { op, .. } if op != CfgUnaryOp::Not);
            if !differentiable {
                return Err(unsupported(
                    artifact,
                    format!(
                        "nonlinear or stateful generated-Rust routing of noise process at CFG value {} ({:?})",
                        value.id, value.kind
                    ),
                ));
            }
            linear = false;
        }
    }
    Ok(linear)
}

#[allow(clippy::too_many_arguments)]
fn emit_partitioned_noise_schedule(
    out: &mut String,
    helper_methods: &mut String,
    artifact: &CanonicalIrArtifact,
    parameter_fields: &HashMap<String, String>,
    variables: &HashMap<String, LoweredVariable>,
    branch_unknowns: &HashMap<String, BranchCurrentSlot>,
    schedule: &MergedNoiseSchedule,
    guarded_replay_safety: &HashMap<StatementKey, bool>,
    prefix: &str,
    active_sources: Option<&str>,
) -> Result<(), RustBackendError> {
    let mut helper_bodies = Vec::new();
    let mut body = String::new();
    let mut body_lines = 0usize;
    for (index, statement) in artifact.hir.statements.iter().enumerate() {
        let mut fragment = String::new();
        emit_noise_statements(
            &mut fragment,
            artifact,
            std::slice::from_ref(statement),
            parameter_fields,
            variables,
            branch_unknowns,
            schedule,
            guarded_replay_safety,
            8,
            &format!("{prefix}_{index}"),
            active_sources.map(|_| "active"),
        )?;
        if fragment.is_empty() {
            continue;
        }
        // Schedule fragments are hoisted into unit-returning helpers, so a
        // `return` inside one either fails to compile or silently skips the
        // rest of the schedule. Control flow that has to escape a statement
        // must record itself on the eval context instead. Catch it here, where
        // the offending statement is still identifiable, rather than in rustc
        // against a multi-megabyte generated file.
        if fragment_contains_return(&fragment) {
            return Err(RustBackendError::internal(
                artifact.metadata.source_package.as_str(),
                artifact.mir.module_name.as_str(),
                format!(
                    "noise schedule statement {index} emits `return` into the unit-returning \
                     helper `{prefix}`; report the condition on the eval context instead"
                ),
            ));
        }
        let fragment_lines = fragment.lines().count();
        if !body.is_empty() && body_lines + fragment_lines > MAX_NOISE_HELPER_SOURCE_LINES {
            helper_bodies.push(std::mem::take(&mut body));
            body_lines = 0;
        }
        body.push_str(&fragment);
        body_lines += fragment_lines;
    }
    if !body.is_empty() {
        helper_bodies.push(body);
    }

    let variable_count = artifact.hir.variables.len();
    let active_mask_chunks = artifact.noise_sources.sources.len().div_ceil(128);
    for (index, body) in helper_bodies.into_iter().enumerate() {
        let helper_name = format!("{prefix}_part_{index}");
        write!(out, "        self.{helper_name}(ctx, &mut w").expect("write noise helper call");
        if active_sources.is_some() {
            out.push_str(", &noise_source_active_mask");
        }
        out.push_str(");\n");

        writeln!(helper_methods, "\n    #[inline(never)]")
            .expect("write noise helper inline policy");
        write!(
            helper_methods,
            "    fn {helper_name}(&self, ctx: &GeneratedEvalContext<'_>, w: &mut [f64; {variable_count}]"
        )
        .expect("write noise helper signature");
        if active_sources.is_some() {
            write!(helper_methods, ", active: &[u128; {active_mask_chunks}]")
                .expect("write noise helper activity parameter");
        }
        helper_methods.push_str(") {\n        let params = &*self.params;\n");
        helper_methods.push_str(&body);
        helper_methods.push_str("    }\n");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_noise_statements(
    out: &mut String,
    artifact: &CanonicalIrArtifact,
    statements: &[HirStatement],
    parameter_fields: &HashMap<String, String>,
    variables: &HashMap<String, LoweredVariable>,
    branch_unknowns: &HashMap<String, BranchCurrentSlot>,
    schedule: &MergedNoiseSchedule,
    guarded_replay_safety: &HashMap<StatementKey, bool>,
    indentation: usize,
    prefix: &str,
    active_sources: Option<&str>,
) -> Result<(), RustBackendError> {
    let padding = " ".repeat(indentation);
    for (index, statement) in statements.iter().enumerate() {
        let statement_prefix = format!("{prefix}_{index}");
        match statement {
            HirStatement::Task(_) | HirStatement::Initialization { .. } => {}
            HirStatement::Assignment(assignment) => {
                let Some(sources) = schedule.assignments.get(&assignment_key(assignment)) else {
                    continue;
                };
                if assignment.index.is_some() {
                    return Err(unsupported(
                        artifact,
                        "array assignment in generated noise evaluation",
                    ));
                }
                if assignment.unfiltered_initial_step_guard.is_some()
                    && !guarded_replay_safety
                        .get(&assignment_key(assignment))
                        .copied()
                        .unwrap_or(false)
                {
                    return Err(unsupported(
                        artifact,
                        format!(
                            "initial-step guarded noise dependency '{}' at {}..{} is not instance-static and requires persisted generated state",
                            assignment.target_name, assignment.span.start, assignment.span.end
                        ),
                    ));
                }
                // Canonical lowering treats an unfiltered initial-step assignment
                // as the instance-static initializer for its target. Replaying
                // the selected initializer here reconstructs that persisted
                // value without spuriously leaving the local at zero.
                let lowered = lower_noise_value_expr(
                    artifact,
                    assignment.expr.id,
                    &statement_prefix,
                    parameter_fields,
                    variables,
                    branch_unknowns,
                )?;
                if let Some(active_sources) = active_sources {
                    writeln!(
                        out,
                        "{padding}if {} {{",
                        active_source_expr(active_sources, sources)
                    )
                    .expect("write noise assignment activity guard");
                }
                let body_indentation = indentation + usize::from(active_sources.is_some()) * 4;
                emit_lines(out, &lowered.lines, body_indentation);
                writeln!(
                    out,
                    "{}w[{}] = {};",
                    " ".repeat(body_indentation),
                    assignment.target.index(),
                    lowered.value
                )
                .expect("write noise assignment");
                if active_sources.is_some() {
                    writeln!(out, "{padding}}}")
                        .expect("write noise assignment activity guard end");
                }
            }
            HirStatement::Loop(loop_statement) => {
                let Some(sources) = schedule.loops.get(&loop_key(loop_statement)) else {
                    continue;
                };
                if let Some(active_sources) = active_sources {
                    writeln!(
                        out,
                        "{padding}if {} {{",
                        active_source_expr(active_sources, sources)
                    )
                    .expect("write noise loop activity guard");
                }
                let body_indentation = indentation + usize::from(active_sources.is_some()) * 4;
                let body_padding = " ".repeat(body_indentation);
                writeln!(
                    out,
                    "{body_padding}let mut {statement_prefix}_iterations = 0usize;"
                )
                .expect("write noise loop counter");
                writeln!(out, "{body_padding}loop {{").expect("write noise loop");
                let condition = lower_noise_value_expr(
                    artifact,
                    loop_statement.condition.id,
                    &format!("{statement_prefix}_condition"),
                    parameter_fields,
                    variables,
                    branch_unknowns,
                )?;
                emit_lines(out, &condition.lines, body_indentation + 4);
                writeln!(
                    out,
                    "{body_padding}    if {} == 0.0 {{ break; }}",
                    condition.value
                )
                .expect("write noise loop condition");
                emit_noise_statements(
                    out,
                    artifact,
                    &loop_statement.body,
                    parameter_fields,
                    variables,
                    branch_unknowns,
                    schedule,
                    guarded_replay_safety,
                    body_indentation + 4,
                    &format!("{statement_prefix}_body"),
                    active_sources,
                )?;
                writeln!(out, "{body_padding}    {statement_prefix}_iterations += 1;")
                    .expect("write noise loop increment");
                writeln!(
                    out,
                    "{body_padding}    if ctx.analog_loop_aborted(\"noise\", {statement_prefix}_iterations) {{ break; }}"
                )
                .expect("write noise loop abort poll");
                writeln!(out, "{body_padding}}}").expect("write noise loop end");
                if active_sources.is_some() {
                    writeln!(out, "{padding}}}").expect("write noise loop activity guard end");
                }
            }
        }
    }
    Ok(())
}

/// Whether emitted Rust contains a `return` keyword outside a string literal.
///
/// Deliberately conservative: it matches the bare keyword only, so identifiers
/// like `returned_value` and the text of a `&str` operand do not trip it.
fn fragment_contains_return(fragment: &str) -> bool {
    let bytes = fragment.as_bytes();
    let mut index = 0usize;
    let mut in_string = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if in_string => {
                index += 2;
                continue;
            }
            b'"' => in_string = !in_string,
            b'r' if !in_string && fragment[index..].starts_with("return") => {
                let before_is_boundary = index == 0
                    || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
                let after = bytes.get(index + "return".len());
                let after_is_boundary =
                    after.is_none_or(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'));
                if before_is_boundary && after_is_boundary {
                    return true;
                }
            }
            _ => {}
        }
        index += 1;
    }
    false
}

fn noise_schedule_selection(
    artifact: &CanonicalIrArtifact,
    liveness: &mut NoiseLivenessIndex,
    roots: &[ExprId],
) -> NoiseScheduleSelection {
    let mut live = HashSet::new();
    for &root in roots {
        liveness.extend_expr_dependencies(artifact, root, &mut live);
    }
    let mut selection = NoiseScheduleSelection::default();
    select_statements_backward(
        artifact,
        liveness,
        &artifact.hir.statements,
        &mut live,
        &mut selection,
    );
    selection
}

#[cfg(test)]
pub(super) fn noise_liveness_expression_walks(artifact: &CanonicalIrArtifact) -> usize {
    let mut liveness = NoiseLivenessIndex::new(artifact);
    for source in &artifact.noise_sources.sources {
        let activation_roots: Vec<_> = source
            .activation
            .iter()
            .map(|activation| activation.id)
            .collect();
        let _ = noise_schedule_selection(artifact, &mut liveness, &activation_roots);
        let mut metadata_roots = vec![source.psd.id];
        metadata_roots.extend(source.exponent.iter().map(|exponent| exponent.id));
        if let Some(table) = &source.table {
            metadata_roots.extend(table.operands.iter().map(|operand| operand.id));
        }
        let _ = noise_schedule_selection(artifact, &mut liveness, &metadata_roots);
    }
    liveness.expression_walks
}

fn select_statements_backward(
    artifact: &CanonicalIrArtifact,
    liveness: &mut NoiseLivenessIndex,
    statements: &[HirStatement],
    live: &mut HashSet<u32>,
    selection: &mut NoiseScheduleSelection,
) {
    for statement in statements.iter().rev() {
        match statement {
            HirStatement::Task(_) | HirStatement::Initialization { .. } => {}
            HirStatement::Assignment(assignment) if live.contains(&assignment.target.index()) => {
                selection.assignments.insert(assignment_key(assignment));
                live.remove(&assignment.target.index());
                liveness.extend_expr_dependencies(artifact, assignment.expr.id, live);
                if let Some(index) = &assignment.index {
                    liveness.extend_expr_dependencies(artifact, index.id, live);
                }
            }
            HirStatement::Assignment(_) => {}
            HirStatement::Loop(loop_statement) => {
                let assigned = liveness.assigned_variables(loop_statement);
                if assigned.iter().any(|variable| live.contains(variable)) {
                    selection.loops.insert(loop_key(loop_statement));
                    let exit_live = live.clone();
                    let mut loop_live = exit_live.clone();
                    loop {
                        let mut body_live = loop_live.clone();
                        select_statements_backward(
                            artifact,
                            liveness,
                            &loop_statement.body,
                            &mut body_live,
                            selection,
                        );
                        liveness.extend_expr_dependencies(
                            artifact,
                            loop_statement.condition.id,
                            &mut body_live,
                        );
                        body_live.extend(exit_live.iter().cloned());
                        let before = loop_live.len();
                        loop_live.extend(body_live);
                        if loop_live.len() == before {
                            break;
                        }
                    }
                    *live = loop_live;
                }
            }
        }
    }
}

fn collect_assigned_variable_ids(statements: &[HirStatement], assigned: &mut HashSet<u32>) {
    for statement in statements {
        match statement {
            HirStatement::Task(_) | HirStatement::Initialization { .. } => {}
            HirStatement::Assignment(assignment) => {
                assigned.insert(assignment.target.index());
            }
            HirStatement::Loop(loop_statement) => {
                collect_assigned_variable_ids(&loop_statement.body, assigned);
            }
        }
    }
}

fn assigned_variables(statements: &[HirStatement]) -> HashSet<String> {
    let mut assigned = HashSet::new();
    for statement in statements {
        match statement {
            HirStatement::Task(_) | HirStatement::Initialization { .. } => {}
            HirStatement::Assignment(assignment) => {
                assigned.insert(assignment.target_name.to_string());
            }
            HirStatement::Loop(loop_statement) => {
                assigned.extend(assigned_variables(&loop_statement.body));
            }
        }
    }
    assigned
}

fn assignment_key(assignment: &HirAssignment) -> StatementKey {
    (
        assignment.span.source_file_id,
        assignment.span.start,
        assignment.span.end,
        assignment.target.index(),
    )
}

fn loop_key(loop_statement: &HirLoop) -> LoopKey {
    (
        loop_statement.span.source_file_id,
        loop_statement.span.start,
        loop_statement.span.end,
    )
}

fn collect_expr_variable_ids(
    artifact: &CanonicalIrArtifact,
    root: ExprId,
    variable_ids: &HashMap<String, u32>,
    dependencies: &mut HashSet<u32>,
) {
    let mut stack = vec![root];
    let mut visited = HashSet::new();
    while let Some(expr) = stack.pop() {
        if !visited.insert(expr) {
            continue;
        }
        match &artifact.hir.expressions[usize::from(expr)].kind {
            HirExprKind::Identifier { name } => {
                if let Some(&variable) = variable_ids.get(name.as_str()) {
                    dependencies.insert(variable);
                }
            }
            HirExprKind::Binary { left, right, .. } => stack.extend([*left, *right]),
            HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
                stack.push(*operand)
            }
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => {
                stack.extend([*condition, *then_expr, *else_expr]);
            }
            HirExprKind::Call { args, .. }
            | HirExprKind::SystemFunction { args, .. }
            | HirExprKind::ArrayLiteral { elements: args, .. } => {
                stack.extend(args.iter().copied())
            }
            HirExprKind::ArrayAccess { index, packed, .. } => {
                stack.push(*index);
                stack.extend(packed.iter().map(|packed| packed.bit));
            }
            HirExprKind::AnalogOperator { op } => push_analog_children(op, &mut stack),
            HirExprKind::NoiseSource { operands, .. } => stack.extend(operands.iter().copied()),
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::BranchAccess { .. }
            | HirExprKind::NamedBranchAccess { .. } => {}
        }
    }
}

fn guarded_assignment_replay_safety(artifact: &CanonicalIrArtifact) -> HashMap<StatementKey, bool> {
    let variable_names: HashSet<_> = artifact
        .hir
        .variables
        .iter()
        .map(|variable| variable.name.to_string())
        .collect();
    let mut variable_safety = HashMap::new();
    let mut assignment_safety = HashMap::new();
    classify_statement_replay_safety(
        artifact,
        &artifact.hir.statements,
        &variable_names,
        &mut variable_safety,
        &mut assignment_safety,
    );
    assignment_safety
}

fn classify_statement_replay_safety(
    artifact: &CanonicalIrArtifact,
    statements: &[HirStatement],
    variable_names: &HashSet<String>,
    variable_safety: &mut HashMap<String, bool>,
    assignment_safety: &mut HashMap<StatementKey, bool>,
) {
    for statement in statements {
        match statement {
            HirStatement::Task(_) | HirStatement::Initialization { .. } => {}
            HirStatement::Assignment(assignment) => {
                let safe = assignment.index.is_none()
                    && expr_is_instance_static(
                        artifact,
                        assignment.expr.id,
                        assignment.target_name.as_str(),
                        variable_names,
                        variable_safety,
                    );
                variable_safety.insert(assignment.target_name.to_string(), safe);
                assignment_safety.insert(assignment_key(assignment), safe);
            }
            HirStatement::Loop(loop_statement) => {
                classify_statement_replay_safety(
                    artifact,
                    &loop_statement.body,
                    variable_names,
                    variable_safety,
                    assignment_safety,
                );
                for variable in assigned_variables(&loop_statement.body) {
                    variable_safety.insert(variable, false);
                }
            }
        }
    }
}

fn expr_is_instance_static(
    artifact: &CanonicalIrArtifact,
    root: ExprId,
    current_target: &str,
    variable_names: &HashSet<String>,
    variable_safety: &HashMap<String, bool>,
) -> bool {
    let mut stack = vec![root];
    let mut visited = HashSet::new();
    while let Some(expr) = stack.pop() {
        if !visited.insert(expr) {
            continue;
        }
        match &artifact.hir.expressions[usize::from(expr)].kind {
            HirExprKind::Identifier { name } => {
                if variable_names.contains(name.as_str())
                    && name.as_str() != current_target
                    && !variable_safety.get(name.as_str()).copied().unwrap_or(false)
                {
                    return false;
                }
            }
            HirExprKind::Binary { left, right, .. } => stack.extend([*left, *right]),
            HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
                stack.push(*operand)
            }
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => stack.extend([*condition, *then_expr, *else_expr]),
            HirExprKind::Call { args, .. } => stack.extend(args.iter().copied()),
            HirExprKind::SystemFunction { name, args } => {
                // `$realtime` is not listed: semantic analysis rewrites it into
                // `$abstime` over the module time unit before any backend reads
                // the HIR, so the name cannot appear here. The `$abstime` it
                // becomes is listed, and carries the same answer.
                if matches!(
                    name.trim_start_matches('$'),
                    "abstime" | "initial_step" | "final_step" | "analysis" | "frequency"
                ) {
                    return false;
                }
                stack.extend(args.iter().copied());
            }
            HirExprKind::ArrayLiteral { elements, .. } => stack.extend(elements.iter().copied()),
            HirExprKind::ArrayAccess { .. }
            | HirExprKind::AnalogOperator { .. }
            | HirExprKind::BranchAccess { .. }
            | HirExprKind::NamedBranchAccess { .. } => return false,
            HirExprKind::NoiseSource { operands, .. } => stack.extend(operands.iter().copied()),
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. } => {}
        }
    }
    true
}

fn unsupported(artifact: &CanonicalIrArtifact, feature: impl Into<String>) -> RustBackendError {
    RustBackendError::unsupported(
        artifact.metadata.source_package.as_str(),
        artifact.mir.module_name.as_str(),
        feature.into(),
    )
}

fn noise_variables(artifact: &CanonicalIrArtifact) -> HashMap<String, LoweredVariable> {
    artifact
        .hir
        .variables
        .iter()
        .enumerate()
        .map(|(index, variable)| {
            (
                variable.name.to_string(),
                LoweredVariable {
                    value: format!("w[{index}]"),
                    condition: None,
                },
            )
        })
        .collect()
}

fn noise_branch_unknowns(artifact: &CanonicalIrArtifact) -> HashMap<String, BranchCurrentSlot> {
    let mut slots = HashMap::new();
    for unknown in &artifact.mir.branch_unknowns {
        let slot = unknown.id.index() as usize;
        if let Some(name) = &unknown.declared_name {
            slots
                .entry(name.to_string())
                .or_insert_with(|| BranchCurrentSlot::forward(slot));
            continue;
        }
        let pos = unknown.pos_node.map(|node| node.index() as usize);
        let neg = unknown.neg_node.map(|node| node.index() as usize);
        slots
            .entry(branch_pair_key(pos, neg))
            .or_insert_with(|| BranchCurrentSlot::forward(slot));
        slots
            .entry(branch_pair_key(neg, pos))
            .or_insert_with(|| BranchCurrentSlot::reverse(slot));
    }
    slots
}

fn emit_lines(out: &mut String, lines: &[String], indentation: usize) {
    let padding = " ".repeat(indentation);
    for line in lines {
        writeln!(out, "{padding}{line}").expect("write lowered noise expression");
    }
}

fn active_source_expr(active_sources: &str, sources: &[usize]) -> String {
    let mut chunk_masks = Vec::<(usize, u128)>::new();
    for &source in sources {
        let chunk = source / 128;
        let bit = source % 128;
        match chunk_masks.last_mut() {
            Some((last_chunk, mask)) if *last_chunk == chunk => *mask |= 1u128 << bit,
            _ => chunk_masks.push((chunk, 1u128 << bit)),
        }
    }
    chunk_masks
        .into_iter()
        .map(|(chunk, mask)| format!("({active_sources}[{chunk}] & 0x{mask:x}) != 0"))
        .collect::<Vec<_>>()
        .join(" || ")
}

fn emit_finite_check(
    out: &mut String,
    index: usize,
    quantity: &str,
    value: &str,
    indentation: usize,
) {
    let padding = " ".repeat(indentation);
    writeln!(
        out,
        "{padding}if !{value}.is_finite() {{ return Err(GeneratedNoiseEvaluationError::NonFinite {{ index: {index}, quantity: {quantity:?}, value: {value} }}); }}"
    )
    .expect("write finite noise value validation");
}

fn emit_optional_finite_check(
    out: &mut String,
    index: usize,
    quantity: &str,
    value: &str,
    indentation: usize,
) {
    let padding = " ".repeat(indentation);
    writeln!(
        out,
        "{padding}if let Some(value) = {value} {{ if !value.is_finite() {{ return Err(GeneratedNoiseEvaluationError::NonFinite {{ index: {index}, quantity: {quantity:?}, value }}); }} }}"
    )
    .expect("write finite optional noise value validation");
}

fn noise_kind(kind: CanonicalNoiseSourceKind) -> &'static str {
    match kind {
        CanonicalNoiseSourceKind::White => "White",
        CanonicalNoiseSourceKind::Flicker => "Flicker",
        CanonicalNoiseSourceKind::Table => "Table",
    }
}

#[inline]
fn noise_rhs_sign(kind: MirEquationKind) -> f64 {
    match kind {
        MirEquationKind::Current => -1.0,
        MirEquationKind::Potential => 1.0,
        // A constraint residual moves to the RHS with a negative sign.
        MirEquationKind::Indirect => -1.0,
    }
}

fn endpoint_literal(node: Option<NodeId>, name: &str, is_internal: bool) -> String {
    format!(
        "GeneratedNoiseEndpoint {{ local_node: {}, name: {:?}, is_internal: {} }}",
        option_usize(node.map(NodeId::index)),
        name,
        is_internal
    )
}

fn option_str(value: Option<&str>) -> String {
    value.map_or_else(|| "None".to_string(), |value| format!("Some({value:?})"))
}

fn option_usize(value: Option<u32>) -> String {
    value.map_or_else(|| "None".to_string(), |value| format!("Some({value})"))
}

#[cfg(test)]
mod tests {
    use super::fragment_contains_return;

    #[test]
    fn bare_return_keyword_is_detected() {
        assert!(fragment_contains_return("    return;\n"));
        assert!(fragment_contains_return("if x > 1.0 { return Err(e); }"));
        assert!(fragment_contains_return("return"));
    }

    #[test]
    fn identifiers_containing_return_are_not_detected() {
        assert!(!fragment_contains_return("let returned_value = 1.0;"));
        assert!(!fragment_contains_return("let x = early_return + 2.0;"));
        assert!(!fragment_contains_return("w[3] = noreturn_flag;"));
    }

    #[test]
    fn return_inside_a_string_literal_is_not_detected() {
        assert!(!fragment_contains_return(
            "ctx.analog_loop_aborted(\"return\", n);"
        ));
        assert!(!fragment_contains_return(
            "let q: &str = \"a return b\"; let y = 1.0;"
        ));
    }

    #[test]
    fn escaped_quote_does_not_unbalance_string_tracking() {
        // The escaped quote must not close the literal, or the `return` that
        // follows inside it would be misread as live code.
        assert!(!fragment_contains_return("let s = \"a \\\" return b\";"));
        // ...and a real return after a literal containing an escape is found.
        assert!(fragment_contains_return("let s = \"a \\\" b\"; return;"));
    }

    #[test]
    fn the_emitted_loop_abort_poll_is_accepted() {
        // Exactly what emit_noise_statements writes for an analog loop's poll.
        assert!(!fragment_contains_return(
            "    if ctx.analog_loop_aborted(\"noise\", p_iterations) { break; }"
        ));
    }

    #[test]
    fn fallback_noise_refuses_live_derivatives() {
        let options = crate::rust_backend::RustTranspileOptions::default();
        for noise in [
            r#"white_noise(ddx(V(p)*V(p),V(p)), "power")"#,
            r#"flicker_noise(1.0, ddx(V(p)*V(p),V(p)), "exponent")"#,
        ] {
            let source = format!(
                "module derivative_noise(p); inout p; electrical p; analog I(p) <+ {noise}; endmodule"
            );
            let artifact = crate::VerilogACompiler::default()
                .compile_canonical_ir(&source)
                .unwrap();
            crate::rust_backend::canonical::generate_device(&artifact, &options)
                .expect("public generation must use the differentiated CFG");
            let error = super::generate_noise_file(
                &artifact,
                &options,
                &std::collections::HashMap::new(),
                super::PeriodicSites::none(),
                &crate::metrics::NoPipelineControl,
            )
            .expect_err("primal-only HIR replay cannot evaluate a live derivative");
            assert!(
                error
                    .to_string()
                    .contains("requires the differentiated CFG"),
                "{error}"
            );
        }
    }

    #[test]
    fn fallback_noise_seeds_event_state_for_both_replay_schedules() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module fallback_event_noise(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("noise")) count = count + 1.0;
        if (count > 0.0)
            I(p, n) <+ white_noise(count, "count");
    end
endmodule
"#,
            )
            .expect("event-state fallback-noise fixture compiles");
        let count = artifact
            .hir
            .variables
            .iter()
            .find(|variable| variable.name == "count")
            .expect("count variable");
        assert!(count.is_state, "event-written variable must be stateful");

        let generated = super::generate_noise_file(
            &artifact,
            &crate::rust_backend::RustTranspileOptions::default(),
            &std::collections::HashMap::new(),
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("fallback noise emission succeeds")
        .contents;
        let seed = format!("w[{}] = self.event_state_accepted[0];", count.id.index());
        assert_eq!(generated.matches(&seed).count(), 2, "{generated}");
        let reset = generated.find("w.fill(0.0);").expect("metadata reset");
        assert!(
            generated[reset..].contains(&seed),
            "metadata replay must be reseeded after clearing its workspace"
        );
    }
}

#[cfg(test)]
mod liveness_tests {
    use crate::canonical_ir::CanonicalIrArtifact;

    fn artifact(source: &str) -> CanonicalIrArtifact {
        crate::VerilogACompiler::default()
            .compile_canonical_ir(source)
            .expect("module must compile")
    }

    /// The liveness cache must not re-walk an expression it has already seen.
    ///
    /// This assertion lived in the scalar tier's ABI test, which Phase 6 deleted
    /// along with the tier. It is about `noise.rs`, which the canonical emitter
    /// still delegates to, and it cannot be an integration test because the
    /// counter it reads is crate-private — so it moved here rather than being
    /// dropped with the file it happened to be sitting in.
    #[test]
    fn cached_liveness_walks_each_expression_root_at_most_once() {
        let artifact = artifact(
            r#"
module noisy(p, n);
    inout p, n;
    electrical p, n;
    parameter real density = 2.0 from [0:inf);
    analog begin
        I(p, n) <+ white_noise(density, "flat");
    end
endmodule
"#,
        );

        assert!(
            super::noise_liveness_expression_walks(&artifact) <= artifact.hir.expressions.len(),
            "cached liveness must walk each expression root at most once"
        );
    }
}

#[cfg(test)]
mod grouped_process_tests {
    use std::collections::HashSet;

    use crate::canonical_ir::{CfgEvalInputs, evaluate_cfg};

    fn evaluated_process_powers(source: &str) -> Vec<(u32, f64)> {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(source)
            .expect("grouped-noise fixture compiles");
        let plan = super::plan_grouped_noise(
            &artifact,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("grouped-noise planning succeeds")
        .expect("fixture has a grouped process");
        let inputs = CfgEvalInputs {
            parameters: artifact
                .mir
                .parameters
                .iter()
                .map(|parameter| parameter.default.unwrap_or(0.0))
                .collect(),
            parameter_given: vec![false; artifact.mir.parameters.len()],
            port_connected: vec![true; artifact.hir.ports.len()],
            event_state: Vec::new(),
            node_potentials: vec![0.0; artifact.mir.nodes.len()],
            branch_flows: vec![0.0; artifact.mir.branches.len()],
            branch_unknown_flows: vec![0.0; artifact.mir.branch_unknowns.len()],
            temperature: 300.15,
            thermal_voltage: 300.15 * rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            multiplicity: 1.0,
            time: 0.0,
            analyses: HashSet::from(["noise".into(), "smallsig".into()]),
            simparams: Default::default(),
            ddt: 0.0,
            ddt_scale: 0.0,
            idt: 0.0,
            idt_scale: 0.0,
            integral_derivatives: Default::default(),
            event_controls: Default::default(),
            staged: Vec::new(),
        };
        let snapshot = evaluate_cfg(&plan.function, &inputs).expect("evaluate grouped plan");
        let value = |position: usize| {
            snapshot
                .value(plan.outputs[position])
                .expect("grouped output is defined")
        };
        plan.processes
            .iter()
            .enumerate()
            .map(|(process, output)| {
                let psd = value(output.psd).abs();
                let gain_power = output
                    .injections
                    .iter()
                    .map(|injection| {
                        let re = injection.real.map(&value).unwrap_or(0.0);
                        let im = injection.reactive.map(&value).unwrap_or(0.0);
                        re * re + im * im
                    })
                    .sum::<f64>();
                (process as u32, psd * gain_power)
            })
            .collect()
    }

    #[test]
    fn assigned_reuse_is_coherent_and_same_label_processes_are_independent() {
        let reused = evaluated_process_powers(
            r#"
module reused(p, n);
    inout p, n; electrical p, n; real x;
    analog begin
        x = white_noise(1.0, "same");
        I(p, n) <+ x + x;
    end
endmodule
"#,
        );
        assert_eq!(reused, vec![(0, 4.0)]);

        let distinct = evaluated_process_powers(
            r#"
module distinct(p, n);
    inout p, n; electrical p, n; real x, y;
    analog begin
        x = white_noise(1.0, "same");
        y = white_noise(1.0, "same");
        I(p, n) <+ x + y;
    end
endmodule
"#,
        );
        assert_eq!(distinct, vec![(0, 1.0), (1, 1.0)]);
        assert_eq!(distinct.iter().map(|(_, power)| power).sum::<f64>(), 2.0);
    }

    /// Xyce's ADMS names a noise source after its branch as the source writes
    /// it, one source at a time. Lowering moves a switch branch's and a probed
    /// flow's contributions onto a private unknown whose injection runs in
    /// lexical order; the names must still follow the source.
    #[test]
    fn a_noise_source_is_named_after_its_branch_as_written() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module written(a, b, c);
    inout a, b, c; electrical a, b, c;
    parameter real r = 1.0;
    analog begin
        if (r > 0.0) begin
            I(b, a) <+ V(b, a) / r;
            I(b, a) <+ white_noise(1.0);
            I(a, b) <+ white_noise(2.0, "back");
        end else
            V(b, a) <+ 0.0;
        I(c, a) <+ V(c, a) / r + white_noise(3.0);
        I(b, c) <+ 1.0e-3 * I(c, a);
        I(c, b) <+ flicker_noise(4.0, 1.0);
    end
endmodule
"#,
            )
            .expect("written-orientation fixture compiles");
        let plan = super::plan_grouped_noise(
            &artifact,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("grouped-noise planning succeeds")
        .expect("fixture has grouped processes");
        let mut names = plan
            .processes
            .iter()
            .map(|process| {
                (
                    process.process_id,
                    super::grouped_process_mechanism(&artifact, &plan.descriptors, process)
                        .to_string(),
                )
            })
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            ["WHITE_B_A", "WHITE_A_B_BACK", "WHITE_C_A", "FLICKER_C_B"]
        );
    }

    #[test]
    fn opposite_injections_of_one_process_cancel() {
        let canceled = evaluated_process_powers(
            r#"
module canceled(p, n);
    inout p, n; electrical p, n; real x;
    analog begin
        x = white_noise(3.0, "one");
        I(p, n) <+ x - x;
    end
endmodule
"#,
        );
        assert_eq!(canceled, vec![(0, 0.0)]);
    }

    #[test]
    fn mixed_current_and_potential_injections_use_opposite_rhs_signs() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module mixed_rhs(p, n, q);
    inout p, n, q; electrical p, n, q; real x;
    analog begin
        x = white_noise(1.0, "mixed");
        I(p, n) <+ x;
        V(q, n) <+ x;
    end
endmodule
"#,
            )
            .expect("mixed current/potential fixture compiles");
        let generated = super::grouped_noise_extension(
            &artifact,
            &crate::rust_backend::RustTranspileOptions::default(),
            &std::collections::HashMap::new(),
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("mixed grouped-noise emission succeeds");
        let gain_lines = generated
            .lines()
            .filter(|line| line.contains("GeneratedNoiseComplex::scaled_transfer("))
            .collect::<Vec<_>>();

        assert_eq!(
            super::noise_rhs_sign(crate::canonical_ir::MirEquationKind::Current),
            -1.0
        );
        assert_eq!(
            super::noise_rhs_sign(crate::canonical_ir::MirEquationKind::Potential),
            1.0
        );
        assert_eq!(gain_lines.len(), 2, "{generated}");
        assert!(
            gain_lines
                .iter()
                .any(|line| line.contains("frequency_hz, -1.0 *")),
            "current-equation gain must carry the -RHS orientation: {generated}"
        );
        assert!(
            gain_lines
                .iter()
                .any(|line| line.contains("frequency_hz, 1.0 *")),
            "potential-equation gain must carry the +RHS orientation: {generated}"
        );
        assert_eq!(
            super::noise_rhs_sign(crate::canonical_ir::MirEquationKind::Current)
                + super::noise_rhs_sign(crate::canonical_ir::MirEquationKind::Potential),
            0.0,
            "equal mixed current/potential transfer paths must cancel coherently"
        );
    }

    #[test]
    fn dead_nonlinear_noise_reports_do_not_disqualify_linear_circuit_routing() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module dead_noise_report(p, n);
    inout p, n; electrical p, n; real x, report;
    analog begin
        x = white_noise(1.0, "linear");
        I(p, n) <+ x;
        I(p, n) <+ idt(V(p,n), 0.25);
        report = (x + 1.0) / (x + 2.0);
        report = ddt(sqrt(V(p,n)) + x);
    end
endmodule
"#,
            )
            .expect("dead-report fixture compiles");

        let plan = super::plan_grouped_noise(
            &artifact,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("dead nonlinear report is irrelevant to circuit noise")
        .expect("fixture has a grouped process");
        assert_eq!(plan.processes.len(), 1);
        assert_eq!(plan.processes[0].injections.len(), 1);
        assert!(
            plan.primal_checks.is_empty(),
            "deterministic integrators and dead reports must not enter the noise slice"
        );
    }

    #[test]
    fn static_noise_projection_evaluates_dynamic_metadata_and_guards() {
        for (body, expected_active) in [
            ("I(p,n)<+white_noise(1.0+ddt(V(p,n)),\"psd\");", 1.0),
            (
                "if(ddt(V(p,n))>0.0) I(p,n)<+white_noise(1.0,\"guard\");",
                0.0,
            ),
            ("I(p,n)<+ddt(white_noise(1.0+ddt(V(p,n)),\"psd\"));", 1.0),
        ] {
            let artifact = crate::VerilogACompiler::default().compile_canonical_ir(&format!(
                "module dynamic_metadata(p,n); inout p,n; electrical p,n; analog begin {body} end endmodule"
            )).unwrap();
            let plan = super::plan_grouped_noise(
                &artifact,
                super::PeriodicSites::none(),
                &crate::metrics::NoPipelineControl,
            )
            .unwrap()
            .unwrap();
            let mut inputs = crate::canonical_ir::CfgEvalInputs {
                node_potentials: vec![2.0, 0.0],
                ..Default::default()
            };
            let result = crate::canonical_ir::evaluate_cfg(&plan.function, &inputs).unwrap();
            assert_eq!(
                result.value(plan.outputs[plan.processes[0].active]),
                Some(expected_active),
                "{body}"
            );
            if expected_active != 0.0 {
                assert_eq!(result.value(plan.outputs[plan.processes[0].psd]), Some(1.0));
            }
            inputs.node_potentials[0] = f64::NAN;
            assert!(
                crate::canonical_ir::evaluate_cfg(&plan.function, &inputs).is_err(),
                "{body}: DC projection must retain input validation"
            );
        }
    }

    #[test]
    fn live_nonlinear_noise_routing_is_differentiated() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module live_nonlinear_noise(p, n);
    inout p, n; electrical p, n; real x;
    analog begin
        x = white_noise(1.0, "nonlinear");
        I(p, n) <+ x / (x + 1.0);
    end
endmodule
"#,
            )
            .expect("nonlinear-routing fixture compiles");

        let plan = super::plan_grouped_noise(
            &artifact,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("smooth nonlinear routing has a small-signal tangent")
        .expect("fixture has a process");
        assert_eq!(plan.processes[0].injections.len(), 1);
        assert!(!plan.primal_checks.is_empty());
    }

    #[test]
    fn dead_noise_control_flow_is_pruned_but_live_control_flow_fails_closed() {
        let dead = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module dead_noise_control(p, n);
    inout p, n; electrical p, n; real x, report;
    analog begin
        x = white_noise(1.0, "linear");
        I(p, n) <+ x;
        if (x > 0.0) report = 1.0; else report = 2.0;
    end
endmodule
"#,
            )
            .expect("dead-control fixture compiles");
        super::plan_grouped_noise(
            &dead,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect("dead report-only control flow is not circuit-observable")
        .expect("fixture has a grouped process");

        let live = crate::VerilogACompiler::default()
            .compile_canonical_ir(
                r#"
module live_noise_control(p, n);
    inout p, n; electrical p, n; real x;
    analog begin
        x = white_noise(1.0, "control");
        if (x > 0.0) I(p, n) <+ 1.0; else I(p, n) <+ 0.0;
    end
endmodule
"#,
            )
            .expect("live-control fixture compiles");
        let error = super::plan_grouped_noise(
            &live,
            super::PeriodicSites::none(),
            &crate::metrics::NoPipelineControl,
        )
        .expect_err("noise-dependent circuit control flow must fail closed");
        assert!(error.to_string().contains("control flow"), "{error}");
    }
}
