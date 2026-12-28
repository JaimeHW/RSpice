//! One included file read again as a root must run its macros again, even
//! across cache hits, project serialization and worker transfer.

use super::*;
use crate::project_veriloga::build_profile::{VerilogABuildProfile, VerilogAUnitRoot};
use crate::project_veriloga::receipt::compile_project_bundle_receipt;
use crate::project_veriloga::{project_bundle_source_closure, project_source_bundle_runtime};
use rspice_design::project_sources::{
    ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
};

fn ordered_profile(second: &str) -> String {
    let mut profile = VerilogABuildProfile::starter("top");
    profile.unit_roots = ["defs.sv", second, "top.sv"]
        .map(|root| VerilogAUnitRoot {
            path: root.into(),
            language: None,
        })
        .to_vec();
    profile.to_toml().unwrap()
}

#[test]
fn ordered_unit_changes_the_worker_value_even_with_the_same_include_graph() {
    let project = rspice_vocabulary::product::ProjectId::new();
    let sources = [
        (
            "defs.sv",
            "`timescale 1ns/1ps\n`include \"flags.sv\"\n`include \"empty.sv\"\n\
             `include \"active.svh\"\n`ifdef OMIT\n`include \"unused.svh\"\n`endif\n",
        ),
        (
            "flags.sv",
            "`ifdef SEEN\n`define TWICE\n`endif\n`define SEEN\n",
        ),
        ("empty.sv", "// no flags\n"),
        ("active.svh", "// clear\n"),
        ("unused.svh", "ignored\n"),
    ];
    let mut bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::ProjectWide,
        "top.sv",
        "module top(output logic q);\n`ifdef TWICE\ninitial q=1;\n`else\ninitial q=0;\n`endif\nendmodule\n",
        sources.map(|(path, text)| ProjectSourceFile::try_new(path, text).unwrap()),
        sources.map(|(path, _)| ProjectSourceDependency::try_new("top.sv", path).unwrap()),
    )
    .unwrap();
    let profile = "build.toml";
    bundle
        .add_build_profile_file(
            "top.sv",
            ProjectSourceFile::try_new(profile, ordered_profile("empty.sv")).unwrap(),
        )
        .unwrap();
    let first = project_bundle_source_closure(&bundle, "top").unwrap();
    let compiled = |bundle: &ProjectSourceBundle| {
        project_source_bundle_runtime(project, bundle, "top", None, Default::default())
            .unwrap()
            .1
    };
    let original = compiled(&bundle);
    let (once, _) = compile_project_bundle_receipt(project, &bundle, Some("top")).unwrap();
    for (path, text, expected) in [
        (profile, ordered_profile("empty.sv"), 0),
        (profile, ordered_profile("flags.sv"), 1),
        (profile, ordered_profile("empty.sv"), 0),
        ("unused.svh", "still ignored\n".into(), 0),
        ("active.svh", "`define TWICE\n".into(), 1),
    ] {
        bundle.replace_file_content(path, text).unwrap();
        let saved = serde_json::to_vec(&bundle).unwrap();
        let reopened: ProjectSourceBundle = serde_json::from_slice(&saved).unwrap();
        let closure = project_bundle_source_closure(&reopened, "top").unwrap();
        assert_eq!(closure.include_graph, first.include_graph);
        assert_eq!(
            closure.dependency_closure == first.dependency_closure,
            path != "active.svh"
        );
        // Reusing the live module across A/B/A or an excluded edit is safe.
        // A changed occurrence or a reached header must produce a new module.
        let module = compiled(&reopened);
        assert_eq!(
            std::sync::Arc::ptr_eq(&original, &module),
            expected == 0,
            "{path}"
        );
        if expected == 1 {
            assert!(once.prepare_runtime(project, &reopened).is_err());
        }
        let result = simulate_top(project, &reopened, "");
        let SimulationResult::Transient { events, .. } = result else {
            panic!("a transient run");
        };
        let q = events
            .digital
            .iter()
            .find(|trace| trace.node_name == "Q")
            .unwrap();
        assert_eq!(q.points.last().unwrap().value_code, expected, "{path}");
    }
}

fn simulate_top(
    project: rspice_vocabulary::product::ProjectId,
    bundle: &ProjectSourceBundle,
    save: &str,
) -> SimulationResult {
    let (receipt, _) = compile_project_bundle_receipt(project, bundle, Some("top")).unwrap();
    let runtime = receipt.prepare_runtime(project, bundle).unwrap();
    let directive = crate::netlist_preparation::project_veriloga_directive(
        runtime.source_key(),
        runtime.module_name(),
    );
    let request = WorkerRequest {
        measurement_references: Default::default(),
        data_files: Default::default(),
        id: 71,
        request: WorkerSimulationRequest::Config(Box::new(WorkerAnalysisConfig::Transient {
            stop_time: 2e-9,
            step_time: 0.2e-9,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        })),
        netlist: format!("* roots\n{directive}\nx1 q top\nr1 q 0 1k\n{save}\n.end\n"),
        source_path: None,
        project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![
            runtime,
        ])
        .unwrap(),
        dependencies: Default::default(),
        environment: None,
        stream_transient_samples: false,
        execution_limits: rspice_core::ResourceLimits::default(),
        transient_states: Default::default(),
        hdl_run_files: Default::default(),
    };
    let mut transport = WorkerRequestTransport::from_request(request).unwrap();
    transport.request =
        serde_json::from_slice(&serde_json::to_vec(&transport.request).unwrap()).unwrap();
    let request = transport.into_request().unwrap();
    worker_response_from_request(request).into_result().unwrap()
}

#[test]
fn reopened_project_exposes_concrete_interface_words_through_the_worker() {
    let project = rspice_vocabulary::product::ProjectId::new();
    let sources = [
        (
            "defs.sv",
            "`timescale 1ns/1ps
            interface channel #(parameter type T=logic);
                T data;
                modport tx(output data);
            endinterface",
        ),
        (
            "send.sv",
            "module send(channel.tx p);
            initial begin p.data=0; #1 p.data='1; end
        endmodule",
        ),
    ];
    let mut bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::ProjectWide,
        "top.sv",
        "module top(output wire q);
            channel #(.T(logic [4:0])) bus();
            send producer(bus);
            assign q=bus.data[4];
        endmodule",
        sources.map(|(path, text)| ProjectSourceFile::try_new(path, text).unwrap()),
        sources.map(|(path, _)| ProjectSourceDependency::try_new("top.sv", path).unwrap()),
    )
    .unwrap();
    bundle
        .add_build_profile_file(
            "top.sv",
            ProjectSourceFile::try_new("build.toml", ordered_profile("send.sv")).unwrap(),
        )
        .unwrap();
    let saved = serde_json::to_vec(&bundle).unwrap();
    let mut reopened: ProjectSourceBundle = serde_json::from_slice(&saved).unwrap();
    let result = simulate_top(project, &reopened, ".esave x1.bus.data");
    let SimulationResult::Transient { events, .. } = result else {
        panic!("a transient run");
    };
    let word = events
        .digital_buses
        .iter()
        .find(|bus| bus.name.eq_ignore_ascii_case("x1.bus.data"))
        .unwrap_or_else(|| panic!("missing interface word in {:?}", events.digital_buses));
    assert_eq!((word.msb, word.lsb), (4, 0));
    let q = events
        .digital
        .iter()
        .find(|trace| trace.node_name == "Q")
        .unwrap();
    assert_eq!(q.points.last().unwrap().value_code, 1);
    reopened
        .replace_file_content("defs.sv", sources[0].1.replace("output data", "input data"))
        .unwrap();
    let errors = compile_project_bundle_receipt(project, &reopened, Some("top"))
        .err()
        .expect("input is read-only");
    assert!(
        errors
            .iter()
            .any(|e| e.source_path.as_deref() == Some("send.sv")
                && (e.message.contains("modport input") || e.detail.contains("modport input"))),
        "{errors:?}"
    );
}
