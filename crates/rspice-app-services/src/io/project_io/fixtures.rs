//! Projects and runs the project-format tests build from, and the shell's
//! feature tests with them.

use rspice_results::provenance::AnalysisResultSourceDomain;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::options::{DampingStrategy, IntegrationMethod, MatrixSolver};

use super::{ProjectSimulationResults, ProjectSnapshot};
use crate::product::{ContentDigest, ObjectRevision, SimulationPlanId};
use crate::state::{
    LibraryManager, PreparedRunReceipt, PreparedRunTaskReceipt, PreparedSourceCheckReceipt,
    ProjectWorkspace, SimulationRun, SimulationRunProvenance,
};

pub fn seal_prepared_run(
    run: &mut SimulationRun,
    source_domain: AnalysisResultSourceDomain,
    simulation_plan_id: Option<SimulationPlanId>,
    project_revision: ObjectRevision,
    source_content_digest: ContentDigest,
    source_check_receipt: PreparedSourceCheckReceipt,
    analysis_kind_tags: &[u8],
) {
    assert_eq!(run.analyses.len(), analysis_kind_tags.len());
    let prepared_snapshot_digest = run
        .analyses
        .first()
        .and_then(|analysis| analysis.provenance.as_ref())
        .expect("prepared fixture has provenance")
        .prepared_snapshot_digest();
    let tasks = run
        .analyses
        .iter()
        .zip(analysis_kind_tags)
        .enumerate()
        .map(|(index, (analysis, kind_tag))| {
            let provenance = analysis.provenance.as_ref().expect("prepared provenance");
            PreparedRunTaskReceipt::new(
                provenance.source_instance_id(),
                provenance.source_revision(),
                provenance.dependency_ids().to_vec(),
                *kind_tag,
                ContentDigest::from_bytes([0xc0_u8.wrapping_add(index as u8); 32]),
            )
            .expect("prepared task receipt")
        })
        .collect::<Vec<_>>();
    let receipt = PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
        source_domain,
        simulation_plan_id,
        project_revision,
        prepared_snapshot_digest,
        source_content_digest,
        source_check_receipt,
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        tasks,
    })
    .expect("prepared run receipt");
    run.restore_provenance(SimulationRunProvenance::Prepared(Box::new(receipt)))
        .expect("prepared fixture seals explicitly");
}

pub fn project_with_execution_context() -> ProjectSnapshot {
    use crate::state::model_library::{DeviceModel, ModelLibrary, ModelLibraryManager, ModelType};
    let mut design_libraries = LibraryManager::with_primitives();
    let workspace = ProjectWorkspace::new_bootstrapped(&mut design_libraries);

    let mut setup = rspice_app_state::workbench::app_state::sim_setup::SimSetupState::new();
    setup
        .set_reference_pvt(crate::product::ProcessCorner::FF, -40.0)
        .expect("fixture PVT is valid");
    let tran = rspice_simulation_contract::drafts::TranSetup {
        stop: "25u".to_owned(),
        step: "2n".to_owned(),
        start: "1u".to_owned(),
        max_step: "100n".to_owned(),
        uic: true,
        ..Default::default()
    };
    let ac = rspice_simulation_contract::drafts::AcSetup {
        fstart: "10".to_owned(),
        fstop: "8G".to_owned(),
        points: "77".to_owned(),
        sweep: 1,
        ..Default::default()
    };
    let noise = rspice_simulation_contract::drafts::NoiseDraft {
        output: "vout".to_owned(),
        reference: "vref".to_owned(),
        input: "VIN".to_owned(),
        fstart: "10".to_owned(),
        fstop: "5G".to_owned(),
        points: "77".to_owned(),
        sweep: rspice_simulation_contract::config::NoiseSweepType::Octave,
        ..Default::default()
    };
    let disto = rspice_simulation_contract::drafts::DistoDraft {
        sweep: ac.clone(),
        f2_over_f1: "0.91".to_owned(),
    };
    setup.options.reltol = 2e-4;
    setup.options.residual_reltol = 3e-4;
    setup.options.vntol = 4e-7;
    setup.options.iabstol = 6e-13;
    setup.options.chgtol = 7e-15;
    setup.options.pivrel = 8e-4;
    setup.options.pivtol = 9e-14;
    setup.options.itl1 = 80;
    setup.options.itl4 = 12;
    setup.options.gmin_stepping = false;
    setup.options.source_stepping = false;
    setup.options.pseudo_transient = false;
    setup.options.arc_length = true;
    setup.options.gmin = 2e-12;
    setup.options.damping = DampingStrategy::Combined;
    setup.options.method = IntegrationMethod::Gear2;
    setup.options.solver = MatrixSolver::SparseLu;
    setup.options.bypass_enabled = true;
    setup.options.bypass_reltol = 5e-4;
    setup.options.bypass_abstol = 5e-7;
    setup.options.min_timestep = 2e-15;
    setup.options.max_timestep = Some(2e-3);
    setup.options.tnom = 25.0;

    let mut model_manager = ModelLibraryManager::new();
    // A project's model library is a file: this one is linked.
    let root = std::path::PathBuf::from(if cfg!(windows) {
        r"C:\fixture\fixture_models.lib"
    } else {
        "/fixture/fixture_models.lib"
    });
    let mut model_library = ModelLibrary::new("fixture_models");
    model_library.root_path = Some(root.clone());
    model_library.pdk_name = "fixture_pdk".to_owned();
    model_library.technology_node = "90nm".to_owned();
    model_library.version = "2.1".to_owned();
    let mut model = DeviceModel::new("nch_fixture", ModelType::Nmos);
    model.add_parameter("kp", 1.25e-3);
    model.file_path = Some(root);
    model_library.add_model(model);
    model_manager.add_library(model_library);

    // The plan carries the drafts above: the enabled analyses in their
    // authored order, then every other kind disabled.
    let plan_id = setup
        .stable_analysis_plan()
        .expect("a new setup has a plan")
        .id();
    let revision = ObjectRevision::INITIAL;
    let authored = [
        AnalysisDraft::Noise(noise),
        AnalysisDraft::Transient(tran),
        AnalysisDraft::Ac(ac),
    ];
    let authored_kinds = authored.iter().map(AnalysisDraft::kind).collect::<Vec<_>>();
    let disabled = AnalysisKind::ALL
        .into_iter()
        .filter(|kind| !authored_kinds.contains(kind))
        .map(|kind| match kind {
            AnalysisKind::Disto => AnalysisDraft::Disto(disto.clone()),
            _ => AnalysisDraft::for_kind(kind),
        });
    let instances = authored
        .into_iter()
        .map(|draft| (draft, true))
        .chain(disabled.map(|draft| (draft, false)))
        .map(|(draft, enabled)| {
            rspice_simulation_contract::plan_model::AnalysisInstance::supplied(
                crate::product::AnalysisInstanceId::new(),
                draft.kind(),
                draft,
                enabled,
                Vec::new(),
                revision,
                revision,
            )
            .expect("fixture instance is valid")
        })
        .collect();
    let mut plan = rspice_simulation_contract::plan_model::SimulationPlan::from_ordered_instances(
        plan_id, revision, instances,
    )
    .expect("fixture plan is valid");
    plan.prepare_after_restore();
    setup.analysis_plan = Some(plan);
    let execution_context = crate::io::capture_execution_context(&setup, &model_manager)
        .expect("execution fixture validates");
    ProjectSnapshot::new_with_execution_context(
        workspace,
        design_libraries,
        ProjectSimulationResults::default(),
        execution_context,
    )
}
