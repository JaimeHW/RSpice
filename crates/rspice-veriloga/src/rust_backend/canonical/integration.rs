//! Sparse derivative / integral controls, indexed by the same executed
//! operator slot the model's ABI reports even when storage is split by kind.

use super::*;
use crate::canonical_ir::{CanonicalStateLayout, CanonicalStateOperator};

#[derive(Clone, Debug)]
pub(super) struct Site {
    pub(super) operator: ExprId,
    pub(super) kind: CanonicalStateOperator,
    pub(super) slot: usize,
    pub(super) reset: Option<ValueId>,
    local: usize,
    tolerance: ExprId,
}

pub(super) fn sites(
    artifact: &CanonicalIrArtifact,
    cfg: &CfgModel,
    rates: &HashMap<ExprId, usize>,
    integrals: &HashMap<ExprId, usize>,
    phases: &HashMap<ExprId, usize>,
) -> Result<Vec<Site>, RustBackendError> {
    let hir = &artifact.hir;
    if hir.integration_tolerances.is_empty() {
        return Ok(Vec::new());
    }
    let layout = CanonicalStateLayout::from_hir(hir);
    let names: Vec<_> = hir.variables.iter().map(|var| var.name.clone()).collect();
    let mut result = Vec::new();
    for (&operator, &local) in rates.iter().chain(integrals).chain(phases) {
        let executed = hir
            .executed_correspondence
            .executed(operator)
            .unwrap_or(operator);
        let Some(tolerance) = hir.integration_tolerances.get(&executed) else {
            continue;
        };
        let site = layout.site(executed).ok_or_else(|| {
            unsupported(
                artifact,
                format!("integration tolerance at {operator} has no executed state"),
            )
        })?;
        let reset = if site.kind == CanonicalStateOperator::Idt
            && let HirExprKind::Call { args, .. } = &hir.expressions[usize::from(operator)].kind
            && let Some(ic) = args.get(1)
            && let HirExprKind::Identifier { name } = &hir.expressions[usize::from(*ic)].kind
            && let Some(index) = names.iter().position(|n| n == name)
            && let Some([_, reset, _]) = crate::semantic::integral_temporaries(&names, index + 3)
        {
            Some(*cfg.observation_roots.get(reset).ok_or_else(|| {
                unsupported(artifact, "a controlled integral has no reset observation")
            })?)
        } else {
            None
        };
        result.push(Site {
            operator,
            kind: site.kind,
            slot: site.slot as usize,
            local,
            tolerance: tolerance.id,
            reset,
        });
    }
    result.sort_unstable_by_key(|site| site.slot);
    let expected = layout
        .sites()
        .iter()
        .filter(|site| hir.integration_tolerances.contains_key(&site.operator))
        .count();
    if result.len() != expected || result.windows(2).any(|pair| pair[0].slot == pair[1].slot) {
        return Err(unsupported(
            artifact,
            "integration tolerance has no unique generated state slot",
        ));
    }
    Ok(result)
}

impl ModelPlan {
    pub(super) fn add_integration_controls(
        &self,
        ext: &mut state_file::StateFileExtensions,
        options: &RustTranspileOptions,
    ) {
        let count = self.integration_sites.len();
        if count == 0 {
            return;
        }
        let runtime = &options.runtime_path;
        ext.integration_abstols
            .extend(self.integration_sites.iter().map(|site| site.tolerance));
        writeln!(ext.instance_fields, "    integration_abstols: Box<[f64; {count}]>,\n    integration_history: Box<[{runtime}::IntegrationHistory]>,").unwrap();
        ext.clone_fields.push_str("            integration_abstols: self.integration_abstols.clone(),\n            integration_history: self.integration_history.clone(),\n");
        writeln!(ext.new_initializers, "            integration_abstols: boxed_zero_f64_array(),\n            integration_history: vec![{runtime}::IntegrationHistory::default(); {count}].into_boxed_slice(),").unwrap();
        ext.reset_analysis_state
            .push_str("        self.integration_history.fill(Default::default());\n");
        let resets = self.integration_reset_positions.len();
        if resets > 0 {
            writeln!(
                ext.instance_fields,
                "    pub(crate) integration_reset: [bool; {resets}],"
            )
            .unwrap();
            ext.clone_fields
                .push_str("            integration_reset: self.integration_reset,\n");
            writeln!(
                ext.new_initializers,
                "            integration_reset: [false; {resets}],"
            )
            .unwrap();
            ext.reset_analysis_state
                .push_str("        self.integration_reset.fill(false);\n");
            ext.rollback_flag_count += resets;
            ext.rollback_capture_flags
                .push_str("        flags.extend_from_slice(&self.integration_reset);\n");
            writeln!(ext.rollback_restore_fields,"        let (resets, remaining) = rollback_flags.split_at({resets});\n        self.integration_reset.copy_from_slice(resets);\n        rollback_flags = remaining;").unwrap();
        }
        let width = 3 * count;
        let start = Self::event_checkpoint_index(ext.persistent_event_lane_count);
        let end = Self::event_checkpoint_index(ext.persistent_event_lane_count + width);
        ext.persistent_event_lane_count += width;
        ext.rollback_value_count += width;
        for (body, output) in [
            (&mut ext.rollback_capture_values, "values"),
            (&mut ext.checkpoint_event_capture, "event_variables"),
        ] {
            writeln!(body,"        for sample in &*self.integration_history {{ {output}.extend_from_slice(&[sample.previous_dt, sample.older_dt, sample.sample]); }}").unwrap();
        }
        let history = format!(
            "{runtime}::IntegrationHistory {{ previous_dt: lane[0], older_dt: lane[1], sample: lane[2] }}"
        );
        writeln!(ext.rollback_restore_fields,"        let (history, remaining) = rollback_values.split_at({width});\n        for (entry, lane) in self.integration_history.iter_mut().zip(history.chunks_exact(3)) {{ *entry = {history}; }}\n        rollback_values = remaining;").unwrap();
        let lanes = format!("state.event_variables[{start}..{end}].chunks_exact(3)");
        writeln!(ext.checkpoint_event_validate,"        if {lanes}.any(|lane| !({history}).valid()) {{ return Err(\"invalid integration tolerance history\".into()); }}").unwrap();
        writeln!(ext.checkpoint_event_restore,"        for (entry, lane) in self.integration_history.iter_mut().zip({lanes}) {{ *entry = {history}; }}").unwrap();

        let methods = &mut ext.impl_methods;
        writeln!(methods,r#"    fn integration_sample(&self, index: usize) -> Option<{runtime}::IntegrationSample> {{
        use {runtime}::IntegrationSample;
        let s = &self.stamp_state;
        let _ = s;
        match index {{"#).unwrap();
        let mut reset = 0;
        for (idx, site) in self.integration_sites.iter().enumerate() {
            let slot = site.local;
            let expression = match site.kind {
                CanonicalStateOperator::Ddt => format!(
                    "(s.ddt_initialized[{slot}] && s.ddt_candidate_valid[{slot}]).then(|| IntegrationSample::Derivative([s.ddt_current[{slot}],s.ddt_previous[{slot}],s.ddt_older[{slot}]]))"
                ),
                CanonicalStateOperator::Idt => {
                    let (kind, enabled) = if site.reset.is_some() {
                        let test = format!(" && !self.integration_reset[{reset}]");
                        reset += 1;
                        ("Resettable", test)
                    } else {
                        ("Integral", String::new())
                    };
                    format!(
                        "(s.idt_initialized[{slot}] && s.idt_candidate_valid[{slot}]{enabled}).then(|| IntegrationSample::{kind}([s.idt_input_current[{slot}],s.idt_input_previous[{slot}]]))"
                    )
                }
                CanonicalStateOperator::IdtMod => format!(
                    "self.idtmod_state[{slot}].trial_input_pair().map(IntegrationSample::Integral)"
                ),
                _ => unreachable!("validated integration control"),
            };
            writeln!(methods, "            {idx} => {expression},").unwrap();
        }
        methods.push_str("            _ => None,\n        }\n    }\n");
        writeln!(methods,"    pub fn integration_truncation_limit(&self) -> Option<{runtime}::IntegrationBound> {{\n        if self.discontinuity_rising() {{ return None; }}\n        const SITES: &[(&str,usize)] = &[").unwrap();
        for site in &self.integration_sites {
            writeln!(
                methods,
                "            ({:?},{}),",
                site.kind.name(),
                site.slot
            )
            .unwrap();
        }
        writeln!(methods,r#"        ];
        SITES.iter().enumerate().filter_map(|(index, &(operator, slot))| {{
            let tolerance = self.integration_abstols[index];
            let estimate = self.integration_history[index].estimate(self.integration_sample(index)?, self.ddt_coefficients, self.timestep, tolerance)?;
            Some({runtime}::IntegrationBound {{ slot, operator, tolerance, estimate }})
        }}).min_by(|a,b| a.estimate.limit.total_cmp(&b.estimate.limit))
    }}
    fn accept_integration_controls(&mut self) {{
        let restart = self.discontinuity_rising() || self.timestep <= 0.0;
        for index in 0..{count} {{
            let sample = if restart {{ None }} else {{ self.integration_sample(index) }};
            self.integration_history[index].accept_sample(sample,self.timestep);
        }}
    }}"#).unwrap();
    }
}
