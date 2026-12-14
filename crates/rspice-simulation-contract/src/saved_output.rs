//! Saved-output records, and the field validators the project model shares.
//!
//! A saved output is a name, an expression in the calculator's language, the
//! analyses it applies to, whether it plots and what of it is saved. Its kind
//! is read from its expression, never chosen. Shared lexical validation comes
//! from `rspice-vocabulary`, independently of a live project workspace.

use rspice_vocabulary::text_validation::{validate_bounded_text, validate_parameter_name};
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use rspice_results::calculator::domain::{ExpressionDomain, WaveformDomain};
use rspice_results::calculator::parser::Parser;
use rspice_vocabulary::product::{AnalysisInstanceId, ObjectRevision, SavedOutputId};

pub use crate::output_policy::OutputSelectionMode;

use rspice_results::saved_output::parse_probe_target;
pub use rspice_results::saved_output::{
    ComplexExpressionPolicy, SavedOutputDisplayIntent, SavedOutputKind, device_current_probe,
    device_trace_probe, raw_probe_unit, saved_output_references, validate_raw_probe,
};

/// Authored authority for a saved output. Probe-owned rows remain in the plan
/// so undo can restore their exact identity, but execution includes them only
/// while an enabled schematic marker still references that identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SavedOutputOrigin {
    #[default]
    Plan,
    SchematicProbe,
    /// A bounded node selection synthesized for the prepared run.
    Automatic,
}

/// The analyses an output applies to: every analysis of the test that can
/// give it a value, or a chosen set of them, any number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedOutputCompatibility {
    #[default]
    AllCompatibleAnalyses,
    Chosen {
        analyses: Vec<AnalysisInstanceId>,
    },
}

impl SavedOutputCompatibility {
    /// The output applies to `analysis` alone.
    #[must_use]
    pub fn only(analysis: AnalysisInstanceId) -> Self {
        Self::Chosen {
            analyses: vec![analysis],
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::AllCompatibleAnalyses => "All compatible analyses",
            Self::Chosen { analyses } if analyses.len() == 1 => "Selected analysis only",
            Self::Chosen { .. } => "Chosen analyses",
        }
    }

    /// Whether `analysis` is one the output was chosen for; `false` for an
    /// output that applies to every compatible analysis.
    #[must_use]
    pub fn chooses(&self, analysis: AnalysisInstanceId) -> bool {
        matches!(self, Self::Chosen { analyses } if analyses.contains(&analysis))
    }
}

/// One output of a test, owned by its plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOutput {
    pub id: SavedOutputId,
    #[serde(default)]
    pub revision: ObjectRevision,
    #[serde(default)]
    pub origin: SavedOutputOrigin,
    #[serde(default)]
    pub display_intent: SavedOutputDisplayIntent,
    pub name: String,
    pub source_expression: String,
    #[serde(
        default,
        skip_serializing_if = "ComplexExpressionPolicy::reads_magnitudes"
    )]
    pub complex_policy: ComplexExpressionPolicy,
    pub compatible_analyses: SavedOutputCompatibility,
    /// Stored at every point the analysis keeps, or, unticked, left as a
    /// recipe the run's retained data evaluates on demand.
    #[serde(default = "saved_at_every_point")]
    pub save: bool,
}

const fn saved_at_every_point() -> bool {
    true
}

impl SavedOutput {
    pub fn new(
        name: impl Into<String>,
        source_expression: impl Into<String>,
        compatible_analyses: SavedOutputCompatibility,
    ) -> Result<Self, String> {
        let output = Self {
            id: SavedOutputId::new(),
            revision: ObjectRevision::INITIAL,
            origin: SavedOutputOrigin::Plan,
            display_intent: SavedOutputDisplayIntent::Plot,
            name: name.into(),
            source_expression: source_expression.into(),
            complex_policy: ComplexExpressionPolicy::Rectangular,
            compatible_analyses,
            save: true,
        };
        output.validate()?;
        Ok(output)
    }

    /// What the output is, read from its expression.
    #[must_use]
    pub fn kind(&self) -> SavedOutputKind {
        SavedOutputKind::of_expression(&self.source_expression)
    }

    /// What the output's expression needs of an analysis to be read from it:
    /// `bandwidth(V(out)/V(in))` a frequency sweep, `rise(V(out))` a time
    /// axis, anything without a measurement nothing. An analysis that does
    /// not hold it gives the output no value: the output does not apply
    /// there.
    #[must_use]
    pub fn expression_domain(&self) -> ExpressionDomain {
        expression_domain(self.kind(), &self.source_expression)
    }

    /// The unit the output's value reads in, from its expression alone: `Hz`
    /// for `bandwidth(V(out)/V(in))`, `V` for `V(out)` or `max(V(out))`, `s`
    /// for a rise time; empty for a ratio, a plain number, or where nothing
    /// states one.
    #[must_use]
    pub fn value_unit(&self) -> String {
        value_unit(
            self.kind(),
            &self.source_expression,
            self.expression_domain(),
        )
    }

    /// How a complex signal reads in the output: as the output says for an
    /// expression, and as the probe's own magnitude for every other kind.
    #[must_use]
    pub fn complex_policy_in_effect(&self) -> ComplexExpressionPolicy {
        if self.kind() == SavedOutputKind::DerivedExpression {
            self.complex_policy
        } else {
            ComplexExpressionPolicy::Magnitude
        }
    }

    #[must_use]
    pub fn with_origin(mut self, origin: SavedOutputOrigin) -> Self {
        self.origin = origin;
        self
    }

    #[must_use]
    pub fn with_display_intent(mut self, display_intent: SavedOutputDisplayIntent) -> Self {
        self.display_intent = display_intent;
        self
    }

    /// The output stored at every point, or left to be evaluated on demand.
    #[must_use]
    pub fn with_save(mut self, save: bool) -> Self {
        self.save = save;
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_bounded_text("name", &self.name, 256, false)?;
        validate_bounded_text(
            "source or expression",
            &self.source_expression,
            8_192,
            false,
        )?;
        validate_saved_output_expression(self.kind(), &self.source_expression)
    }

    /// Unit preview derived from the output schema without inspecting a
    /// mutable result dataset. Derived expressions remain explicit until the
    /// calculator's dimensional resolver evaluates their dependencies.
    pub fn inferred_unit(&self) -> &'static str {
        match self.kind() {
            SavedOutputKind::RawVoltageOrCurrent => match raw_probe_unit(&self.source_expression) {
                Some("V") => "volts",
                Some("A") => "amperes",
                None if device_trace_probe(&self.source_expression).is_some() => {
                    "from device quantity"
                }
                _ => "invalid probe",
            },
            SavedOutputKind::DerivedExpression => "resolved from expression",
            SavedOutputKind::DeviceOperatingPointQuantity => "from device quantity",
            SavedOutputKind::NoiseContributor => "V²/Hz or A²/Hz",
            SavedOutputKind::RfPortQuantity => "dimensionless",
        }
    }

    pub const fn status_label(&self) -> &'static str {
        if self.save {
            "every point"
        } else {
            "on demand"
        }
    }

    pub fn cloned_for_new_plan(
        &self,
        analysis_identity_map: &HashMap<AnalysisInstanceId, AnalysisInstanceId>,
    ) -> Result<Self, AnalysisInstanceId> {
        let mut cloned = self.clone();
        cloned.id = SavedOutputId::new();
        cloned.revision = ObjectRevision::INITIAL;
        if let SavedOutputCompatibility::Chosen { analyses } = &mut cloned.compatible_analyses {
            for analysis_id in analyses {
                *analysis_id = analysis_identity_map
                    .get(analysis_id)
                    .copied()
                    .ok_or(*analysis_id)?;
            }
        }
        Ok(cloned)
    }
}

fn validate_saved_output_expression(kind: SavedOutputKind, expression: &str) -> Result<(), String> {
    let expression = expression.trim();
    match kind {
        SavedOutputKind::RawVoltageOrCurrent => validate_raw_probe(expression),
        SavedOutputKind::DerivedExpression => parse_calculator_expression(expression),
        SavedOutputKind::DeviceOperatingPointQuantity => validate_device_op_probe(expression),
        // An expression reads as either only when it is written as one.
        SavedOutputKind::NoiseContributor | SavedOutputKind::RfPortQuantity => Ok(()),
    }
}

/// The axis an output's expression needs of the analyses it is read from:
/// any, for a probe or an expression without a measurement.
fn expression_domain(kind: SavedOutputKind, expression: &str) -> ExpressionDomain {
    if kind != SavedOutputKind::DerivedExpression {
        return ExpressionDomain::Any;
    }
    Parser::new(expression.trim(), crate::spice_value::parse_spice_literal)
        .try_parse()
        .map_or(ExpressionDomain::Any, |parsed| {
            ExpressionDomain::of(&parsed)
        })
}

/// What [`SavedOutput::value_unit`] reads: a voltage in volts and a current
/// in amperes, over the axis the expression's measurements read.
fn value_unit(kind: SavedOutputKind, expression: &str, domain: ExpressionDomain) -> String {
    struct Units(&'static str);
    impl rspice_results::calculator::evaluator::UnitContext for Units {
        fn signal_unit(&self, signal: &str, _dataset: Option<&str>) -> Option<String> {
            let quantity = signal.split('(').next()?.trim();
            if quantity.eq_ignore_ascii_case("V") {
                Some("V".to_owned())
            } else if quantity.eq_ignore_ascii_case("I") {
                Some("A".to_owned())
            } else {
                None
            }
        }

        fn x_unit(&self) -> String {
            self.0.to_owned()
        }
    }
    if !matches!(
        kind,
        SavedOutputKind::RawVoltageOrCurrent | SavedOutputKind::DerivedExpression
    ) {
        return String::new();
    }
    let axis = match domain {
        ExpressionDomain::Only(WaveformDomain::Frequency) => "Hz",
        ExpressionDomain::Only(WaveformDomain::Time) => "s",
        ExpressionDomain::Any | ExpressionDomain::Both => "",
    };
    Parser::new(expression.trim(), crate::spice_value::parse_spice_literal)
        .try_parse()
        .ok()
        .and_then(|parsed| {
            rspice_results::calculator::evaluator::infer_unit(&parsed, &Units(axis)).ok()
        })
        .map(|unit| unit.label())
        .unwrap_or_default()
}

fn parse_calculator_expression(expression: &str) -> Result<(), String> {
    Parser::new(expression, crate::spice_value::parse_spice_literal)
        .try_parse()
        .map(|_| ())
        .map_err(|error| format!("expression is invalid: {error}"))
}

fn validate_device_op_probe(expression: &str) -> Result<(), String> {
    let Some(body) = expression.strip_prefix('@') else {
        return Err("device operating-point quantity must use @device[quantity] syntax".to_owned());
    };
    let Some(open) = body.find('[') else {
        return Err("device operating-point quantity must use @device[quantity] syntax".to_owned());
    };
    if !body.ends_with(']') {
        return Err("device operating-point quantity has an unterminated quantity".to_owned());
    }
    parse_probe_target(&body[..open])?;
    validate_parameter_name(&body[open + 1..body.len() - 1])
        .map_err(|error| format!("device quantity is invalid: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complex_policy_keeps_its_wire_format() {
        let mut derived = raw_output("V(out)*2").unwrap();
        derived.complex_policy = ComplexExpressionPolicy::Magnitude;
        let mut json = serde_json::to_value(&derived).unwrap();
        assert!(json.get("complex_policy").is_none());
        let first: SavedOutput = serde_json::from_value(json.clone()).unwrap();
        assert!(first.complex_policy.reads_magnitudes());
        assert!(
            serde_json::to_value(&first)
                .unwrap()
                .get("complex_policy")
                .is_none()
        );
        json["complex_policy"] = "rectangular".into();
        let current: SavedOutput = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(current.complex_policy, ComplexExpressionPolicy::Rectangular);
        for invalid in [serde_json::Value::Null, "future_interpretation".into()] {
            json["complex_policy"] = invalid;
            assert!(serde_json::from_value::<SavedOutput>(json.clone()).is_err());
        }
    }

    fn raw_output(expression: &str) -> Result<SavedOutput, String> {
        SavedOutput::new(
            "probe",
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
    }

    #[test]
    fn raw_probes_take_every_scope_spelling_and_no_empty_segment() {
        for expression in [
            "V(out)",
            "V(vdd$)",
            "V(/X1/n)",
            "V(x1.n)",
            "V(x1:n)",
            "V(/X1/a, /X1/b)",
            "I(x1.r1)",
        ] {
            assert!(
                raw_output(expression).is_ok(),
                "{expression} must be accepted"
            );
        }
        for expression in ["V(/X1/)", "V(//n)", "V()", "V(a b)", "V(/X1/x2.n)"] {
            assert!(
                validate_saved_output_expression(SavedOutputKind::RawVoltageOrCurrent, expression)
                    .is_err(),
                "{expression} must be rejected"
            );
        }
    }

    #[test]
    fn every_spelling_of_one_target_resolves_to_the_same_canonical_path() {
        for spelling in ["/x1/n", "x1.n", "x1:n"] {
            let target = parse_probe_target(spelling).expect("probe spelling resolves");
            assert_eq!(target.to_string(), "/x1/n", "{spelling}");
            assert_eq!(
                target.engine_name().expect("engine name"),
                "x1.n",
                "{spelling}"
            );
        }
        assert_eq!(
            parse_probe_target("out").expect("root probe").to_string(),
            "out",
            "a probe at the design root is named by its leaf alone"
        );
    }

    #[test]
    fn device_and_noise_probes_read_the_same_scopes_as_a_raw_probe() {
        for expression in ["@x1.m1[gm]", "@/X1/M1[gm]", "@m1[id]"] {
            assert_eq!(
                validate_saved_output_expression(
                    SavedOutputKind::DeviceOperatingPointQuantity,
                    expression
                ),
                Ok(()),
                "{expression}"
            );
        }
        for expression in ["@[gm]", "@x1.m1[]", "@//m1[gm]", "@x1.m1"] {
            assert!(
                validate_saved_output_expression(
                    SavedOutputKind::DeviceOperatingPointQuantity,
                    expression
                )
                .is_err(),
                "{expression} must be rejected"
            );
        }
        for expression in ["noise(x1.rload)", "noise(/X1/Rload)"] {
            let output = raw_output(expression).expect("a noise contributor");
            assert_eq!(
                output.kind(),
                SavedOutputKind::NoiseContributor,
                "{expression}"
            );
        }
    }

    #[test]
    fn loading_a_project_keeps_the_expression_the_project_stored() {
        let stored = r#"{
            "id": "6f1c2a4e-3b7d-4c59-9e21-8a0f5d3b7c11",
            "name": "probe",
            "source_expression": "V(x1.n)",
            "compatible_analyses": { "kind": "all_compatible_analyses" }
        }"#;
        let output: SavedOutput = serde_json::from_str(stored).expect("a stored output loads");
        assert_eq!(
            output.source_expression, "V(x1.n)",
            "a read resolves the target; it does not rewrite what the project persisted"
        );
        assert_eq!(output.validate(), Ok(()));
    }

    /// An output's value reads in the unit its expression measures, which a
    /// limit on it takes: a bandwidth in hertz, a peak voltage in volts, a
    /// rise time in seconds, a ratio in nothing.
    #[test]
    fn an_output_value_reads_in_the_unit_its_expression_measures() {
        for (expression, unit) in [
            ("bandwidth(V(out)/V(in))", "Hz"),
            ("max(V(out))", "V"),
            ("rise(V(out), 10, 90)", "s"),
            ("V(out)", "V"),
            ("I(V1)", "A"),
            ("V(out)/V(in)", ""),
        ] {
            let output = SavedOutput::new(
                "value",
                expression,
                SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("a valid output");
            assert_eq!(output.value_unit(), unit, "{expression}");
        }
    }
}
