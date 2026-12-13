//! The check a Verilog-A source gets while it is being written.
//!
//! It reads the source as its compile does, through the preprocessor, the
//! parser and semantic analysis, and stops there: no code is generated, so a
//! check costs a fraction of a compile and can follow the writer's pauses.
//! The same pause gives the editor its reading of the source
//! ([`SourceReading`]): what the compile's front end reads in it, placed
//! where the writer wrote it, for the outline, hover, completion and the
//! language tools. The desktop checks on a thread of its own; the browser,
//! which has none to spare, checks in a worker kept for checks, beside the
//! one a compile uses.

use std::sync::Arc;

use rspice_design::project_sources::ProjectSourceBundle;
use rspice_veriloga::source_reading::SourceReading;
use rspice_veriloga::{
    CompileDiagnosticSeverity, NoPipelineControl, PipelineControl, VerilogACompiler,
};
use rspice_vocabulary::diagnostics::SourceDiagnostic;
use serde::{Deserialize, Serialize};

use super::ProjectVerilogACompileError;
#[cfg(not(target_arch = "wasm32"))]
use super::compile_service::CompileCancellation;

/// What stops a check: cancelled, or dropped with its last clone (the
/// editor let go of the check), the check stops, a constant function it is
/// evaluating included. The desktop's is a compile's own.
#[cfg(not(target_arch = "wasm32"))]
pub type CheckCancellation = CompileCancellation;
use super::diagnostics::{ProjectCompileDiagnostic, ProjectDiagnosticSeverity};
#[cfg(target_arch = "wasm32")]
pub use browser::CheckCancellation;

/// What reading `bundle` through semantic analysis finds: the errors that
/// stop the reading, or the warnings it reads past. Empty when the source
/// reads clean. `selected_module` is the module its compile builds, whose
/// name the build profile is checked for.
pub fn check_source(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
) -> Vec<SourceDiagnostic> {
    check_source_with_control(bundle, selected_module, &NoPipelineControl)
}

/// [`check_source`], stopped between its phases once `control` is
/// cancelled.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn check_source_with_control(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
    control: &dyn PipelineControl,
) -> Vec<SourceDiagnostic> {
    let findings = match read_source(bundle, selected_module, control) {
        Ok(warnings) => warnings,
        Err(error) => super::diagnostics::project_compile_outcome(bundle, Err(error))
            .err()
            .unwrap_or_default(),
    };
    findings.into_iter().map(SourceDiagnostic::from).collect()
}

fn read_source(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
    control: &dyn PipelineControl,
) -> Result<Vec<ProjectCompileDiagnostic>, ProjectVerilogACompileError> {
    let resolved = super::build_profile::resolve_veriloga_build_profile(bundle)
        .map_err(ProjectVerilogACompileError::BuildProfile)?;
    let selected_module = selected_module.or(match resolved.profile.entry_modules.as_slice() {
        [module] => Some(module.as_str()),
        _ => None,
    });
    if let Some(module) = selected_module {
        resolved
            .profile
            .validate_selected_module(module)
            .map_err(ProjectVerilogACompileError::BuildProfile)?;
    }
    let sources =
        super::build_profile::project_bundle_as_virtual_with_profile(bundle, &resolved.profile)
            .map_err(ProjectVerilogACompileError::SourceClosure)?;
    let prepared = VerilogACompiler::new(resolved.profile.compiler_options())
        .prepare_virtual_runtime_source_with_control(
            &sources,
            super::project_virtual_compile_limits(),
            control,
        )
        .map_err(|failure| ProjectVerilogACompileError::Virtual(Box::new(failure)))?;
    Ok(prepared
        .diagnostics()
        .iter()
        .map(|diagnostic| ProjectCompileDiagnostic {
            producer: "rspice.veriloga.compiler".to_owned(),
            code: diagnostic.code.clone(),
            severity: match diagnostic.severity {
                CompileDiagnosticSeverity::Error => ProjectDiagnosticSeverity::Error,
                CompileDiagnosticSeverity::Warning => ProjectDiagnosticSeverity::Warning,
            },
            message: Arc::from(diagnostic.message.as_str()),
            detail: Arc::from(""),
            source_path: diagnostic.path.clone(),
            source: None,
            byte_range: diagnostic
                .byte_start
                .zip(diagnostic.byte_end)
                .and_then(|(start, end)| (start <= end).then_some(start..end)),
            line: diagnostic.line,
            column: diagnostic.column,
        })
        .collect())
}

/// The editor's reading of `bundle` ([`SourceReading`]), under its build
/// profile's definitions and include paths as its compile would read it, or
/// under none when the profile does not read. `None` once `control` is
/// cancelled.
pub fn read_source_for_editor(
    bundle: &ProjectSourceBundle,
    control: &dyn PipelineControl,
) -> Option<SourceReading> {
    use super::build_profile::{
        VerilogABuildProfile, project_bundle_as_virtual_with_profile,
        resolve_veriloga_build_profile,
    };
    let profile = resolve_veriloga_build_profile(bundle).map_or_else(
        |_| VerilogABuildProfile::starter(bundle.root().logical_path()),
        |resolved| resolved.profile,
    );
    let sources = project_bundle_as_virtual_with_profile(bundle, &profile).ok()?;
    VerilogACompiler::new(profile.compiler_options()).read_virtual_source(
        &sources,
        super::project_virtual_compile_limits(),
        control,
    )
}

/// What a check answers: what it found, when findings were asked for, and
/// the editor's reading of the source, when it was not cancelled first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckAnswer {
    pub findings: Option<Vec<SourceDiagnostic>>,
    pub reading: Option<SourceReading>,
}

/// Check `bundle` (its findings only when `findings` asks for them) and
/// read it for the editor.
fn answer_check(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
    findings: bool,
    control: &dyn PipelineControl,
) -> CheckAnswer {
    let reading = read_source_for_editor(bundle, control);
    CheckAnswer {
        findings: findings
            .then(|| check_source_with_control(bundle, selected_module, control)),
        reading,
    }
}

/// Run [`check_source`] (when `findings` asks for its findings) and
/// [`read_source_for_editor`] on a thread of their own, send what they
/// answer, and call `wake` so the editor shows it. The check stops, a
/// constant function it is evaluating included, once `cancellation` is
/// cancelled or its requester keeps no clone of it (see
/// [`CompileCancellation`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn start_check(
    bundle: ProjectSourceBundle,
    selected_module: Option<String>,
    findings: bool,
    cancellation: CompileCancellation,
    sender: std::sync::mpsc::Sender<CheckAnswer>,
    wake: impl Fn() + Send + 'static,
) {
    let job = cancellation.job();
    drop(cancellation);
    std::thread::spawn(move || {
        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job.run(|| answer_check(&bundle, selected_module.as_deref(), findings, &job))
        }))
        .unwrap_or_else(|_| CheckAnswer {
            findings: findings.then(stopped_check_findings),
            reading: None,
        });
        let _ = sender.send(answer);
        wake();
    });
}

/// What a check that stopped without an answer finds: a fault in the
/// checker, not in the source. The source keeps it until it is edited, so a
/// check that cannot finish is not started again on the same text.
pub fn stopped_check_findings() -> Vec<SourceDiagnostic> {
    vec![SourceDiagnostic::from(ProjectCompileDiagnostic::new(
        "rspice.veriloga.compiler",
        "VA-COMPILER-FAULT",
        ProjectDiagnosticSeverity::Error,
        "The check of this source stopped on an internal fault. This is a fault in RSpice, \
         not in the source; Compile reports what the source holds.",
        "",
    ))]
}

/// 2: a request says whether it wants findings, and a response carries the
/// editor's reading of the source beside them.
const VERILOGA_CHECK_PROTOCOL_VERSION: u32 = 2;

/// A check the browser hands to its check worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerilogACheckRequest {
    protocol: u32,
    id: u32,
    bundle: ProjectSourceBundle,
    selected_module: Option<String>,
    findings: bool,
}

/// What the check worker found for the request of the same id.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerilogACheckResponse {
    protocol: u32,
    id: u32,
    answer: CheckAnswer,
}

impl VerilogACheckRequest {
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    fn new(
        id: u32,
        bundle: ProjectSourceBundle,
        selected_module: Option<String>,
        findings: bool,
    ) -> Self {
        Self {
            protocol: VERILOGA_CHECK_PROTOCOL_VERSION,
            id,
            bundle,
            selected_module,
            findings,
        }
    }
}

impl VerilogACheckResponse {
    /// Check the source `request` carries.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    fn from_request(request: VerilogACheckRequest) -> Result<Self, String> {
        if request.protocol != VERILOGA_CHECK_PROTOCOL_VERSION {
            return Err(format!(
                "Unsupported Verilog-A check protocol {}; expected {}.",
                request.protocol, VERILOGA_CHECK_PROTOCOL_VERSION
            ));
        }
        if request.id == 0 {
            return Err("Verilog-A check request id must be non-zero.".to_owned());
        }
        Ok(Self {
            protocol: VERILOGA_CHECK_PROTOCOL_VERSION,
            id: request.id,
            answer: answer_check(
                &request.bundle,
                request.selected_module.as_deref(),
                request.findings,
                &NoPipelineControl,
            ),
        })
    }

    /// The answer, when this answers the request `expected_id`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    fn into_answer(self, expected_id: u32) -> Result<CheckAnswer, String> {
        if self.protocol != VERILOGA_CHECK_PROTOCOL_VERSION {
            return Err(format!(
                "Unsupported Verilog-A check response protocol {}; expected {}.",
                self.protocol, VERILOGA_CHECK_PROTOCOL_VERSION
            ));
        }
        if self.id != expected_id {
            return Err(format!(
                "Stale Verilog-A check response id {}; expected {}.",
                self.id, expected_id
            ));
        }
        Ok(self.answer)
    }
}

/// The check worker's side: check the request `value` and answer it.
#[cfg(target_arch = "wasm32")]
pub fn run_check_request_value(
    value: wasm_bindgen::JsValue,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let request: VerilogACheckRequest = serde_wasm_bindgen::from_value(value)
        .map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))?;
    let response = VerilogACheckResponse::from_request(request)
        .map_err(|error| wasm_bindgen::JsValue::from_str(&error))?;
    serde_wasm_bindgen::to_value(&response)
        .map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
}

/// Check `bundle` in the browser's check worker, send what it finds, and
/// call `wake` so the editor shows it. A check the browser cannot run ends
/// without an answer (see [`stopped_check_findings`]).
#[cfg(target_arch = "wasm32")]
pub fn start_check(
    bundle: ProjectSourceBundle,
    selected_module: Option<String>,
    findings: bool,
    cancellation: CheckCancellation,
    sender: std::sync::mpsc::Sender<CheckAnswer>,
    wake: impl Fn() + 'static,
) {
    browser::start(
        bundle,
        selected_module,
        findings,
        &cancellation,
        sender,
        std::rc::Rc::new(wake),
    );
}

#[cfg(target_arch = "wasm32")]
mod browser;

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_vocabulary::diagnostics::DiagnosticSeverity;

    const PROBE: &str = "`include \"disciplines.vams\"\n\nmodule probe(p, n);\n  inout p, n;\n  electrical p, n;\n  real g;\n  analog begin\n    g = 2;\n    I(p, n) <+ g * V(p, n);\n  end\nendmodule\n";

    fn bundle(source: &str) -> ProjectSourceBundle {
        use rspice_design::project_sources::ProjectSourceOwner;
        ProjectSourceBundle::try_new(ProjectSourceOwner::ProjectWide, "probe.va", source, [], [])
            .expect("a valid bundle")
    }

    /// The browser's check worker answers the request it was sent, through
    /// the same protocol both ways, and its answer to another request or
    /// from another protocol is refused.
    #[test]
    fn a_check_request_crosses_to_the_worker_and_back_with_its_findings() {
        let request = VerilogACheckRequest::new(
            7,
            bundle(&PROBE.replace("g = 2;", "h = 2;")),
            Some("probe".to_owned()),
            true,
        );
        let carried: VerilogACheckRequest =
            serde_json::from_str(&serde_json::to_string(&request).expect("encoded"))
                .expect("decoded");
        let response = VerilogACheckResponse::from_request(carried).expect("checked");
        let carried: VerilogACheckResponse =
            serde_json::from_str(&serde_json::to_string(&response).expect("encoded"))
                .expect("decoded");
        assert!(carried.into_answer(8).is_err(), "another request's answer");
        let response = VerilogACheckResponse::from_request(request).expect("checked");
        let answer = response.into_answer(7).expect("its own answer");
        // The reading crosses with the findings, and reads the module.
        let reading = answer.reading.expect("the source is read");
        assert!(reading.modules.iter().any(|module| module.name == "probe"));
        let findings = answer.findings.expect("findings were asked for");
        assert!(
            findings
                .iter()
                .any(|finding| finding.severity == DiagnosticSeverity::Error),
            "{findings:?}"
        );

        let mut old = VerilogACheckRequest::new(9, bundle(PROBE), None, true);
        old.protocol = 0;
        assert!(VerilogACheckResponse::from_request(old).is_err());
        let unnumbered = VerilogACheckRequest::new(0, bundle(PROBE), None, true);
        assert!(VerilogACheckResponse::from_request(unnumbered).is_err());
    }

    /// A check held in a constant function that never returns stops once
    /// the editor lets go of it: a later edit, or the project closing.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_check_held_in_a_constant_function_stops_once_its_requester_lets_go() {
        use std::sync::mpsc;
        let spinning = PROBE.replace(
            "  real g;\n",
            "  function integer spin(input integer n);\n    begin spin = n; while (spin > 0) spin = spin + 0; end\n  endfunction\n  localparam integer N = spin(1);\n  genvar i;\n  generate for (i = 0; i < N; i = i + 1) begin : s end endgenerate\n  real g;\n",
        );
        let (sender, receiver) = mpsc::channel();
        let cancellation = CompileCancellation::default();
        start_check(
            bundle(&spinning),
            Some("probe".to_owned()),
            true,
            cancellation.clone(),
            sender,
            || {},
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(cancellation);
        receiver
            .recv_timeout(std::time::Duration::from_secs(120))
            .expect("the stopped check answers");
    }

    #[test]
    fn a_clean_source_reads_clean_and_an_undeclared_name_is_placed_where_it_was_written() {
        for module in [None, Some("probe")] {
            assert!(
                check_source(&bundle(PROBE), module).is_empty(),
                "{:#?}",
                check_source(&bundle(PROBE), module)
            );
        }
        let broken = PROBE.replace("<+ g *", "<+ gain *");
        let findings = check_source(&bundle(&broken), Some("probe"));
        let [finding] = findings.as_slice() else {
            panic!("one error: {findings:#?}");
        };
        assert_eq!(finding.severity, DiagnosticSeverity::Error);
        assert_eq!(finding.source_path.as_deref(), Some("probe.va"));
        assert_eq!((finding.line, finding.column), (Some(9), Some(16)));
        assert!(finding.message.contains("gain"), "{}", finding.message);
    }

    #[test]
    fn a_syntax_error_is_a_finding_of_its_own() {
        let broken = PROBE.replace("g = 2;", "g = 2");
        let findings = check_source(&bundle(&broken), None);
        assert!(
            findings
                .iter()
                .any(|finding| finding.severity == DiagnosticSeverity::Error
                    && finding.line.is_some()),
            "{findings:#?}"
        );
    }
}
