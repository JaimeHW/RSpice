//! The Verilog-A modules a run compiled.
//!
//! A run compiles each project Verilog-A source its design instantiates, as
//! the source stands when the run starts. The module's cell then takes in the
//! parameters it declares, and the module reads as compiled, by the run, in
//! the source's compile history. A module whose ports are not its cell's any
//! more keeps reading as edited since the last compile: its new ports would
//! redraw the instances the run solved, which is left to a compile the reader
//! asks for.

use rspice_simulation::execution::AuthorizedRunDispatch;
use rspice_simulation::veriloga::PreparedVerilogARuntime;
use rspice_vocabulary::product::ContentDigest;

use crate::state::{
    CellViewRef, ProjectSourceCompileTrigger, ProjectSourceId, ProjectSourceOwner,
    ProjectSourceQualificationDisposition,
};

use super::Model;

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

/// A module a run compiled, whose source's compile history does not have it
/// as compiled at the text the run read.
#[derive(Clone)]
pub(super) struct RunCompiledModule {
    bundle: ProjectSourceId,
    closure_digest: ContentDigest,
    module: String,
    view: CellViewRef,
    runtime: PreparedVerilogARuntime,
}

impl Model {
    /// Hold each module the run `dispatch` starts compiled, where its
    /// source's compile history does not have it as compiled at that text,
    /// for [`Self::take_in_run_compiles`]. The deck names each source by the
    /// text it compiles.
    pub fn note_veriloga_run(&mut self, dispatch: &AuthorizedRunDispatch) {
        let keys = compiled_source_keys(dispatch.executable_netlist());
        let project = self.workspace.content.project.id();
        let mut compiled = Vec::new();
        for bundle in self.workspace.content.project_sources.iter_bundles() {
            let prefix = format!("__rspice_project__/{project}/{}/", bundle.id());
            if !keys.iter().any(|key| key.starts_with(&prefix)) {
                continue;
            }
            // The module a cell view's source is compiled as is the one its
            // view selects, under the key the run names it by while its text
            // stands as the run read it.
            let ProjectSourceOwner::CellView { reference } = bundle.owner() else {
                continue;
            };
            let Some(binding) = crate::state::workspace::project_veriloga_binding_for_view(
                &self.workspace,
                &self.library_manager,
                reference,
            )
            .ok()
            .filter(|binding| keys.contains(&binding.source_key())) else {
                continue;
            };
            let module = binding.selected_module();
            let already = bundle
                .qualification_at(Some(module), bundle.closure_digest())
                .is_some_and(|record| {
                    record.disposition == ProjectSourceQualificationDisposition::Passed
                });
            if already {
                continue;
            }
            if let Some(runtime) = dispatch.veriloga_runtime(binding.source_key()) {
                compiled.push(RunCompiledModule {
                    bundle: bundle.id(),
                    closure_digest: bundle.closure_digest(),
                    module: module.to_owned(),
                    view: reference.clone(),
                    runtime: runtime.clone(),
                });
            }
        }
        self.run_compiled_modules.retain(|held| {
            !compiled
                .iter()
                .any(|module| (module.bundle, &module.module) == (held.bundle, &held.module))
        });
        self.run_compiled_modules.extend(compiled);
    }

    /// Give each cell whose module the last runs compiled the parameters the
    /// module declares, and keep the module as compiled, by a run, in its
    /// source's compile history. A module whose cell does not take it in, and
    /// one whose text has moved since, is let go. A dialog over the design
    /// may hold an instance's parameters, so this is called while none is
    /// open.
    pub fn take_in_run_compiles(&mut self) {
        for compiled in std::mem::take(&mut self.run_compiled_modules) {
            let RunCompiledModule {
                bundle: id,
                closure_digest,
                module,
                view,
                runtime,
            } = compiled;
            let stands = self
                .workspace
                .content
                .project_sources
                .get_bundle(id)
                .is_some_and(|bundle| bundle.closure_digest() == closure_digest);
            let taken = stands
                && runtime
                    .compile_report()
                    .is_ok_and(|report| self.take_in_compiled_parameters(&view, &report));
            if !taken {
                continue;
            }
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
