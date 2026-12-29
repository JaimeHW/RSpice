//! Read-only adapters for the same projection and run preparation used by the application.

use crate::{
    abort::ProcessAbort,
    cli::{CliError, Config, ProjectNetlistArgs},
};
use rspice_design::{
    drc::{CheckWaivers, DrcConfig},
    hierarchy::HierarchySourceFiles,
    library::ViewType,
    projection::{
        ConfigurationExecutionProjection, DesignProjectionCache, ProjectionContext,
        ProjectionSources, SchematicSource,
    },
    schematic::{component::LibraryCellInstance, owned::Schematic},
    stimulus_library::definition::StoredDataFile,
};
use rspice_model_library::shipped::ProjectDevices;
use rspice_project::{ProjectFile, reference_from_key};
use rspice_simulation::{
    analysis_preparation::AnalysisInputs,
    execution::{
        PreparedRunSnapshot,
        preparation::{
            NetlistOrigins, RunPreparationInputs, RunRetention, prepare_project_netlist,
        },
    },
    netlist_gen::{NetlistSourceData, NetlistSourceHost, TableRoute},
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::Arc,
};

type Wave = Arc<rspice_results::waveform::RetainedWaveform>;
type Analysis = Arc<rspice_results::analysis_result::AnalysisResult<Wave>>;
type Run = Arc<rspice_results::run::SimulationRun<Analysis>>;

pub(super) struct Prepared {
    pub projection: ConfigurationExecutionProjection,
    pub snapshot: PreparedRunSnapshot,
    pub origins: NetlistOrigins,
    pub sources: Vec<PathBuf>,
    pub configuration: Option<String>,
}

pub(super) fn prepare(
    file: &mut ProjectFile,
    args: &ProjectNetlistArgs,
    config: &Config,
) -> Result<Prepared, CliError> {
    let invalid = |message| CliError::ProjectInput {
        path: args.project.clone(),
        message,
    };
    if let Some(repair) = &file.load_repair_warning
        && file.libraries.references().next().is_none()
    {
        return Err(invalid(repair.clone()));
    }
    let context = file.execution_context.take().ok_or_else(|| {
        invalid("Save a project with an open simulation test before exporting".into())
    })?;
    let setup = context.simulation_plan;
    if setup.run_set.enabled_dimensions().next().is_some() {
        return Err(invalid(
            "Export requires a single test point. Disable run-set sweeps and corners.".into(),
        ));
    }
    let workspace = &file.workspace;
    let configuration_sets = workspace
        .plan_configuration(setup.design())
        .and_then(|configuration| workspace.configuration_sets_with(configuration))
        .map_err(|e| invalid(e.to_string()))?
        .map(Into::into);
    let configurations = configuration_sets
        .as_ref()
        .unwrap_or(&workspace.configuration_sets);
    let saved = workspace.plan_root_under(setup.design(), configurations);
    let root = match &args.top {
        Some(top) => reference_from_key(top).map_err(invalid)?,
        None => saved.clone(),
    };
    let key = root.key();
    if configurations.active().is_some() && !key.eq_ignore_ascii_case(&saved.key()) {
        return Err(invalid(format!(
            "The selected configuration requires top '{}', not '{key}'",
            saved.key()
        )));
    }
    let (key, schematic) = workspace
        .schematic_buffers
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .ok_or_else(|| invalid(format!("Top '{key}' has no saved schematic")))?;
    let root = reference_from_key(key).map_err(invalid)?;
    let path = workspace
        .project
        .path
        .as_deref()
        .expect("resolved project path");
    let host = Host {
        path,
        files: Default::default(),
        config,
    };
    let sources = &host;
    let source = sources.schematic_source(key, schematic);
    let libraries = file.libraries.catalog();
    let projection = ProjectionContext {
        schematic_buffers: &workspace.schematic_buffers,
        sources,
        configuration_sets: configurations,
        design_management: &workspace.design_management,
        project_id: workspace.project.id(),
        project_revision: workspace.project.revision(),
        project_sources: &workspace.project_sources,
        root: root.clone(),
        source_files: &host,
        cache: &DesignProjectionCache::default(),
    }
    .inspect_design_projection(libraries, &root, &source)
    .and_then(|p| p.into_execution())
    .map_err(|error| invalid(format!("{key}: {error}")))?;
    if let Some(unresolved) = projection
        .hierarchy_resolution()
        .bindings
        .iter()
        .find(|binding| !binding.status.is_resolved())
    {
        return Err(invalid(format!(
            "{key}: unresolved binding '{}': {}",
            unresolved.reference.key(),
            unresolved
                .diagnostic
                .as_deref()
                .unwrap_or_else(|| unresolved.status.label())
        )));
    }
    let mut models = rspice_model_library::ModelCatalog::default();
    for library in context.model_libraries {
        let mut sources = host.files.borrow_mut();
        sources.extend(library.root_path.iter().cloned());
        sources.extend(
            library
                .source_closure
                .iter()
                .map(|source| source.path.clone()),
        );
        models.add_library(library.into_model_library());
    }
    models.set_devices(ProjectDevices::keeping(context.library_devices).map_err(invalid)?);
    let mut waivers = CheckWaivers::for_subject(&schematic.document().waivers);
    for (name, buffer) in &workspace.schematic_buffers {
        if name != key {
            waivers = waivers.instantiating(
                &reference_from_key(name).map_err(invalid)?,
                &buffer.document().waivers,
            );
        }
    }
    let design_checks = DrcConfig {
        check_missing_ground: true,
        severity_overrides: workspace.design_rules.severity_overrides(),
        waivers,
        deck_reads: setup
            .options
            .written_connect_rule_block()
            .map(|rules| rules.supply_nets().map(str::to_owned).collect())
            .unwrap_or_default(),
        ..Default::default()
    };
    let limits = config.resources.limits();
    let folders = args
        .includes
        .iter()
        .chain(&config.paths.library_paths)
        .map(|path| {
            std::path::absolute(path).map_err(|source| CliError::InputReadError {
                path: path.to_owned(),
                source,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let inputs: RunPreparationInputs<'_, Run, Analysis> = RunPreparationInputs {
        analysis: AnalysisInputs {
            sim_setup: &setup,
            schematic: schematic.document(),
            testbench: schematic.document(),
            selected_components: &Default::default(),
            selection_occurrence: None,
            runs: &[],
            active_run: None,
            project_revision: workspace.project.revision(),
            plan_payloads: &workspace.simulation_plan_payloads,
        },
        project: &workspace.project,
        models: &models,
        libraries,
        project_sources: &workspace.project_sources,
        design_management: &workspace.design_management,
        configuration_sets: configurations,
        source_data: NetlistSourceData::project(
            &host,
            workspace.project.data_root(),
            &workspace.stimulus_library,
        ),
        schematic_topology_revision: schematic.topology_version(),
        imported_transient_checkpoints: &Default::default(),
        max_parallel_workers: Some(limits.max_parallel_workers),
        machine_memory: None,
        library_folders: &folders,
        compilation: None,
        design_checks,
        retention: RunRetention::DEFAULT,
    };
    let (snapshot, origins) = prepare_project_netlist(
        &inputs,
        projection.clone(),
        &ProcessAbort,
        limits,
        config.isolated,
    )
    .map_err(|error| invalid(format!("{key} ({:?}): {error}", error.stage())))?;
    Ok(Prepared {
        projection,
        snapshot,
        origins,
        sources: host.files.into_inner(),
        configuration: configurations
            .active()
            .map(|active| active.name().to_owned()),
    })
}

struct Host<'a> {
    path: &'a Path,
    files: RefCell<Vec<PathBuf>>,
    config: &'a Config,
}

impl ProjectionSources for &Host<'_> {
    fn schematic_source<'a>(&'a self, _: &str, schematic: &'a Schematic) -> SchematicSource<'a> {
        SchematicSource {
            schematic,
            current_file: Some(self.path),
            read_only: true,
            modified: false,
        }
    }
}

impl HierarchySourceFiles for Host<'_> {
    fn source_paths_match(&self, left: &Path, right: &Path) -> bool {
        left == right || matches!((left.canonicalize(),right.canonicalize()),(Ok(a),Ok(b)) if a==b)
    }
    fn validate_source_file(
        &self,
        path: &Path,
        view: ViewType,
        binding: &LibraryCellInstance,
    ) -> Result<(), String> {
        self.files.borrow_mut().push(path.to_owned());
        let text = super::super::read_netlist_input(path, &Default::default(), self.config)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let master = binding
            .module_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&binding.cell);
        let found = text.lines().any(|line| match view {
            ViewType::Verilog
            | ViewType::VerilogA
            | ViewType::VerilogAms
            | ViewType::SystemVerilog => {
                let mut words = line
                    .split("//")
                    .next()
                    .unwrap_or_default()
                    .split(|c: char| !c.is_alphanumeric() && c != '_');
                words.any(|word| word.eq_ignore_ascii_case("module"))
                    && words.any(|word| word.eq_ignore_ascii_case(master))
            }
            ViewType::Spice | ViewType::Extracted => {
                let mut words = line.split_ascii_whitespace();
                words.next().is_some_and(|kind| {
                    kind.eq_ignore_ascii_case(".subckt")
                        || (binding.netlist_template.is_some()
                            && kind.eq_ignore_ascii_case(".model"))
                }) && words
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(master))
            }
            _ => false,
        });
        if found {
            Ok(())
        } else {
            Err(format!("{} does not declare '{master}'", path.display()))
        }
    }
}

// File tables require a project data folder or a materialized retained copy.
// Neither is portable as a standalone deck. Never create retained files here.
impl NetlistSourceHost for Host<'_> {
    fn route_retaining(
        &self,
        path: &str,
        _: Option<&Path>,
        _: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        (TableRoute::Named(path.into()), None)
    }
    fn is_file(&self, _: &str) -> std::io::Result<bool> {
        Ok(false)
    }
    fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
        Some("Export requires a self-contained stimulus".into())
    }
    fn named_file_matches(&self, _: &str, _: &StoredDataFile) -> Option<bool> {
        None
    }
    fn subcircuits_in(&self, path: &str) -> std::collections::BTreeSet<String> {
        rspice_simulation::netlist_gen::included_subcircuits(path)
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation::{
        execution::{PreparedRunAuthorization, preparation::build_prepared_run_set_reporting},
        results::SimulationResult,
        runner::SimulationRunner,
    };

    /// A saved test that names a cell is exported from that cell, whichever
    /// cell the project's top is.
    #[test]
    fn export_starts_from_the_cell_the_saved_test_simulates() {
        let config = Config::default();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/cli_release/bench.rspiceproj");
        let args = ProjectNetlistArgs {
            project: path.clone(),
            top: None,
            includes: vec![],
            output: "test.cir".into(),
            summary: None,
        };
        let load = || super::super::input::load(&path, &config).unwrap().file;
        let of_the_top = prepare(&mut load(), &args, &config).expect("export route");

        let mut file = load();
        file.workspace.project.top_cell = "load".to_owned();
        let context = file.execution_context.as_mut().expect("a saved test");
        context.simulation_plan.simulated_cell =
            Some(reference_from_key("user/top/schematic").expect("a cell view"));
        let of_the_test = prepare(&mut file, &args, &config).expect("export route");
        assert_eq!(of_the_test.projection.root().key(), "user/top/schematic");
        assert_eq!(
            of_the_test.snapshot.executable_netlist(),
            of_the_top.snapshot.executable_netlist()
        );
    }

    #[test]
    fn export_preserves_the_applications_sealed_hierarchy_and_operating_point() {
        let config = Config::default();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/cli_release/bench.rspiceproj");
        let args = ProjectNetlistArgs {
            project: path.clone(),
            top: Some("user/top/schematic".into()),
            includes: vec![],
            output: "test.cir".into(),
            summary: None,
        };
        let load = || super::super::input::load(&path, &config).unwrap().file;
        let exported = prepare(&mut load(), &args, &config).expect("export route");

        // Construct the application inputs independently from the saved test
        // and run them through the ordinary preparation and dispatch entry points.
        let original = load();
        let ws = &original.workspace;
        let context = original.execution_context.unwrap();
        let project = &ws.project;
        let source = Host {
            path: &path,
            files: Default::default(),
            config: &config,
        };
        let reference = ws.simulation_root_reference();
        let root = &ws.schematic_buffers[&reference.key()];
        let mut models = rspice_model_library::ModelCatalog::default();
        for library in context.model_libraries {
            models.add_library(library.into_model_library());
        }
        models.set_devices(ProjectDevices::keeping(context.library_devices).unwrap());
        let app = RunPreparationInputs::<Run, Analysis> {
            analysis: AnalysisInputs {
                sim_setup: &context.simulation_plan,
                schematic: root.document(),
                testbench: root.document(),
                selected_components: &Default::default(),
                selection_occurrence: None,
                runs: &[],
                active_run: None,
                project_revision: project.revision(),
                plan_payloads: &ws.simulation_plan_payloads,
            },
            project,
            models: &models,
            libraries: original.libraries.catalog(),
            project_sources: &ws.project_sources,
            design_management: &ws.design_management,
            configuration_sets: &ws.configuration_sets,
            source_data: NetlistSourceData::project(
                &source,
                project.data_root(),
                &ws.stimulus_library,
            ),
            schematic_topology_revision: root.topology_version(),
            imported_transient_checkpoints: &Default::default(),
            max_parallel_workers: Some(config.resources.limits().max_parallel_workers),
            machine_memory: None,
            library_folders: &[],
            compilation: None,
            design_checks: Default::default(),
            retention: RunRetention::DEFAULT,
        };
        let snapshot = build_prepared_run_set_reporting(
            &app,
            exported.projection,
            &rspice_core::NoAbort,
            &|_| {},
        )
        .expect("application route");
        assert_eq!(
            snapshot.executable_netlist(),
            exported.snapshot.executable_netlist()
        );
        assert_eq!(snapshot.digest(), exported.snapshot.digest());
        assert_eq!(
            snapshot.sealed_source_dependencies(),
            exported.snapshot.sealed_source_dependencies()
        );
        let mut tasks = PreparedRunAuthorization::default()
            .authorize_campaign_member(snapshot)
            .unwrap()
            .into_tasks();
        assert_eq!(tasks.len(), 1);
        let task = tasks
            .pop_front()
            .unwrap()
            .resolve_dependency_artifacts(&Default::default())
            .unwrap();
        let mut runner = SimulationRunner::new();
        runner.start_prepared(task, false).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let result = loop {
            if let Some(outcome) = runner.poll_result() {
                break outcome.unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out running native divider"
            );
            runner.drain_engine_log();
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let SimulationResult::DcOp(op) = result else {
            panic!("expected operating point")
        };
        let voltage = op
            .node_voltages
            .iter()
            .find(|(node, _)| node.eq_ignore_ascii_case("out"))
            .expect("output node")
            .1;
        assert!((voltage - 0.5).abs() < 1e-12);
    }
}
