use crate::model_sources::SealedModelExecutionSources;
use crate::project_veriloga::preparation::prepared_model_library_veriloga_runtimes;
use crate::veriloga::thread_compiles;
use rspice_vocabulary::product::ProcessCorner;

/// The sealed sources of a model file whose one Verilog-A module is named
/// after `tag`, so no other test's preparation compiles the same source, and
/// that module's name.
fn sealed_library(tag: &str) -> (SealedModelExecutionSources, String) {
    use rspice_design::project_sources::{
        MAX_PROJECT_CODE_SOURCE_BYTES, MAX_PROJECT_SOURCE_BUNDLE_BYTES,
        MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH, MAX_PROJECT_SOURCE_FILES,
        MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
    };
    let module = format!("resistor_{tag}");
    let root = format!(".va \"resistor.va\" {}\n", module.to_ascii_uppercase());
    let source = format!(
        "module {module}(p, n);\n    inout p, n;\n    electrical p, n;\n    parameter real r = 1k;\n    analog I(p, n) <+ V(p, n) / r;\nendmodule\n"
    );
    let (_, library) = crate::model_import::import_source_bundle(
        &format!("{tag}.lib"),
        None,
        vec![
            ("root.lib".into(), root.into_bytes()),
            ("resistor.va".into(), source.into_bytes()),
        ],
        None,
        rspice_model_library::source_bundle::ImportLimits {
            max_files: MAX_PROJECT_SOURCE_FILES,
            max_total_bytes: MAX_PROJECT_SOURCE_BUNDLE_BYTES,
        },
        rspice_veriloga::VirtualCompileLimits {
            max_files: MAX_PROJECT_SOURCE_FILES,
            max_path_bytes: MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
            max_file_bytes: MAX_PROJECT_CODE_SOURCE_BYTES,
            max_total_source_bytes: MAX_PROJECT_SOURCE_BUNDLE_BYTES,
            max_include_depth: MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH,
            max_expanded_bytes: MAX_PROJECT_SOURCE_BUNDLE_BYTES.saturating_mul(2),
            max_module_name_bytes: 128,
        },
    )
    .expect("the model file imports");
    let mut catalog = rspice_model_library::ModelCatalog::default();
    catalog.add_library(library);
    let sealed = crate::model_sources::seal_catalog_execution_sources(
        &catalog,
        &rspice_model_library::ModelResolutionRecords::default(),
    )
    .expect("the model file seals");
    (sealed, module)
}

/// Every member of a campaign prepares the same model-file source; the
/// first compiles it and the rest read that runtime.
#[test]
fn a_model_file_source_compiles_once_per_process() {
    let (sealed, module) = sealed_library("compiles_once");
    thread_compiles::take();
    let first = prepared_model_library_veriloga_runtimes(&sealed, ProcessCorner::TT)
        .expect("the source compiles");
    let second = prepared_model_library_veriloga_runtimes(&sealed, ProcessCorner::TT)
        .expect("the source is read");
    assert_eq!(thread_compiles::take(), [module]);
    assert_eq!(first, second);
}

/// A frame that names a project's sources warms them: they compile on
/// another thread, and the preparation after that, in the frame that
/// validates a manual deck or queues a campaign, compiles nothing.
#[test]
fn a_warmed_model_file_source_compiles_off_the_calling_thread() {
    let (sealed, _) = sealed_library("warmed");
    thread_compiles::take();
    super::warm(&sealed, ProcessCorner::TT);
    let warmed = prepared_model_library_veriloga_runtimes(&sealed, ProcessCorner::TT)
        .expect("the warmed source is read");
    assert!(thread_compiles::take().is_empty());
    assert_eq!(warmed.len(), 1);
}

/// A preparation that must not wait stops at a source another thread is
/// compiling, and `compiling` holds on its thread until that compile ends.
/// The preparation after that compiles the source as before.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_preparation_that_must_not_wait_stops_at_a_source_still_compiling() {
    let (sealed, module) = sealed_library("must_not_wait");
    let authority = sealed
        .reference_model_library_veriloga_authority(ProcessCorner::TT)
        .expect("the file's Verilog-A")
        .expect("the file has Verilog-A");
    let compile = super::native::hold_compile(super::native::Key::model_library(&authority));
    thread_compiles::take();
    assert!(
        super::unless_compiling(|| prepared_model_library_veriloga_runtimes(
            &sealed,
            ProcessCorner::TT
        ))
        .is_none()
    );
    assert!(super::compiling());
    assert!(thread_compiles::take().is_empty());

    drop(compile);
    assert!(!super::compiling());
    let prepared = super::unless_compiling(|| {
        prepared_model_library_veriloga_runtimes(&sealed, ProcessCorner::TT)
    })
    .expect("nothing is compiling");
    assert!(prepared.is_ok());
    assert_eq!(thread_compiles::take(), [module]);
}
