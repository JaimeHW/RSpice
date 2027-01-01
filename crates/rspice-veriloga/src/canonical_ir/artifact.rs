//! The sealed canonical IR artifact handed to backends.
//!
//! [`CanonicalIrArtifact`] carries HIR, MIR, the canonical noise plan, and
//! source metadata, with a content digest per semantic level. The
//! digests are what let a backend, a cache, or a runtime report assert it is
//! looking at the same compilation the front end produced, so the levels
//! travel together and are validated as a unit rather than separately.

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::fmt::Write;

use super::CanonicalNoiseSourcePlan;
use super::digital::CanonicalDigitalPlan;
use super::mir::is_ground_name;
use super::{
    CANONICAL_IR_SCHEMA_VERSION, CanonicalMetadata, CanonicalValueType, CompilerPhase,
    HirAnalogOperator, HirArray, HirAssignment, HirBranch, HirContribution, HirContributionKind,
    HirExprKind, HirExprRef, HirExpression, HirFormalPort, HirInternalNode, HirLoop, HirModel,
    HirParamRange, HirParameter, HirParameterDimension, HirPort, HirStatement, HirVariable,
    IrDiagnostic, IrValidationResult, MirAnalysisDomain, MirBranch, MirBranchRef, MirBranchUnknown,
    MirEquation, MirEquationKind, MirModel, MirNode, MirParameterSlot, MirStateSlot, SourceSpanRef,
    StableDigest,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalIrArtifact {
    /// Preprocessed source for parameterized mixed modules and elaboration-bound
    /// analog parameters, so source specialization is available on every platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_source: Option<SmolStr>,
    /// Canonical root assignments replayed before changing connection rules.
    pub source_specialization: Vec<(SmolStr, crate::ScalarParameterValue)>,
    pub source_specialization_identity: [u8; 32],
    /// Active source closure for design-level connection elaboration. This is
    /// required in the serialized schema, even when the source has no rules;
    /// losing it must not silently select default electrical conversions.
    pub connections: CanonicalConnectionContext,
    /// Separate from the payload so replacing a stored connection context with
    /// `None` cannot silently discard design-level behavior.
    pub connection_identity: [u8; 32],
    pub metadata: CanonicalMetadata,
    pub hir_digest: SmolStr,
    pub mir_digest: SmolStr,
    /// Stored outside the optional digital payload so dropping that payload
    /// cannot silently turn a mixed design into an analog-only artifact.
    pub digital_identity: [u8; 32],
    #[serde(default)]
    pub noise_sources: CanonicalNoiseSourcePlan,
    pub hir: HirModel,
    pub mir: MirModel,
    /// The module's discrete-domain half, lowered to process functions.
    ///
    /// Omitted when empty. The separate `digital_identity` still distinguishes
    /// an absent plan from a nonempty plan lost during storage or transport.
    #[serde(default, skip_serializing_if = "CanonicalDigitalPlan::is_empty")]
    pub digital: CanonicalDigitalPlan,
}

/// Connection declarations and bodies travel with their compiled source,
/// including through sealed virtual registration and persistent model caches.
/// The source identity is the artifact's existing full closure identity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum CanonicalConnectionContext {
    #[default]
    None,
    Source(SmolStr),
    /// The source's selected rules are already part of the executable hierarchy.
    ElaboratedSource(SmolStr),
    /// The original device closure plus an explicit selected library/block.
    Configured {
        source: SmolStr,
        configuration: Box<crate::ConnectionConfiguration>,
        elaborated: bool,
    },
}

impl CanonicalConnectionContext {
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Source(source)
            | Self::ElaboratedSource(source)
            | Self::Configured { source, .. } => Some(source),
        }
    }

    pub fn is_elaborated(&self) -> bool {
        matches!(
            self,
            Self::ElaboratedSource(_)
                | Self::Configured {
                    elaborated: true,
                    ..
                }
        )
    }

    pub fn configuration(&self) -> Option<&crate::ConnectionConfiguration> {
        match self {
            Self::Configured { configuration, .. } => Some(configuration),
            _ => None,
        }
    }

    fn identity(&self) -> [u8; 32] {
        match self {
            Self::None => [0; 32],
            Self::Configured {
                source,
                configuration,
                elaborated,
            } => {
                let mut hash = blake3::Hasher::new();
                hash.update(b"rspice.configured-connections\0");
                hash.update(blake3::hash(source.as_bytes()).as_bytes());
                hash.update(&configuration.identity());
                hash.update(&[u8::from(*elaborated)]);
                *hash.finalize().as_bytes()
            }
            Self::Source(source) => *blake3::hash(source.as_bytes()).as_bytes(),
            Self::ElaboratedSource(source) => {
                let mut hash = blake3::Hasher::new();
                hash.update(b"rspice.elaborated-connections\0");
                hash.update(source.as_bytes());
                *hash.finalize().as_bytes()
            }
        }
    }
}

impl CanonicalIrArtifact {
    pub fn runtime_source_identity(&self) -> [u8; 32] {
        crate::prepared_source::runtime_source_identity(
            &self.metadata.source_identity,
            &self.hir.module_name,
            &self.source_specialization_identity,
            self.metadata.discipline_resolution(),
        )
    }

    pub fn from_parts(
        metadata: CanonicalMetadata,
        hir: HirModel,
        mut mir: MirModel,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        let mut hir = hir;
        let noise_sources = CanonicalNoiseSourcePlan::from_hir_and_mir(&mut hir, &mut mir)?;
        Self::from_parts_with_noise_plan(metadata, hir, mir, noise_sources)
    }

    pub fn from_parts_with_noise_plan(
        metadata: CanonicalMetadata,
        hir: HirModel,
        mir: MirModel,
        noise_sources: CanonicalNoiseSourcePlan,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        let diagnostics = validate_parts(&metadata, &hir, &mir, &noise_sources);
        if !diagnostics.is_empty() {
            return Err(diagnostics);
        }

        let span = crate::metrics::FineSpan::new("artifact.phase_digests");
        let (hir_digest, mir_digest) = phase_digests(&hir, &mir);
        span.finish(&format!("expressions={}", hir.expressions.len()));

        Ok(Self {
            parameter_source: None,
            source_specialization: Vec::new(),
            source_specialization_identity: [0; 32],
            connections: CanonicalConnectionContext::None,
            connection_identity: [0; 32],
            metadata,
            hir_digest,
            mir_digest,
            digital_identity: [0; 32],
            noise_sources,
            hir,
            mir,
            digital: CanonicalDigitalPlan::default(),
        })
    }

    /// Attach the lowered discrete-domain plan.
    ///
    /// Separate from [`Self::from_parts_with_noise_plan`] because the analog
    /// levels are built from HIR and MIR while the plan is built from the
    /// analyzed module, and threading the analyzed module through the analog
    /// constructors to reach one field would give every analog caller an
    /// argument it has no use for.
    pub fn with_digital(mut self, digital: CanonicalDigitalPlan) -> Self {
        self.digital_identity = digital.content_identity;
        self.digital = digital;
        self
    }

    /// Rebind diagnostic origins after a cache loader has checked the same
    /// source bytes in a different tree. Never reseal an invalid payload.
    pub fn relocate_digital_sources(
        &mut self,
        mut relocated: impl FnMut(&str) -> Option<SmolStr>,
    ) -> IrValidationResult {
        self.validate()?;
        let plan = &mut self.digital;
        for site in plan
            .signals
            .iter_mut()
            .filter_map(|s| s.origin.as_mut())
            .chain(plan.processes.iter_mut().filter_map(|p| p.origin.as_mut()))
            .chain(
                plan.system_calls
                    .iter_mut()
                    .filter_map(|c| c.origin.as_mut()),
            )
            .chain(
                plan.delays
                    .checks
                    .iter_mut()
                    .filter_map(|c| c.origin.as_mut()),
            )
            .chain(self.hir.discrete_reads.iter_mut().map(|r| &mut r.origin))
        {
            if let Some(file) = relocated(&site.file) {
                site.file = file;
            }
        }
        plan.content_identity = plan.compute_identity()?;
        self.digital_identity = plan.content_identity;
        Ok(())
    }

    pub fn with_connection_source(mut self, source: &str) -> Self {
        self.connection_identity = *blake3::hash(source.as_bytes()).as_bytes();
        self.connections = CanonicalConnectionContext::Source(source.into());
        self
    }

    pub(crate) fn with_elaborated_connection_source(mut self, source: &str) -> Self {
        self.connections = CanonicalConnectionContext::ElaboratedSource(source.into());
        self.connection_identity = self.connections.identity();
        self
    }

    pub(crate) fn with_connection_configuration(
        mut self,
        source: &str,
        configuration: &crate::ConnectionConfiguration,
        elaborated: bool,
    ) -> Self {
        self.connections = CanonicalConnectionContext::Configured {
            source: source.into(),
            configuration: Box::new(configuration.clone()),
            elaborated,
        };
        self.connection_identity = self.connections.identity();
        self
    }

    pub fn validate(&self) -> IrValidationResult {
        let mut diagnostics =
            validate_parts(&self.metadata, &self.hir, &self.mir, &self.noise_sources);
        for (kind, source) in [
            ("parameter elaboration", self.parameter_source.as_deref()),
            ("connection elaboration", self.connections.source()),
        ] {
            let Some(source) = source else { continue };
            if super::metadata::source_identity(source) != self.metadata.source_identity
                || super::metadata::StableDigest::from_text(source).as_hex()
                    != self.metadata.source_digest
            {
                diagnostics.push(artifact_error(format!(
                    "{kind} source does not match its source identity"
                )));
            }
        }
        if self.hir.parameters.iter().any(|parameter| {
            parameter.elaboration_value.is_some() || parameter.elaboration_given.is_some()
        }) && self.parameter_source.is_none()
            && self.connections.source().is_none()
        {
            diagnostics.push(artifact_error(
                "elaboration-bound parameters require retained parameter source",
            ));
        }
        if let Some(configuration) = self.connections.configuration()
            && let Err(error) = configuration.validate_integrity()
        {
            diagnostics.push(artifact_error(error));
        }
        if crate::parameter_override::specialization_identity(&self.source_specialization)
            != self.source_specialization_identity
        {
            diagnostics.push(artifact_error(
                "source specialization identity does not match its assignments",
            ));
        }
        if !self.source_specialization.is_empty()
            && self.parameter_source.is_none()
            && self.connections.source().is_none()
        {
            diagnostics.push(artifact_error(
                "source specialization requires retained source",
            ));
        }
        let mut assigned = std::collections::HashSet::new();
        for (name, value) in &self.source_specialization {
            if !assigned.insert(name)
                || matches!(value, crate::ScalarParameterValue::Real(value) if !value.is_finite())
                || matches!(value, crate::ScalarParameterValue::RealArray(values)
                    if values.iter().any(|value| !value.is_finite()))
            {
                diagnostics.push(artifact_error(
                    "source specialization has duplicate or invalid assignments",
                ));
            }
        }
        let connection_identity = self.connections.identity();
        if self.connection_identity != connection_identity {
            diagnostics.push(artifact_error(
                "stored connection identity does not match the connection source",
            ));
        }
        let numeric_names: std::collections::HashSet<_> = self
            .hir
            .parameters
            .iter()
            .flat_map(|parameter| std::iter::once(&parameter.name).chain(&parameter.aliases))
            .collect();
        for parameter in &self.digital.elaboration_parameters {
            if std::iter::once(&parameter.name)
                .chain(&parameter.aliases)
                .any(|name| numeric_names.contains(name))
            {
                diagnostics.push(artifact_error(
                    "packed elaboration parameters must not alias numeric runtime parameters",
                ));
            }
        }
        let signals: std::collections::HashMap<_, _> = self
            .digital
            .signals
            .iter()
            .map(|signal| (&signal.name, signal))
            .collect();
        let selections: std::collections::HashMap<_, _> = self
            .hir
            .discrete_selections
            .iter()
            .map(|selection| (selection.value, selection))
            .collect();
        let edges: std::collections::HashMap<_, _> = self
            .hir
            .discrete_edges
            .iter()
            .map(|edge| (edge.value, edge.edge))
            .collect();
        for [value, _] in &self.hir.discrete_inputs {
            let Some(name) = self.hir.discrete_bindings.get(value) else {
                continue;
            };
            let Some(signal) = signals.get(name) else {
                diagnostics.push(artifact_error(format!(
                    "analog input '{name}' has no digital signal"
                )));
                continue;
            };
            // An edge flag is an integer whatever it watches, and a real net
            // has value changes but no edges. A whole packed grouping of 32
            // bits or more reads as a real (an extension beyond Verilog-AMS
            // 2023 Table 7-1), and so does a numeric selection that wide; an
            // encoded chunk never does.
            let event = edges.get(value).copied();
            let edge = event.is_some();
            let selection = selections.get(value);
            let wide = match selection {
                Some(selection) => !selection.clog2 && !selection.encoded && selection.width > 31,
                None => !signal.kind.is_real() && !signal.integer && signal.width > 31,
            };
            let expected = if !edge && (signal.kind.is_real() || wide) {
                super::hir::CanonicalValueType::Real
            } else {
                super::hir::CanonicalValueType::Integer
            };
            if self
                .hir
                .variables
                .get(usize::from(*value))
                .is_none_or(|variable| variable.value_type != expected)
                || (selection.is_some() && (signal.kind.is_real() || edge))
                || selection.is_some_and(|s| s.clog2 && s.width != signal.width)
                || (event.is_some_and(|event| event.edge().is_some()) && signal.kind.is_real())
            {
                diagnostics.push(artifact_error(format!(
                    "analog input '{name}' has an incompatible digital type or bit grouping"
                )));
            }
        }
        for driver in &self.hir.analog_drivers {
            let ty = self
                .hir
                .variables
                .get(usize::from(driver.variable))
                .map(|v| v.value_type);
            if signals.get(&driver.signal).is_none_or(|signal| {
                !signal.procedurally_assignable
                    || match ty {
                        Some(super::hir::CanonicalValueType::Real) => {
                            !signal.kind.is_real() || signal.integer
                        }
                        Some(super::hir::CanonicalValueType::Integer) => {
                            signal.kind.is_real() || !signal.integer
                        }
                        _ => true,
                    }
            }) {
                diagnostics.push(artifact_error(format!(
                    "analog driver of '{}' needs a matching discrete numeric variable",
                    driver.signal
                )));
            }
        }
        let mut observed = std::collections::BTreeSet::new();
        for probe in &self.digital.analog_probes {
            if let super::digital::DigitalAnalogProbeTarget::Variable { name } = &probe.target {
                observed.insert(name.clone());
                let expected = match probe.quantity {
                    super::digital::DigitalAnalogQuantity::IntegerVariable => {
                        super::hir::CanonicalValueType::Integer
                    }
                    _ => super::hir::CanonicalValueType::Real,
                };
                if !self
                    .hir
                    .variables
                    .iter()
                    .any(|variable| variable.name == *name && variable.value_type == expected)
                {
                    diagnostics.push(artifact_error(format!(
                        "digital read `{name}` does not match an analog variable declaration"
                    )));
                }
            }
        }
        if observed.into_iter().collect::<Vec<_>>() != self.hir.digital_observations {
            diagnostics.push(artifact_error(
                "digital variable reads do not match retained analog observations",
            ));
        }
        if let Err(mut errors) = self.digital.validate() {
            diagnostics.append(&mut errors);
        }
        if self.digital_identity != self.digital.content_identity {
            diagnostics.push(artifact_error(
                "stored digital identity does not match the digital plan",
            ));
        }
        let (hir_digest, mir_digest) = phase_digests(&self.hir, &self.mir);

        if self.hir_digest != hir_digest {
            diagnostics.push(artifact_error(format!(
                "stored hir_digest '{}' is stale; expected '{}'",
                self.hir_digest, hir_digest
            )));
        }
        if self.mir_digest != mir_digest {
            diagnostics.push(artifact_error(format!(
                "stored mir_digest '{}' is stale; expected '{}'",
                self.mir_digest, mir_digest
            )));
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(diagnostics)
        }
    }

    pub fn dump_text(&self) -> String {
        let mut out = String::new();
        let (hir_digest, mir_digest) = phase_digests(&self.hir, &self.mir);

        writeln!(out, "canonical-veriloga-ir").expect("write to string");
        writeln!(out, "schema_version={}", self.metadata.schema_version).expect("write to string");
        writeln!(out, "source_package={}", self.metadata.source_package).expect("write to string");
        writeln!(out, "source_digest={}", self.metadata.source_digest).expect("write to string");
        writeln!(out, "source_identity={}", self.metadata.source_identity)
            .expect("write to string");
        writeln!(out, "compiler_version={}", self.metadata.compiler_version)
            .expect("write to string");
        writeln!(out, "hir_digest={}", hir_digest).expect("write to string");
        writeln!(out, "mir_digest={}", mir_digest).expect("write to string");
        writeln!(
            out,
            "hir module={} ports={} parameters={} contributions={}",
            self.hir.module_name,
            self.hir.ports.len(),
            self.hir.parameters.len(),
            self.hir.contributions.len()
        )
        .expect("write to string");
        for parameter in &self.hir.parameters {
            write!(out, "hir ").expect("write to string");
            write_hir_parameter(&mut out, parameter);
        }
        writeln!(
            out,
            "mir nodes={} equations={}",
            self.mir.nodes.len(),
            self.mir.equations.len()
        )
        .expect("write to string");
        for parameter in &self.mir.parameters {
            write!(out, "mir ").expect("write to string");
            write_mir_parameter(&mut out, parameter);
        }
        writeln!(out, "noise sources={}", self.noise_sources.sources.len())
            .expect("write to string");
        out
    }
}

fn validate_parts(
    metadata: &CanonicalMetadata,
    hir: &HirModel,
    mir: &MirModel,
    noise_sources: &CanonicalNoiseSourcePlan,
) -> Vec<IrDiagnostic> {
    let mut diagnostics = Vec::new();

    if metadata.schema_version != CANONICAL_IR_SCHEMA_VERSION {
        diagnostics.push(artifact_error(format!(
            "unsupported canonical IR schema_version {}; this build requires {}",
            metadata.schema_version, CANONICAL_IR_SCHEMA_VERSION
        )));
        return diagnostics;
    }

    if hir.schema_version != CANONICAL_IR_SCHEMA_VERSION {
        diagnostics.push(artifact_error(format!(
            "unsupported HIR schema_version {}; this build requires {}",
            hir.schema_version, CANONICAL_IR_SCHEMA_VERSION
        )));
        return diagnostics;
    }

    if !super::metadata::is_source_identity(metadata.source_identity.as_str()) {
        diagnostics.push(artifact_error(
            "canonical source_identity must be a 64-character lowercase BLAKE3 digest",
        ));
        return diagnostics;
    }

    let span = crate::metrics::FineSpan::new("artifact.hir_validate");
    if let Err(mut child) = hir.validate() {
        diagnostics.append(&mut child);
    }
    span.finish(&format!("expressions={}", hir.expressions.len()));
    let span = crate::metrics::FineSpan::new("artifact.mir_validate");
    if let Err(mut child) = mir.validate() {
        diagnostics.append(&mut child);
    }
    span.finish(&format!("expressions={}", mir.expressions.len()));
    let span = crate::metrics::FineSpan::new("artifact.noise_diagnostics");
    diagnostics.extend(noise_sources.diagnostics(hir, mir));
    span.finish(&format!("sources={}", noise_sources.sources.len()));

    let span = crate::metrics::FineSpan::new("artifact.diagnostics");
    diagnostics.extend(artifact_diagnostics(metadata, hir, mir));
    span.finish(&format!("expressions={}", hir.expressions.len()));
    diagnostics
}

fn artifact_diagnostics(
    metadata: &CanonicalMetadata,
    hir: &HirModel,
    mir: &MirModel,
) -> Vec<IrDiagnostic> {
    let mut diagnostics = Vec::new();

    if metadata.schema_version != hir.schema_version {
        diagnostics.push(artifact_error(format!(
            "metadata schema_version {} must match HIR schema_version {}",
            metadata.schema_version, hir.schema_version
        )));
    }

    if metadata.source_package != hir.source_package {
        diagnostics.push(artifact_error(format!(
            "metadata source_package '{}' must match HIR source_package '{}'",
            metadata.source_package, hir.source_package
        )));
    }

    if metadata.source_digest != hir.source_digest {
        diagnostics.push(artifact_error(format!(
            "metadata source_digest '{}' must match HIR source_digest '{}'",
            metadata.source_digest, hir.source_digest
        )));
    }

    if metadata.source_identity != hir.source_identity {
        diagnostics.push(artifact_error(format!(
            "metadata source_identity '{}' must match HIR source_identity '{}'",
            metadata.source_identity, hir.source_identity
        )));
    }

    if metadata.compiler_version != hir.compiler_version {
        diagnostics.push(artifact_error(format!(
            "metadata compiler_version '{}' must match HIR compiler_version '{}'",
            metadata.compiler_version, hir.compiler_version
        )));
    }

    if metadata.feature_flags != hir.feature_flags {
        diagnostics.push(artifact_error(format!(
            "metadata feature_flags must match HIR feature_flags: metadata={} hir={}",
            join_smol(&metadata.feature_flags),
            join_smol(&hir.feature_flags)
        )));
    }

    if hir.module_name != mir.module_name {
        diagnostics.push(artifact_error(format!(
            "HIR/MIR module names must match: hir='{}' mir='{}'",
            hir.module_name, mir.module_name
        )));
    }
    if hir.default_transition.to_bits() != mir.default_transition.to_bits() {
        diagnostics.push(artifact_error(format!(
            "HIR default_transition {} must match MIR default_transition {}",
            hir.default_transition, mir.default_transition
        )));
    }
    if hir.digital_observations != mir.digital_observations {
        diagnostics.push(artifact_error(
            "HIR and MIR digital observation roots disagree",
        ));
    }
    validate_hir_mir_nodes(&mut diagnostics, hir, mir);
    validate_hir_mir_ground_nodes(&mut diagnostics, hir, mir);
    validate_hir_mir_value_symbols(&mut diagnostics, hir, mir);
    validate_hir_mir_parameters(&mut diagnostics, hir, mir);
    validate_hir_mir_branches(&mut diagnostics, hir, mir);
    validate_hir_mir_expressions(&mut diagnostics, hir, mir);
    validate_hir_mir_contributions(&mut diagnostics, hir, mir);

    diagnostics
}

fn validate_hir_mir_nodes(diagnostics: &mut Vec<IrDiagnostic>, hir: &HirModel, mir: &MirModel) {
    let expected_node_count = hir.ports.len() + hir.internal_nodes.len();
    if mir.nodes.len() != expected_node_count {
        diagnostics.push(artifact_error(format!(
            "MIR node count {} must match HIR ports plus internal nodes {}",
            mir.nodes.len(),
            expected_node_count
        )));
    }

    for (index, port) in hir.ports.iter().enumerate() {
        let Some(node) = mir.nodes.get(index) else {
            diagnostics.push(artifact_error(format!(
                "MIR missing external node for HIR port {} '{}'",
                index, port.name
            )));
            continue;
        };

        if node.name != port.name || !node.is_external || node.is_state {
            diagnostics.push(artifact_error(format!(
                "MIR node {} must match HIR port '{}': found name='{}' is_external={} is_state={}",
                index, port.name, node.name, node.is_external, node.is_state
            )));
        }
    }

    for (internal_index, internal_node) in hir.internal_nodes.iter().enumerate() {
        let node_index = hir.ports.len() + internal_index;
        let Some(node) = mir.nodes.get(node_index) else {
            diagnostics.push(artifact_error(format!(
                "MIR missing internal node for HIR internal node {} '{}'",
                internal_index, internal_node.name
            )));
            continue;
        };

        if node.name != internal_node.name
            || node.is_external
            || node.is_state != internal_node.is_state
        {
            diagnostics.push(artifact_error(format!(
                "MIR node {} must match HIR internal node '{}': found name='{}' is_external={} is_state={} (expected {})",
                node_index, internal_node.name, node.name, node.is_external, node.is_state, internal_node.is_state
            )));
        }
    }
}

fn validate_hir_mir_ground_nodes(
    diagnostics: &mut Vec<IrDiagnostic>,
    hir: &HirModel,
    mir: &MirModel,
) {
    if hir.ground_nodes != mir.ground_nodes {
        diagnostics.push(artifact_error(format!(
            "HIR/MIR ground nodes must match: hir={} mir={}",
            join_smol(&hir.ground_nodes),
            join_smol(&mir.ground_nodes)
        )));
    }
}

fn validate_hir_mir_value_symbols(
    diagnostics: &mut Vec<IrDiagnostic>,
    hir: &HirModel,
    mir: &MirModel,
) {
    if hir.arrays != mir.arrays {
        diagnostics.push(artifact_error("HIR/MIR array metadata must match"));
    }
    let mut expected: Vec<_> = hir.known_value_symbol_names().into_iter().collect();
    expected.sort();

    if expected != mir.value_symbols {
        diagnostics.push(artifact_error(format!(
            "HIR/MIR value symbols must match: hir={} mir={}",
            join_smol(&expected),
            join_smol(&mir.value_symbols)
        )));
    }
}

fn validate_hir_mir_parameters(
    diagnostics: &mut Vec<IrDiagnostic>,
    hir: &HirModel,
    mir: &MirModel,
) {
    if hir.parameters.len() != mir.parameters.len() {
        diagnostics.push(artifact_error(format!(
            "MIR parameter count {} must match HIR parameter count {}",
            mir.parameters.len(),
            hir.parameters.len()
        )));
    }

    for (index, (hir_parameter, mir_parameter)) in
        hir.parameters.iter().zip(mir.parameters.iter()).enumerate()
    {
        if hir_parameter.id != mir_parameter.id
            || hir_parameter.name != mir_parameter.name
            || hir_parameter.is_public != mir_parameter.is_public
            || hir_parameter.instance_string != mir_parameter.instance_string
            || hir_parameter.scope != mir_parameter.scope
            || hir_parameter.also_model != mir_parameter.also_model
            || hir_parameter.value_type != mir_parameter.value_type
            || hir_parameter.dimensions != mir_parameter.dimensions
            || hir_parameter.default != mir_parameter.default
            || hir_parameter.elaboration_value.map(f64::to_bits)
                != mir_parameter.elaboration_value.map(f64::to_bits)
            || hir_parameter.elaboration_given != mir_parameter.elaboration_given
            || hir_parameter
                .elaboration_value
                .is_some_and(|value| !value.is_finite())
            || hir_parameter.default_expr != mir_parameter.default_expr
            || hir_parameter.range != mir_parameter.range
            || hir_parameter.aliases != mir_parameter.aliases
        {
            diagnostics.push(artifact_error(format!(
                "HIR/MIR parameter {} must match exactly",
                index
            )));
        }
    }
}

fn validate_hir_mir_branches(diagnostics: &mut Vec<IrDiagnostic>, hir: &HirModel, mir: &MirModel) {
    if hir.branches.len() != mir.branches.len() {
        diagnostics.push(artifact_error(format!(
            "MIR branch count {} must match HIR branch count {}",
            mir.branches.len(),
            hir.branches.len()
        )));
    }

    for (index, (hir_branch, mir_branch)) in
        hir.branches.iter().zip(mir.branches.iter()).enumerate()
    {
        let expected_pos = resolve_hir_endpoint(&hir_branch.pos_node, hir, mir);
        let expected_neg = if hir_branch.neg_node.is_empty() {
            None
        } else {
            resolve_hir_endpoint(&hir_branch.neg_node, hir, mir)
        };

        if hir_branch.id != mir_branch.id
            || hir_branch.name != mir_branch.name
            || hir_branch.discipline != mir_branch.discipline
            || expected_pos != mir_branch.pos_node
            || expected_neg != mir_branch.neg_node
        {
            diagnostics.push(artifact_error(format!(
                "HIR/MIR branch {} must match declaration endpoints and metadata",
                index
            )));
        }
    }
}

fn validate_hir_mir_expressions(
    diagnostics: &mut Vec<IrDiagnostic>,
    hir: &HirModel,
    mir: &MirModel,
) {
    if hir.expressions.len() != mir.expressions.len() {
        diagnostics.push(artifact_error(format!(
            "MIR expression arena length {} must match HIR expression arena length {}",
            mir.expressions.len(),
            hir.expressions.len()
        )));
    }

    for (index, (hir_expression, mir_expression)) in hir
        .expressions
        .iter()
        .zip(mir.expressions.iter())
        .enumerate()
    {
        if hir_expression != mir_expression {
            diagnostics.push(artifact_error(format!(
                "HIR/MIR expression {} must match exactly",
                index
            )));
        }
    }
}

fn validate_hir_mir_contributions(
    diagnostics: &mut Vec<IrDiagnostic>,
    hir: &HirModel,
    mir: &MirModel,
) {
    if hir.contributions.len() != mir.equations.len() {
        diagnostics.push(artifact_error(format!(
            "MIR equation count {} must match HIR contribution count {}",
            mir.equations.len(),
            hir.contributions.len()
        )));
    }

    for (index, (contribution, equation)) in hir
        .contributions
        .iter()
        .zip(mir.equations.iter())
        .enumerate()
    {
        let expected_branch = expected_branch_ref(contribution, hir, mir);
        if equation.contribution != contribution.id {
            diagnostics.push(artifact_error(format!(
                "MIR equation {} contribution {} must match HIR contribution {}",
                index, equation.contribution, contribution.id
            )));
        }
        if equation.kind != MirEquationKind::from(contribution.kind) {
            diagnostics.push(artifact_error(format!(
                "MIR equation {} kind must match HIR contribution kind",
                index
            )));
        }
        if equation.expression != contribution.expression {
            diagnostics.push(artifact_error(format!(
                "MIR equation {} expression must match HIR contribution expression",
                index
            )));
        }
        if equation.equation_abstol != contribution.equation_abstol {
            diagnostics.push(artifact_error(format!(
                "MIR equation {index} tolerance must match HIR contribution tolerance"
            )));
        }
        if equation.span != contribution.span {
            diagnostics.push(artifact_error(format!(
                "MIR equation {} span must match HIR contribution span",
                index
            )));
        }
        if equation.branch != expected_branch {
            diagnostics.push(artifact_error(format!(
                "MIR equation {} branch must match HIR contribution branch '{}'",
                index, contribution.branch
            )));
        }
    }
}

fn resolve_hir_endpoint(name: &SmolStr, hir: &HirModel, mir: &MirModel) -> Option<super::NodeId> {
    if is_ground_name(name, hir) {
        return None;
    }

    mir.nodes
        .iter()
        .find(|node| node.name == *name)
        .map(|node| node.id)
}

fn expected_branch_ref(
    contribution: &HirContribution,
    hir: &HirModel,
    mir: &MirModel,
) -> MirBranchRef {
    let branch = &contribution.branch;
    let mut declared_name = contribution.declared_branch.clone();
    let (pos_name, neg_name) = hir
        .branches
        .iter()
        .find(|declared| {
            contribution
                .declared_branch
                .as_ref()
                .is_some_and(|name| declared.name.as_str() == name.as_str())
        })
        .or_else(|| {
            hir.branches
                .iter()
                .find(|declared| declared.name == *branch)
        })
        .map(|declared| {
            declared_name = Some(declared.name.clone());
            (
                declared.pos_node.clone(),
                if declared.neg_node.is_empty() {
                    None
                } else {
                    Some(declared.neg_node.clone())
                },
            )
        })
        .unwrap_or_else(|| {
            if let Some((pos, neg)) = branch.split_once(',') {
                (pos.into(), Some(neg.into()))
            } else {
                (branch.clone(), None)
            }
        });

    let pos_node = resolve_hir_endpoint(&pos_name, hir, mir);
    let neg_node = neg_name
        .as_ref()
        .and_then(|name| resolve_hir_endpoint(name, hir, mir));
    let label = canonical_branch_label(pos_node, neg_node, mir);

    MirBranchRef {
        label,
        declared_name,
        pos_node,
        neg_node,
    }
}

fn canonical_branch_label(
    pos_node: Option<super::NodeId>,
    neg_node: Option<super::NodeId>,
    mir: &MirModel,
) -> SmolStr {
    let endpoint_name = |node: Option<super::NodeId>| match node {
        Some(node) => mir
            .nodes
            .iter()
            .find(|candidate| candidate.id == node)
            .map(|node| node.name.as_str())
            .unwrap_or("?"),
        None => "0",
    };

    format!("{},{}", endpoint_name(pos_node), endpoint_name(neg_node)).into()
}

fn artifact_error(message: impl Into<String>) -> IrDiagnostic {
    IrDiagnostic::global_error(CompilerPhase::Artifact, message)
}

// A serialized artifact can carry folded values in either phase. Its
// source identity and wire layout alone cannot distinguish older kernels.
// Bump this independently of layout revisions when math semantics change.
const NUMERIC_PROFILE: &str = "fpmath-0.2.0-v1";

/// Each phase's text is its opening, its expression arena and its closing. The
/// arena is most of it, so it is hashed as it is written and never held whole.
fn phase_digests(hir: &HirModel, mir: &MirModel) -> (SmolStr, SmolStr) {
    let mut hir_digest = StableDigest::from_text(&hir_opening(hir));
    let mut mir_digest = StableDigest::from_text(&mir_opening(mir));
    // Lowering hands the MIR a copy of the HIR's arena, which is then written
    // once for both.
    if same_text(&mir.expressions, &hir.expressions) {
        digest_expressions(&hir.expressions, [&mut hir_digest, &mut mir_digest]);
    } else {
        digest_expressions(&hir.expressions, [&mut hir_digest]);
        digest_expressions(&mir.expressions, [&mut mir_digest]);
    }
    hir_digest.append(&hir_closing(hir));
    mir_digest.append(&mir_closing(mir));
    (hir_digest.as_hex().into(), mir_digest.as_hex().into())
}

/// Whether two arenas are written as one text. Equality alone would take a
/// zero for a negative zero.
fn same_text(left: &[HirExpression], right: &[HirExpression]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left == right
                && match (&left.kind, &right.kind) {
                    (
                        HirExprKind::Number { value: left, .. },
                        HirExprKind::Number { value: right, .. },
                    ) => left.to_bits() == right.to_bits(),
                    _ => true,
                }
        })
}

fn digest_expressions<const N: usize>(
    expressions: &[HirExpression],
    mut digests: [&mut StableDigest; N],
) {
    let mut text = String::new();
    for expression in expressions {
        text.clear();
        write_hir_expression(&mut text, expression);
        for digest in &mut digests {
            digest.append(&text);
        }
    }
}

/// The HIR's text up to its expression arena.
fn hir_opening(hir: &HirModel) -> String {
    let mut out = String::new();
    writeln!(out, "hir").expect("write to string");
    writeln!(out, "numeric_profile={NUMERIC_PROFILE}").expect("write to string");
    writeln!(out, "module_id={}", hir.module_id.index()).expect("write to string");
    writeln!(out, "module_name={}", enc_str(&hir.module_name)).expect("write to string");
    writeln!(out, "schema_version={}", hir.schema_version).expect("write to string");
    writeln!(out, "source_package={}", enc_str(&hir.source_package)).expect("write to string");
    writeln!(out, "source_digest={}", enc_str(&hir.source_digest)).expect("write to string");
    writeln!(out, "source_identity={}", enc_str(&hir.source_identity)).expect("write to string");
    writeln!(out, "compiler_version={}", enc_str(&hir.compiler_version)).expect("write to string");
    writeln!(out, "feature_flags={}", join_smol(&hir.feature_flags)).expect("write to string");
    writeln!(
        out,
        "default_transition={}",
        f64_label(hir.default_transition)
    )
    .expect("write to string");
    for port in &hir.ports {
        write_hir_port(&mut out, port);
    }
    for port in &hir.formal_ports {
        write_hir_formal_port(&mut out, port);
    }
    for parameter in &hir.parameters {
        write_hir_parameter(&mut out, parameter);
    }
    for variable in &hir.variables {
        write_hir_variable(&mut out, variable);
    }
    for array in &hir.arrays {
        write_hir_array(&mut out, array);
    }
    for branch in &hir.branches {
        write_hir_branch(&mut out, branch);
    }
    for node in &hir.internal_nodes {
        write_hir_internal_node(&mut out, node);
    }
    for (operator, tolerance) in &hir.integration_tolerances {
        writeln!(
            out,
            "integration_tolerance site={} expression={}",
            operator.index(),
            expr_ref_label(Some(tolerance))
        )
        .expect("write to string");
    }
    writeln!(out, "ground_nodes={}", join_smol(&hir.ground_nodes)).expect("write to string");
    for leaf in &hir.external_leaves {
        write_hir_external_leaf(&mut out, leaf);
    }
    for port in &hir.hoisted_ports {
        writeln!(
            out,
            "hoisted_port signal={} bit={:?} direction={:?} net={} discipline={:?}",
            enc_str(&port.signal),
            port.bit,
            port.direction,
            external_net(&port.net),
            port.discipline.as_deref()
        )
        .expect("write to string");
        for (attribute, net) in [
            ("supply", &port.supply_sensitivity),
            ("ground", &port.ground_sensitivity),
        ] {
            if let Some(net) = net {
                writeln!(out, "hoisted_port_{attribute} net={}", external_net(net))
                    .expect("write to string");
            }
        }
    }
    if let Some(discipline) = &hir.default_discipline {
        writeln!(out, "default_discipline={}", enc_str(discipline)).expect("write to string");
    }
    for alias in &hir.node_aliases {
        writeln!(
            out,
            "node_alias net={} path={} port={}",
            enc_str(&alias.net),
            enc_str(&alias.path),
            alias.port
        )
        .expect("write to string");
    }
    out
}

/// The HIR's text after its expression arena.
fn hir_closing(hir: &HirModel) -> String {
    let mut out = String::new();
    for contribution in &hir.contributions {
        write_hir_contribution(&mut out, contribution);
    }
    write_hir_statements(&mut out, "statement", &hir.statements);
    out
}

/// The MIR's text up to its expression arena.
fn mir_opening(mir: &MirModel) -> String {
    let mut out = String::new();
    writeln!(out, "mir").expect("write to string");
    writeln!(out, "numeric_profile={NUMERIC_PROFILE}").expect("write to string");
    writeln!(out, "module_name={}", enc_str(&mir.module_name)).expect("write to string");
    writeln!(
        out,
        "default_transition={}",
        f64_label(mir.default_transition)
    )
    .expect("write to string");
    for node in &mir.nodes {
        write_mir_node(&mut out, node);
    }
    for parameter in &mir.parameters {
        write_mir_parameter(&mut out, parameter);
    }
    for array in &mir.arrays {
        write_hir_array(&mut out, array);
    }
    for branch in &mir.branches {
        write_mir_branch(&mut out, branch);
    }
    for branch_unknown in &mir.branch_unknowns {
        write_mir_branch_unknown(&mut out, branch_unknown);
    }
    for state_slot in &mir.state_slots {
        write_mir_state_slot(&mut out, state_slot);
    }
    writeln!(out, "value_symbols={}", join_smol(&mir.value_symbols)).expect("write to string");
    writeln!(out, "ground_nodes={}", join_smol(&mir.ground_nodes)).expect("write to string");
    out
}

/// The MIR's text after its expression arena.
fn mir_closing(mir: &MirModel) -> String {
    let mut out = String::new();
    for equation in &mir.equations {
        write_mir_equation(&mut out, equation);
    }
    out
}

fn write_hir_port(out: &mut String, port: &HirPort) {
    writeln!(
        out,
        "port id={} name={} direction={} discipline={} nature_potential={} nature_flow={}",
        port.id.index(),
        enc_str(&port.name),
        enc_str(port.direction.label()),
        enc_str(&port.discipline),
        option_smol(port.nature_potential.as_ref()),
        option_smol(port.nature_flow.as_ref())
    )
    .expect("write to string");
    // Written only where present, so a port without them reads as before.
    for (field, value) in [
        ("qualified_discipline", &port.qualified_discipline),
        ("supply_sensitivity", &port.supply_sensitivity),
        ("ground_sensitivity", &port.ground_sensitivity),
    ] {
        if let Some(value) = value {
            writeln!(
                out,
                "port_attribute id={} {field}={}",
                port.id.index(),
                enc_str(value)
            )
            .expect("write to string");
        }
    }
}

fn write_hir_formal_port(out: &mut String, port: &HirFormalPort) {
    writeln!(
        out,
        "formal_port name={} domain={} range={} lanes={}",
        enc_str(&port.name),
        port.domain.label(),
        port.range
            .map(|range| format!("{}:{}", range.msb, range.lsb))
            .unwrap_or_else(|| "-".to_string()),
        enc_list(
            port.lanes
                .iter()
                .map(|lane| lane.index().to_string())
                .collect()
        )
    )
    .expect("write to string");
}

fn write_hir_parameter(out: &mut String, parameter: &HirParameter) {
    if let Some(input) = &parameter.instance_string {
        writeln!(
            out,
            "instance_string suffix={} values={}",
            enc_str(&input.suffix),
            join_smol(&input.values)
        )
        .expect("write to string");
    }
    writeln!(
        out,
        "parameter id={} name={} public={} scope={} also_model={} type={} dimensions={} default={} default_expr={} range={} aliases={}",
        parameter.id.index(),
        enc_str(&parameter.name),
        parameter.is_public,
        parameter.scope.name(),
        parameter.also_model,
        value_type_label(parameter.value_type),
        parameter_dimensions_label(&parameter.dimensions),
        option_f64(parameter.default),
        expr_ref_label(parameter.default_expr.as_ref()),
        range_label(parameter.range.as_ref()),
        join_smol(&parameter.aliases)
    )
    .expect("write to string");
    if let Some(value) = parameter.elaboration_value {
        writeln!(out, "elaboration_value={}", f64_label(value)).expect("write to string");
    }
    if let Some(given) = parameter.elaboration_given {
        writeln!(out, "elaboration_given={given}").expect("write to string");
    }
    // Presentation metadata, certified here and kept out of the MIR digest:
    // none of it changes what the model computes.
    let range_text = parameter.range.as_ref().map_or_else(
        || "-".to_string(),
        |range| {
            format!(
                "min:{} max:{} exclude:{}",
                option_smol(range.min_text.as_ref()),
                option_smol(range.max_text.as_ref()),
                join_smol(&range.exclude_texts)
            )
        },
    );
    writeln!(
        out,
        "parameter_metadata units={} description={} range_text={range_text}",
        option_smol(parameter.units.as_ref()),
        option_smol(parameter.description.as_ref()),
    )
    .expect("write to string");
}

fn write_hir_variable(out: &mut String, variable: &HirVariable) {
    writeln!(
        out,
        "variable id={} name={} type={} is_state={}",
        variable.id.index(),
        enc_str(&variable.name),
        value_type_label(variable.value_type),
        variable.is_state
    )
    .expect("write to string");
}

fn write_hir_array(out: &mut String, array: &HirArray) {
    writeln!(
        out,
        "array id={} name={} base={} lower={} len={}",
        array.id.index(),
        enc_str(&array.name),
        array.base.index(),
        array.lower,
        array.len
    )
    .expect("write to string");
    if !array.dimensions.is_empty() {
        writeln!(out, "array_dimensions={:?}", array.dimensions).expect("write to string");
    }
}

fn write_hir_branch(out: &mut String, branch: &HirBranch) {
    writeln!(
        out,
        "branch id={} name={} pos={} neg={} discipline={}",
        branch.id.index(),
        enc_str(&branch.name),
        enc_str(&branch.pos_node),
        enc_str(&branch.neg_node),
        enc_str(&branch.discipline)
    )
    .expect("write to string");
}

fn write_hir_internal_node(out: &mut String, node: &HirInternalNode) {
    writeln!(
        out,
        "internal_node id={} name={} discipline={} index={} is_state={}",
        node.id.index(),
        enc_str(&node.name),
        enc_str(&node.discipline),
        node.index,
        node.is_state
    )
    .expect("write to string");
    if let Some(tol) = node.laplace_abstol {
        writeln!(out, "laplace_abstol={:016x}", tol.to_bits()).expect("write to string");
    }
}

fn write_hir_external_leaf(out: &mut String, leaf: &super::HirExternalLeaf) {
    write!(
        out,
        "external_leaf cell={} instance={} connections=",
        enc_str(&leaf.cell),
        enc_str(&leaf.instance)
    )
    .expect("write to string");
    for net in &leaf.connections {
        write!(out, "{};", external_net(net)).expect("write to string");
    }
    out.push_str(" parameters=");
    for (name, value) in &leaf.parameters {
        write!(out, "{}:{:016x};", enc_str(name), value.to_bits()).expect("write to string");
    }
    out.push('\n');
}

fn external_net(net: &super::HirExternalNet) -> String {
    match net {
        super::HirExternalNet::Ground => "ground".to_owned(),
        super::HirExternalNet::Port(port) => format!("port:{}", port.index()),
        super::HirExternalNet::Net(name) => format!("net:{}", enc_str(name)),
    }
}

fn write_hir_contribution(out: &mut String, contribution: &HirContribution) {
    writeln!(
        out,
        "contribution id={} branch={} declared={} kind={} expression={} abstol={} expr_type={} span={}",
        contribution.id.index(),
        enc_str(&contribution.branch),
        contribution
            .declared_branch
            .as_deref()
            .map(enc_str)
            .unwrap_or_else(|| "-".to_string()),
        contribution_kind_label(contribution.kind),
        expr_ref_label(Some(&contribution.expression)),
        expr_ref_label(contribution.equation_abstol.as_ref()),
        value_type_label(contribution.expr_type),
        span_label(contribution.span)
    )
    .expect("write to string");
}

/// A large model has hundreds of thousands of these, so each part is appended
/// in place rather than formatted into a string of its own first.
fn write_hir_expression(out: &mut String, expression: &HirExpression) {
    out.push_str("expression id=");
    push_id(out, expression.id);
    out.push_str(" kind=");
    write_hir_expr_kind(out, &expression.kind);
    out.push_str(" span=");
    push_span(out, expression.span);
    out.push('\n');
}

fn write_hir_statements(out: &mut String, prefix: &str, statements: &[HirStatement]) {
    for (index, statement) in statements.iter().enumerate() {
        match statement {
            HirStatement::Initialization { phase, body, span } => {
                writeln!(
                    out,
                    "{prefix}[{index}]=initialization phase={phase:?} span={}",
                    span_label(*span)
                )
                .expect("write to string");
                write_hir_statements(out, &format!("{prefix}[{index}].body"), body);
            }
            HirStatement::Task(task) => {
                writeln!(
                    out,
                    "{prefix}[{index}]=task {}",
                    serde_json::to_string(task).expect("HIR task serialization")
                )
                .expect("write to string");
            }
            HirStatement::Assignment(assignment) => {
                write_hir_assignment(out, &format!("{prefix}[{index}]"), assignment);
            }
            HirStatement::Loop(loop_statement) => {
                write_hir_loop(out, &format!("{prefix}[{index}]"), loop_statement);
            }
        }
    }
}

fn write_hir_assignment(out: &mut String, label: &str, assignment: &HirAssignment) {
    writeln!(
        out,
        "{}=assignment target={} target_name={} index={} expr={} expr_type={} unfiltered_initial_step_guard={} span={}",
        label,
        assignment.target.index(),
        enc_str(&assignment.target_name),
        expr_ref_label(assignment.index.as_ref()),
        expr_ref_label(Some(&assignment.expr)),
        value_type_label(assignment.expr_type),
        assignment
            .unfiltered_initial_step_guard
            .as_deref()
            .map(enc_str)
            .unwrap_or_else(|| "-".to_string()),
        span_label(assignment.span)
    )
    .expect("write to string");
}

fn write_hir_loop(out: &mut String, label: &str, loop_statement: &HirLoop) {
    writeln!(
        out,
        "{}=loop condition={} span={} body_len={}",
        label,
        expr_ref_label(Some(&loop_statement.condition)),
        span_label(loop_statement.span),
        loop_statement.body.len()
    )
    .expect("write to string");
    write_hir_statements(out, &format!("{label}.body"), &loop_statement.body);
}

fn write_mir_node(out: &mut String, node: &MirNode) {
    writeln!(
        out,
        "node id={} name={} is_external={} is_state={}",
        node.id.index(),
        enc_str(&node.name),
        node.is_external,
        node.is_state
    )
    .expect("write to string");
}

fn write_mir_parameter(out: &mut String, parameter: &MirParameterSlot) {
    if let Some(input) = &parameter.instance_string {
        writeln!(
            out,
            "instance_string suffix={} values={}",
            enc_str(&input.suffix),
            join_smol(&input.values)
        )
        .expect("write to string");
    }
    writeln!(
        out,
        "parameter id={} name={} public={} scope={} also_model={} type={} dimensions={} default={} default_expr={} range={} aliases={}",
        parameter.id.index(),
        enc_str(&parameter.name),
        parameter.is_public,
        parameter.scope.name(),
        parameter.also_model,
        value_type_label(parameter.value_type),
        parameter_dimensions_label(&parameter.dimensions),
        option_f64(parameter.default),
        expr_ref_label(parameter.default_expr.as_ref()),
        range_label(parameter.range.as_ref()),
        join_smol(&parameter.aliases)
    )
    .expect("write to string");
    if let Some(value) = parameter.elaboration_value {
        writeln!(out, "elaboration_value={}", f64_label(value)).expect("write to string");
    }
    if let Some(given) = parameter.elaboration_given {
        writeln!(out, "elaboration_given={given}").expect("write to string");
    }
}

fn write_mir_branch(out: &mut String, branch: &MirBranch) {
    writeln!(
        out,
        "branch id={} name={} pos={} neg={} discipline={}",
        branch.id.index(),
        enc_str(&branch.name),
        option_id(branch.pos_node.map(|id| id.index())),
        option_id(branch.neg_node.map(|id| id.index())),
        enc_str(&branch.discipline)
    )
    .expect("write to string");
}

fn write_mir_branch_unknown(out: &mut String, branch_unknown: &MirBranchUnknown) {
    writeln!(
        out,
        "branch_unknown id={} equation={} declared_name={} pos={} neg={}",
        branch_unknown.id.index(),
        branch_unknown.equation.index(),
        option_smol(branch_unknown.declared_name.as_ref()),
        option_id(branch_unknown.pos_node.map(|id| id.index())),
        option_id(branch_unknown.neg_node.map(|id| id.index()))
    )
    .expect("write to string");
}

fn write_mir_state_slot(out: &mut String, state_slot: &MirStateSlot) {
    writeln!(
        out,
        "state_slot id={} name={} owner={}",
        state_slot.id.index(),
        enc_str(&state_slot.name),
        state_slot.owner.index()
    )
    .expect("write to string");
}

fn write_mir_equation(out: &mut String, equation: &MirEquation) {
    writeln!(
        out,
        "equation id={} contribution={} branch={} branch_unknown={} kind={} expression={} abstol={} domains={} span={}",
        equation.id.index(),
        equation.contribution.index(),
        branch_ref_label(&equation.branch),
        option_id(equation.branch_unknown.map(|id| id.index())),
        equation_kind_label(equation.kind),
        expr_ref_label(Some(&equation.expression)),
        expr_ref_label(equation.equation_abstol.as_ref()),
        join_domains(&equation.active_domains),
        span_label(equation.span)
    )
    .expect("write to string");
}

fn branch_ref_label(branch: &MirBranchRef) -> String {
    format!(
        "label:{} declared:{} pos:{} neg:{}",
        enc_str(&branch.label),
        branch
            .declared_name
            .as_deref()
            .map(enc_str)
            .unwrap_or_else(|| "-".to_string()),
        option_id(branch.pos_node.map(|id| id.index())),
        option_id(branch.neg_node.map(|id| id.index()))
    )
}

fn expr_ref_label(expr: Option<&HirExprRef>) -> String {
    expr.map(|expr| {
        format!(
            "id:{} kind:{} span:{}",
            expr.id.index(),
            enc_str(&expr.kind),
            span_label(expr.span)
        )
    })
    .unwrap_or_else(|| "-".to_string())
}

fn write_hir_expr_kind(out: &mut String, kind: &HirExprKind) {
    match kind {
        HirExprKind::NullArgument => out.push_str("null_argument"),
        HirExprKind::Number { value, raw } => {
            out.push_str("number value:");
            push_f64(out, *value);
            out.push_str(" raw:");
            push_encoded(out, raw);
        }
        HirExprKind::StringLiteral { value } => {
            out.push_str("string value:");
            push_encoded(out, value);
        }
        HirExprKind::Identifier { name } => {
            out.push_str("identifier name:");
            push_encoded(out, name);
        }
        HirExprKind::SystemFunction { name, args } => {
            out.push_str("system_function name:");
            push_encoded(out, name);
            out.push_str(" args:");
            push_expr_ids(out, args);
        }
        HirExprKind::Binary { op, left, right } => {
            out.push_str("binary op:");
            push_encoded(out, op);
            out.push_str(" left:");
            push_id(out, *left);
            out.push_str(" right:");
            push_id(out, *right);
        }
        HirExprKind::ArrayIndex {
            operand,
            lower,
            len,
        } => {
            out.push_str("array-index operand:");
            push_id(out, *operand);
            write!(out, " lower:{lower} len:{len}").expect("write to string");
        }
        HirExprKind::Unary { op, operand } => {
            out.push_str("unary op:");
            push_encoded(out, op);
            out.push_str(" operand:");
            push_id(out, *operand);
        }
        HirExprKind::Conditional {
            condition,
            then_expr,
            else_expr,
        } => {
            out.push_str("conditional condition:");
            push_id(out, *condition);
            out.push_str(" then:");
            push_id(out, *then_expr);
            out.push_str(" else:");
            push_id(out, *else_expr);
        }
        HirExprKind::Call { name, args } => {
            out.push_str("call name:");
            push_encoded(out, name);
            out.push_str(" args:");
            push_expr_ids(out, args);
        }
        HirExprKind::BranchAccess {
            access,
            kind,
            pos,
            neg,
        } => {
            write!(out, "branch_access kind:{kind:?} access:").expect("write to string");
            push_encoded(out, access);
            out.push_str(" pos:");
            push_encoded(out, pos);
            out.push_str(" neg:");
            push_encoded_or_dash(out, neg.as_ref());
        }
        HirExprKind::NamedBranchAccess { access, kind, name } => {
            write!(out, "named_branch_access kind:{kind:?} access:").expect("write to string");
            push_encoded(out, access);
            out.push_str(" name:");
            push_encoded(out, name);
        }
        HirExprKind::ArrayAccess {
            array,
            index,
            discrete_validity,
            packed,
        } => {
            out.push_str("array_access array:");
            push_encoded(out, array);
            out.push_str(" index:");
            push_id(out, *index);
            if let Some(name) = discrete_validity {
                out.push_str(" validity:");
                push_encoded(out, name);
            }
            write!(out, " packed:{packed:?}").expect("write to string");
        }
        HirExprKind::ArrayLiteral {
            elements,
            assignment_pattern,
        } => {
            write!(
                out,
                "array_literal assignment_pattern:{assignment_pattern} elements:"
            )
            .expect("write to string");
            push_expr_ids(out, elements);
        }
        HirExprKind::AnalogOperator { op } => write_analog_operator(out, op),
        HirExprKind::NoiseSource {
            process_id,
            source,
            operands,
            name,
        } => {
            write!(out, "noise_source process:{process_id} source:").expect("write to string");
            push_encoded(out, source);
            out.push_str(" operands:");
            push_expr_ids(out, operands);
            out.push_str(" name:");
            push_encoded_or_dash(out, name.as_ref());
        }
    }
}

fn write_analog_operator(out: &mut String, op: &HirAnalogOperator) {
    match op {
        HirAnalogOperator::Limit {
            proposed,
            candidate,
            type_metadata,
            selector,
        } => {
            out.push_str("analog_operator limit selector:");
            push_encoded(out, selector);
            out.push_str(" proposed:");
            push_id(out, *proposed);
            out.push_str(" candidate:");
            push_id(out, *candidate);
            out.push_str(" type_metadata:");
            out.push_str(&option_expr_id(*type_metadata));
        }
        HirAnalogOperator::LimiterArgument { argument } => {
            write!(out, "analog_operator limiter_argument {argument:?}").expect("write to string");
        }
    }
}

fn push_number(out: &mut String, mut value: usize) {
    let mut digits = [0_u8; 20];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend(digits[start..].iter().map(|&digit| char::from(digit)));
}

fn push_id(out: &mut String, id: super::ExprId) {
    push_number(out, id.index() as usize);
}

/// [`enc_str`], appended.
fn push_encoded(out: &mut String, value: &str) {
    out.push_str("s:");
    push_number(out, value.len());
    out.push(':');
    out.push_str(value);
}

/// [`option_smol`], appended.
fn push_encoded_or_dash(out: &mut String, value: Option<&SmolStr>) {
    match value {
        Some(value) => push_encoded(out, value),
        None => out.push('-'),
    }
}

/// The ids as [`enc_list`] writes them, appended.
fn push_expr_ids(out: &mut String, values: &[super::ExprId]) {
    out.push_str("list:");
    push_number(out, values.len());
    out.push_str(":[");
    for value in values {
        let digits = value.index().checked_ilog10().map_or(1, |tens| tens + 1);
        out.push_str("s:");
        push_number(out, digits as usize);
        out.push(':');
        push_id(out, *value);
    }
    out.push(']');
}

fn push_span(out: &mut String, span: SourceSpanRef) {
    push_number(out, span.source_file_id as usize);
    out.push(':');
    push_number(out, span.start as usize);
    out.push('-');
    push_number(out, span.end as usize);
}

/// [`f64_label`], appended.
fn push_f64(out: &mut String, value: f64) {
    if value.is_finite() {
        write!(out, "{value}").expect("write to string");
    } else {
        out.push_str(&f64_label(value));
    }
}

fn range_label(range: Option<&HirParamRange>) -> String {
    range
        .map(|range| {
            let mut label = format!(
                "min:{} max:{} min_parameter:{} max_parameter:{} min_expression:{} max_expression:{} min_exclusive:{} max_exclusive:{} exclude:{} exclude_parameters:{} exclude_expressions:{}",
                option_f64(range.min),
                option_f64(range.max),
                range
                    .min_parameter
                    .as_deref()
                    .map(enc_str)
                    .unwrap_or_else(|| "-".to_string()),
                range
                    .max_parameter
                    .as_deref()
                    .map(enc_str)
                    .unwrap_or_else(|| "-".to_string()),
                expr_ref_label(range.min_expression.as_ref()),
                expr_ref_label(range.max_expression.as_ref()),
                range.min_exclusive,
                range.max_exclusive,
                enc_list(
                    range
                        .exclude
                        .iter()
                        .map(|value| f64_label(*value))
                        .collect::<Vec<_>>()
                ),
                enc_list(
                    range
                        .exclude_parameters
                        .iter()
                        .map(|name| name.to_string())
                        .collect::<Vec<_>>()
                ),
                enc_list(
                    range
                        .exclude_expressions
                        .iter()
                        .map(|expression| expr_ref_label(Some(expression)))
                        .collect::<Vec<_>>()
                ),
            );
            if !range.intervals.is_empty() {
                let endpoint = |bound: &crate::types::RangeEndpoint<_>| match bound {
                    crate::types::RangeEndpoint::Constant(value) => f64_label(*value),
                    crate::types::RangeEndpoint::Unbounded => "-".to_string(),
                    crate::types::RangeEndpoint::Expression(e) => expr_ref_label(Some(e)),
                };
                label.push_str(" intervals:");
                label.push_str(&enc_list(range.intervals.iter().map(|i| format!(
                    "{} {} {} {} {}", i.excluded, i.lower_exclusive, i.upper_exclusive,
                    endpoint(&i.lower), endpoint(&i.upper)
                )).collect::<Vec<_>>()));
            }
            label
        })
        .unwrap_or_else(|| "-".to_string())
}

fn span_label(span: SourceSpanRef) -> String {
    let mut label = String::new();
    push_span(&mut label, span);
    label
}

fn parameter_dimensions_label(dimensions: &[HirParameterDimension]) -> String {
    enc_list(
        dimensions
            .iter()
            .map(|dimension| {
                format!(
                    "left={};right={};span={}",
                    expr_ref_label(Some(&dimension.left)),
                    expr_ref_label(Some(&dimension.right)),
                    span_label(dimension.span)
                )
            })
            .collect(),
    )
}

fn enc_str(value: &str) -> String {
    format!("s:{}:{}", value.len(), value)
}

fn enc_list(values: Vec<String>) -> String {
    let body = values
        .iter()
        .map(|value| enc_str(value))
        .collect::<Vec<_>>()
        .concat();
    format!("list:{}:[{}]", values.len(), body)
}

fn join_smol(values: &[SmolStr]) -> String {
    enc_list(values.iter().map(|value| value.to_string()).collect())
}

fn join_domains(values: &[MirAnalysisDomain]) -> String {
    enc_list(
        values
            .iter()
            .map(|value| analysis_domain_label(*value).to_string())
            .collect(),
    )
}

fn option_smol(value: Option<&SmolStr>) -> String {
    value
        .map(|value| enc_str(value))
        .unwrap_or_else(|| "-".to_string())
}

fn option_id(value: Option<u32>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn option_expr_id(value: Option<super::ExprId>) -> String {
    value
        .map(|value| value.index().to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn option_f64(value: Option<f64>) -> String {
    value.map(f64_label).unwrap_or_else(|| "-".to_string())
}

fn f64_label(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value == f64::INFINITY {
        "inf".to_string()
    } else if value == f64::NEG_INFINITY {
        "-inf".to_string()
    } else {
        value.to_string()
    }
}

fn value_type_label(value_type: CanonicalValueType) -> &'static str {
    match value_type {
        CanonicalValueType::Real => "real",
        CanonicalValueType::Integer => "integer",
        CanonicalValueType::String => "string",
        CanonicalValueType::Boolean => "boolean",
        CanonicalValueType::NatureAccess => "nature_access",
        CanonicalValueType::Void => "void",
        CanonicalValueType::Unknown => "unknown",
        CanonicalValueType::Error => "error",
    }
}

fn contribution_kind_label(kind: HirContributionKind) -> &'static str {
    match kind {
        HirContributionKind::Current => "current",
        HirContributionKind::Potential => "potential",
        HirContributionKind::Indirect => "indirect",
    }
}

fn analysis_domain_label(domain: MirAnalysisDomain) -> &'static str {
    match domain {
        MirAnalysisDomain::Dc => "dc",
        MirAnalysisDomain::Ac => "ac",
        MirAnalysisDomain::Transient => "transient",
        MirAnalysisDomain::Noise => "noise",
        MirAnalysisDomain::OperatingPoint => "operating_point",
    }
}

fn equation_kind_label(kind: MirEquationKind) -> &'static str {
    match kind {
        MirEquationKind::Current => "current",
        MirEquationKind::Potential => "potential",
        MirEquationKind::Indirect => "indirect",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_digests_reject_artifacts_folded_before_portable_math() {
        let artifact = crate::VerilogACompiler::default()
            .compile_canonical_ir("module m(p); inout p; electrical p; analog I(p)<+exp(46.191164527571246); endmodule")
            .unwrap();
        artifact.validate().unwrap();
        let profile = format!("numeric_profile={NUMERIC_PROFILE}\n");
        let before = |opening: String, expressions: &[HirExpression], closing: String| {
            assert!(opening.contains(&profile));
            let mut digest = StableDigest::from_text(&opening.replace(&profile, ""));
            digest_expressions(expressions, [&mut digest]);
            digest.append(&closing);
            SmolStr::from(digest.as_hex())
        };
        let mut old = artifact.clone();
        old.hir_digest = before(
            hir_opening(&old.hir),
            &old.hir.expressions,
            hir_closing(&old.hir),
        );
        assert!(old.validate().is_err());
        let mut old = artifact;
        old.mir_digest = before(
            mir_opening(&old.mir),
            &old.mir.expressions,
            mir_closing(&old.mir),
        );
        assert!(old.validate().is_err());
    }
}
