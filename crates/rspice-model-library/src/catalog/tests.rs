//! Headless catalog publication and snapshot atomicity.

use super::*;
use crate::CapturedHdlSources;
use crate::source_bundle::ImportLimits;
use rspice_core_netlist::library::{
    LibParseResult, LibParser, ResolvedLibDependency, ResolvedLibSource,
};
use std::collections::BTreeMap;
use std::{path::Path, sync::Arc};

fn captured_parse(root: &Path, source: &str) -> LibParseResult {
    let mut parsed = LibParser::new(root.parent().unwrap()).parse_string(source);
    assert!(parsed.is_ok());
    parsed.resolved_sources = vec![ResolvedLibSource {
        path: root.to_path_buf(),
        bytes: Arc::from(source.as_bytes()),
        content: Arc::from(source),
    }];
    parsed
}

/// A file of parameters alone, the switches a foundry's cards read, is a
/// library a run reads; a file that defines nothing is still refused.
#[test]
fn a_file_of_parameters_alone_is_a_library() {
    let limits = ImportLimits {
        max_total_bytes: 4096,
    };
    let mut catalog = ModelCatalog::default();
    let switches = Path::new("/kit/design.ngspice");
    let parsed = captured_parse(
        switches,
        "* switches\n.param\n+ sw_stat_global = 1\n+ fnoicor = 0\n",
    );
    let name = catalog
        .import_external_library(switches, parsed, None, limits, |_| panic!("no HDL root"))
        .expect("a file of parameters is a library");
    assert_eq!(name, "design");
    let notes = Path::new("/kit/notes.lib");
    let parsed = captured_parse(notes, "* nothing but a comment\n");
    let refused = catalog
        .import_external_library(notes, parsed, None, limits, |_| panic!("no HDL root"))
        .expect_err("a file that defines nothing is refused");
    assert!(refused.contains("holds no model"), "{refused}");
}

#[test]
fn external_refresh_keeps_the_catalog_on_projection_limits_or_name_failure() {
    let root = Path::new("/models/owned.lib");
    let parsed = captured_parse(root, ".model nch NMOS (LEVEL=1 VTH0=0.4)\n");
    let limits = ImportLimits {
        max_total_bytes: 4096,
    };
    let mut catalog = ModelCatalog::default();
    catalog
        .import_external_library(root, parsed.clone(), None, limits, |_| {
            panic!("no HDL root")
        })
        .unwrap();
    let before = serde_json::to_value(&catalog).unwrap();
    assert!(
        catalog
            .import_external_library(root, parsed.clone(), Some("missing"), limits, |_| panic!(
                "no HDL root"
            ))
            .is_err()
    );
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
    assert!(
        catalog
            .import_external_library(
                root,
                parsed.clone(),
                None,
                ImportLimits { max_total_bytes: 0 },
                |_| panic!("no HDL root")
            )
            .unwrap_err()
            .contains("over the project limit")
    );
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
}

/// Files of one name are all held, each under a name that tells it apart: a
/// second one takes its whole file name, one called as another file is takes
/// its folder's name with it, and a number where that is taken too. A name
/// that differs in letter case only is taken. A file read again keeps the
/// name it has.
#[test]
fn model_files_of_one_name_are_all_held() {
    let limits = ImportLimits {
        max_total_bytes: usize::MAX,
    };
    let mut catalog = ModelCatalog::default();
    let mut import = |path: &str| {
        let path = Path::new(path);
        let parsed = captured_parse(path, ".model nch NMOS (LEVEL=1)\n");
        catalog
            .import_external_library(path, parsed, None, limits, |_| panic!("no HDL root"))
            .expect("the file is taken")
    };
    let names = [
        "/a/standard.mos",
        "/a/standard.dio",
        "/b/Standard.dio",
        "/c/b/standard.dio",
        "/b/Standard.dio",
    ]
    .map(&mut import);
    assert_eq!(
        names,
        [
            "standard",
            "standard.dio",
            "Standard.dio (b)",
            "standard.dio-2",
            "Standard.dio (b)"
        ]
    );
    assert_eq!(catalog.library_count(), 4);
}

#[test]
fn hdl_capture_rejection_does_not_publish_a_partial_import() {
    let root = Path::new("/models/owned.lib");
    let hdl = Path::new("/models/device.va");
    let source = ".model nch NMOS (LEVEL=1)\n";
    let mut parsed = captured_parse(root, source);
    let content = format!("{source}.hdl \"device.va\"\n");
    parsed.resolved_sources[0].bytes = Arc::from(content.as_bytes());
    parsed.resolved_sources[0].content = Arc::from(content);
    parsed.resolved_sources.push(ResolvedLibSource {
        path: hdl.to_path_buf(),
        bytes: Arc::from(b"module device; endmodule\n".as_slice()),
        content: Arc::from("module device; endmodule\n"),
    });
    parsed.resolved_dependencies.push(ResolvedLibDependency {
        owner: root.to_path_buf(),
        requested_path: "device.va".to_owned(),
        target: hdl.to_path_buf(),
    });
    let mut catalog = ModelCatalog::default();
    catalog.add_library(ModelLibrary::new("retained"));
    let before = serde_json::to_value(&catalog).unwrap();
    let limits = ImportLimits {
        max_total_bytes: 4096,
    };
    let error = catalog
        .import_external_library(root, parsed.clone(), None, limits, |requested| {
            assert_eq!(requested, hdl);
            Err("host rejected HDL".to_owned())
        })
        .unwrap_err();
    assert_eq!(error, "host rejected HDL");
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
    let error = catalog
        .import_external_library(root, parsed, None, limits, |_| {
            Ok(CapturedHdlSources {
                sources: vec![(hdl.to_path_buf(), "module changed; endmodule\n".to_owned())],
                dependencies: vec![],
            })
        })
        .unwrap_err();
    assert!(error.contains("changed while it was read"));
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
}

fn definition(value: f64) -> ProjectModelRevisionDefinition {
    let base = ProjectModelDefinition {
        name: "nch".to_owned(),
        spice_type: "NMOS".to_owned(),
        description: String::new(),
        numeric_parameters: BTreeMap::from([("vth0".to_owned(), value)]),
        string_parameters: BTreeMap::new(),
        source_text: None,
    };
    let metadata = base.reconcile_metadata(None).unwrap();
    ProjectModelRevisionDefinition::new(base, metadata)
}

#[test]
fn guarded_revision_publishes_only_after_complete_validation() {
    let mut catalog = ModelCatalog::default();
    let created = catalog
        .create_project_model_revision("owned", &definition(0.4))
        .unwrap();
    let ModelSourceAuthority::ProjectOwned {
        source_id,
        revision,
        digest,
    } = created.after.source_authority
    else {
        panic!("project-owned fixture");
    };
    let target = ProjectModelTarget {
        library_name: "owned",
        source_id,
        library_revision: revision,
        model_revision: revision,
        model_name: "nch",
        model_digest: digest,
    };
    let before = serde_json::to_value(&catalog).unwrap();
    for stale in [
        ProjectModelTarget {
            source_id: ModelSourceId::new(),
            ..target
        },
        ProjectModelTarget {
            model_digest: ContentDigest::from_bytes([0; 32]),
            ..target
        },
    ] {
        assert!(
            catalog
                .replace_project_model_revision_in_library(stale, &definition(0.5),)
                .unwrap_err()
                .contains("changed after")
        );
        assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
    }

    let mut invalid = definition(0.5);
    invalid
        .base
        .numeric_parameters
        .insert("vth0".to_owned(), f64::NAN);
    assert!(
        catalog
            .replace_project_model_revision_in_library(target, &invalid,)
            .unwrap_err()
            .contains("must be finite")
    );
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);

    let commit = catalog
        .replace_project_model_revision_in_library(target, &definition(0.5))
        .unwrap();
    assert_eq!(commit.after.models["nch"].parameters["vth0"], 0.5);
    assert_eq!(
        commit.after.project_source_revision(),
        Some(revision.next().unwrap())
    );
    assert!(commit.affects_execution);
    assert_eq!(
        serde_json::to_value(commit.before.unwrap()).unwrap(),
        before["owned"]
    );
}

#[test]
fn snapshot_replacement_rejects_duplicates_atomically() {
    let mut catalog = ModelCatalog::default();
    catalog.add_library(ModelLibrary::new("owned"));
    let before = serde_json::to_value(&catalog).unwrap();
    assert!(
        catalog
            .replace_library_snapshot(vec![ModelLibrary::new("next"), ModelLibrary::new("next")])
            .is_err()
    );
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
    catalog
        .replace_library_snapshot(vec![ModelLibrary::new("owned")])
        .unwrap();
    assert_eq!(serde_json::to_value(&catalog).unwrap(), before);
}

/// A parse captured exactly as `captured_parse` does, errors included.
fn captured_parse_with_errors(root: &Path, source: &str) -> LibParseResult {
    let mut parsed = LibParser::new(root.parent().unwrap()).parse_string(source);
    parsed.resolved_sources = vec![ResolvedLibSource {
        path: root.to_path_buf(),
        bytes: Arc::from(source.as_bytes()),
        content: Arc::from(source),
    }];
    parsed
}

const LIMITS: ImportLimits = ImportLimits {
    max_total_bytes: 1 << 20,
};

#[test]
fn a_broken_or_repeated_definition_is_skipped_and_the_rest_of_its_file_imports() {
    let root = Path::new("/models/vendor.lib");
    let source = ".model D1N D (IS=1e-14)\n\
                  .model BROKEN D (IS=1e-14 N=1\n\
                  .subckt BUF IN OUT\nR1 IN OUT 1k\n.ends BUF\n\
                  .subckt BUF IN OUT\nR1 IN OUT 2k\n.ends BUF\n";
    let mut catalog = ModelCatalog::default();
    let name = catalog
        .import_external_library(
            root,
            captured_parse_with_errors(root, source),
            None,
            LIMITS,
            |_| panic!("no HDL root"),
        )
        .expect("the good definitions import");
    let library = catalog.get_library(&name).unwrap();
    assert!(library.models.contains_key("D1N"));
    assert_eq!(library.subcircuits["BUF"].source_line, Some(3));
    let skipped = library
        .skipped_definitions
        .iter()
        .map(|skip| (skip.name.as_str(), skip.line))
        .collect::<Vec<_>>();
    assert_eq!(skipped, [("BROKEN", Some(2)), ("BUF", Some(6))]);
    assert!(
        library.skipped_definitions[1]
            .reason
            .contains("the definition at line 3 is kept"),
        "{:?}",
        library.skipped_definitions
    );
    assert!(library.skipped_definitions[0].reason.ends_with('.'));
}

#[test]
fn a_file_with_only_encrypted_definitions_is_refused_by_name() {
    let root = Path::new("/models/sealed.lib");
    let source = "* vendor header\n.subckt SEALED IN+ IN- V+ V- OUT\n.prot\n\
                  Zk3Qw8Ur1Ty6Op4As9Df2Gh7Jk5Lz0Xc\n.unprot\n.ends SEALED\n";
    let error = ModelCatalog::default()
        .import_external_library(
            root,
            captured_parse_with_errors(root, source),
            None,
            LIMITS,
            |_| panic!("no HDL root"),
        )
        .unwrap_err();
    assert!(
        error.contains(
            "Subcircuit SEALED is an HSPICE/QSPICE protected block (.prot), which RSpice cannot \
             read; ask the vendor for an unencrypted SPICE or Verilog-A model."
        ),
        "{error}"
    );
}

/// A transistor written as size bins is one library of the project's, every
/// bin a card of it, and one bin is revised without touching the others.
#[test]
fn a_transistors_size_bins_are_kept_in_one_library() {
    let bin = |name: &str, vth0: f64| {
        let mut base = definition(vth0).base;
        base.name = name.to_owned();
        base.source_text = Some(format!("* {name}\n.model {name} NMOS (vth0={vth0})"));
        let metadata = base.reconcile_metadata(None).expect("metadata");
        ProjectModelRevisionDefinition::new(base, metadata)
    };
    let mut catalog = ModelCatalog::default();
    let created = catalog
        .create_project_size_bins(
            "nch project",
            "nch",
            &[bin("nch.1", 0.4), bin("nch.2", 0.5)],
        )
        .expect("the bins are kept");
    assert_eq!(created.model_name, "nch");
    let family = created.after.bin_family("nch").expect("one family");
    assert_eq!(
        family
            .bins
            .iter()
            .map(|bin| (bin.name.as_str(), bin.source_line, bin.parameters["vth0"]))
            .collect::<Vec<_>>(),
        [("nch.1", Some(2), 0.4), ("nch.2", Some(4), 0.5)]
    );
    created
        .after
        .validate_project_owned_retained_closure()
        .expect("the library holds what it says");
    let identities = catalog
        .project_model_definition_identities()
        .expect("a run can read both");
    assert_eq!(identities.len(), 2);

    let (source_id, _, revision, digest) = identities
        .into_iter()
        .find(|(_, name, ..)| name == "nch.2")
        .expect("the second bin");
    let commit = catalog
        .replace_project_model_revision_in_library(
            ProjectModelTarget {
                library_name: "nch project",
                source_id,
                library_revision: revision,
                model_revision: revision,
                model_name: "nch.2",
                model_digest: digest,
            },
            &bin("nch.2", 0.6),
        )
        .expect("one bin is revised");
    assert_eq!(
        commit.after.source_contents[0].text(),
        "* nch.1\n.model nch.1 NMOS (vth0=0.4)\n* nch.2\n.model nch.2 NMOS (vth0=0.6)\n"
    );

    let twice = catalog
        .create_project_size_bins("twice", "nch", &[bin("nch.1", 0.4), bin("nch.1", 0.5)])
        .expect_err("two bins of one name are none a run can tell apart");
    assert!(twice.contains("two models named 'nch.1'"), "{twice}");
}
