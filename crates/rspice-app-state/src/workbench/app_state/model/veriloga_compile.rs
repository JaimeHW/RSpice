//! A Verilog-A source's compile, as the receipt the source editor keeps.
//!
//! A receipt speaks for one exact revision of a source bundle: its findings
//! are bound to that revision, so an edit since makes them history. A compile
//! the reader starts is published from the report its worker returns; a
//! starter module, which no reader could compile before its view exists, is
//! compiled here in place.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use std::sync::Arc;

use rspice_simulation::project_veriloga::VerilogASourceOperationToken;
use rspice_veriloga::{RuntimeCompileReport, RuntimeTarget};
use rspice_vocabulary::diagnostics::{
    DiagnosticSeverity as SourceEditorSeverity, SourceDiagnostic as SourceEditorDiagnostic,
};

use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::state::{ProjectSourceBundle, VerilogACompileReceipt};

/// Compile `bundle`'s `selected_module` in place, as the receipt a published
/// compile carries. Refused with the compiler's findings, bound to the
/// bundle's revision.
pub fn compile_project_bundle_receipt(
    project_id: crate::product::ProjectId,
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
) -> Result<VerilogACompileReceipt, Vec<SourceEditorDiagnostic>> {
    let token = VerilogASourceOperationToken::capture(project_id, bundle, selected_module);
    match rspice_simulation::project_veriloga::receipt::compile_project_bundle_receipt(
        project_id,
        bundle,
        selected_module,
    ) {
        Ok((compilation, diagnostics)) => receipt_projection(compilation, diagnostics)
            .map_err(|error| vec![diagnostic_capacity_failure(token, error)]),
        Err(diagnostics) => Err(diagnostics
            .into_iter()
            .map(|diagnostic| bind_to_compile(SourceEditorDiagnostic::from(diagnostic), token))
            .collect()),
    }
}

/// `diagnostic` bound to the compile `token` names, in the document it was
/// found in: two findings in different documents are two findings.
fn bind_to_compile(
    diagnostic: SourceEditorDiagnostic,
    token: VerilogASourceOperationToken,
) -> SourceEditorDiagnostic {
    let document_id = diagnostic
        .source_path
        .clone()
        .unwrap_or_else(|| token.bundle_id.to_string().into());
    diagnostic.bind_validation(
        document_id,
        token.revision,
        token.closure_digest.to_string(),
    )
}

/// The receipt of the compile `token` names, from the report its worker
/// returned for `bundle`.
pub fn receipt_from_report(
    token: VerilogASourceOperationToken,
    report: &RuntimeCompileReport,
    bundle: Option<&ProjectSourceBundle>,
    cells: Option<&[rspice_veriloga::ExternalCell]>,
    delay_select: rspice_veriloga::canonical_ir::digital::DigitalDelaySelect,
) -> Result<VerilogACompileReceipt, String> {
    let (compilation, diagnostics) =
        rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt::from_report_against(
            token,
            report,
            bundle,
            cells,
            delay_select,
        )?;
    receipt_projection(compilation, diagnostics)
}

fn receipt_projection(
    compilation: rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt,
    diagnostics: Vec<rspice_simulation::project_veriloga::diagnostics::ProjectCompileDiagnostic>,
) -> Result<VerilogACompileReceipt, String> {
    let token = compilation.token();
    let report = compilation.report();
    let diagnostics = diagnostics
        .into_iter()
        .map(|diagnostic| bind_to_compile(SourceEditorDiagnostic::from(diagnostic), token))
        .collect();
    let diagnostics = Arc::new(SourceDiagnosticCollection::try_new(diagnostics)?);
    Ok(VerilogACompileReceipt {
        bytecode_available: report.targets.is_available(RuntimeTarget::BytecodeVm),
        diagnostics,
        compilation,
        interface: None,
        placement: None,
    })
}

/// What a compile of a module found and how it went, as the bundle's compile
/// history keeps it.
pub struct CompileRecordInputs<'a> {
    /// The compiler's report of a compile that passed; `None` for one that
    /// was refused.
    pub report: Option<&'a RuntimeCompileReport>,
    pub diagnostics: &'a [SourceEditorDiagnostic],
    /// The module the view selects, where the compiler did not report one.
    pub selected_module: Option<&'a str>,
    pub duration: Option<std::time::Duration>,
    pub trigger: crate::state::ProjectSourceCompileTrigger,
    /// Whether the compile passed. A compile a run made passes with no
    /// report kept here.
    pub passed: bool,
}

/// The compile history entry for a compile of `bundle` as it stands now.
pub fn compile_record(
    bundle: &ProjectSourceBundle,
    inputs: CompileRecordInputs<'_>,
) -> Result<crate::state::ProjectSourceQualificationAttempt, String> {
    use sha2::Digest as _;

    let CompileRecordInputs {
        report,
        diagnostics,
        selected_module,
        duration,
        trigger,
        passed,
    } = inputs;
    let resolved =
        rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(bundle)?;
    let selected_module = report
        .map(|report| report.abi.module_name.to_string())
        .or_else(|| selected_module.map(str::to_owned))
        .or_else(|| resolved.profile.entry_modules.first().cloned())
        .unwrap_or_else(|| {
            rspice_simulation::project_veriloga::build_profile::module_name_from_path(
                bundle.root().logical_path(),
            )
        });
    let report_bytes = match report {
        Some(report) => serde_json::to_vec(report),
        None => serde_json::to_vec(diagnostics),
    }
    .map_err(|error| format!("could not encode the compile report: {error}"))?;
    let report_digest =
        crate::product::ContentDigest::from_bytes(sha2::Sha256::digest(&report_bytes).into());
    let targets = report
        .map(|report| {
            report
                .targets
                .all()
                .iter()
                .map(|target| crate::state::ProjectSourceQualificationTarget {
                    name: target.target.label().to_owned(),
                    readiness: runtime_readiness_label(target.readiness).to_owned(),
                    maturity: runtime_maturity_label(target.maturity).to_owned(),
                    detail: target.detail.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let checks = report
        .map(|report| {
            report
                .specialist
                .checks
                .iter()
                .map(|check| crate::state::ProjectSourceQualificationCheck {
                    name: specialist_check_label(check.kind).to_owned(),
                    disposition: specialist_disposition_label(check.disposition).to_owned(),
                    findings: check.findings,
                    detail: check.detail.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let count = |severity: SourceEditorSeverity| {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == severity)
            .count()
    };
    let recorded_at_unix_ms = crate::time_compat::unix_epoch()
        .as_millis()
        .try_into()
        .map_err(|_| "the compile time exceeds the range a record can hold".to_owned())?;
    Ok(crate::state::ProjectSourceQualificationAttempt {
        attempt_id: uuid::Uuid::new_v4(),
        recorded_at_unix_ms,
        source_revision: bundle.revision().get(),
        source_closure_digest: bundle.closure_digest(),
        profile_digest: resolved.digest,
        package_name: resolved.profile.package.name,
        package_version: resolved.profile.package.version,
        selected_module,
        compiler_version: env!("CARGO_PKG_VERSION").to_owned(),
        disposition: if passed {
            crate::state::ProjectSourceQualificationDisposition::Passed
        } else {
            crate::state::ProjectSourceQualificationDisposition::Failed
        },
        report_digest,
        targets,
        checks,
        error_count: count(SourceEditorSeverity::Error),
        warning_count: count(SourceEditorSeverity::Warning),
        duration_ms: duration
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        stages: report.map(|report| compile_stages(&report.metrics)),
        findings: diagnostics
            .iter()
            .map(|diagnostic| recorded_finding(diagnostic, bundle.root().logical_path()))
            .collect(),
        trigger,
    })
}

/// How long the compiler took to read the text, to check it and to build
/// what runs, from the time it kept of each of its phases.
fn compile_stages(
    metrics: &rspice_veriloga::PipelineMetrics,
) -> crate::state::ProjectSourceCompileStages {
    use rspice_veriloga::PipelinePhase;
    let mut nanos = [0_u64; 3];
    for timing in &metrics.phases {
        let stage = match timing.phase {
            PipelinePhase::Preprocess | PipelinePhase::Lex | PipelinePhase::Parse => 0,
            PipelinePhase::Semantic => 1,
            _ => 2,
        };
        nanos[stage] = nanos[stage].saturating_add(timing.elapsed_nanos);
    }
    let ms = |nanos: u64| nanos / 1_000_000;
    crate::state::ProjectSourceCompileStages {
        read_ms: ms(nanos[0]),
        check_ms: ms(nanos[1]),
        build_ms: ms(nanos[2]),
    }
}

/// `diagnostic` as the compile history keeps it. A finding in text read
/// without a document name is in the source's main file, `root`.
fn recorded_finding(
    diagnostic: &SourceEditorDiagnostic,
    root: &str,
) -> crate::state::ProjectSourceQualificationFinding {
    use crate::state::ProjectSourceFindingSeverity as Severity;
    crate::state::ProjectSourceQualificationFinding {
        severity: match diagnostic.severity {
            SourceEditorSeverity::Hint => Severity::Hint,
            SourceEditorSeverity::Info => Severity::Information,
            SourceEditorSeverity::Warning => Severity::Warning,
            SourceEditorSeverity::Error => Severity::Error,
        },
        producer: diagnostic.canonical.source.to_string(),
        code: diagnostic.code().to_owned(),
        message: diagnostic.message.to_string(),
        detail: diagnostic.detail.to_string(),
        file: Some(diagnostic.source_path.as_deref().unwrap_or(root).to_owned()),
        line: diagnostic.line,
        column: diagnostic.column,
    }
}

/// The findings `record` keeps, as the editor's findings about the text it
/// compiled: what a reopened project lists for a compile of an earlier
/// session.
pub fn recorded_findings(
    bundle_id: crate::state::ProjectSourceId,
    record: &crate::state::ProjectSourceQualificationRecord,
) -> SourceDiagnosticCollection {
    use crate::state::ProjectSourceFindingSeverity as Severity;
    let findings = record
        .findings
        .iter()
        .map(|finding| {
            SourceEditorDiagnostic::current(
                finding.producer.clone(),
                finding.code.clone(),
                match finding.severity {
                    Severity::Hint => SourceEditorSeverity::Hint,
                    Severity::Information => SourceEditorSeverity::Info,
                    Severity::Warning => SourceEditorSeverity::Warning,
                    Severity::Error => SourceEditorSeverity::Error,
                },
                finding.message.as_str(),
                finding.detail.as_str(),
                finding.file.clone(),
                None,
                None,
                finding.line,
                finding.column,
            )
            .bind_validation(
                finding
                    .file
                    .clone()
                    .unwrap_or_else(|| bundle_id.to_string()),
                record.source_revision,
                record.source_closure_digest.to_string(),
            )
        })
        .collect();
    SourceDiagnosticCollection::try_new(findings).unwrap_or_default()
}

const fn runtime_readiness_label(
    readiness: rspice_veriloga::RuntimeTargetReadiness,
) -> &'static str {
    use rspice_veriloga::RuntimeTargetReadiness;
    match readiness {
        RuntimeTargetReadiness::Available => "available",
        RuntimeTargetReadiness::Unavailable => "unavailable",
        RuntimeTargetReadiness::Rejected => "rejected",
    }
}

const fn runtime_maturity_label(maturity: rspice_veriloga::RuntimeTargetMaturity) -> &'static str {
    use rspice_veriloga::RuntimeTargetMaturity;
    match maturity {
        RuntimeTargetMaturity::Production => "production",
        RuntimeTargetMaturity::Preview => "preview",
        RuntimeTargetMaturity::QualificationOnly => "qualification-only",
    }
}

const fn specialist_check_label(check: rspice_veriloga::SpecialistCheckKind) -> &'static str {
    use rspice_veriloga::SpecialistCheckKind;
    match check {
        SpecialistCheckKind::HiddenState => "hidden-state",
        SpecialistCheckKind::Discontinuity => "discontinuity",
        SpecialistCheckKind::UnitsAndRanges => "units-and-ranges",
        SpecialistCheckKind::Convergence => "convergence",
        SpecialistCheckKind::Portability => "portability",
    }
}

const fn specialist_disposition_label(
    disposition: rspice_veriloga::SpecialistCheckDisposition,
) -> &'static str {
    use rspice_veriloga::SpecialistCheckDisposition;
    match disposition {
        SpecialistCheckDisposition::Evaluated => "evaluated",
        SpecialistCheckDisposition::Findings => "findings",
        SpecialistCheckDisposition::EvidenceOnly => "evidence-only",
        SpecialistCheckDisposition::NotEvaluated => "not-evaluated",
    }
}

/// Keep the starter compile of a module made at its creation in `bundle`'s
/// compile history, as every compile of it is kept.
pub fn record_starter_compile(
    bundle: &mut ProjectSourceBundle,
    receipt: &VerilogACompileReceipt,
) -> Result<(), String> {
    let attempt = compile_record(
        bundle,
        CompileRecordInputs {
            report: Some(receipt.compilation.report()),
            diagnostics: receipt.diagnostics.as_slice(),
            selected_module: None,
            duration: None,
            trigger: crate::state::ProjectSourceCompileTrigger::Compile,
            passed: true,
        },
    )?;
    bundle
        .append_qualification(attempt)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// The one finding that stands for a compile whose findings exceed what a
/// diagnostic collection holds.
pub fn diagnostic_capacity_failure(
    token: VerilogASourceOperationToken,
    detail: String,
) -> SourceEditorDiagnostic {
    SourceEditorDiagnostic::current(
        "rspice.diagnostics",
        "DIAGNOSTIC-CAPACITY",
        SourceEditorSeverity::Error,
        "Diagnostic collection exceeded the supported maximum",
        detail,
        None,
        None,
        None,
        None,
        None,
    )
    .bind_validation(
        token.bundle_id.to_string(),
        token.revision,
        token.closure_digest.to_string(),
    )
}
