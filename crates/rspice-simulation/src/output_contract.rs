//! Immutable saved-output contracts compiled against exact analysis identities.

use crate::execution_identity::analysis_kind_tag;
use rspice_results::saved_output::{
    SavedOutputDisplayIntent, SavedOutputKind, SavedOutputMaterializationStatus, SavedOutputReceipt,
};
use rspice_simulation_contract::analysis_run_type::AnalysisRunType;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};
use rspice_vocabulary::canonical::content_digest;
use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, ObjectRevision, SavedOutputId,
};
use std::sync::Arc;

mod bindings;
pub mod engine_saves;
pub mod kept_blocks;
pub mod materialization;
mod preflight;
pub(crate) use preflight::fixed_point_count;
pub mod save_census;
pub mod selection;
pub use bindings::SourceCandidate;
pub use materialization::apply_saved_output_policy;
pub use preflight::{
    SavedOutputPreflightReport, SavedOutputSemanticStatus, SavedOutputStorageEstimate,
    analysis_point_count, analysis_point_count_with_profile, preflight_saved_output,
    preflight_saved_output_with_profile, retained_engine_source_upper_bound_bytes,
};

/// One output contract resolved for exactly one prepared analysis task.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSavedOutput {
    output_id: SavedOutputId,
    output_revision: ObjectRevision,
    analysis_id: AnalysisInstanceId,
    kind: SavedOutputKind,
    name: String,
    source_expression: String,
    complex_policy: rspice_results::saved_output::ComplexExpressionPolicy,
    save: bool,
    display_intent: SavedOutputDisplayIntent,
    candidates: Option<Arc<bindings::Candidates>>,
    digest: ContentDigest,
}

impl PreparedSavedOutput {
    pub fn prepare(
        output: &SavedOutput,
        analysis_id: AnalysisInstanceId,
        spec: &AnalysisSpec,
    ) -> Result<Option<Self>, String> {
        output.validate()?;
        // Automatic node probes belong to ordinary circuit waveforms. Other
        // families retain their native spectra, study statistics or reports.
        // Explicit output requests still use the full compatibility contract.
        if output.origin == rspice_simulation_contract::saved_output::SavedOutputOrigin::Automatic
            && (!matches!(
                spec.run_type(),
                AnalysisRunType::DcOp
                    | AnalysisRunType::DcSweep
                    | AnalysisRunType::Transient
                    | AnalysisRunType::Ac
                    | AnalysisRunType::TransientNoise
            ) || matches!(spec, AnalysisSpec::AcData { frequencies, table_options, .. }
                if table_options.from_netlist && frequencies.is_empty()))
        {
            return Ok(None);
        }
        // An expression whose measurements need an axis this analysis does
        // not hold has no value here: `bandwidth(...)` on a transient. It does
        // not apply, rather than failing, wherever "all" analyses take it.
        let readable = output
            .expression_domain()
            .reads(crate::execution_identity::canonical_analysis_kind(spec).result_analysis_type());
        let selected = match &output.compatible_analyses {
            SavedOutputCompatibility::AllCompatibleAnalyses => {
                output_kind_supports_run_type(output.kind(), spec.run_type()) && readable
            }
            SavedOutputCompatibility::Chosen { analyses } => {
                if !analyses.contains(&analysis_id) {
                    false
                } else if readable && output_kind_supports_run_type(output.kind(), spec.run_type())
                {
                    true
                } else {
                    return Err(format!(
                        "output '{}' is set to read {}, and {} cannot be read from it; choose \
                         another analysis for it",
                        output.name,
                        spec.run_type().display_name(),
                        output.source_expression,
                    ));
                }
            }
        };
        if !selected {
            return Ok(None);
        }
        validate_static_contract_semantics(output, spec)?;

        let digest = output_contract_digest(output, analysis_id, spec);
        Ok(Some(Self {
            output_id: output.id,
            output_revision: output.revision,
            analysis_id,
            kind: output.kind(),
            name: output.name.clone(),
            source_expression: output.source_expression.clone(),
            complex_policy: output.complex_policy_in_effect(),
            save: output.save,
            display_intent: output.display_intent,
            candidates: None,
            digest,
        }))
    }

    /// Recompile this immutable contract for a deterministically derived
    /// analysis identity. PVT expansion happens after plan outputs have been
    /// prepared, so copying the old digest or identity would make the
    /// expanded task fail authentication (or, worse, retain data under the
    /// wrong analysis). The reconstructed authored contract deliberately uses
    /// `AllCompatibleAnalyses`: selection was already proven when the original
    /// prepared contract was created, and every derived task has the same OP
    /// run type.
    pub fn rebind_analysis(
        &self,
        analysis_id: AnalysisInstanceId,
        spec: &AnalysisSpec,
    ) -> Result<Self, String> {
        let output = SavedOutput {
            id: self.output_id,
            revision: self.output_revision,
            origin: rspice_simulation_contract::saved_output::SavedOutputOrigin::Plan,
            display_intent: self.display_intent,
            name: self.name.clone(),
            source_expression: self.source_expression.clone(),
            complex_policy: self.complex_policy,
            compatible_analyses: SavedOutputCompatibility::AllCompatibleAnalyses,
            save: self.save,
        };
        Self::prepare(&output, analysis_id, spec)?.ok_or_else(|| {
            format!(
                "saved output '{}' is incompatible with derived analysis {analysis_id}",
                self.name
            )
        })
    }

    pub const fn output_id(&self) -> SavedOutputId {
        self.output_id
    }

    pub const fn output_revision(&self) -> ObjectRevision {
        self.output_revision
    }

    pub const fn analysis_id(&self) -> AnalysisInstanceId {
        self.analysis_id
    }

    pub const fn kind(&self) -> SavedOutputKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source_expression(&self) -> &str {
        &self.source_expression
    }

    /// Stored at every point, or left as a recipe evaluated on demand.
    pub const fn save(&self) -> bool {
        self.save
    }

    /// Drawn while the solve runs: an output that is plotted and stored.
    pub fn streams_live(&self) -> bool {
        self.save && self.display_intent == SavedOutputDisplayIntent::Plot
    }

    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    pub const fn complex_policy(&self) -> rspice_results::saved_output::ComplexExpressionPolicy {
        self.complex_policy
    }

    pub const fn display_intent(&self) -> SavedOutputDisplayIntent {
        self.display_intent
    }

    /// Restore the output projection recorded by a deferred result receipt.
    pub fn from_deferred_receipt(receipt: &SavedOutputReceipt) -> Result<Self, String> {
        if receipt.status != SavedOutputMaterializationStatus::Deferred {
            return Err("saved-output receipt is not deferred".to_owned());
        }
        Ok(Self {
            output_id: receipt.output_id,
            output_revision: receipt.output_revision,
            analysis_id: receipt.analysis_id,
            kind: receipt.output_kind,
            name: receipt.name.clone(),
            source_expression: receipt.source_expression.clone(),
            complex_policy: receipt.complex_policy,
            save: receipt.save,
            display_intent: receipt.display_intent,
            candidates: None,
            digest: receipt.contract_digest,
        })
    }

    pub fn receipt(
        &self,
        status: SavedOutputMaterializationStatus,
        source_bindings: Option<rspice_results::saved_output::SavedOutputSourceBindings>,
    ) -> SavedOutputReceipt {
        SavedOutputReceipt {
            scalar_unit: None,
            output_id: self.output_id,
            output_revision: self.output_revision,
            analysis_id: self.analysis_id,
            contract_digest: self.digest,
            name: self.name.clone(),
            source_expression: self.source_expression.clone(),
            complex_policy: self.complex_policy,
            output_kind: self.kind,
            save: self.save,
            display_intent: self.display_intent,
            source_bindings,
            status,
        }
    }
}

pub fn compile_saved_output_contracts<'a>(
    output: &SavedOutput,
    analyses: impl IntoIterator<Item = (AnalysisInstanceId, &'a AnalysisSpec)>,
) -> Result<Vec<PreparedSavedOutput>, String> {
    let mut contracts = Vec::new();
    for (analysis_id, spec) in analyses {
        if let Some(contract) = PreparedSavedOutput::prepare(output, analysis_id, spec)? {
            contracts.push(contract);
        }
    }
    if contracts.is_empty()
        && output.origin != rspice_simulation_contract::saved_output::SavedOutputOrigin::Automatic
    {
        return Err(format!(
            "no analysis that is switched on saves output '{}'; choose one for it",
            output.name
        ));
    }
    Ok(contracts)
}

/// Whether an analysis of `run_type` draws waveforms that an output can be
/// read from, so a run that saves only its outputs keeps none of them
/// without one. The values of an operating point are kept either way.
pub(crate) fn outputs_keep_its_waveforms(run_type: AnalysisRunType) -> bool {
    !matches!(run_type, AnalysisRunType::DcOp)
        && output_kind_supports_run_type(SavedOutputKind::DerivedExpression, run_type)
}

fn output_kind_supports_run_type(kind: SavedOutputKind, run_type: AnalysisRunType) -> bool {
    match kind {
        SavedOutputKind::RawVoltageOrCurrent | SavedOutputKind::DerivedExpression => match run_type
        {
            AnalysisRunType::DcOp
            | AnalysisRunType::DcSweep
            | AnalysisRunType::Ac
            | AnalysisRunType::Stb
            | AnalysisRunType::Hbstb
            | AnalysisRunType::Pstb
            | AnalysisRunType::Transient
            | AnalysisRunType::Noise
            | AnalysisRunType::MonteCarlo
            | AnalysisRunType::Parametric
            | AnalysisRunType::Optimization
            | AnalysisRunType::SParameter
            | AnalysisRunType::Pac
            | AnalysisRunType::Hbac
            | AnalysisRunType::Pnoise
            | AnalysisRunType::Pxf
            | AnalysisRunType::Pss
            | AnalysisRunType::Qpss
            | AnalysisRunType::Qpac
            | AnalysisRunType::HarmonicBalance
            | AnalysisRunType::Envelope
            | AnalysisRunType::Fourier
            | AnalysisRunType::TransientNoise => true,
            // These keep scattering, transfer or noise signals and no node
            // voltage, which a formula reads by their names.
            AnalysisRunType::Psp
            | AnalysisRunType::Hbsp
            | AnalysisRunType::Qpsp
            | AnalysisRunType::Hbnoise
            | AnalysisRunType::Qpxf
            | AnalysisRunType::Qpnoise => kind == SavedOutputKind::DerivedExpression,
            AnalysisRunType::Disto
            | AnalysisRunType::Tf
            | AnalysisRunType::Sensitivity
            | AnalysisRunType::PoleZero
            | AnalysisRunType::PssSpectrum
            | AnalysisRunType::Fft
            | AnalysisRunType::DcMismatch
            | AnalysisRunType::AcMismatch => false,
        },
        SavedOutputKind::DeviceOperatingPointQuantity => matches!(run_type, AnalysisRunType::DcOp),
        SavedOutputKind::NoiseContributor => matches!(
            run_type,
            AnalysisRunType::Noise
                | AnalysisRunType::Pnoise
                | AnalysisRunType::Qpnoise
                | AnalysisRunType::Hbnoise
                | AnalysisRunType::TransientNoise
        ),
        SavedOutputKind::RfPortQuantity => matches!(
            run_type,
            AnalysisRunType::SParameter | AnalysisRunType::Hbsp | AnalysisRunType::Psp
        ),
    }
}

fn validate_static_contract_semantics(
    output: &SavedOutput,
    spec: &AnalysisSpec,
) -> Result<(), String> {
    if output.kind() != SavedOutputKind::RfPortQuantity {
        return Ok(());
    }
    let (output_port, input_port) = parse_rf_port(&output.source_expression)?;
    let port_count = match spec {
        // SP's configured ports are a fallback. Authored hierarchical ports
        // may replace them, so only the solved circuit can establish this bound.
        AnalysisSpec::SParameter { .. } => return Ok(()),
        AnalysisSpec::Hbsp { ports, .. } | AnalysisSpec::Psp { ports, .. } => ports.len(),
        _ => {
            return Err(format!(
                "saved output '{}' requires an RF-port analysis",
                output.name
            ));
        }
    };
    if output_port > port_count || input_port > port_count {
        return Err(format!(
            "saved output '{}' references S({output_port},{input_port}), but {} has {port_count} configured port{}",
            output.name,
            spec.run_type().display_name(),
            if port_count == 1 { "" } else { "s" }
        ));
    }
    Ok(())
}

pub fn parse_probe(expression: &str) -> Result<(String, Vec<String>), String> {
    let expression = expression.trim();
    let open = expression
        .find('(')
        .ok_or_else(|| "probe is missing '('".to_owned())?;
    let inner = expression[open + 1..]
        .strip_suffix(')')
        .ok_or_else(|| "probe is missing ')'".to_owned())?;
    Ok((
        expression[..open].trim().to_owned(),
        inner
            .split(',')
            .map(|value| value.trim().to_owned())
            .collect(),
    ))
}

pub fn parse_rf_port(expression: &str) -> Result<(usize, usize), String> {
    let (function, arguments) = parse_probe(expression)?;
    if !function.eq_ignore_ascii_case("S") || arguments.len() != 2 {
        return Err("RF quantity must use S(output, input)".to_owned());
    }
    let output = arguments[0]
        .parse::<usize>()
        .map_err(|_| "RF output port must be a positive integer".to_owned())?;
    let input = arguments[1]
        .parse::<usize>()
        .map_err(|_| "RF input port must be a positive integer".to_owned())?;
    if output == 0 || input == 0 {
        return Err("RF ports are one-based".to_owned());
    }
    Ok((output, input))
}

pub fn probe_identity(name: &str) -> (bool, &str) {
    let name = name.trim_matches('|');
    if rspice_results::saved_output::device_current_probe(name).is_some() {
        return (true, name);
    }
    if let Some(inner) = name.get(2..).and_then(|inner| inner.strip_suffix(')')) {
        if name
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("I("))
        {
            return (true, inner);
        }
        if name
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("V("))
        {
            return (false, inner);
        }
    }
    (false, name)
}

fn output_contract_digest(
    output: &SavedOutput,
    analysis_id: AnalysisInstanceId,
    spec: &AnalysisSpec,
) -> ContentDigest {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(output.id.as_uuid().as_bytes());
    bytes.extend_from_slice(&output.revision.get().to_be_bytes());
    bytes.extend_from_slice(analysis_id.as_uuid().as_bytes());
    bytes.push(analysis_kind_tag(spec));
    bytes.push(output.kind().digest_tag());
    append_string(&mut bytes, &output.name);
    append_string(&mut bytes, &output.source_expression);
    bytes.push(u8::from(output.save));
    bytes.push(match output.display_intent {
        SavedOutputDisplayIntent::Plot => 0,
        SavedOutputDisplayIntent::DataBrowserOnly => 1,
    });
    // Historical contracts retain their exact digest. The new domain binds
    // rectangular evaluation without reinterpreting an old receipt.
    let domain = if output.complex_policy_in_effect().reads_magnitudes() {
        "rspice.prepared-saved-output/v1"
    } else {
        "rspice.prepared-saved-output/rectangular-v2"
    };
    content_digest(domain, &bytes)
}

fn append_string(bytes: &mut Vec<u8>, value: &str) {
    bytes.extend_from_slice(&(value.len() as u64).to_be_bytes());
    bytes.extend_from_slice(value.as_bytes());
}
