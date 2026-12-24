//! The Console's Compile channel: every Verilog-A compile the project keeps a
//! record of, oldest first, each with its module, how long it took, how it
//! ended, and every finding with the file and line it is on.
//!
//! The channel is read from the compile history each source keeps, so a
//! project reopened tomorrow lists the compiles it had today. Like every
//! Console log it only grows: a compile a history gains is added at its
//! foot, and a source deleted leaves its compiles listed. Another project
//! starts the channel again.

use rspice_vocabulary::diagnostics::{LogSeverity, LogSource};
use rspice_vocabulary::run_log::{RunLog, RunLogLine, RunLogSource};

use std::collections::BTreeMap;

use crate::state::{
    ProjectSourceCompileTrigger, ProjectSourceFindingSeverity, ProjectSourceId,
    ProjectSourceQualificationDisposition, ProjectSourceQualificationRecord, ProjectSourceRegistry,
};
use crate::workbench::app_state::diagnostic_store::DiagnosticRoute;

/// The Compile channel's lines, and the source each line's place is in.
#[derive(Debug, Clone, Default)]
pub struct VerilogACompileLog {
    log: RunLog,
    /// The source each line that names a place is in, by the line's
    /// position, in ascending order.
    sources: Vec<(usize, ProjectSourceId)>,
    /// The project the lines are of.
    project: Option<rspice_vocabulary::product::ProjectId>,
    /// Each source's last compile the lines list, by its sequence.
    read: BTreeMap<ProjectSourceId, u64>,
}

impl VerilogACompileLog {
    /// The channel's lines.
    #[must_use]
    pub fn log(&self) -> &RunLog {
        &self.log
    }

    /// Where the line at `position` names a place in a source, the route
    /// that opens it there.
    #[must_use]
    pub fn route(&self, position: usize) -> Option<DiagnosticRoute> {
        let place = self.log.source(position)?;
        let index = self
            .sources
            .binary_search_by_key(&position, |(at, _)| *at)
            .ok()?;
        Some(DiagnosticRoute::CodeDocument {
            bundle: self.sources[index].1,
            logical_path: place.file.as_str().into(),
            line: usize::try_from(place.line).ok().filter(|line| *line > 0),
            column: None,
        })
    }

    /// Add the compiles `project`'s source histories gained since they were
    /// last read, oldest first; another project than the one listed starts
    /// the channel again.
    pub fn refresh(
        &mut self,
        project: rspice_vocabulary::product::ProjectId,
        sources: &ProjectSourceRegistry,
    ) {
        if self.project != Some(project) {
            *self = Self {
                project: Some(project),
                ..Self::default()
            };
        }
        let read = &self.read;
        let mut compiles = sources
            .iter_bundles()
            .flat_map(|bundle| {
                let after = read.get(&bundle.id()).copied();
                bundle
                    .qualifications()
                    .iter()
                    .filter(move |record| after.is_none_or(|after| record.sequence() > after))
                    .map(move |record| (bundle.id(), record))
            })
            .collect::<Vec<_>>();
        if compiles.is_empty() {
            return;
        }
        compiles.sort_by_key(|(_, record)| (record.recorded_at_unix_ms, record.sequence()));
        for (bundle, record) in compiles {
            self.read.insert(bundle, record.sequence());
            let log = &mut self.log;
            log.push(RunLogLine {
                unix_ms: record.recorded_at_unix_ms,
                severity: match record.disposition {
                    ProjectSourceQualificationDisposition::Passed => LogSeverity::Info,
                    ProjectSourceQualificationDisposition::Failed => LogSeverity::Error,
                },
                source: LogSource::Run,
                message: compile_line(record),
            });
            for finding in &record.findings {
                let place = finding
                    .file
                    .as_ref()
                    .zip(finding.line)
                    .and_then(|(file, line)| {
                        Some(RunLogSource {
                            file: file.clone(),
                            line: u32::try_from(line).ok()?,
                        })
                    });
                let message = match &place {
                    Some(place) => {
                        let file = sources.get_bundle(bundle).map_or_else(
                            || place.file.clone(),
                            |held| held.shown_path(&place.file),
                        );
                        format!("{} ({file}:{})", finding.message, place.line)
                    }
                    None => finding.message.clone(),
                };
                if place.is_some() {
                    self.sources.push((log.lines().len(), bundle));
                }
                log.push_sourced(
                    RunLogLine {
                        unix_ms: record.recorded_at_unix_ms,
                        severity: match finding.severity {
                            ProjectSourceFindingSeverity::Error => LogSeverity::Error,
                            ProjectSourceFindingSeverity::Warning => LogSeverity::Warning,
                            ProjectSourceFindingSeverity::Information
                            | ProjectSourceFindingSeverity::Hint => LogSeverity::Info,
                        },
                        source: LogSource::Run,
                        message,
                    },
                    place,
                );
            }
        }
    }
}

/// The line that opens one compile: its module, how long it took and how it
/// ended. "Compiled opamp in 0.4 s: 1 warning",
/// "Compile of opamp failed in 0.2 s: 2 errors".
fn compile_line(record: &ProjectSourceQualificationRecord) -> String {
    let module = &record.selected_module;
    // A compile timed only by its stages (a new cell's starter module) took
    // their sum.
    let took = record
        .duration_ms
        .or_else(|| {
            record
                .stages
                .map(|stages| stages.read_ms + stages.check_ms + stages.build_ms)
        })
        .map(|ms| format!(" in {}", compile_duration_text(ms)))
        .unwrap_or_default();
    let stages = record
        .stages
        .map(|stages| {
            format!(
                " (read {}, checked {}, built {})",
                compile_duration_text(stages.read_ms),
                compile_duration_text(stages.check_ms),
                compile_duration_text(stages.build_ms)
            )
        })
        .unwrap_or_default();
    let counted = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    match record.disposition {
        ProjectSourceQualificationDisposition::Failed => format!(
            "Compile of {module}{} failed{took}{stages}: {}",
            match record.trigger {
                ProjectSourceCompileTrigger::Compile => "",
                ProjectSourceCompileTrigger::Run => " for a run",
            },
            counted(record.error_count.max(1), "error", "errors")
        ),
        ProjectSourceQualificationDisposition::Passed => {
            let compiled = match record.trigger {
                ProjectSourceCompileTrigger::Compile => format!("Compiled {module}"),
                ProjectSourceCompileTrigger::Run => format!("Compiled {module} for a run"),
            };
            let notes = record.findings.len().saturating_sub(record.warning_count);
            let mut advice = Vec::new();
            if record.warning_count > 0 {
                advice.push(counted(record.warning_count, "warning", "warnings"));
            }
            if notes > 0 {
                advice.push(counted(notes, "info", "info"));
            }
            if advice.is_empty() {
                format!("{compiled}{took}{stages}")
            } else {
                format!("{compiled}{took}{stages}: {}", advice.join(", "))
            }
        }
    }
}

/// A finished compile's time as the channel gives it: milliseconds under a
/// second, tenths of a second under a minute, then minutes and seconds.
#[must_use]
pub fn compile_duration_text(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1_000.0)
    } else {
        format!("{} min {:02} s", ms / 60_000, (ms / 1_000) % 60)
    }
}
