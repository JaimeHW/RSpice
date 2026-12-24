//! The Verilog-A text each run of the session compiled.
//!
//! A run compiles each project Verilog-A source its design instantiates, as
//! the source stands when the run starts. Each is kept here with the run, by
//! the revision it compiled, so the run's values are known to be of another
//! module once the source is edited; and the module reads as compiled, by the
//! run, in the source's compile history.

use std::collections::BTreeMap;

use crate::state::{
    ProjectSourceCompileTrigger, ProjectSourceId, ProjectSourceOwner,
    ProjectSourceQualificationDisposition,
};

use super::Model;

/// The sources each run compiled: each source, by the revision of its text
/// the run compiled. A revision of 0 is text that had moved before the run
/// started.
#[derive(Debug, Clone, Default)]
pub struct VerilogARunSources {
    runs: BTreeMap<u64, Vec<(ProjectSourceId, u64)>>,
}

impl VerilogARunSources {
    /// Whether a source run `run_sequence` compiled has changed since.
    fn moved_since(&self, run_sequence: u64, model: &Model) -> bool {
        self.runs.get(&run_sequence).is_some_and(|sources| {
            sources.iter().any(|(id, revision)| {
                model
                    .workspace
                    .content
                    .project_sources
                    .get_bundle(*id)
                    .is_none_or(|bundle| bundle.revision().get() != *revision)
            })
        })
    }
}

/// The source key of each project Verilog-A source `netlist` compiles: the
/// quoted name of each of its `.veriloga` cards.
fn compiled_source_keys(netlist: &str) -> Vec<&str> {
    netlist
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let card = line.get(..9)?;
            if !card.eq_ignore_ascii_case(".veriloga") {
                return None;
            }
            let quoted = line[9..].trim_start().strip_prefix('"')?;
            quoted.split('"').next()
        })
        .collect()
}

impl Model {
    /// Keep the project Verilog-A sources run `run_sequence` compiles, read
    /// off the deck it runs, `netlist`, which names each one by the text it
    /// compiles. A module the run compiles that its source's compile history
    /// does not have as compiled at that text is kept there as compiled, by
    /// a run.
    pub fn note_veriloga_run(&mut self, run_sequence: u64, netlist: &str) {
        let keys = compiled_source_keys(netlist);
        let project = self.workspace.content.project.id();
        let mut kept = Vec::new();
        let mut compiled = Vec::new();
        for bundle in self.workspace.content.project_sources.iter_bundles() {
            let prefix = format!("__rspice_project__/{project}/{}/", bundle.id());
            if !keys.iter().any(|key| key.starts_with(&prefix)) {
                continue;
            }
            // The module a cell view's source is compiled as is the one its
            // view selects, under the key the run names it by while its text
            // stands as the run read it.
            let binding = match bundle.owner() {
                ProjectSourceOwner::CellView { reference } => {
                    crate::state::workspace::project_veriloga_binding_for_view(
                        &self.workspace,
                        &self.library_manager,
                        reference,
                    )
                    .ok()
                }
                ProjectSourceOwner::ProjectWide => None,
            }
            .filter(|binding| keys.contains(&binding.source_key()));
            let Some(binding) = binding else {
                kept.push((bundle.id(), 0));
                continue;
            };
            kept.push((bundle.id(), bundle.revision().get()));
            let module = binding.selected_module();
            let already = bundle
                .qualification_at(Some(module), bundle.closure_digest())
                .is_some_and(|record| {
                    record.disposition == ProjectSourceQualificationDisposition::Passed
                });
            if !already {
                compiled.push((bundle.id(), module.to_owned()));
            }
        }
        let retained = &self.simulation.retained.runs;
        self.veriloga_run_sources
            .runs
            .retain(|sequence, _| retained.iter().any(|run| run.id == *sequence));
        if !kept.is_empty() {
            self.veriloga_run_sources.runs.insert(run_sequence, kept);
        }
        for (id, module) in compiled {
            let Some(bundle) = self.workspace.content.project_sources.get_bundle(id) else {
                continue;
            };
            let kept = super::compile_record(
                bundle,
                super::CompileRecordInputs {
                    report: None,
                    diagnostics: &[],
                    selected_module: Some(&module),
                    duration: None,
                    trigger: ProjectSourceCompileTrigger::Run,
                    passed: true,
                },
            )
            .and_then(|attempt| {
                self.workspace
                    .content
                    .append_project_source_qualification(id, attempt)
                    .map_err(|error| error.to_string())
            });
            if let Err(error) = kept {
                self.record(
                    crate::diagnostics::LogSeverity::Warning,
                    crate::diagnostics::LogSource::VerilogA,
                    format!(
                        "The run compiled {module}, but its compile could not be recorded: {error}"
                    ),
                );
            }
        }
    }

    /// Keep what the compiler found in each of `modules`, which it refused
    /// as a run compiled them, in the source's compile history: the module
    /// then reads as failed, with its errors listed where they were written.
    /// A module whose text the history already has as failed is not kept
    /// again, and one whose text has moved since is let go.
    pub fn keep_refused_veriloga(
        &mut self,
        modules: &[rspice_simulation::preparation::RefusedVerilogAModule],
    ) {
        for refused in modules {
            let Some(bundle) = self
                .workspace
                .content
                .project_sources
                .get_bundle(refused.bundle)
                .filter(|bundle| bundle.closure_digest() == refused.closure_digest)
            else {
                continue;
            };
            if self.lists_errors_of_module(refused.bundle, &refused.module) {
                continue;
            }
            let kept = super::compile_record(
                bundle,
                super::CompileRecordInputs {
                    report: None,
                    diagnostics: &refused.findings,
                    selected_module: Some(&refused.module),
                    duration: None,
                    trigger: ProjectSourceCompileTrigger::Run,
                    passed: false,
                },
            )
            .and_then(|attempt| {
                self.workspace
                    .content
                    .append_project_source_qualification(refused.bundle, attempt)
                    .map_err(|error| error.to_string())
            });
            // What could not be kept is still stated, by the finding that
            // stopped the run.
            if let Err(error) = kept {
                log::warn!(
                    "the refused compile of {} was not recorded: {error}",
                    refused.module
                );
            }
        }
    }

    /// Whether the compile history of `bundle` has `module`, at the text the
    /// source holds now, as refused for errors: what lists each of them at
    /// its file and line.
    #[must_use]
    pub fn lists_errors_of_module(&self, bundle: ProjectSourceId, module: &str) -> bool {
        self.workspace
            .content
            .project_sources
            .get_bundle(bundle)
            .and_then(|bundle| bundle.qualification_at(Some(module), bundle.closure_digest()))
            .is_some_and(|record| {
                record.disposition == ProjectSourceQualificationDisposition::Failed
                    && record.error_count > 0
            })
    }

    /// Whether a Verilog-A source the shown run compiled has been edited
    /// since: its values are then of another module than the one the drawing
    /// now instantiates.
    #[must_use]
    pub fn veriloga_changed_since_shown_run(&self) -> bool {
        self.simulation
            .active_run()
            .is_some_and(|run| self.veriloga_run_sources.moved_since(run.id, self))
    }

    /// Add the compiles the source histories gained to the Console's Compile
    /// channel.
    pub fn refresh_veriloga_compile_log(&mut self) {
        self.veriloga_compile_log.refresh(
            self.workspace.content.project.id(),
            &self.workspace.content.project_sources,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::compiled_source_keys;

    #[test]
    fn the_keys_are_read_off_every_veriloga_card_whatever_its_case() {
        let netlist = "* deck\nX1 a b amp\n.veriloga \"__rspice_project__/p/b/d/m/amp.va\" amp\n  .VERILOGA  \"k2\" x\n.end\n";
        assert_eq!(
            compiled_source_keys(netlist),
            ["__rspice_project__/p/b/d/m/amp.va", "k2"]
        );
    }
}
