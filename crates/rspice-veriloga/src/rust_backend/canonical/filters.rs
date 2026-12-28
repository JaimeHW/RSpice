//! Plan generated filter storage from canonical call sites. The zero-site
//! route contributes no state, checkpoint lanes, shape records or stamp code.

use super::{
    CanonicalIrArtifact, CfgFunction, CfgValueKind, ExprId, HirExprKind, ModelPlan, RowIntegral,
    RowTarget, RustBackendError, operator_spelling, state_file::StateFileExtensions, unsupported,
};
use crate::canonical_ir::cfg::{CfgLaplaceTransfer, CfgZiPolynomial};
use crate::laplace::{StateSpaceFilter, laplace_roots_to_polynomial};
use crate::rust_backend::expr::format_f64;
use crate::zfilter::{ZiPolynomialLayout, ZiRuntimeLayout};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

pub(super) struct LaplaceSite {
    pub(super) operator: ExprId,
    pub(super) num: Vec<f64>,
    pub(super) den: Vec<f64>,
    pub(super) order: usize,
    pub(super) abstol: Option<f64>,
}

#[derive(Default)]
pub(super) struct FilterPlan {
    pub(super) laplace: Vec<LaplaceSite>,
    pub(super) zi: Vec<(ExprId, ZiRuntimeLayout)>,
    pub(super) delay: Vec<(ExprId, bool)>,
    sampled_delays: Vec<usize>,
    parameterized_samples: Vec<(usize, BTreeSet<usize>)>,
    pub(super) slew: Vec<ExprId>,
    pub(super) transition: Vec<(ExprId, Option<f64>)>,
    history_fields: HashMap<ExprId, &'static str>,
    pub(super) coupled_tolerances: Vec<(usize, f64)>,
    pub(super) slots: HashMap<ExprId, usize>,
}

impl FilterPlan {
    pub(super) fn build(
        artifact: &CanonicalIrArtifact,
        function: &CfgFunction,
    ) -> Result<Self, RustBackendError> {
        let mut plan = Self::default();
        for value in &function.values {
            if let CfgValueKind::Transition { operator, .. } = &value.kind
                && !plan.slots.contains_key(operator)
            {
                let tolerance = match &artifact.hir.expressions[usize::from(*operator)].kind {
                    HirExprKind::Call { args, .. } if args.len() > 4 => {
                        match artifact.hir.expressions[usize::from(args[4])].kind {
                            HirExprKind::Number { value, .. }
                                if value.is_finite() && value >= 0. =>
                            {
                                Some(value)
                            }
                            _ => {
                                return Err(unsupported(
                                    artifact,
                                    format!(
                                        "transition site {operator} needs a resolved nonnegative time tolerance"
                                    ),
                                ));
                            }
                        }
                    }
                    _ => None,
                };
                plan.slots.insert(*operator, plan.transition.len());
                plan.history_fields.insert(*operator, "transition");
                plan.transition.push((*operator, tolerance));
            }
            if let CfgValueKind::Slew { operator, .. } = &value.kind
                && !plan.slots.contains_key(operator)
            {
                plan.slots.insert(*operator, plan.slew.len());
                plan.history_fields.insert(*operator, "slew");
                plan.slew.push(*operator);
            }
            if let CfgValueKind::AbsDelay {
                operator,
                max_delay,
                ..
            } = &value.kind
                && !plan.slots.contains_key(operator)
            {
                plan.slots.insert(*operator, plan.delay.len());
                plan.history_fields.insert(*operator, "delay");
                plan.delay.push((*operator, max_delay.is_some()));
            }
            if let CfgValueKind::Zi {
                operator,
                numerator,
                denominator,
                direct_assignment,
                ..
            } = &value.kind
            {
                if plan.slots.contains_key(operator) {
                    continue;
                }
                let polynomial = |p: &CfgZiPolynomial| match p {
                    CfgZiPolynomial::Coefficients(values) => {
                        ZiPolynomialLayout::Coefficients { len: values.len() }
                    }
                    CfgZiPolynomial::Roots(values) => {
                        ZiPolynomialLayout::Roots { len: values.len() }
                    }
                };
                let slot = plan.zi.len();
                let layout = ZiRuntimeLayout {
                    filter_id: slot,
                    numerator: polynomial(numerator),
                    denominator: polynomial(denominator),
                    direct_assignment: *direct_assignment,
                };
                layout
                    .validate_operand_budget()
                    .map_err(|e| unsupported(artifact, format!("zi site {operator}: {e}")))?;
                plan.slots.insert(*operator, slot);
                plan.history_fields.insert(*operator, "zi");
                plan.zi.push((*operator, layout));
            }
            if let CfgValueKind::Laplace {
                operator, transfer, ..
            } = &value.kind
            {
                if plan.slots.contains_key(operator) {
                    continue;
                }
                let bad = |error| {
                    unsupported(
                        artifact,
                        format!(
                            "{} site {} requires a finite equilibrium for offline generation ({error}). Use a solver-coupled runtime for poles at the origin.",
                            operator_spelling(artifact, *operator, "laplace"),
                            usize::from(*operator)
                        ),
                    )
                };
                let (mut num, mut den) = match transfer {
                    CfgLaplaceTransfer::Coefficients {
                        numerator,
                        denominator,
                    } => (numerator.clone(), denominator.clone()),
                    CfgLaplaceTransfer::ZeroPole { zeros, poles } => (
                        laplace_roots_to_polynomial(zeros).map_err(bad)?,
                        laplace_roots_to_polynomial(poles).map_err(bad)?,
                    ),
                };
                // The CFG follows the language (ascending s), the shared
                // realization consumes descending powers.
                num.reverse();
                den.reverse();
                let filter = StateSpaceFilter::from_transfer_function(&num, &den).map_err(bad)?;
                filter.dc_output(1.0).map_err(bad)?;
                let order = filter.realization().map_err(bad)?.b.len();
                let abstol = match &artifact.hir.expressions[usize::from(*operator)].kind {
                    HirExprKind::Call { args, .. } if args.len() > 3 => {
                        match artifact.hir.expressions[usize::from(args[3])].kind {
                            HirExprKind::Number { value, .. }
                                if value.is_finite() && value > 0. =>
                            {
                                Some(value)
                            }
                            _ => {
                                return Err(unsupported(
                                    artifact,
                                    format!(
                                        "laplace site {operator} does not have a resolved positive output tolerance"
                                    ),
                                ));
                            }
                        }
                    }
                    _ => None,
                };
                plan.slots.insert(*operator, plan.laplace.len());
                plan.laplace.push(LaplaceSite {
                    operator: *operator,
                    num,
                    den,
                    order,
                    abstol,
                });
            }
        }
        if !plan.delay.is_empty() && (!plan.zi.is_empty() || !plan.transition.is_empty()) {
            plan.find_sampled_delays(function, artifact.hir.default_transition);
        }
        Ok(plan)
    }

    /// A delay fed by an instantaneous sample has a left limit at each
    /// sample time. Track the same distinction as the runtime landing
    /// analysis. A ramp or a continuous summand still needs interpolation.
    fn find_sampled_delays(&mut self, function: &CfgFunction, default_transition: f64) {
        use crate::canonical_ir::cfg::{CfgBinaryOp as Binary, CfgUnaryOp as Unary};
        use CfgValueKind as Kind;
        #[derive(Clone, PartialEq, Eq)]
        enum Hold {
            Fixed,
            // Every contributing filter must have zero transition time.
            Sampled(BTreeSet<usize>),
            Unknown,
        }
        use Hold::*;
        impl Hold {
            fn join(self, other: Self) -> Self {
                match (self, other) {
                    (Unknown, _) | (_, Unknown) => Unknown,
                    (Fixed, v) | (v, Fixed) => v,
                    (Sampled(mut a), Sampled(b)) => {
                        a.extend(b);
                        Sampled(a)
                    }
                }
            }
        }
        let mut hold = vec![Unknown; function.values.len()];
        let choices = super::frequency_scale::choices(function);
        let mut sampled = vec![Sampled(BTreeSet::new()); self.delay.len()];
        // Walk only timing operands. Both arms must prove zero, including
        // the default-time selector inserted around transition arguments.
        let zero = |root| {
            let mut parameters = BTreeSet::new();
            let mut pending = vec![root];
            let mut seen = BTreeSet::new();
            while let Some(id) = pending.pop() {
                if !seen.insert(id) {
                    continue;
                }
                match function.value(id).kind {
                    Kind::RealConstant(0.0) => {}
                    Kind::Parameter(parameter) => {
                        parameters.insert(usize::from(parameter));
                    }
                    Kind::BlockParameter if let Some(&(_, yes, no)) = choices.get(&id) => {
                        pending.extend([yes, no]);
                    }
                    Kind::Unary {
                        op: Unary::Neg | Unary::Abs,
                        input,
                    } => pending.push(input),
                    Kind::Binary {
                        op: Binary::Mul,
                        left,
                        right,
                    } => {
                        let constant = |id| matches!(function.value(id).kind, Kind::RealConstant(v) if v.is_finite());
                        if constant(left) {
                            pending.push(right);
                        } else if constant(right) {
                            pending.push(left);
                        } else {
                            return Unknown;
                        }
                    }
                    _ => return Unknown,
                }
            }
            Sampled(parameters)
        };
        for value in &function.values {
            let mode = |id| hold[usize::from(id)].clone();
            let output = match value.kind {
                Kind::RealConstant(_)
                | Kind::BooleanConstant(_)
                | Kind::Parameter(_)
                | Kind::ParameterGiven(_)
                | Kind::PortConnected(_)
                | Kind::EventState(_)
                | Kind::Temperature
                | Kind::ThermalVoltage
                | Kind::ThermalVoltagePerKelvin
                | Kind::Multiplicity
                | Kind::SimParamValue(_)
                | Kind::SimParamPresent(_) => Fixed,
                Kind::Zi {
                    direct_assignment: false,
                    transition,
                    ..
                } => zero(transition),
                Kind::Transition {
                    input,
                    timing: [delay, rise, fall],
                    ..
                } if default_transition == 0.0 && mode(delay) == Fixed => {
                    mode(input).join(zero(rise)).join(zero(fall))
                }
                Kind::Unary { input, .. } => mode(input),
                Kind::Binary { left, right, .. } => mode(left).join(mode(right)),
                // Joining sampled levels preserves their hold only when
                // the selector itself cannot move between samples.
                Kind::BlockParameter
                    if let Some(&(condition, yes, no)) = choices.get(&value.id) =>
                {
                    mode(condition).join(mode(yes)).join(mode(no))
                }
                Kind::AbsDelay {
                    operator,
                    input,
                    max_delay,
                    ..
                } => {
                    let slot = self.slots[&operator];
                    sampled[slot] = match mode(input) {
                        source @ Sampled(_) if max_delay.is_none() => {
                            sampled[slot].clone().join(source)
                        }
                        _ => Unknown,
                    };
                    Unknown
                }
                _ => Unknown,
            };
            hold[usize::from(value.id)] = output;
        }
        for (slot, held) in sampled.into_iter().enumerate() {
            if let Sampled(parameters) = held {
                if parameters.is_empty() {
                    self.sampled_delays.push(slot);
                } else {
                    self.parameterized_samples.push((slot, parameters));
                }
            }
        }
    }

    pub(super) fn active(&self) -> bool {
        !self.slots.is_empty()
    }

    pub(super) fn emit_frequency(&self, sites: &[ExprId]) -> String {
        sites
            .iter()
            .map(|id| match self.history_fields.get(id) {
                Some(field) => format!("&self.histories.{field}[{}]", self.slots[id]),
                None => format!("&self.generated_laplace[{}]", self.slots[id]),
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(super) fn resolve_coupled_tolerances(
        &mut self,
        artifact: &CanonicalIrArtifact,
        rows: &[RowIntegral],
        first_slot: usize,
    ) -> Result<(), RustBackendError> {
        for node in &artifact.hir.internal_nodes {
            let Some(abstol) = node.laplace_abstol else {
                continue;
            };
            let row=rows.iter().position(|r|match r.target {
                RowTarget::Node(id)=>artifact.mir.nodes.get(usize::from(id)).is_some_and(|n|n.name==node.name),
                _=>false,
            }).ok_or_else(||unsupported(artifact,format!("laplace output {} has an explicit tolerance but no private integrated row. Use the runtime backend for this realization.",node.name)))?;
            self.coupled_tolerances.push((first_slot + row, abstol));
        }
        Ok(())
    }

    fn emit_tolerances(&self, runtime: &str, out: &mut String) {
        let local = self.laplace.iter().any(|s| s.abstol.is_some());
        if !local && self.coupled_tolerances.is_empty() {
            return;
        }
        out.push_str(
            r#"
    /// Most restrictive explicit Laplace error bound for the candidate step.
    pub fn laplace_truncation_limit(&self, previous_dt:f64, reltol:f64) -> Option<f64> {
        if !self.ddt_coefficients.active { return None; }
        let mut limit = f64::INFINITY;
"#,
        );
        if local {
            out.push_str(r#"        for f in self.generated_laplace.iter() {
            if let Some(bound) = f.truncation_limit(self.ddt_coefficients,self.timestep,previous_dt,reltol) {
                limit = limit.min(bound);
            }
        }
"#);
        }
        if !self.coupled_tolerances.is_empty() {
            let controls = self
                .coupled_tolerances
                .iter()
                .map(|(slot, abstol)| format!("({slot}usize,{})", format_f64(*abstol)))
                .collect::<Vec<_>>()
                .join(",");
            writeln!(out,r#"        let s = &self.stamp_state;
        for (k,abstol) in [{controls}] {{
            if !s.ddt_initialized[k] || !s.ddt_candidate_valid[k] {{ continue; }}
            let state = {runtime}::laplace::LaplaceOutputState {{
                weight:1.0, current:s.ddt_current[k], previous:s.ddt_previous[k], older:s.ddt_older[k],
                slope:s.ddt_derivative_current[k], previous_slope:s.ddt_derivative_previous[k],
            }};
            if let Some(bound) = {runtime}::laplace::StateSpaceFilter::output_truncation_limit(self.ddt_coefficients,self.timestep,previous_dt,reltol,abstol,std::iter::once(state)) {{
                limit = limit.min(bound);
            }}
        }}"#).unwrap();
        }
        out.push_str("        limit.is_finite().then_some(limit)\n    }\n");
    }

    pub(super) fn uses_histories(&self) -> bool {
        !self.history_fields.is_empty()
    }
    fn extend_histories(
        &self,
        artifact: &CanonicalIrArtifact,
        runtime: &str,
        ext: &mut StateFileExtensions,
    ) {
        if !self.uses_histories() {
            return;
        }
        ext.uses_histories = true;
        writeln!(
            ext.instance_fields,
            "    pub(crate) histories:{runtime}::histories::GeneratedHistories,"
        )
        .unwrap();
        ext.clone_fields
            .push_str("            histories:self.histories.clone(),\n");
        let digest =
            blake3::hash(format!("{}:{}", artifact.hir_digest, artifact.mir_digest).as_bytes());
        let identity: Vec<_> = digest
            .as_bytes()
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        writeln!(
            ext.new_initializers,
            "            histories:{runtime}::histories::GeneratedHistories::new({identity:?},&["
        )
        .unwrap();
        let polynomial = |p: ZiPolynomialLayout| {
            format!(
                "{runtime}::zfilter::ZiPolynomialLayout::{} {{len:{}}}",
                if p.is_roots() {
                    "Roots"
                } else {
                    "Coefficients"
                },
                p.definition_len()
            )
        };
        for (_, layout) in &self.zi {
            writeln!(ext.new_initializers,"                {runtime}::zfilter::ZiRuntimeLayout {{ filter_id:{}, numerator:{},denominator:{},direct_assignment:{} }},",layout.filter_id,polynomial(layout.numerator),polynomial(layout.denominator),layout.direct_assignment).unwrap();
        }
        ext.new_initializers.push_str("            ])?");
        if !self.delay.is_empty() {
            let bounded = self.delay.iter().map(|(_, flag)| *flag).collect::<Vec<_>>();
            write!(ext.new_initializers, ".with_delay(&{bounded:?})").unwrap();
            if !self.sampled_delays.is_empty() {
                write!(
                    ext.new_initializers,
                    ".with_sampled_delay_inputs(&{:?})?",
                    self.sampled_delays
                )
                .unwrap();
            }
            writeln!(ext.impl_methods,r#"    /// Accepted-event hooks in canonical transport site order.
    pub fn delay_sites(&mut self)->&mut [{runtime}::transport_delay::GeneratedDelay] {{ &mut self.histories.delay }}"#).unwrap();
        }
        if !self.slew.is_empty() {
            write!(ext.new_initializers, ".with_slew({})", self.slew.len()).unwrap();
        }
        if !self.transition.is_empty() {
            write!(
                ext.new_initializers,
                ".with_transition(&{:?})?",
                self.transition
                    .iter()
                    .map(|&(_, tolerance)| tolerance)
                    .collect::<Vec<_>>()
            )
            .unwrap();
            ext.impl_methods.push_str(r#"    /// Date a discrete input change at its accepted step, or clear its origin.
    pub fn set_transition_input_step_origin(&mut self,origin:Option<f64>)->Result<(),String>{self.histories.set_transition_input_step_origin(origin)}
    /// If a trial crossed this corner too far, retry at the returned time.
    pub fn transition_corner_refinement_time(&self)->Option<f64>{self.histories.transition_corner_refinement_time()}
"#);
        }
        if !self.slew.is_empty() || !self.transition.is_empty() {
            ext.promote_operating_point
                .push_str("        self.histories.promote_operating_point();\n");
        }
        ext.new_initializers.push_str(",\n");
        ext.set_parameter_hook.push_str("self.histories.reset();\n");
        if !self.parameterized_samples.is_empty() {
            ext.after_new
                .push_str("        instance.bind_sampled_delays();\n");
            ext.set_parameter_hook
                .push_str("self.bind_sampled_delays();\n");
            ext.impl_methods
                .push_str("    fn bind_sampled_delays(&mut self) {\n");
            for (slot, parameters) in &self.parameterized_samples {
                let test = parameters
                    .iter()
                    .map(|p| format!("self.params.values[{p}] == 0.0"))
                    .collect::<Vec<_>>()
                    .join(" && ");
                writeln!(
                    ext.impl_methods,
                    "        self.histories.delay[{slot}].configure_sampled_input({test});"
                )
                .unwrap();
            }
            ext.impl_methods.push_str("    }\n");
        }
        ext.set_multiplicity_hook
            .push_str("self.histories.reset();\n");
        ext.validate_advance_state
            .push_str("        self.histories.validate_commit(self.time)?;\n");
        ext.apply_advance_state
            .push_str("        self.histories.commit(self.time);\n");
        ext.normalize_candidates
            .push_str("        self.histories.begin_evaluation();\n");
        ext.validate_checkpoint_ready
            .push_str("        self.histories.validate_checkpoint_ready()?;\n");
        if !self.zi.is_empty() {
            ext.impl_methods.push_str("    /// Declare the solver's minimum step for coincident sample edges.\n    pub fn set_analog_step_floor(&mut self,floor:f64){for site in &mut self.histories.zi {site.set_analog_step_floor(floor);}}\n");
        }
        ext.impl_methods.push_str("    /// The upcoming sample or transition corner. The host must land on this time.\n    pub fn next_filter_event_time(&self,time:f64)->Result<Option<f64>,String>{self.histories.next_event_time(time)}\n");
    }

    pub(super) fn extend(
        &self,
        artifact: &CanonicalIrArtifact,
        runtime: &str,
        ext: &mut StateFileExtensions,
    ) {
        ext.reusable_rollback = self.active();
        self.extend_histories(artifact, runtime, ext);
        self.emit_tolerances(runtime, &mut ext.impl_methods);
        if self.laplace.is_empty() {
            return;
        }
        ext.has_laplace = true;
        let n = self.laplace.len();
        let orders = self.laplace.iter().map(|s| s.order).sum::<usize>();
        let width = 2
            + n * 6
            + orders * 3
            + self
                .laplace
                .iter()
                .map(|s| s.num.len() + s.den.len())
                .sum::<usize>();
        writeln!(
            ext.instance_fields,
            "    pub(crate) generated_laplace: Box<[{runtime}::laplace::GeneratedLaplace]>,"
        )
        .unwrap();
        ext.clone_fields
            .push_str("            generated_laplace: self.generated_laplace.clone(),\n");
        ext.new_initializers
            .push_str("            generated_laplace: vec![\n");
        let array = |xs: &[f64]| {
            xs.iter()
                .copied()
                .map(format_f64)
                .collect::<Vec<_>>()
                .join(",")
        };
        for (slot, site) in self.laplace.iter().enumerate() {
            writeln!(
                ext.new_initializers,
                "                {runtime}::laplace::GeneratedLaplace::new({slot},&[{}],&[{}])?{},",
                array(&site.num),
                array(&site.den),
                site.abstol
                    .map(|x| format!(".with_abstol({})", format_f64(x)))
                    .unwrap_or_default()
            )
            .unwrap();
        }
        ext.new_initializers
            .push_str("            ].into_boxed_slice(),\n");
        ext.reset_analysis_state
            .push_str("        for f in self.generated_laplace.iter_mut() { f.reset(); }\n");
        ext.validate_advance_state
            .push_str("        for f in self.generated_laplace.iter() { f.validate_commit()?; }\n");
        ext.apply_advance_state
            .push_str("        for f in self.generated_laplace.iter_mut() { f.commit(); }\n");
        ext.promote_operating_point.push_str("        for f in self.generated_laplace.iter_mut() { f.promote_operating_point_candidate(); }\n");
        ext.normalize_candidates.push_str(
            "        for f in self.generated_laplace.iter_mut() { f.begin_evaluation(); }\n",
        );
        ext.rollback_value_count += orders * 5;
        ext.rollback_flag_count += n * 2;
        ext.rollback_capture_flags.push_str("        for f in self.generated_laplace.iter() { f.capture_rollback(&mut values,&mut flags); }\n");
        ext.rollback_restore_fields.push_str("        for f in self.generated_laplace.iter_mut() { f.restore_rollback(&mut rollback_values,&mut rollback_flags); }\n");
        ext.validate_checkpoint_ready.push_str(
            "        for f in self.generated_laplace.iter() { f.validate_checkpoint_ready()?; }\n",
        );
        let start = ModelPlan::event_checkpoint_index(ext.persistent_event_lane_count);
        ext.persistent_event_lane_count += width;
        writeln!(ext.checkpoint_event_capture,"        event_variables.extend([1.0,{n}.0]);\n        for f in self.generated_laplace.iter() {{ f.write_accepted(&mut event_variables); }}").unwrap();
        let prefix =
            format!("        let mut lp_lanes=&state.event_variables[{start}..{start}+{width}];\n");
        ext.checkpoint_event_validate.push_str(&prefix);
        writeln!(ext.checkpoint_event_validate,"        if lp_lanes[..2] != [1.0,{n}.0] {{ return Err(\"incompatible generated laplace history version or count\".into()); }}").unwrap();
        ext.checkpoint_event_validate.push_str("        lp_lanes=&lp_lanes[2..];\n        for f in self.generated_laplace.iter() { f.check_accepted(&mut lp_lanes)?; }\n");
        ext.checkpoint_event_restore.push_str(&prefix);
        ext.checkpoint_event_restore.push_str("        lp_lanes=&lp_lanes[2..];\n        for f in self.generated_laplace.iter_mut() { f.restore_accepted(&mut lp_lanes)?; }\n");
    }
}
