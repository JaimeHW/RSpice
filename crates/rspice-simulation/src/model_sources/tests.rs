//! Exact retained-byte publication and tamper rejection across catalog and execution.

use super::*;
use rspice_model_library::{ProjectModelDefinition, ProjectModelRevisionDefinition};
use rspice_vocabulary::product::ObjectRevision;

fn create_project_model(
    catalog: &mut rspice_model_library::ModelCatalog,
    name: &str,
    definition: &ProjectModelDefinition,
) -> Result<rspice_model_library::ProjectModelCommit, String> {
    let metadata = definition.reconcile_metadata(None)?;
    catalog.create_project_model_revision(
        name,
        &ProjectModelRevisionDefinition::new(definition.clone(), metadata),
    )
}

fn seal(
    catalog: &rspice_model_library::ModelCatalog,
    read_external: impl FnMut(&Path) -> Result<Vec<u8>, String>,
) -> Result<SealedModelExecutionSources, String> {
    let libraries = catalog
        .libraries_sorted()
        .into_iter()
        .filter(|library| library.has_execution_source())
        .flat_map(|library| {
            rspice_model_library::corners_read(library, &[])
                .into_iter()
                .map(move |corner| (library, corner))
        })
        .collect();
    seal_model_sources(libraries, BTreeMap::new(), read_external)
}

fn project_definition(vth0: f64, tag: &str) -> ProjectModelDefinition {
    ProjectModelDefinition {
        name: "owned_nch".to_owned(),
        spice_type: "NMOS".to_owned(),
        description: "Project-owned regression model".to_owned(),
        numeric_parameters: BTreeMap::from([("level".to_owned(), 1.0), ("vth0".to_owned(), vth0)]),
        string_parameters: BTreeMap::from([("revision_tag".to_owned(), tag.to_owned())]),
        source_text: None,
    }
}

#[test]
fn project_model_create_and_replace_publish_exact_retained_execution_bytes() {
    let mut manager = rspice_model_library::ModelCatalog::default();
    let created = create_project_model(
        &mut manager,
        "owned_models",
        &project_definition(0.48, "r1"),
    )
    .expect("create project model");
    let ModelSourceAuthority::ProjectOwned {
        source_id,
        revision,
        digest: first_digest,
    } = created.after.source_authority
    else {
        panic!("created model must be project-owned")
    };
    assert_eq!(revision, ObjectRevision::INITIAL);
    assert_eq!(
        created.after.models["owned_nch"].string_parameters["revision_tag"],
        "r1"
    );

    let sealed = seal(&manager, |path| {
        panic!(
            "project-owned desktop sealing must not read {}",
            path.display()
        )
    })
    .expect("retained project bytes seal");
    assert_eq!(sealed.sources.len(), 1);
    assert!(sealed.sources[0].1.contains("VTH0=0.48"));
    assert!(sealed.sources[0].1.contains("REVISION_TAG=\"r1\""));

    let replaced = manager
        .replace_project_model_revision_in_library(
            rspice_model_library::ProjectModelTarget {
                library_name: "owned_models",
                source_id,
                library_revision: revision,
                model_revision: revision,
                model_name: "owned_nch",
                model_digest: first_digest,
            },
            &ProjectModelRevisionDefinition::new(
                project_definition(0.51, "r2"),
                project_definition(0.51, "r2")
                    .reconcile_metadata(None)
                    .expect("candidate metadata"),
            ),
        )
        .expect("replace project model");
    let ModelSourceAuthority::ProjectOwned {
        revision: second_revision,
        digest: second_digest,
        ..
    } = replaced.after.source_authority
    else {
        panic!("replacement must remain project-owned")
    };
    assert_eq!(second_revision.get(), 2);
    assert_ne!(first_digest, second_digest);
    assert_eq!(replaced.after.models["owned_nch"].parameters["vth0"], 0.51);
    assert_eq!(
        replaced.after.models["owned_nch"].string_parameters["revision_tag"],
        "r2"
    );
}

#[test]
fn project_model_tamper_fails_before_any_external_read() {
    let mut manager = rspice_model_library::ModelCatalog::default();
    create_project_model(
        &mut manager,
        "owned_models",
        &project_definition(0.48, "r1"),
    )
    .expect("create project model");
    let library = manager.get_library_mut("owned_models").unwrap();
    let bytes = &mut library.source_contents[0].bytes;
    *bytes = [&bytes[..], b" "].concat().into();
    let error = seal(&manager, |path| {
        panic!(
            "tampered project source must fail before reading {}",
            path.display()
        )
    })
    .expect_err("tampered retained bytes must fail");
    assert!(error.contains("is damaged"), "{error}");
}

/// A foundry file whose sections are `typical`, `ff` and `ss`: none is named
/// after the nominal process.
const PROCESS_FILE: &str = ".lib typical\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl typical\n\
     .lib ff\n.model nch NMOS (LEVEL=1 KP=2e-3)\n.endl ff\n\
     .lib ss\n.model nch NMOS (LEVEL=1 KP=5e-4)\n.endl ss\n";

/// The catalogue holding [`PROCESS_FILE`], and the test's choice for it
/// with `section` chosen on Simulate's Models card.
pub(crate) fn process_file(
    section: Option<&str>,
) -> (
    rspice_model_library::ModelCatalog,
    Vec<rspice_model_library::ModelFileChoice>,
) {
    let (_, library) = crate::model_import::import_project_source_bundle(
        "process.lib",
        None,
        vec![("process.lib".to_owned(), PROCESS_FILE.as_bytes().to_vec())],
        None,
    )
    .expect("the sectioned file imports");
    let name = library.name.clone();
    let mut catalog = rspice_model_library::ModelCatalog::default();
    catalog.add_library(library);
    let choice = rspice_model_library::ModelFileChoice {
        file: name,
        enabled: true,
        sections: section.map(str::to_owned).into_iter().collect(),
    };
    (catalog, vec![choice])
}

/// `ff`, chosen on Simulate's Models card over a file with no `tt` section,
/// is what runs: in a single run, and at each point of a run set of two
/// temperatures. A file with sections and none chosen is refused by name.
#[test]
fn the_chosen_section_runs_once_and_at_every_point_of_a_run_set() {
    use rspice_simulation_contract::corner_config::CornerBaseAnalysis;
    use rspice_simulation_contract::run_set::{
        AxisTarget, ReferencePoint, RunSetDimension, RunSetDimensionKind, RunSetState,
    };

    const DECK: &str = "process\nV1 d 0 DC 1\nM1 d d 0 0 nch\n.op\n.end\n";
    let (catalog, rows) = process_file(Some("ff"));
    let sealed = seal_plan_execution_sources(
        &catalog,
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &PartNamedSources::default(),
    )
    .expect("the test's file seals");
    let reference = ReferencePoint::default();
    let reads_ff = |deck: &str| {
        deck.contains("KP=2e-3") && !deck.contains("KP=1e-3") && !deck.contains("KP=5e-4")
    };

    let cards = sealed
        .reference_model_execution_plan()
        .expect("a single run binds the chosen section")
        .model_cards();
    let deck = crate::analysis_preparation::apply_reference_model_bindings_to_netlist(DECK, &cards);
    assert!(reads_ff(&deck), "{deck}");

    let two_points = RunSetState {
        dimensions: vec![RunSetDimension::new(
            "dimension-temperature",
            RunSetDimensionKind::Temperature,
            &["27", "85"],
        )],
        ..RunSetState::default()
    };
    for run_set in [RunSetState::default(), two_points] {
        let points = run_set
            .to_corner_config(CornerBaseAnalysis::Op, reference)
            .expect("the run set states its points");
        let contract = crate::analysis_preparation::corner_run_config_from_dialog(&points, &sealed)
            .unwrap_or_else(|error| panic!("the run is refused: {error}"));
        for sections in &contract.section_sets {
            let point = crate::netlist_preparation::materialize_corner_process_source(
                &deck,
                &contract,
                sections,
                &rspice_core::NoAbort,
            )
            .unwrap_or_else(|error| panic!("a point's deck is refused: {error}"));
            assert!(reads_ff(&point), "{point}");
        }
        let runtimes =
            crate::project_veriloga::preparation::prepared_model_library_veriloga_runtimes(&sealed)
                .expect("the single run's Verilog-A prepares");
        crate::project_veriloga::preparation::prepared_corner_veriloga_runtimes(
            &sealed,
            &runtimes,
            contract.section_sets.iter().cloned(),
        )
        .unwrap_or_else(|error| panic!("a point's Verilog-A is refused: {error}"));
    }

    // The run set's row of the file names each point's section.
    let mut row = RunSetDimension::new(
        "dimension-process",
        RunSetDimensionKind::ModelSection,
        &["ff", "ss"],
    );
    row.target = AxisTarget::ModelFile {
        file: Some(rows[0].file.clone()),
    };
    let by_row = RunSetState {
        dimensions: vec![row],
        ..RunSetState::default()
    };
    let points = by_row
        .to_corner_config(CornerBaseAnalysis::Op, reference)
        .expect("the run set states its points");
    let contract = crate::analysis_preparation::corner_run_config_from_dialog(&points, &sealed)
        .unwrap_or_else(|error| panic!("the row's sections are refused: {error}"));
    for (section, card) in [("ff", "KP=2e-3"), ("ss", "KP=5e-4")] {
        let sections = rspice_vocabulary::product::ModelSections::chosen()
            .with(&rows[0].file, &[section.to_owned()]);
        let point = crate::netlist_preparation::materialize_corner_process_source(
            &deck,
            &contract,
            &sections,
            &rspice_core::NoAbort,
        )
        .unwrap_or_else(|error| panic!("a point's deck is refused: {error}"));
        assert!(point.contains(card), "{point}");
    }

    // With no section chosen, the single run is refused by the file's name,
    // as the Models card names it, rather than read at a section named after
    // a process.
    let (catalog, rows) = process_file(None);
    let unchosen = seal_plan_execution_sources(
        &catalog,
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &PartNamedSources::default(),
    )
    .expect("the test's file seals");
    let refusal = unchosen
        .reference_model_execution_plan()
        .expect_err("a file with sections and none chosen is refused");
    assert_eq!(refusal, "Choose a section for process.lib");
}

/// A second file, `design.lib`, whose sections are `typical` and `slow`.
fn with_design_file(
    catalog: &mut rspice_model_library::ModelCatalog,
    rows: &mut Vec<rspice_model_library::ModelFileChoice>,
    section: Option<&str>,
) {
    let (_, library) = crate::model_import::import_project_source_bundle(
        "design.lib",
        None,
        vec![(
            "design.lib".to_owned(),
            b".lib typical\n.model rd D (IS=1e-14)\n.endl typical\n\
              .lib slow\n.model rd D (IS=1e-15)\n.endl slow\n"
                .to_vec(),
        )],
        None,
    )
    .expect("the second file imports");
    let name = library.name.clone();
    catalog.add_library(library);
    let choice = rspice_model_library::ModelFileChoice {
        file: name,
        enabled: true,
        sections: section.map(str::to_owned).into_iter().collect(),
    };
    rows.push(choice);
}

/// The sections the toolbar names are the ones the run reads: the chosen
/// one, each file's where files differ, and none for a file whose row chose
/// none, a file without sections or a row left out of the run.
#[test]
fn sections_in_effect_names_what_each_ticked_file_runs() {
    let names = |sections: &SectionsInEffect| {
        sections
            .files()
            .iter()
            .map(|file| format!("{} {}", file.file, file.section))
            .collect::<Vec<_>>()
    };

    let (catalog, rows) = process_file(Some("ff"));
    let chosen = sections_in_effect(
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &catalog,
    );
    assert_eq!(names(&chosen), ["process ff"]);
    assert_eq!(chosen.sections(), ["ff"]);

    let (mut catalog, mut rows) = process_file(Some("ff"));
    with_design_file(&mut catalog, &mut rows, Some("typical"));
    let two = sections_in_effect(
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &catalog,
    );
    assert_eq!(names(&two), ["process ff", "design typical"]);
    assert_eq!(two.sections(), ["ff", "typical"]);
    rows[1].enabled = false;
    let ticked = sections_in_effect(
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &catalog,
    );
    assert_eq!(
        names(&ticked),
        ["process ff"],
        "an unticked file runs nothing"
    );

    // No section chosen: the run is refused, and no section is named.
    let (catalog, rows) = process_file(None);
    let unchosen = sections_in_effect(
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &catalog,
    );
    assert!(unchosen.files().is_empty());

    let (_, plain) = crate::model_import::import_project_source_bundle(
        "opamp.lib",
        None,
        vec![("opamp.lib".to_owned(), b".model qn NPN (BF=100)\n".to_vec())],
        None,
    )
    .expect("a file without sections imports");
    let mut catalog = rspice_model_library::ModelCatalog::default();
    let name = plain.name.clone();
    catalog.add_library(plain);
    let rows = vec![rspice_model_library::ModelFileChoice::unchosen(&name)];
    let none = sections_in_effect(
        &rows,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &catalog,
    );
    assert!(none.files().is_empty() && none.sections().is_empty());

    // Beside a file with sections, a file with none is read whole and names
    // no section of its own.
    let (mut both, mut choices) = process_file(Some("ff"));
    both.add_library(
        catalog
            .get_library(&name)
            .expect("the plain file is held")
            .clone(),
    );
    choices.push(rspice_model_library::ModelFileChoice::unchosen(&name));
    let fast = sections_in_effect(
        &choices,
        &rspice_vocabulary::product::ModelSections::chosen(),
        &both,
    );
    assert_eq!(names(&fast), ["process ff"]);
}

#[test]
fn materialized_cards_leave_their_veriloga_directives_to_the_sealed_runtimes() {
    let cards = ".model fast_d D (IS=1e-14)\n\
                 .va \"rules.vams\" CONNECTIONS\n\
                 .veriloga \"devices.va\" cell\n\
                 + module=device\n\
                 .model slow_d D (IS=1e-15\n\
                 + N=1.2)\n";

    assert_eq!(
        without_veriloga_source_directives(cards.to_owned()).as_deref(),
        Some(".model fast_d D (IS=1e-14)\n.model slow_d D (IS=1e-15\n+ N=1.2)\n")
    );
    let plain = ".model d D\n".to_owned();
    assert_eq!(
        without_veriloga_source_directives(plain.clone()),
        Some(plain)
    );
    // A connection library: its rules reach the deck as their runtime alone.
    assert_eq!(
        without_veriloga_source_directives(
            "* rules\n.va \"rules.vams\" CONNECTIONS\n\n".to_owned()
        ),
        None
    );
}

/// A linked file saved with no copy of what it read is read as it is now,
/// rather than refused.
#[test]
fn a_linked_file_with_nothing_read_when_it_was_added_is_read_as_it_is_now() {
    let root = if cfg!(windows) {
        PathBuf::from(r"C:\models\linked.lib")
    } else {
        PathBuf::from("/models/linked.lib")
    };
    let mut library = rspice_model_library::ModelLibrary::new("linked");
    library.source_authority = ModelSourceAuthority::External;
    library.root_path = Some(root.clone());
    let mut catalog = rspice_model_library::ModelCatalog::default();
    catalog.add_library(library);

    let sealed = seal(&catalog, |path| {
        assert_eq!(path, root.as_path());
        Ok(b".model linked_nch NMOS (LEVEL=1 KP=3e-3)\n".to_vec())
    })
    .expect("an unpinned linked file seals from its bytes now");
    assert_eq!(sealed.sources.len(), 1);
    assert!(sealed.sources[0].1.contains("KP=3e-3"));
    assert!(
        sealed.changed_model_files().is_empty(),
        "nothing was read before, so nothing changed"
    );
}

/// A named device a part names is written into the run's deck, after every
/// source the project has: this build's text, or the older one the project
/// keeps. A card of the project's own under the name runs in its place, unless
/// a part names the RSpice library for it.
#[test]
fn a_named_devices_card_joins_the_sources_of_a_run() {
    use rspice_model_library::lookup::DefinitionKind;
    use rspice_model_library::shipped::{KeptDevice, ProjectDevices, RSPICE_LIBRARY};

    const DECK: &str = "switch\nV1 d 0 DC 5\nV2 g 0 DC 4\nM1 d g 0 2N7002\n.op\n.end\n";
    let deck = |catalog: &rspice_model_library::ModelCatalog, source: Option<&str>| {
        let named = PartNamedSources {
            sources: (source.into_iter())
                .map(|source| {
                    let name = (DefinitionKind::Model, "2n7002".to_owned());
                    (name, source.to_owned())
                })
                .collect(),
            cards: ["2n7002".to_owned(), "nowhere".to_owned()].into(),
            ..Default::default()
        };
        let sealed = seal_plan_execution_sources(
            catalog,
            &[],
            &rspice_vocabulary::product::ModelSections::chosen(),
            &named,
        )
        .expect("the sources seal");
        let cards = sealed
            .reference_model_execution_plan()
            .expect("the run binds its models")
            .model_cards();
        crate::analysis_preparation::apply_reference_model_bindings_to_netlist(DECK, &cards)
    };

    let mut catalog = rspice_model_library::ModelCatalog::default();
    let shipped = deck(&catalog, None);
    assert_eq!(
        shipped.matches(".model 2N7002 VDMOS").count(),
        1,
        "{shipped}"
    );

    let older = KeptDevice {
        name: "2N7002".to_owned(),
        text: "* An older text.\n.model 2N7002 VDMOS(VTO=1.75 KP=0.3)\n".to_owned(),
        version: "0.0.9".to_owned(),
    };
    catalog.set_devices(ProjectDevices::keeping([older]).expect("the older text reads"));
    let kept = deck(&catalog, None);
    assert!(kept.contains("VDMOS(VTO=1.75 KP=0.3)"), "{kept}");
    assert_eq!(kept.matches(".model 2N7002").count(), 1, "{kept}");

    let own = ProjectModelDefinition {
        name: "2N7002".to_owned(),
        ..project_definition(0.48, "own")
    };
    create_project_model(&mut catalog, "own", &own).expect("the project's own model");
    let project = deck(&catalog, None);
    assert!(
        project.contains("0.48") && !project.contains("VDMOS"),
        "{project}"
    );
    assert!(
        !project.contains("An older text"),
        "a card that gave way leaves no comment: {project}"
    );
    let library = deck(&catalog, Some(RSPICE_LIBRARY));
    assert!(
        library.contains("VTO=1.75") && !library.contains("0.48"),
        "{library}"
    );
}
