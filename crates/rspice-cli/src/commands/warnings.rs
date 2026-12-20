//! Typed, duplicate-free run warnings. Parallel builds often discover the
//! same mixed boundary and compiler assumptions at every solve.
use rspice_core::circuit::{ConverterGroup, ConverterInsertion, ConverterSource};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialOrd, Ord, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Warning {
    pub code: String,
    pub path: Option<String>,
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RunWarnings(Arc<Mutex<BTreeSet<Warning>>>);

impl RunWarnings {
    pub(crate) fn entries(&self) -> Vec<Warning> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    fn record(&self, warning: Warning) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(warning)
    }

    pub(crate) fn netlist(&self, netlist: &rspice_core::Netlist, quiet: bool) {
        for diagnostic in &netlist.diagnostics {
            if diagnostic.severity == rspice_core::netlist::DiagnosticSeverity::Warning {
                self.record(Warning {
                    code: diagnostic.code.clone(),
                    path: diagnostic.origin.as_ref().and_then(|location| {
                        location
                            .path
                            .as_ref()
                            .map(|path| path.display().to_string())
                    }),
                    line: (diagnostic.line != 0).then_some(diagnostic.line),
                    message: diagnostic.message.clone(),
                });
            }
        }
        crate::commands::emit_netlist_diagnostics(
            netlist,
            quiet && !crate::observability::machine_diagnostics(),
        );
    }

    pub(crate) fn warn(&self, code: &str, message: String, quiet: bool) {
        let added = self.record(Warning {
            code: code.into(),
            path: None,
            line: None,
            message: message.clone(),
        });
        if added && (!quiet || crate::observability::machine_diagnostics()) {
            crate::observability::diagnostic(code, None, format_args!("Warning: {message}"));
        }
    }

    pub(crate) fn compiler(
        &self,
        diagnostic: &rspice_veriloga::SourceCompileDiagnostic,
        quiet: bool,
    ) {
        if diagnostic.severity == rspice_veriloga::CompileDiagnosticSeverity::Warning
            && !self.record(Warning {
                code: diagnostic.code.clone(),
                message: diagnostic.message.clone(),
                path: diagnostic.path.clone(),
                line: diagnostic.line,
            })
        {
            return;
        }
        if !quiet || crate::observability::machine_diagnostics() {
            crate::observability::compiler_diagnostic(diagnostic);
        }
    }
}

/// Use actual construction records, including the physical levels a rule
/// selected. A converter with explicitly selected rails needs no supply guess.
pub(crate) fn converter_warnings(
    records: &[ConverterInsertion],
    groups: &[ConverterGroup],
    mut report: impl FnMut(&'static str, String),
) {
    for record in records {
        if let Some(supply) = &record.supply {
            match &supply.source {
                ConverterSource::Default(level) => report(
                    "DEFAULT_BOUNDARY_SUPPLY",
                    format!(
                        "No supply reaches boundary net '{}' for {}. Using {level} V.",
                        record.boundary, record.module,
                    ),
                ),
                ConverterSource::Inferred { source, level } => report(
                    "INFERRED_BOUNDARY_SUPPLY",
                    format!(
                        "Boundary net '{}' for {} uses {level} V inferred from {source}.",
                        record.boundary, record.module,
                    ),
                ),
                _ => {}
            }
        }
    }
    for group in groups {
        if let Some(message) = group.default_warning() {
            report("DEFAULT_CONVERTER", message);
        }
    }
}
