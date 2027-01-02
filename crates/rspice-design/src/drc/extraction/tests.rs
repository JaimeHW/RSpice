//! Independent source classification, and what the hierarchy walk checks.

use super::*;
use crate::configuration_set::{
    ConfigurationBlackBoxPolicy, ConfigurationModelProfile, ConfigurationSetCatalog,
    ConfigurationSetDefinition, UnresolvedBindingPolicy,
};
use crate::connectivity::terminal_positions_with_hierarchy;
use crate::hierarchy::{
    ConfigurationExecutionPlan, HierarchyContext, HierarchyDocuments, HierarchySchematic,
    HierarchySourceFiles, resolve_hierarchy,
};
use crate::library::{Cell, Library, LibraryCatalog, View, ViewType};
use crate::project_sources::{ProjectSourceBundle, ProjectSourceOwner, ProjectSourceRegistry};
use crate::schematic::component::LibraryCellInstance;
use crate::schematic::net_label::NetLabel;
use crate::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_vocabulary::product::ProjectId;
use std::collections::HashMap;
use std::path::Path;

/// A cell instance bound to one project cellview that declares no ports, so
/// the instance itself has no terminal to leave open and every finding below
/// it is the master's.
fn instance(id: u64, name: &str, cell: &str) -> Component {
    let mut binding = LibraryCellInstance::new("work", cell, "schematic");
    binding.bind_interface(&[]);
    Component::new(id, ComponentType::CellInstance, Point::new(0, 0))
        .with_library_cell(binding)
        .with_name_value(name, cell)
}

/// A primitive whose two legs the drawing leaves open.
fn open_resistor(id: u64, name: &str) -> Component {
    Component::new(id, ComponentType::Resistor, Point::new(0, 0)).with_name_value(name, "1k")
}

/// A resistor wired to a ground symbol: node 0 bound by something other than
/// the symbol's own terminal, which is what the ground rule asks for.
fn grounded_resistor() -> SchematicDocument {
    let resistor = open_resistor(1, "R1");
    let ground = Component::new(2, ComponentType::Ground, Point::new(0, 200));
    let wire = Wire::segment(
        10,
        terminal_positions_with_hierarchy(&resistor, None)[1].1,
        terminal_positions_with_hierarchy(&ground, None)[0].1,
    );
    SchematicDocument {
        components: vec![resistor, ground],
        wires: vec![wire],
        ..SchematicDocument::default()
    }
}

fn buffers(
    views: impl IntoIterator<Item = (&'static str, SchematicDocument)>,
) -> HashMap<String, SchematicDocument> {
    views
        .into_iter()
        .map(|(cell, document)| (format!("work/{cell}/schematic"), document))
        .collect()
}

fn connectivity_only() -> DrcConfig {
    DrcConfig {
        check_missing_ground: false,
        check_floating_nodes: false,
        ..DrcConfig::default()
    }
}

fn of_type(result: &DrcResult, violation_type: DrcViolationType) -> Vec<&DrcViolation> {
    result
        .violations()
        .iter()
        .filter(|violation| violation.violation_type == violation_type)
        .collect()
}

/// Where each finding sits: the occurrence path and cellview for one below the
/// subject, the root path and no cellview for the subject's own.
fn placed(result: &DrcResult, violation_type: DrcViolationType) -> Vec<(String, Option<String>)> {
    let mut placed = of_type(result, violation_type)
        .into_iter()
        .map(|finding| match &finding.location {
            DrcLocation::InsideInstance { path, view, .. } => (path.to_string(), Some(view.key())),
            _ => ("/".to_owned(), None),
        })
        .collect::<Vec<_>>();
    placed.sort();
    placed
}

/// The walk checks the cellviews a design instantiates, and states what it
/// finds in one once, at the first copy placed, with every copy named.
#[test]
fn a_sub_cellviews_findings_are_stated_once_with_every_occurrence() {
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "X1", "amp"));
    top.components.push(instance(2, "X2", "amp"));
    let mut amp = SchematicDocument::default();
    amp.components.push(open_resistor(1, "R1"));
    let views = buffers([("amp", amp)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let open = of_type(&result, DrcViolationType::UnconnectedPin);
    assert_eq!(open.len(), 2, "each of two legs");
    let mut paths = open
        .iter()
        .map(|finding| match &finding.location {
            DrcLocation::InsideInstance { path, view, inner } => {
                assert_eq!(view.key(), "work/amp/schematic");
                assert!(
                    matches!(inner.as_ref(), DrcLocation::Terminal { .. }),
                    "{inner:?}"
                );
                path.to_string()
            }
            other => panic!("a sub-cell finding carries its occurrence path: {other:?}"),
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    assert_eq!(paths, vec!["/X1".to_owned()]);
    for finding in &open {
        assert!(
            finding.message.ends_with("(in 2 placed copies: /X1, /X2)"),
            "{}",
            finding.message
        );
    }
    // The report names the terminal inside the occurrence, which is the whole
    // point of carrying the path.
    assert!(
        open[0]
            .location
            .display()
            .starts_with("/X1 \u{00b7} Pin R1."),
        "{}",
        open[0].location.display()
    );
}

/// Of a cellview placed more times than a finding names, the exact count is
/// given and the first.
#[test]
fn a_flood_of_occurrences_is_counted_rather_than_repeated() {
    let mut top = SchematicDocument::default();
    for id in 1..=32u64 {
        top.components.push(instance(id, &format!("X{id}"), "amp"));
    }
    let mut amp = SchematicDocument::default();
    amp.components.push(open_resistor(1, "R1"));
    let views = buffers([("amp", amp)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let open = of_type(&result, DrcViolationType::UnconnectedPin);
    assert_eq!(
        open.len(),
        2,
        "one finding per open leg, not per occurrence"
    );
    assert!(
        open.iter().all(|finding| finding
            .message
            .ends_with("(in 32 placed copies, the first at /X1)")),
        "{:?}",
        open.iter()
            .map(|finding| &finding.message)
            .collect::<Vec<_>>()
    );
}

/// The count multiplies down the levels: three `mid` placing four `leaf` each
/// is twelve leaves. Counting one per edge instead would say four, and would
/// list eight places where twelve exist.
#[test]
fn an_occurrence_count_multiplies_down_the_levels() {
    let mut top = SchematicDocument::default();
    for id in 1..=3u64 {
        top.components.push(instance(id, &format!("X{id}"), "mid"));
    }
    let mut mid = SchematicDocument::default();
    for id in 1..=4u64 {
        mid.components.push(instance(id, &format!("Y{id}"), "leaf"));
    }
    let mut leaf = SchematicDocument::default();
    leaf.components.push(open_resistor(1, "R1"));
    let views = buffers([("mid", mid), ("leaf", leaf)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let open = of_type(&result, DrcViolationType::UnconnectedPin);
    assert_eq!(open.len(), 2, "{:?}", result.violations());
    for finding in open {
        assert!(
            finding
                .message
                .ends_with("(in 12 placed copies, the first at /X1/Y1)"),
            "{}",
            finding.message
        );
    }
}

/// Sixty-four levels that each place the next twice reach the last level 2^64
/// times, one more than a `u64` holds. The count stops at its ceiling and the
/// report says the true count is at least that, rather than wrapping or
/// quietly stating a ceiling as an exact number.
#[test]
fn an_occurrence_count_past_its_ceiling_is_stated_as_a_floor() {
    let mut views = HashMap::new();
    for level in 0..64u32 {
        let next = format!("c{}", level + 1);
        let mut cell = SchematicDocument::default();
        cell.components.push(instance(1, "XA", &next));
        cell.components.push(instance(2, "XB", &next));
        views.insert(format!("work/c{level}/schematic"), cell);
    }
    let mut last = SchematicDocument::default();
    last.components.push(open_resistor(1, "R1"));
    views.insert("work/c64/schematic".to_owned(), last);
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "X0", "c0"));
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let open = of_type(&result, DrcViolationType::UnconnectedPin);
    assert_eq!(open.len(), 2, "{:?}", result.violations());
    for finding in open {
        assert!(
            finding.message.contains(&format!(
                "(in at least {} placed copies, the first at /X0/XA",
                u64::MAX
            )),
            "{}",
            finding.message
        );
    }
}

/// An occurrence whose path runs past the hierarchy's length limit has no
/// path to be named by. It is still counted.
#[test]
fn an_occurrence_without_a_path_is_counted_rather_than_dropped() {
    let long = "M".repeat(1022);
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "M", "mid"));
    top.components.push(instance(2, &long, "mid"));
    let mut mid = SchematicDocument::default();
    mid.components.push(instance(1, "L", "leaf"));
    let mut leaf = SchematicDocument::default();
    leaf.components.push(open_resistor(1, "R1"));
    let views = buffers([("mid", mid), ("leaf", leaf)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let open = of_type(&result, DrcViolationType::UnconnectedPin);
    assert_eq!(open.len(), 2, "{:?}", result.violations());
    for finding in open {
        assert!(
            matches!(&finding.location, DrcLocation::InsideInstance { path, .. } if path.to_string() == "/M/L"),
            "{:?}",
            finding.location
        );
        assert!(
            finding
                .message
                .ends_with("(in 2 placed copies, the first at /M/L)"),
            "{}",
            finding.message
        );
    }
}

/// A cellview reached through two parents is checked once and stated once,
/// with both of its paths.
#[test]
fn a_diamond_is_stated_once_with_both_of_its_paths() {
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "XA", "a"));
    top.components.push(instance(2, "XB", "b"));
    let mut a = SchematicDocument::default();
    a.components.push(instance(1, "XL", "leaf"));
    let mut b = SchematicDocument::default();
    b.components.push(instance(1, "XL", "leaf"));
    let mut leaf = SchematicDocument::default();
    leaf.components.push(open_resistor(1, "R1"));
    let views = buffers([("a", a), ("b", b), ("leaf", leaf)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let leaf_key = Some("work/leaf/schematic".to_owned());
    assert_eq!(
        placed(&result, DrcViolationType::UnconnectedPin),
        vec![
            ("/XA/XL".to_owned(), leaf_key.clone()),
            ("/XA/XL".to_owned(), leaf_key),
        ]
    );
    for leg in of_type(&result, DrcViolationType::UnconnectedPin) {
        let copies = "(in 2 placed copies: /XA/XL, /XB/XL)";
        assert!(leg.message.ends_with(copies), "{}", leg.message);
    }
}

/// A cellview that reaches itself has no finite expansion. The walk states it
/// and stops rather than following the cycle.
/// Whether a subtree is walked does not depend on which occurrence of its
/// parent is visited first. Under a reference so long that no child path
/// fits beside it, `mid` still has a second occurrence, `/M`, through which
/// its `leaf` is named — whichever of the two the walk meets first.
#[test]
fn a_subtree_is_walked_whichever_occurrence_is_visited_first() {
    let long = format!("X{}", "a".repeat(1_021));
    let mut mid = SchematicDocument::default();
    mid.components.push(instance(1, "L", "leaf"));
    let mut leaf = SchematicDocument::default();
    leaf.components.push(open_resistor(1, "R1"));
    let views = buffers([("mid", mid), ("leaf", leaf)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    for ids in [[1, 2], [2, 1]] {
        let top = SchematicDocument {
            components: vec![instance(ids[0], &long, "mid"), instance(ids[1], "M", "mid")],
            ..SchematicDocument::default()
        };
        let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
        let legs = of_type(&result, DrcViolationType::UnconnectedPin);
        assert_eq!(
            placed(&result, DrcViolationType::UnconnectedPin),
            vec![("/M/L".to_owned(), Some("work/leaf/schematic".to_owned())); 2],
            "ids {ids:?}: {:?}",
            result.violations()
        );
        // The occurrence with no path is counted, not dropped.
        assert!(
            legs.iter().all(|finding| finding
                .message
                .ends_with("(in 2 placed copies, the first at /M/L)")),
            "{legs:?}"
        );
    }
}

#[test]
fn a_cycle_is_reported_rather_than_followed() {
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "XA", "a"));
    let mut a = SchematicDocument::default();
    a.components.push(instance(1, "XB", "b"));
    let mut b = SchematicDocument::default();
    b.components.push(instance(1, "XA", "a"));
    let views = buffers([("a", a), ("b", b)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let recursive = of_type(&result, DrcViolationType::RecursiveInstantiation);
    assert_eq!(recursive.len(), 1, "{:?}", result.violations());
    assert_eq!(recursive[0].severity, DrcSeverity::Critical);
    assert!(
        recursive[0]
            .message
            .contains("work/a/schematic -> work/b/schematic -> work/a/schematic"),
        "{}",
        recursive[0].message
    );
    assert!(matches!(
        &recursive[0].location,
        DrcLocation::InsideInstance { path, .. } if path.to_string() == "/XA/XB"
    ));
    // The description holds for a cycle through another cellview, which is
    // not a cellview instantiating itself.
    assert_eq!(
        DrcViolationType::RecursiveInstantiation.description(),
        "Cellview reaches itself through its instances"
    );
}

/// A cellview that instantiates itself directly terminates too.
#[test]
fn a_self_referential_cellview_terminates() {
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "XA", "a"));
    let mut a = SchematicDocument::default();
    a.components.push(instance(1, "XA", "a"));
    let views = buffers([("a", a)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    assert_eq!(
        of_type(&result, DrcViolationType::RecursiveInstantiation).len(),
        1,
        "{:?}",
        result.violations()
    );
}

/// A subject that places its own cellview closes the cycle at itself: the
/// instance is the finding, on the subject, and nothing of the subject is
/// stated a second time under it.
#[test]
fn a_subject_that_instantiates_itself_closes_the_cycle_at_the_subject() {
    let mut top = SchematicDocument::default();
    top.components.push(open_resistor(1, "R1"));
    top.components.push(instance(2, "X1", "top"));
    let views = buffers([("top", top)]);
    let hierarchy = HierarchySource::from_buffers(&views);
    let subject = &views["work/top/schematic"];

    let result = run_check_with_hierarchy(subject, &hierarchy, connectivity_only());

    let recursive = of_type(&result, DrcViolationType::RecursiveInstantiation);
    assert_eq!(recursive.len(), 1, "{:?}", result.violations());
    assert_eq!(
        recursive[0].location,
        DrcLocation::Component {
            id: 2,
            name: "X1".to_owned()
        }
    );
    assert_eq!(
        placed(&result, DrcViolationType::UnconnectedPin),
        vec![("/".to_owned(), None), ("/".to_owned(), None)],
        "the subject's two open legs, once"
    );
}

/// A cycle through the subject, A -> B -> A with A checked: the cycle is
/// stated once, where it closes, and A's own findings are not repeated under
/// the occurrence that closes it. A check of either cellview alone states the
/// cycle on its own instance in it, since the cycle closes in the other one.
#[test]
fn a_cycle_through_the_subject_is_stated_once() {
    let mut a = SchematicDocument::default();
    a.components.push(open_resistor(1, "R1"));
    a.components.push(instance(2, "XB", "b"));
    let mut b = SchematicDocument::default();
    b.components.push(instance(1, "XA", "a"));
    let views = buffers([("a", a), ("b", b)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result =
        run_check_with_hierarchy(&views["work/a/schematic"], &hierarchy, connectivity_only());

    assert_eq!(
        placed(&result, DrcViolationType::RecursiveInstantiation),
        vec![("/XB".to_owned(), Some("work/b/schematic".to_owned()))]
    );
    assert_eq!(
        placed(&result, DrcViolationType::UnconnectedPin),
        vec![("/".to_owned(), None), ("/".to_owned(), None)]
    );

    for (cell, own_instance) in [("a", "XB"), ("b", "XA")] {
        let reference = CellViewRef::new("work", cell, "schematic");
        let alone = run_check_of_cellview(
            &views[&reference.key()],
            &reference,
            &hierarchy,
            connectivity_only(),
            CheckReach::Cellview,
        );
        let recursive = of_type(&alone, DrcViolationType::RecursiveInstantiation);
        assert_eq!(recursive.len(), 1, "{cell}: {:?}", alone.violations());
        assert!(
            matches!(&recursive[0].location, DrcLocation::Component { name, .. } if name == own_instance),
            "{cell}: {:?}",
            recursive[0].location
        );
        assert!(
            recursive[0].message.contains("again through its instances"),
            "{}",
            recursive[0].message
        );
        assert!(
            alone
                .violations()
                .iter()
                .all(|finding| !matches!(finding.location, DrcLocation::InsideInstance { .. })),
            "{cell}: a cellview check restates nothing from below: {:?}",
            alone.violations()
        );
    }
}

/// The reference node is global, so a ground symbol inside a sub-cell grounds
/// the design above it. Asking the rule per cellview instead would fail the
/// top-level design of every correct hierarchy whose ground lives one level
/// down, and would fail every reusable cell that takes its reference from the
/// parent.
///
/// That holds for a port-less sub-cell too: its ground symbol is node 0 of the
/// flattened deck, the same node the top would name. A top circuit with no DC
/// path to that node is the no-DC-path rule's to refuse, not this one's.
#[test]
fn the_ground_rule_is_asked_once_over_the_whole_hierarchy() {
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "X1", "bias"));
    let views = buffers([("bias", grounded_resistor())]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let grounded_below = run_check_with_hierarchy(&top, &hierarchy, DrcConfig::default());
    assert!(
        of_type(&grounded_below, DrcViolationType::MissingGround).is_empty(),
        "{:?}",
        grounded_below.violations()
    );

    let ungrounded = buffers([(
        "bias",
        SchematicDocument {
            components: vec![open_resistor(1, "R1")],
            ..SchematicDocument::default()
        },
    )]);
    let hierarchy = HierarchySource::from_buffers(&ungrounded);
    let result = run_check_with_hierarchy(&top, &hierarchy, DrcConfig::default());
    let missing = of_type(&result, DrcViolationType::MissingGround);
    assert_eq!(
        missing.len(),
        1,
        "one design, one verdict: {:?}",
        result.violations()
    );
    assert_eq!(missing[0].location, DrcLocation::Global);
}

/// Exactly the independent sources that write a `V` card are voltage sources.
///
/// `VoltageSourcePwlFile` was missing from [`is_voltage_source`], so a voltage
/// source driven from a PWL file was not a driver as far as any rule that asks
/// whether a net has one. The oracle is the deck: an independent voltage
/// source is a placed source whose SPICE card starts with `V`, which is
/// exactly what the emitter writes, so a family added tomorrow is classified
/// by this test before anyone has to remember the list.
#[test]
fn exactly_the_independent_v_card_sources_are_voltage_sources() {
    for kind in ComponentType::ALL {
        let voltage = is_voltage_source(kind);
        // `LoopProbe` writes a `V` card and is not a source: it is a 0 V
        // probe, and the rules must not read it as a driver.
        let independent = kind.is_source().then(|| kind.spice_prefix());
        match independent {
            Some("V") => assert!(
                voltage,
                "{kind:?} writes a V card and is a source, so it is a voltage source"
            ),
            // A current source writes an `I` card, a dependent or behavioural
            // source drives through an expression rather than by itself, and a
            // non-source drives nothing.
            _ => assert!(
                !voltage,
                "{kind:?} is not an independent voltage source and must not be \
                 claimed as one"
            ),
        }
    }
}

/// Cellviews looked up from the test's own buffers.
struct Buffers<'b>(&'b HashMap<String, SchematicDocument>);

impl HierarchyDocuments for Buffers<'_> {
    fn find_schematic(&self, reference: &CellViewRef) -> Option<HierarchySchematic<'_>> {
        self.0
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&reference.key()))
            .map(|(_, document)| HierarchySchematic {
                document,
                modified: false,
            })
    }
}

/// Sources that are all project keys: a host file is never read.
struct ProjectKeysOnly;

impl HierarchySourceFiles for ProjectKeysOnly {
    fn source_paths_match(&self, _left: &Path, _right: &Path) -> bool {
        panic!("a project-owned source must not be compared as a host file")
    }
    fn validate_source_file(
        &self,
        _path: &Path,
        _view: ViewType,
        _binding: &LibraryCellInstance,
    ) -> Result<(), String> {
        panic!("a project-owned source must not be read as a host file")
    }
}

/// A top that places `amp` once, where `amp` has a schematic with an open
/// `R1`, a second schematic view with an open `R2`, and a Verilog-A view.
struct Rebindable {
    views: HashMap<String, SchematicDocument>,
    libraries: LibraryCatalog,
    sources: ProjectSourceRegistry,
    project: ProjectId,
}

impl Rebindable {
    fn new() -> Self {
        let mut top = SchematicDocument::default();
        top.components.push(instance(1, "X1", "amp"));
        let mut amp = SchematicDocument::default();
        amp.components.push(open_resistor(1, "R1"));
        let mut amp_v2 = SchematicDocument::default();
        amp_v2.components.push(open_resistor(1, "R2"));
        let views = HashMap::from([
            ("work/top/schematic".to_owned(), top),
            ("work/amp/schematic".to_owned(), amp),
            ("work/amp/schematic_v2".to_owned(), amp_v2),
        ]);

        let mut library = Library::new("work");
        for name in ["top", "wrap"] {
            let mut cell = Cell::new(name);
            cell.add_view(View::new("schematic", ViewType::Schematic));
            library.add_cell(cell);
        }
        let mut amp_cell = Cell::new("amp");
        amp_cell.add_view(View::new("schematic", ViewType::Schematic));
        amp_cell.add_view(View::new("schematic_v2", ViewType::Schematic));
        let mut veriloga = View::new("veriloga", ViewType::VerilogA);
        veriloga
            .metadata
            .insert("veriloga.module".to_owned(), "amp".to_owned());
        veriloga
            .metadata
            .insert("veriloga.ports".to_owned(), r#"["p"]"#.to_owned());
        amp_cell.add_view(veriloga);
        library.add_cell(amp_cell);
        let mut libraries = LibraryCatalog::default();
        libraries.add_library(library);

        let mut sources = ProjectSourceRegistry::default();
        sources
            .insert_bundle(
                ProjectSourceBundle::try_new(
                    ProjectSourceOwner::cell_view(CellViewRef::new("work", "amp", "veriloga")),
                    "amp.va",
                    "module amp(p);\n  inout p;\n  electrical p;\n  analog I(p) <+ V(p) / 1k;\nendmodule\n",
                    [],
                    [],
                )
                .expect("a cell-view bundle"),
            )
            .expect("one bundle per cell view");

        Self {
            views,
            libraries,
            sources,
            project: ProjectId::new(),
        }
    }

    /// The plan a configuration with this view policy resolves to.
    fn plan(&self, executable_views: &[&str], stop_views: &[&str]) -> ConfigurationExecutionPlan {
        let root = CellViewRef::new("work", "top", "schematic");
        let mut catalog = ConfigurationSetCatalog::default();
        let id = catalog
            .create(ConfigurationSetDefinition {
                name: "walk".to_owned(),
                root: root.clone(),
                dut_path: "/X1".to_owned(),
                executable_view_policy: executable_views
                    .iter()
                    .map(|view| (*view).to_owned())
                    .collect(),
                stop_views: stop_views.iter().map(|view| (*view).to_owned()).collect(),
                unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
                black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
                overrides: Vec::new(),
                cell_bindings: Vec::new(),
                model_profile: ConfigurationModelProfile::ProjectRunSetSections,
                owner: "drc walk test".to_owned(),
            })
            .expect("the configuration is well formed");
        let (resolution, plan) = resolve_hierarchy(
            HierarchyContext {
                documents: &Buffers(&self.views),
                libraries: &self.libraries,
                project_id: self.project,
                project_sources: &self.sources,
                source_files: &ProjectKeysOnly,
            },
            root,
            catalog.find(id),
        );
        assert!(
            resolution.is_valid(),
            "{:?}",
            resolution
                .bindings
                .iter()
                .map(|binding| (&binding.reference, &binding.diagnostic))
                .collect::<Vec<_>>()
        );
        plan
    }

    fn check(&self, hierarchy: &HierarchySource<'_>) -> DrcResult {
        run_check_with_hierarchy(
            &self.views["work/top/schematic"],
            hierarchy,
            connectivity_only(),
        )
    }
}

/// Under a configuration the run gate checks what the deck runs: the view the
/// configuration materializes at each occurrence, and nothing below a view
/// the deck writes from its own source.
#[test]
fn a_configured_walk_descends_where_the_deck_does() {
    let design = Rebindable::new();
    let at = |result: &DrcResult| {
        of_type(result, DrcViolationType::UnconnectedPin)
            .into_iter()
            .map(|finding| match &finding.location {
                DrcLocation::InsideInstance { path, view, inner } => {
                    let DrcLocation::Terminal { component_name, .. } = inner.as_ref() else {
                        panic!("an open leg is located on its terminal: {inner:?}");
                    };
                    format!("{path} {} {component_name}", view.key())
                }
                other => panic!("the open leg is inside the occurrence: {other:?}"),
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    };

    // Without a configuration, the drawing's placed binding is the one read.
    let drawn = HierarchySource::from_buffers(&design.views);
    assert_eq!(at(&design.check(&drawn)), vec!["/X1 work/amp/schematic R1"]);

    // A configuration that rebinds `amp` to its second schematic checks that
    // one, and not the drawn binding the deck no longer runs.
    let rebound = HierarchySource::from_buffers(&design.views)
        .with_execution_plan(design.plan(&["schematic_v2", "schematic"], &[]));
    assert_eq!(
        at(&design.check(&rebound)),
        vec!["/X1 work/amp/schematic_v2 R2"]
    );

    // A configuration that stops at the Verilog-A view runs no schematic of
    // `amp` at all, so none of its drawing's findings may refuse the run.
    let stopped = HierarchySource::from_buffers(&design.views)
        .with_execution_plan(design.plan(&["veriloga", "schematic"], &["veriloga"]));
    let result = design.check(&stopped);
    assert!(
        result.violations().is_empty(),
        "nothing below the stop view is checked: {:?}",
        result.violations()
    );

    // Run without a stop view, the Verilog-A view is still written from its
    // own source, so nothing below it is checked either. A drawing filed under
    // that view's key takes away the other reason the walk could stop — no
    // schematic to read — so here it is the binding's own text alone.
    let plan = design.plan(&["veriloga", "schematic"], &[]);
    let occurrence = plan
        .binding(&InstancePath::parse("/X1").expect("an instance path"))
        .expect("the plan binds the occurrence");
    assert!(!occurrence.stop_boundary());
    assert_eq!(occurrence.resolved_reference().view, "veriloga");
    let mut shadowed = design.views.clone();
    shadowed.insert(
        "work/amp/veriloga".to_owned(),
        design.views["work/amp/schematic"].clone(),
    );
    let unstopped = HierarchySource::from_buffers(&shadowed).with_execution_plan(plan);
    let result = run_check_with_hierarchy(
        &shadowed["work/top/schematic"],
        &unstopped,
        connectivity_only(),
    );
    assert!(
        result.violations().is_empty(),
        "nothing below a view written from its own source is checked: {:?}",
        result.violations()
    );
}

/// The configured walk keys a cellview by what its subtree resolves to. A
/// configuration that rebinds one occurrence of a cell's instance and not the
/// other makes the two occurrences different masters, and each is checked
/// with what it actually instantiates.
#[test]
fn a_rebound_occurrence_is_checked_with_what_it_instantiates() {
    let mut design = Rebindable::new();
    let mut top = SchematicDocument::default();
    top.components.push(instance(1, "X1", "wrap"));
    top.components.push(instance(2, "X2", "wrap"));
    let mut wrap = SchematicDocument::default();
    wrap.components.push(instance(1, "XA", "amp"));
    design.views.insert("work/top/schematic".to_owned(), top);
    design.views.insert("work/wrap/schematic".to_owned(), wrap);

    let root = CellViewRef::new("work", "top", "schematic");
    let mut catalog = ConfigurationSetCatalog::default();
    let id = catalog
        .create(ConfigurationSetDefinition {
            name: "one occurrence rebound".to_owned(),
            root: root.clone(),
            dut_path: "/X1".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: vec![crate::configuration_set::ConfigurationSetOverride {
                instance_path: "/X2/XA".to_owned(),
                executable_views: vec!["schematic_v2".to_owned()],
                stop_view: None,
                eligible_platforms: crate::configuration_set::ConfigurationPlatform::ALL.to_vec(),
                target: None,
            }],
            cell_bindings: Vec::new(),
            model_profile: ConfigurationModelProfile::ProjectRunSetSections,
            owner: "drc walk test".to_owned(),
        })
        .expect("the configuration is well formed");
    let (resolution, plan) = resolve_hierarchy(
        HierarchyContext {
            documents: &Buffers(&design.views),
            libraries: &design.libraries,
            project_id: design.project,
            project_sources: &design.sources,
            source_files: &ProjectKeysOnly,
        },
        root,
        catalog.find(id),
    );
    assert!(resolution.is_valid());
    let hierarchy = HierarchySource::from_buffers(&design.views).with_execution_plan(plan);

    let result = design.check(&hierarchy);

    let mut legs = of_type(&result, DrcViolationType::UnconnectedPin)
        .into_iter()
        .map(|finding| match &finding.location {
            DrcLocation::InsideInstance { path, view, .. } => format!("{path} {}", view.key()),
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    legs.sort();
    legs.dedup();
    assert_eq!(
        legs,
        vec![
            "/X1/XA work/amp/schematic".to_owned(),
            "/X2/XA work/amp/schematic_v2".to_owned(),
        ]
    );
}

/// A placement made from a cell's symbol instantiates the cell's schematic.
/// The plan binds it so with no configuration at all, and the deck is written
/// from the plan; a walk that followed only a configured plan, and took the
/// symbol view literally, found no master where the deck has one and called
/// the instance unknown.
#[test]
fn a_symbol_placement_is_walked_as_the_unconfigured_plan_binds_it() {
    let mut design = Rebindable::new();
    let mut binding = LibraryCellInstance::new("work", "amp", "symbol");
    binding.bind_interface(&[]);
    let on_symbol = Component::new(1, ComponentType::CellInstance, Point::new(0, 0))
        .with_library_cell(binding)
        .with_name_value("X1", "amp");
    let top = SchematicDocument {
        components: vec![on_symbol],
        ..SchematicDocument::default()
    };
    design.views.insert("work/top/schematic".to_owned(), top);
    let (resolution, plan) = resolve_hierarchy(
        HierarchyContext {
            documents: &Buffers(&design.views),
            libraries: &design.libraries,
            project_id: design.project,
            project_sources: &design.sources,
            source_files: &ProjectKeysOnly,
        },
        CellViewRef::new("work", "top", "schematic"),
        None,
    );
    assert!(resolution.is_valid());
    assert!(plan.configuration_id().is_none());

    let planned = HierarchySource::from_buffers(&design.views).with_execution_plan(plan);
    let drawn = HierarchySource::from_buffers(&design.views);
    for hierarchy in [&planned, &drawn] {
        let result = design.check(hierarchy);
        assert!(
            of_type(&result, DrcViolationType::UnknownComponent).is_empty(),
            "{:?}",
            result.violations()
        );
        assert_eq!(
            placed(&result, DrcViolationType::UnconnectedPin),
            vec![("/X1".to_owned(), Some("work/amp/schematic".to_owned())); 2],
        );
    }
}

/// An instance placed before its cell lost a pin still has its cell: the
/// check claims no missing source for it, and the deck refuses it with the
/// reason the hierarchy walk gives, which says what to update.
#[test]
fn a_stale_instance_is_not_called_unknown() {
    let mut design = Rebindable::new();
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.terminal_order = vec!["a".to_owned()];
    let stale = Component::new(1, ComponentType::CellInstance, Point::new(0, 0))
        .with_library_cell(binding)
        .with_name_value("X1", "amp");
    let top = SchematicDocument {
        components: vec![stale],
        ..SchematicDocument::default()
    };
    design.views.insert("work/top/schematic".to_owned(), top);
    let (resolution, plan) = resolve_hierarchy(
        HierarchyContext {
            documents: &Buffers(&design.views),
            libraries: &design.libraries,
            project_id: design.project,
            project_sources: &design.sources,
            source_files: &ProjectKeysOnly,
        },
        CellViewRef::new("work", "top", "schematic"),
        None,
    );
    assert!(!resolution.is_valid(), "the stale instance blocks the run");
    let hierarchy = HierarchySource::from_buffers(&design.views).with_execution_plan(plan);

    let result = design.check(&hierarchy);
    assert!(
        of_type(&result, DrcViolationType::UnknownComponent).is_empty(),
        "{:?}",
        result.violations()
    );
    assert_eq!(
        hierarchy.materialized_binding(&InstancePath::parse("/X1").expect("an instance path")),
        Err(
            "X1's pins no longer match cell amp: amp no longer has pin a. Select X1 and run \
             Update instance interface, or run Update all instances."
                .to_owned()
        )
    );
}

/// The reference rules decide by what the deck does with the name, driven
/// through the extraction that computes it.
#[test]
fn a_refused_reference_is_judged_by_what_the_deck_writes() {
    let mut top = SchematicDocument::default();
    // Imported: a resistor carrying a capacitor's letter, and one with none.
    top.components.push(
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("C4", "1k"),
    );
    top.components.push(
        Component::new(5, ComponentType::Resistor, Point::new(0, 100)).with_name_value("", "1k"),
    );
    // Cell instances are addressed by path; these two have no path segment.
    top.components.push(instance(7, "X1-a", "amp"));
    top.components.push(instance(8, "", "amp"));
    // A transformer is written as its windings and their coupling, named in
    // letters, digits and underscores whatever it is drawn as.
    top.components.push(
        Component::new(9, ComponentType::Transformer, Point::new(0, 200))
            .with_name_value("X(1)", "10m"),
    );
    let views = buffers([("amp", SchematicDocument::default())]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(
        &top,
        &hierarchy,
        DrcConfig {
            check_missing_ground: false,
            check_floating_nodes: false,
            check_unconnected_pins: false,
            ..DrcConfig::default()
        },
    );

    let finding = |id: u64| {
        result
            .violations()
            .iter()
            .find(|finding| {
                matches!(&finding.location, DrcLocation::Component { id: found, .. } if *found == id)
            })
            .unwrap_or_else(|| panic!("component #{id} is reported: {:?}", result.violations()))
    };
    let misnamed = finding(1);
    assert_eq!(misnamed.violation_type, DrcViolationType::InvalidName);
    assert_eq!(misnamed.severity, DrcSeverity::Warning);
    assert!(
        misnamed.message.ends_with("the netlist writes it as RC4"),
        "{}",
        misnamed.message
    );
    let unnamed = finding(5);
    assert_eq!(unnamed.violation_type, DrcViolationType::EmptyName);
    assert_eq!(unnamed.severity, DrcSeverity::Warning);
    assert!(
        unnamed.message.ends_with("the netlist writes it as R5"),
        "{}",
        unnamed.message
    );
    for id in [7, 8] {
        assert_eq!(
            finding(id).severity,
            DrcSeverity::Error,
            "{:?}",
            finding(id)
        );
    }
    let transformer = finding(9);
    assert_eq!(transformer.violation_type, DrcViolationType::InvalidName);
    assert_eq!(transformer.severity, DrcSeverity::Warning);
    assert!(
        transformer
            .message
            .ends_with("the netlist writes it as LX_1_PRI, LX_1_SEC and KX_1"),
        "{}",
        transformer.message
    );
    assert_eq!(result.errors().len(), 2, "{:?}", result.violations());
}

/// A name the netlister writes but the engine's element-head parser refuses
/// never runs, so it is an error rather than a renamed-and-run warning. Each
/// character the parser keeps for the card's own grammar is tried on its own;
/// punctuation the parser does read as part of a name stays a warning.
#[test]
fn a_reference_the_engine_cannot_parse_is_an_error() {
    let refused = [
        "R(1", "R1)", "R1,2", "Rx=1", "R{a", "Ra}", "R'a", "R\"a", "R;a",
    ];
    let mut top = SchematicDocument::default();
    for (index, name) in (1_u64..).zip(refused) {
        top.components.push(
            Component::new(
                index,
                ComponentType::Resistor,
                Point::new(0, 200 * index as i32),
            )
            .with_name_value(name, "1k"),
        );
    }
    top.components.push(
        Component::new(100, ComponentType::Resistor, Point::new(1000, 0))
            .with_name_value("R+1", "1k"),
    );
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(
        &top,
        &hierarchy,
        DrcConfig {
            check_missing_ground: false,
            check_floating_nodes: false,
            check_unconnected_pins: false,
            ..DrcConfig::default()
        },
    );

    let finding = |id: u64| {
        result
            .violations()
            .iter()
            .find(|finding| {
                matches!(&finding.location, DrcLocation::Component { id: found, .. } if *found == id)
            })
            .unwrap_or_else(|| panic!("component #{id} is reported: {:?}", result.violations()))
    };
    for (id, name) in (1_u64..).zip(refused) {
        let refused = finding(id);
        assert_eq!(
            refused.violation_type,
            DrcViolationType::InvalidName,
            "{name}"
        );
        assert_eq!(refused.severity, DrcSeverity::Error, "{name}");
        assert!(
            refused
                .message
                .ends_with("the netlist cannot write this instance"),
            "{name}: {}",
            refused.message
        );
    }
    let readable = finding(100);
    assert_eq!(readable.severity, DrcSeverity::Warning);
    assert!(
        readable.message.ends_with("the netlist writes it as R+1"),
        "{}",
        readable.message
    );
}

/// The engine refuses two element names that fold together in one scope, and
/// what it reads are the written names. Each pair here is drawn under two
/// different names that the deck writes as one.
#[test]
fn instances_written_under_one_name_are_duplicates() {
    let resistor = |id: u64, name: &str| {
        Component::new(id, ComponentType::Resistor, Point::new(200 * id as i32, 0))
            .with_name_value(name, "1k")
    };
    let cases = [
        (
            vec![resistor(1, "C4"), resistor(2, "RC4")],
            "C4 and RC4 are both written RC4",
        ),
        (
            vec![resistor(4, ""), resistor(5, "R4")],
            "component #4 and R4 are both written R4",
        ),
        (
            vec![instance(1, "amp", "amp"), instance(2, "Xamp", "amp")],
            "amp and Xamp are both written Xamp",
        ),
        (
            vec![resistor(1, "R1"), resistor(2, "r1")],
            "R1 and r1 are written R1 and r1, which the simulator reads as one name",
        ),
    ];
    let views = buffers([("amp", SchematicDocument::default())]);
    let hierarchy = HierarchySource::from_buffers(&views);
    for (components, message) in cases {
        let top = SchematicDocument {
            components,
            ..SchematicDocument::default()
        };
        let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
        let duplicates = of_type(&result, DrcViolationType::DuplicateName);
        assert_eq!(duplicates.len(), 1, "{message}: {:?}", result.violations());
        assert_eq!(duplicates[0].message, message);
        assert!(duplicates[0].severity >= DrcSeverity::Error);
    }
}

/// A diode drawn with `variant`'s symbol, naming `model`.
fn skinned_diode(id: u64, name: &str, variant: &str, model: &str) -> Component {
    let mut part = Component::new(id, ComponentType::Diode, Point::new(200 * id as i32, 0))
        .with_name_value(name, model);
    part.symbol_variant = Some(variant.to_owned());
    part
}

/// A drawn part the standard SPICE defaults would misdescribe is named by
/// the missing-model finding of its kind until a model is chosen for it; a
/// plain diode or transistor with no model runs the defaults and is not.
#[test]
fn parts_the_standard_defaults_would_misdescribe_are_named_until_given_a_model() {
    let diode = skinned_diode;
    let top = SchematicDocument {
        components: vec![
            diode(1, "D1", "default", ""),
            diode(2, "D2", "zener", ""),
            diode(3, "D3", "zener", "BZX84C5V1"),
            diode(5, "D5", "led", ""),
            Component::new(6, ComponentType::NpnBjt, Point::new(1200, 0)).with_name_value("Q1", ""),
            Component::new(7, ComponentType::NpnBjt5, Point::new(1400, 0))
                .with_name_value("Q2", ""),
        ],
        ..SchematicDocument::default()
    };
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);
    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
    let missing = of_type(&result, DrcViolationType::MissingModel)
        .into_iter()
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        missing,
        [
            "Zener diode D2 has no model, so the design cannot run.",
            "LED D5 has no model, so the design cannot run.",
            "Self-heating transistor Q2 has no model, so the design cannot run.",
        ],
        "{:?}",
        result.violations()
    );
    assert!(
        of_type(&result, DrcViolationType::MissingModel)
            .iter()
            .all(|finding| finding.severity == DrcSeverity::Error)
    );
}

/// A kind of part that needs a model is one finding across the hierarchy:
/// the subject's own parts first, then each part drawn in a placed cell,
/// named once at its first occurrence however many times the cell is
/// placed, since one choice of model serves every occurrence.
#[test]
fn a_kind_of_part_that_needs_a_model_is_one_finding_across_the_hierarchy() {
    let top = SchematicDocument {
        components: vec![
            skinned_diode(3, "D3", "zener", ""),
            instance(1, "X1", "amp"),
            instance(2, "X2", "amp"),
        ],
        ..SchematicDocument::default()
    };
    let amp = SchematicDocument {
        components: vec![
            skinned_diode(1, "D1", "zener", ""),
            skinned_diode(2, "D2", "led", ""),
        ],
        ..SchematicDocument::default()
    };
    let views = buffers([("amp", amp)]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let missing = of_type(&result, DrcViolationType::MissingModel);
    let rows = missing
        .iter()
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "2 zener diodes have no model, so the design cannot run.",
            "LED D2 has no model, so the design cannot run.",
        ],
        "{:?}",
        result.violations()
    );
    assert_eq!(
        missing[0].location,
        DrcLocation::Component {
            id: 3,
            name: "D3".to_owned()
        }
    );
    assert_eq!(missing[0].related_items(), ["/X1/D1"]);
    assert!(missing[1].related.is_empty());
    let ids = result
        .violations()
        .iter()
        .map(|finding| finding.id)
        .collect::<Vec<_>>();
    assert_eq!(ids, (0..ids.len()).collect::<Vec<_>>());
}

/// A controlled source with an output limit or a polynomial is written as a
/// behavioural card named after it — a limited `E1` is the card `B1` — so a
/// drawn `B1` beside it is two `B1` cards, which the engine refuses.
#[test]
fn a_lowered_controlled_source_collides_with_the_name_it_is_written_under() {
    let mut limited =
        Component::new(2, ComponentType::Vcvs, Point::new(400, 0)).with_name_value("E1", "10");
    limited.params = "vmax=1 vmin=-1".to_owned();
    let top = SchematicDocument {
        components: vec![
            Component::new(1, ComponentType::BehavioralSource, Point::new(0, 0))
                .with_name_value("B1", "V=1"),
            limited,
        ],
        ..SchematicDocument::default()
    };
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);
    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
    let duplicates = of_type(&result, DrcViolationType::DuplicateName);
    assert_eq!(duplicates.len(), 1, "{:?}", result.violations());
    assert_eq!(duplicates[0].message, "B1 and E1 are both written B1");
    assert!(duplicates[0].severity >= DrcSeverity::Error);
}

/// The duplicate findings of one drawing, as messages.
fn duplicates_of(components: Vec<Component>) -> Vec<String> {
    let top = SchematicDocument {
        components,
        ..SchematicDocument::default()
    };
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);
    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
    of_type(&result, DrcViolationType::DuplicateName)
        .into_iter()
        .map(|finding| {
            assert!(finding.severity >= DrcSeverity::Error, "{finding:?}");
            finding.message.clone()
        })
        .collect()
}

fn with_params(mut component: Component, params: &str) -> Component {
    component.params = params.to_owned();
    component
}

/// A transformer writes no card under its own name: the deck writes its two
/// windings and their coupling. So a transmission line drawn `T1` beside a
/// transformer drawn `T1` is one `T1` card, while two transformers drawn alike
/// collide on all three cards, which is one defect.
#[test]
fn a_transformer_writes_no_card_under_its_own_name() {
    let transformer = |id: u64| part(id, ComponentType::Transformer, "T1");
    assert_eq!(
        duplicates_of(vec![
            transformer(1),
            part(2, ComponentType::TransmissionLine, "T1"),
        ]),
        Vec::<String>::new()
    );
    assert_eq!(
        duplicates_of(vec![transformer(1), transformer(2)]),
        vec!["Duplicate component name 'T1' (2 instances), written LT1_PRI"]
    );
}

/// An inductor or a coupling drawn under the name of one of a transformer's
/// cards is a second card of that name.
#[test]
fn a_card_drawn_under_a_transformer_card_name_is_a_duplicate() {
    let transformer = || part(1, ComponentType::Transformer, "T1");
    assert_eq!(
        duplicates_of(vec![
            transformer(),
            part(2, ComponentType::Inductor, "LT1_PRI")
        ]),
        vec!["T1's primary winding and LT1_PRI are both written LT1_PRI"]
    );
    assert_eq!(
        duplicates_of(vec![
            transformer(),
            part(2, ComponentType::Inductor, "lt1_sec")
        ]),
        vec![
            "T1's secondary winding and lt1_sec are written LT1_SEC and lt1_sec, which the \
             simulator reads as one name"
        ]
    );
    assert_eq!(
        duplicates_of(vec![
            transformer(),
            part(2, ComponentType::Inductor, "L1"),
            part(3, ComponentType::Inductor, "L2"),
            with_params(
                part(4, ComponentType::CoupledInductor, "KT1"),
                "inductors=\"L1 L2\"",
            ),
        ]),
        vec!["T1's coupling and KT1 are both written KT1"]
    );
}

/// A current-controlled source or switch with no controlling element of its
/// own senses its control current through a 0 V source the deck writes beside
/// it, `VSENSE_` before its name. A source drawn under that name is a second
/// card of it.
#[test]
fn a_synthesized_sense_source_collides_with_a_drawn_one() {
    let ccvs = |params: &str| with_params(part(1, ComponentType::Ccvs, "H1"), params);
    assert_eq!(
        duplicates_of(vec![
            ccvs(""),
            part(2, ComponentType::VoltageSource, "VSENSE_H1"),
        ]),
        vec!["H1's sense source and VSENSE_H1 are both written VSENSE_H1"]
    );
    assert_eq!(
        duplicates_of(vec![
            ccvs(""),
            part(2, ComponentType::VoltageSource, "SENSE_H1"),
        ]),
        vec!["H1's sense source and SENSE_H1 are both written VSENSE_H1"]
    );
    assert_eq!(
        duplicates_of(vec![
            part(1, ComponentType::ISwitch, "W1"),
            part(2, ComponentType::VoltageSource, "VSENSE_W1"),
        ]),
        vec!["W1's sense source and VSENSE_W1 are both written VSENSE_W1"]
    );
    // A source that names its controlling element writes no sense source.
    assert_eq!(
        duplicates_of(vec![
            ccvs("vref=VSENSE_H1"),
            part(2, ComponentType::VoltageSource, "VSENSE_H1"),
        ]),
        Vec::<String>::new()
    );
    // Two sources drawn alike collide on the element and on its sense source,
    // which is one defect.
    assert_eq!(
        duplicates_of(vec![
            ccvs(""),
            with_params(part(2, ComponentType::Ccvs, "H1"), "")
        ]),
        vec!["Duplicate component name 'H1' (2 instances)"]
    );
}

/// An independent source's parasitics are cards of their own, named from the
/// source's id, so a part drawn under one of those names is a second card of
/// it. A parasitic the source does not set writes nothing to collide with.
#[test]
fn a_source_parasitic_collides_with_a_part_drawn_under_its_name() {
    let source = |kind: ComponentType, params: &str| with_params(part(7, kind, "V1"), params);
    assert_eq!(
        duplicates_of(vec![
            source(ComponentType::VoltageSource, "rs=50"),
            part(2, ComponentType::Resistor, "R__RSPICE_SOURCE_7_RS"),
        ]),
        vec![
            "R__RSPICE_SOURCE_7_RS and V1's series resistance are both written \
             R__RSPICE_SOURCE_7_RS"
        ]
    );
    assert_eq!(
        duplicates_of(vec![
            source(ComponentType::CurrentSourcePulse, "rp=10k cpar=1p"),
            part(2, ComponentType::Capacitor, "C__rspice_source_7_cpar"),
        ]),
        vec![
            "C__rspice_source_7_cpar and V1's parallel capacitance are written \
             C__RSPICE_SOURCE_7_CPAR and C__rspice_source_7_cpar, which the simulator reads \
             as one name"
        ]
    );
    assert_eq!(
        duplicates_of(vec![
            source(ComponentType::VoltageSource, "rs=0 rp="),
            part(2, ComponentType::Resistor, "R__RSPICE_SOURCE_7_RS"),
            part(3, ComponentType::Resistor, "R__RSPICE_SOURCE_7_RP"),
        ]),
        Vec::<String>::new()
    );
}

/// A logic part's input wired to ground reads through a 0 V source named from
/// the part's id, so a part drawn under that name is a second card of it,
/// whatever the logic part's inputs are wired to. A part that never writes one,
/// such as an op-amp, has none to collide with.
#[test]
fn a_ground_source_collides_with_a_part_drawn_under_its_name() {
    use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
    let functional = |stable_id: &str, name: &str| {
        let descriptor = functional_part(stable_id).expect("catalog part");
        let mut component = part(7, ComponentType::CellInstance, name)
            .with_library_cell(functional_library_binding(descriptor));
        component.value.clear();
        component
    };
    assert_eq!(
        duplicates_of(vec![
            functional("rspice.functional.and", "U1"),
            part(2, ComponentType::VoltageSource, "V__RSPICE_PART_7_GROUND"),
        ]),
        vec![
            "V__RSPICE_PART_7_GROUND and U1's ground source are both written \
             V__RSPICE_PART_7_GROUND"
        ]
    );
    assert_eq!(
        duplicates_of(vec![
            functional("rspice.functional.dff", "U1"),
            part(2, ComponentType::VoltageSource, "v__rspice_part_7_ground"),
        ]),
        vec![
            "v__rspice_part_7_ground and U1's ground source are written \
             V__RSPICE_PART_7_GROUND and v__rspice_part_7_ground, which the simulator reads \
             as one name"
        ]
    );
    assert_eq!(
        duplicates_of(vec![
            functional("rspice.functional.opamp", "U1"),
            part(2, ComponentType::VoltageSource, "V__RSPICE_PART_7_GROUND"),
        ]),
        Vec::<String>::new()
    );
}

/// Two logic outputs on one net fight, and a functional gate's output is a
/// logic output: two push-pull inverters wired together are shorted
/// outputs. An open drain or an open source pulls only one way and shares
/// its net with a pull-up by design, as a wired-AND does, so two of those
/// are not.
#[test]
fn functional_outputs_are_shorted_unless_their_stage_shares_the_net() {
    use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
    let shorted = |stage: &str| {
        let inverter = |id: u64, name: &str, y: i32| {
            let descriptor = functional_part("rspice.functional.inverter").expect("catalog part");
            let mut component = Component::new(id, ComponentType::CellInstance, Point::new(0, y))
                .with_library_cell(functional_library_binding(descriptor))
                .with_name_value(name, "");
            component.params = format!("OUTPUT=\"{stage}\"");
            component
        };
        let libraries = LibraryCatalog::default();
        let views = buffers([]);
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let (u1, u2) = (inverter(1, "U1", 0), inverter(2, "U2", 400));
        let output = |component: &Component| {
            terminal_positions_with_hierarchy(component, Some(&hierarchy))
                .into_iter()
                .find(|(pin, _)| pin == "Y")
                .expect("an output")
                .1
        };
        let (first, second) = (output(&u1), output(&u2));
        let wire = Wire::new(
            10,
            vec![
                first,
                Point::new(first.x + 100, first.y),
                Point::new(first.x + 100, second.y),
                second,
            ],
        );
        let schematic = SchematicDocument {
            components: vec![u1, u2],
            wires: vec![wire],
            ..SchematicDocument::default()
        };
        let result = run_check_with_hierarchy(&schematic, &hierarchy, DrcConfig::default());
        of_type(&result, DrcViolationType::ShortedOutputs).len()
    };
    assert_eq!(shorted("Push-pull"), 1);
    assert_eq!(shorted("Open drain"), 0);
    assert_eq!(shorted("Open source"), 0);
}

/// An inductor's `coupled_to` asks for a coupling of a winding set, which the
/// deck writes once, as `K` before the windings' names. That card collides
/// with a coupling drawn under the same name, and two inductors that name each
/// other ask for one card, not two. Two drawn couplings of one winding set are
/// one card as well: the deck writes the first.
#[test]
fn a_coupling_is_judged_once_per_winding_set() {
    let windings = |first: &str, second: &str| {
        vec![
            with_params(part(1, ComponentType::Inductor, "L1"), first),
            with_params(part(2, ComponentType::Inductor, "L2"), second),
            part(3, ComponentType::Inductor, "L3"),
            part(4, ComponentType::Inductor, "L4"),
        ]
    };
    let coupling = |id: u64, name: &str, inductors: &str| {
        with_params(
            part(id, ComponentType::CoupledInductor, name),
            &format!("inductors=\"{inductors}\""),
        )
    };
    let mut drawing = windings("coupled_to=L2 coupling_factor=0.5", "");
    drawing.push(coupling(5, "KL1_L2", "L3 L4"));
    assert_eq!(
        duplicates_of(drawing),
        vec!["L1's coupling and KL1_L2 are both written KL1_L2"]
    );

    let reciprocal = windings(
        "coupled_to=L2 coupling_factor=0.5",
        "coupled_to=L1 coupling_factor=0.5",
    );
    assert_eq!(duplicates_of(reciprocal), Vec::<String>::new());

    let mut twice = windings("", "");
    twice.push(coupling(5, "K1", "L1 L2"));
    twice.push(coupling(6, "K1", "L2 L1"));
    assert_eq!(duplicates_of(twice), Vec::<String>::new());
}

/// Every leg of a passive is undeclared, so a drawing made of passives raises
/// no undriven-input error however many terminals it leaves open — and each
/// open leg is one finding, not an open pin and a floating node besides.
#[test]
fn open_passive_legs_raise_no_input_error() {
    let mut top = SchematicDocument::default();
    top.components.push(open_resistor(1, "R1"));
    top.components.push(
        Component::new(2, ComponentType::Capacitor, Point::new(200, 0)).with_name_value("C1", "1p"),
    );
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(
        &top,
        &hierarchy,
        DrcConfig {
            check_missing_ground: false,
            ..DrcConfig::default()
        },
    );

    assert_eq!(of_type(&result, DrcViolationType::UnconnectedPin).len(), 4);
    assert!(of_type(&result, DrcViolationType::FloatingNode).is_empty());
    assert!(of_type(&result, DrcViolationType::UndrivenInput).is_empty());
    assert!(of_type(&result, DrcViolationType::UnloadedOutput).is_empty());
    assert_eq!(result.total_count(), 4, "{:?}", result.violations());
    assert!(result.passed(), "{:?}", result.violations());
}

/// A structural object writes no instance, so it is never an unknown
/// component; a cell instance whose master resolves to nothing is, and it
/// cannot be written under any name.
#[test]
fn only_an_emitted_instance_can_be_an_unknown_component() {
    let mut top = SchematicDocument::default();
    top.components
        .push(Component::new(1, ComponentType::Port, Point::new(0, 0)).with_name_value("", "IN"));
    top.components.push(instance(2, "X2", "missing"));
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let unknown = of_type(&result, DrcViolationType::UnknownComponent);
    assert_eq!(unknown.len(), 1, "{:?}", result.violations());
    assert_eq!(
        unknown[0].location,
        DrcLocation::Component {
            id: 2,
            name: "X2".to_owned()
        }
    );
    assert_eq!(unknown[0].severity, DrcSeverity::Error);
}

/// A voltage source declares no direction for either terminal, as KiCad's
/// and Virtuoso's sources do not: an open `+` is an open pin like an open
/// `-`, never an output that drives nothing.
#[test]
fn an_open_voltage_source_terminal_is_an_open_pin() {
    let mut top = SchematicDocument::default();
    top.components
        .push(part(1, ComponentType::VoltageSource, "V1"));
    let views = buffers([]);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    assert!(
        of_type(&result, DrcViolationType::UnloadedOutput).is_empty(),
        "{:?}",
        result.violations()
    );
    let open = of_type(&result, DrcViolationType::UnconnectedPin)
        .iter()
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        open,
        ["Pin V1.+ is not connected", "Pin V1.- is not connected"]
    );
}

/// A master port named `dir=` and spelled however the master spells it.
fn port(id: u64, name: &str, direction: &str) -> Component {
    let mut port = Component::new(id, ComponentType::Port, Point::new(0, id as i32 * 40))
        .with_name_value("", name);
    port.params = format!("dir={direction}");
    port
}

/// An instance placed when `amp`'s only port was declared `pin`.
fn placed_amp(pin: &str, direction: PortDirection) -> Component {
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&[PortSpec {
        name: pin.to_owned(),
        direction,
    }]);
    Component::new(1, ComponentType::CellInstance, Point::new(0, 0))
        .with_library_cell(binding)
        .with_name_value("X1", "amp")
}

/// Direction is read from the master as it stands, not from the copy the
/// instance took when it was placed, and a pin matches its port whatever the
/// case.
#[test]
fn an_instance_pin_is_classified_by_its_masters_live_interface() {
    let check = |placed: Component, master_port: Component| {
        let mut top = SchematicDocument::default();
        top.components.push(placed);
        let views = buffers([(
            "amp",
            SchematicDocument {
                components: vec![master_port],
                ..SchematicDocument::default()
            },
        )]);
        let libraries = LibraryCatalog::default();
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
        result
            .violations()
            .iter()
            .filter(|finding| matches!(finding.location, DrcLocation::Terminal { .. }))
            .map(|finding| finding.violation_type)
            .collect::<Vec<_>>()
    };

    // Placed as an input; the master has since made it an output.
    assert_eq!(
        check(placed_amp("A", PortDirection::In), port(1, "A", "out")),
        vec![DrcViolationType::UnloadedOutput]
    );
    // The symbol spells it `A`, the master `a`: one pin.
    assert_eq!(
        check(placed_amp("A", PortDirection::In), port(1, "a", "in")),
        vec![DrcViolationType::UndrivenInput]
    );
}

/// A global is one node in the deck, so two placements of one cell that each
/// put a source across the same pair of globals are two ideal sources in
/// parallel — a loop no single cellview's check can see.
#[test]
fn sources_across_one_pair_of_globals_in_two_occurrences_are_a_loop() {
    let source = Component::new(1, ComponentType::VoltageSource, Point::new(0, 0))
        .with_name_value("V1", "1");
    let terminals = terminal_positions_with_hierarchy(&source, None);
    let at = |pin: &str| {
        terminals
            .iter()
            .find_map(|(name, point)| (name == pin).then_some(*point))
            .expect("a voltage source has both terminals")
    };
    let supply = SchematicDocument {
        net_labels: vec![
            NetLabel::new(10, at("+"), "vdd!"),
            NetLabel::new(11, at("-"), "0"),
        ],
        components: vec![source],
        ..SchematicDocument::default()
    };
    let views = buffers([("supply", supply)]);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);

    let placed_twice = SchematicDocument {
        components: vec![instance(1, "X1", "supply"), instance(2, "X2", "supply")],
        ..SchematicDocument::default()
    };
    let result = run_check_with_hierarchy(&placed_twice, &hierarchy, DrcConfig::default());
    let loops = of_type(&result, DrcViolationType::SourceToSource);
    assert_eq!(loops.len(), 1, "{:?}", result.violations());
    assert_eq!(loops[0].severity, DrcSeverity::Error);
    assert!(
        loops[0].message.contains("/X1/V1") && loops[0].message.contains("/X2/V1"),
        "{}",
        loops[0].message
    );
    // Ground is the reference both sources hold the global against, so the
    // loop is stated at the global. Nothing in the top draws either source,
    // so it is stated inside the first occurrence, where it can be changed.
    assert!(
        loops[0]
            .message
            .starts_with("2 voltage sources form a closed loop through global node 'vdd!'"),
        "{}",
        loops[0].message
    );
    let DrcLocation::InsideInstance { path, view, inner } = &loops[0].location else {
        panic!("stated inside an occurrence: {:?}", loops[0].location);
    };
    assert_eq!(
        (path.to_string(), view.key()),
        ("/X1".to_owned(), "work/supply/schematic".to_owned())
    );
    assert_eq!(
        **inner,
        DrcLocation::Node {
            net_name: "vdd!".to_owned(),
            terminals: Vec::new(),
        }
    );
    // Within the cell the global is touched once, and that is not floating.
    assert!(of_type(&result, DrcViolationType::FloatingNode).is_empty());

    let placed_once = SchematicDocument {
        components: vec![instance(1, "X1", "supply")],
        ..SchematicDocument::default()
    };
    let result = run_check_with_hierarchy(&placed_once, &hierarchy, DrcConfig::default());
    assert!(
        of_type(&result, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        result.violations()
    );

    // With one of the two sources drawn in the top, the loop is the top's
    // own to break, and it is stated there.
    let mut beside = labelled(vec![(
        part(2, ComponentType::VoltageSource, "V2"),
        vec![("+", "vdd!"), ("-", "0")],
    )]);
    beside.components.push(instance(1, "X1", "supply"));
    let result = run_check_with_hierarchy(&beside, &hierarchy, DrcConfig::default());
    assert_eq!(
        placed(&result, DrcViolationType::SourceToSource),
        vec![("/".to_owned(), None)],
        "{:?}",
        result.violations()
    );
}

/// One cellview drawn as `parts`, each listed terminal labelled with the node
/// it stands on. Every part sits at its own spot, so only labels join them.
fn labelled(parts: Vec<(Component, Vec<(&str, &str)>)>) -> SchematicDocument {
    let mut document = SchematicDocument::default();
    for (component, nodes) in parts {
        let terminals = terminal_positions_with_hierarchy(&component, None);
        for (index, (pin, node)) in (0_u64..).zip(nodes) {
            let point = terminals
                .iter()
                .find_map(|(name, point)| (name == pin).then_some(*point))
                .unwrap_or_else(|| panic!("{} has a terminal {pin}", component.name));
            document
                .net_labels
                .push(NetLabel::new(component.id * 100 + index, point, node));
        }
        document.components.push(component);
    }
    document
}

/// A primitive at a spot of its own.
fn part(id: u64, kind: ComponentType, name: &str) -> Component {
    Component::new(id, kind, Point::new(400 * id as i32, 0)).with_name_value(name, "1")
}

/// A supply symbol gives its net no voltage. One no source reaches is said
/// once, however many parts and symbols are on it, and in place of the count
/// of its connections. A source sets it at once, through a part that carries a
/// current, through a converter, from another cellview, or as a card on the
/// sheet; what only senses it, or takes from it, does not.
#[test]
fn a_supply_nothing_drives_is_said_once() {
    use crate::schematic::design_note::{DesignNote, DesignNoteKind};
    use crate::schematic::net_label::{NetLabelKind, SupplyGlyph};
    use ComponentType as Kind;

    type Drawn = (Kind, Vec<(&'static str, &'static str)>);
    let sheet = |parts: Vec<Drawn>| {
        let parts = (1..).zip(parts).map(|(id, (kind, nodes))| {
            let name = format!("{}{id}", kind.spice_prefix());
            (part(id, kind, &name), nodes)
        });
        let mut document = labelled(parts.collect());
        for label in document
            .net_labels
            .iter_mut()
            .filter(|label| label.name == "5V")
        {
            label.kind = NetLabelKind::supply(SupplyGlyph::Bar);
        }
        document
    };
    let ends = |kind: Kind, plus, minus| -> Drawn {
        let pins = kind.terminal_offsets();
        (kind, vec![(pins[0].0, plus), (pins[1].0, minus)])
    };
    let checked = |top: SchematicDocument| {
        let views = buffers([("top", top)]);
        let libraries = LibraryCatalog::default();
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let top = &views["work/top/schematic"];
        let result = run_check_with_hierarchy(top, &hierarchy, DrcConfig::default());
        let said = of_type(&result, DrcViolationType::SupplyWithoutSource);
        let said = said.iter().map(|finding| finding.message.clone());
        let global = of_type(&result, DrcViolationType::FloatingNode)
            .iter()
            .filter(|finding| finding.message.starts_with("Global node"))
            .count();
        (said.collect::<Vec<_>>(), global)
    };
    let load = || ends(Kind::Resistor, "5V", "0");
    let none = vec!["Supply 5V has no source, so it runs at 0 V".to_owned()];

    let without: [Vec<Drawn>; 6] = [
        vec![load()],
        vec![load(), load()],
        // A source elsewhere, and one a gate or a capacitor keeps apart.
        vec![load(), ends(Kind::VoltageSource, "in", "0")],
        vec![
            (
                Kind::Nmos,
                vec![("D", "5V"), ("G", "in"), ("S", "0"), ("B", "0")],
            ),
            ends(Kind::VoltageSource, "in", "0"),
        ],
        vec![
            load(),
            ends(Kind::Capacitor, "5V", "in"),
            ends(Kind::VoltageSource, "in", "0"),
        ],
        // A divider from it into an amplifier.
        vec![
            ends(Kind::Resistor, "5V", "half"),
            ends(Kind::Resistor, "half", "0"),
            (
                Kind::OpAmp,
                vec![("in+", "half"), ("in-", "out"), ("out", "out")],
            ),
        ],
    ];
    for parts in without {
        let kinds = parts.iter().map(|part| part.0).collect::<Vec<_>>();
        assert_eq!(checked(sheet(parts)), (none.clone(), 0), "{kinds:?}");
    }

    let source = |net| ends(Kind::VoltageSource, net, "0");
    let with: [Vec<Drawn>; 7] = [
        vec![load(), source("5V")],
        vec![load(), ends(Kind::BehavioralSource, "5V", "0")],
        vec![load(), ends(Kind::Inductor, "in", "5V"), source("in")],
        // A series pass regulator.
        vec![
            load(),
            (Kind::NpnBjt, vec![("C", "in"), ("B", "base"), ("E", "5V")]),
            ends(Kind::Resistor, "in", "base"),
            source("in"),
        ],
        // A charge pump.
        vec![
            load(),
            ends(Kind::Diode, "pump", "5V"),
            ends(Kind::Diode, "0", "pump"),
            ends(Kind::Capacitor, "pump", "clock"),
            source("clock"),
        ],
        // A flyback converter on coupled windings.
        vec![
            load(),
            ends(Kind::Diode, "second", "5V"),
            ends(Kind::Inductor, "0", "second"),
            ends(Kind::Inductor, "in", "switch"),
            (Kind::CoupledInductor, Vec::new()),
            source("in"),
        ],
        // A cell whose drawing and pins are not known here.
        vec![load(), ends(Kind::CellInstance, "5V", "0")],
    ];
    for parts in with {
        let kinds = parts.iter().map(|part| part.0).collect::<Vec<_>>();
        assert_eq!(checked(sheet(parts)), (Vec::new(), 0), "{kinds:?}");
    }

    let mut carded = sheet(vec![load()]);
    let note = |text| {
        let kind = DesignNoteKind::SpiceDirective;
        DesignNote::new(900, Point::new(0, 900), kind, text).expect("a directive")
    };
    carded.design_notes = vec![note(".print tran v(5V!)")];
    assert_eq!(checked(carded.clone()).0, none);
    carded.design_notes = vec![note("Vsup 5V! 0 5")];
    assert_eq!(checked(carded).0, Vec::<String>::new());
}

/// A supply is one node of the design: a source in a placed cell drives it for
/// every drawing, and so does one that comes in through a pin of the cell.
#[test]
fn a_supply_is_driven_from_any_cellview_of_the_design() {
    use crate::schematic::net_label::{NetLabelKind, SupplyGlyph};

    let supplied = |mut document: SchematicDocument| {
        for label in document
            .net_labels
            .iter_mut()
            .filter(|label| label.name == "5V")
        {
            label.kind = NetLabelKind::supply(SupplyGlyph::Bar);
        }
        document
    };
    let two = |id, kind, name: &str, plus: &'static str, minus: &'static str| {
        (part(id, kind, name), vec![("+", plus), ("-", minus)])
    };
    let port = |id: u64, net: &'static str| {
        let port = part(id, ComponentType::Port, "").with_name_value("", net);
        (port, vec![("P", net)])
    };
    // X1 of the cell between `net` and ground, a source on `in`, and a load
    // on the supply.
    let said = |cell: SchematicDocument, net: &'static str| {
        let mut binding = LibraryCellInstance::new("work", "cell", "schematic");
        binding.bind_interface(&["a", "b"].map(|name| PortSpec {
            name: name.to_owned(),
            direction: PortDirection::InOut,
        }));
        let instance = Component::new(1, ComponentType::CellInstance, Point::new(400, 0))
            .with_library_cell(binding)
            .with_name_value("X1", "cell");
        let libraries = LibraryCatalog::default();
        let cell = supplied(cell);
        // Its pins stand where the cell's symbol has them.
        let cells = buffers([("cell", cell.clone())]);
        let cells = HierarchySource::from_workspace(&libraries, &cells);
        let pins = terminal_positions_with_hierarchy(&instance, Some(&cells));
        let mut top = labelled(vec![
            two(2, ComponentType::VoltageSource, "V1", "in", "0"),
            two(3, ComponentType::Resistor, "R1", "5V", "0"),
        ]);
        for (pin, net) in [("a", net), ("b", "0")] {
            let at = pins.iter().find(|(name, _)| name == pin);
            let at = at
                .unwrap_or_else(|| panic!("X1 has a pin {pin}: {pins:?}"))
                .1;
            let id = 100 + top.net_labels.len() as u64;
            top.net_labels.push(NetLabel::new(id, at, net));
        }
        top.components.push(instance);
        let views = buffers([("top", supplied(top)), ("cell", cell)]);
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let top = &views["work/top/schematic"];
        let result = run_check_with_hierarchy(top, &hierarchy, DrcConfig::default());
        of_type(&result, DrcViolationType::SupplyWithoutSource).len()
    };
    let through = labelled(vec![
        port(1, "a"),
        port(2, "b"),
        two(3, ComponentType::Resistor, "R1", "a", "5V"),
        two(4, ComponentType::Resistor, "R2", "b", "0"),
    ]);
    assert_eq!(said(through.clone(), "in"), 0);
    assert_eq!(said(through, "x"), 1);
    let inside = labelled(vec![
        port(1, "a"),
        port(2, "b"),
        two(3, ComponentType::VoltageSource, "V1", "5V", "0"),
        two(4, ComponentType::Resistor, "R2", "a", "b"),
    ]);
    assert_eq!(said(inside, "x"), 0);
}

/// A global continues into every cellview that names it, so a terminal on one
/// is connected only if something else in the design names it too. Touched
/// once in the whole design, it is floating; touched once in each of two
/// cells, it is two connections.
#[test]
fn a_global_touched_once_in_the_design_is_floating() {
    let resistor = |nodes: [&str; 2]| {
        labelled(vec![(
            part(1, ComponentType::Resistor, "R1"),
            vec![("+", nodes[0]), ("-", nodes[1])],
        )])
    };
    let libraries = LibraryCatalog::default();
    let vref = DrcLocation::Node {
        net_name: "vref!".to_owned(),
        terminals: Vec::new(),
    };

    // R1 from `in` to `vref!`, and nothing else names `vref!`.
    let views = buffers([("top", resistor(["in", "vref!"]))]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let result = run_check_with_hierarchy(
        &views["work/top/schematic"],
        &hierarchy,
        DrcConfig::default(),
    );
    let floating = of_type(&result, DrcViolationType::FloatingNode);
    let global = floating
        .iter()
        .find(|finding| finding.location == vref)
        .unwrap_or_else(|| panic!("vref! is floating: {:?}", result.violations()));
    assert_eq!(global.severity, DrcSeverity::Warning);

    let views = buffers([
        ("a", resistor(["vref!", "0"])),
        ("b", resistor(["vref!", "0"])),
    ]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let both = SchematicDocument {
        components: vec![instance(1, "XA", "a"), instance(2, "XB", "b")],
        ..SchematicDocument::default()
    };
    let result = run_check_with_hierarchy(&both, &hierarchy, DrcConfig::default());
    assert!(
        of_type(&result, DrcViolationType::FloatingNode).is_empty(),
        "{:?}",
        result.violations()
    );

    // Either cell alone touches it once, and the finding is stated inside it.
    let one = SchematicDocument {
        components: vec![instance(1, "XA", "a")],
        ..SchematicDocument::default()
    };
    let result = run_check_with_hierarchy(&one, &hierarchy, DrcConfig::default());
    assert_eq!(
        placed(&result, DrcViolationType::FloatingNode),
        vec![("/XA".to_owned(), Some("work/a/schematic".to_owned()))],
        "{:?}",
        result.violations()
    );
}

/// A net the deck reads by name at its top, as a connect rule reads the
/// supply it converts against, is a connection no terminal represents: a
/// source standing alone on a gate drive's supply net is not floating. The
/// name is in the deck's top scope, so a cell's own node of that name is
/// still one connection.
#[test]
fn a_net_the_deck_reads_is_connected_only_at_the_top() {
    let resistor = |nodes: [&str; 2]| {
        labelled(vec![(
            part(1, ComponentType::Resistor, "R1"),
            vec![("+", nodes[0]), ("-", nodes[1])],
        )])
    };
    let libraries = LibraryCatalog::default();
    let read = DrcConfig {
        deck_reads: ["VDRV".to_owned()].into(),
        ..DrcConfig::default()
    };
    let on_vdrv = |result: &DrcResult| {
        of_type(result, DrcViolationType::FloatingNode)
            .into_iter()
            .filter(|finding| finding.message.contains("'vdrv'"))
            .count()
    };

    let views = buffers([("top", resistor(["vdrv", "0"]))]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let top = &views["work/top/schematic"];
    let result = run_check_with_hierarchy(top, &hierarchy, read.clone());
    assert_eq!(on_vdrv(&result), 0, "{:?}", result.violations());
    let result = run_check_with_hierarchy(top, &hierarchy, DrcConfig::default());
    assert_eq!(on_vdrv(&result), 1, "{:?}", result.violations());

    let views = buffers([("a", resistor(["vdrv", "0"]))]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let top = SchematicDocument {
        components: vec![instance(1, "XA", "a")],
        ..SchematicDocument::default()
    };
    let result = run_check_with_hierarchy(&top, &hierarchy, read);
    assert_eq!(on_vdrv(&result), 1, "{:?}", result.violations());
    assert_eq!(
        placed(&result, DrcViolationType::FloatingNode),
        vec![("/XA".to_owned(), Some("work/a/schematic".to_owned()))],
        "{:?}",
        result.violations()
    );
}

/// A transistor's width and length have no ceiling, whether a device card
/// takes them in metres or the subcircuit a process kit writes a transistor as
/// takes them in a unit of its own. The number of devices in parallel has one.
#[test]
fn a_transistor_has_no_largest_size_as_a_card_or_as_a_subcircuit() {
    let mut transistor = part(1, ComponentType::Nmos, "M1");
    transistor.value = "nfet_01v8".to_owned();
    transistor.params = "w=1 l=0.15 m=20000".to_owned();
    let document = labelled(vec![(transistor, Vec::new())]);
    let libraries = LibraryCatalog::default();
    let views = buffers([]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let kit = DrcConfig {
        subcircuit_models: ["nfet_01v8".to_owned()].into(),
        ..DrcConfig::default()
    };
    for (model, config) in [("card", DrcConfig::default()), ("subcircuit", kit)] {
        let result = run_check_with_hierarchy(&document, &hierarchy, config);
        let messages: Vec<&str> = of_type(&result, DrcViolationType::ValueOutOfRange)
            .iter()
            .map(|finding| finding.message.as_str())
            .collect();
        assert_eq!(
            messages,
            ["M1 parameter 'Multiplier' is 20000 but must be between 1 and 10000"],
            "{model}"
        );
    }
}

/// The instance whose one leg a floating stub's finding stands on.
fn stands_on_stub(finding: &DrcViolation) -> &str {
    match finding.related.as_slice() {
        [
            DrcRelated {
                location: DrcLocation::Terminal { component_name, .. },
                relation: DrcRelation::OnNode,
            },
        ] => component_name,
        related => panic!("a stub's node holds one leg: {related:?}"),
    }
}

/// A resistor at `x` with one leg wired out to nothing: a node of one
/// connection that no label names, so the extractor numbers it by where it
/// is drawn.
fn stubbed(id: u64, name: &str, x: i32) -> (Component, Wire) {
    let resistor =
        Component::new(id, ComponentType::Resistor, Point::new(x, 0)).with_name_value(name, "1k");
    let leg = terminal_positions_with_hierarchy(&resistor, None)[0].1;
    let wire = Wire::segment(100 + id, leg, Point::new(leg.x, leg.y - 100));
    (resistor, wire)
}

/// A finding on a node the drawing does not name is keyed by what stands on
/// the node, not by the number the extractor gave it. Placing a part to the
/// left renumbers every node to its right; a waiver of one node's finding
/// stays on that node, and covers no other node's.
#[test]
fn a_waiver_on_an_unnamed_node_stays_on_its_node_when_the_nodes_are_renumbered() {
    let check = |parts: Vec<(Component, Wire)>| {
        let (components, wires) = parts.into_iter().unzip();
        let drawing = SchematicDocument {
            components,
            wires,
            ..SchematicDocument::default()
        };
        let libraries = LibraryCatalog::default();
        let views = HashMap::<String, SchematicDocument>::new();
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        run_check_with_hierarchy(
            &drawing,
            &hierarchy,
            DrcConfig {
                check_missing_ground: false,
                ..DrcConfig::default()
            },
        )
    };
    let on = |result: &DrcResult, name: &str| {
        of_type(result, DrcViolationType::FloatingNode)
            .into_iter()
            .find(|finding| stands_on_stub(finding) == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name}'s stub floats: {:?}", result.violations()))
    };

    let before = check(vec![stubbed(1, "R1", 400), stubbed(2, "R2", 800)]);
    let r2 = on(&before, "R2");
    let mut stored = super::super::DrcWaivers::default();
    stored
        .waive(super::super::DrcWaiver {
            rule: r2.violation_type.rule_code().to_owned(),
            object: super::super::location_key(&r2.location),
            reason: "a test point".to_owned(),
            author: "ana".to_owned(),
            waived_at_ms: 1,
        })
        .expect("a floating node may be waived");

    let mut after = check(vec![
        stubbed(3, "R0", -400),
        stubbed(1, "R1", 400),
        stubbed(2, "R2", 800),
    ]);
    super::super::CheckWaivers::for_subject(&stored).apply(&mut after);
    let waived = of_type(&after, DrcViolationType::FloatingNode)
        .into_iter()
        .filter(|finding| finding.waiver.is_some())
        .map(stands_on_stub)
        .collect::<Vec<_>>();
    assert_eq!(waived, ["R2"], "{:?}", after.violations());

    // A waiver an earlier build keyed by the number covers no node at all,
    // so it is reported rather than following the number.
    let DrcLocation::Node { net_name, .. } = &r2.location else {
        panic!("a floating node is located on its node: {:?}", r2.location);
    };
    let mut numbered = super::super::DrcWaivers::default();
    numbered
        .waive(super::super::DrcWaiver {
            object: format!("net:{net_name}"),
            ..stored.entries()[0].clone()
        })
        .expect("a floating node may be waived");
    let numbered = super::super::CheckWaivers::for_subject(&numbered);
    assert_eq!(numbered.unmatched_in(&after).len(), 1);
}

/// What the cross-cellview driver rules leave alone: sources on different
/// globals, a source on a port or on a local net of a cell placed twice —
/// each occurrence's node is its own there — and a conflict confined to one
/// occurrence, which that cellview's own rule states once.
#[test]
fn only_a_conflict_on_one_global_across_occurrences_is_a_hierarchy_finding() {
    let source = |id: u64, plus: &'static str, minus: &'static str| {
        (
            part(id, ComponentType::VoltageSource, &format!("V{id}")),
            vec![("+", plus), ("-", minus)],
        )
    };
    let libraries = LibraryCatalog::default();
    let check = |views: &HashMap<String, SchematicDocument>, top: Vec<Component>| {
        let hierarchy = HierarchySource::from_workspace(&libraries, views);
        let top = SchematicDocument {
            components: top,
            ..SchematicDocument::default()
        };
        run_check_with_hierarchy(&top, &hierarchy, DrcConfig::default())
    };

    let views = buffers([
        ("vdd", labelled(vec![source(1, "vdd!", "0")])),
        ("vcc", labelled(vec![source(1, "vcc!", "0")])),
    ]);
    let result = check(
        &views,
        vec![instance(1, "XD", "vdd"), instance(2, "XC", "vcc")],
    );
    assert!(
        of_type(&result, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        result.violations()
    );

    let views = buffers([
        (
            "port",
            labelled(vec![
                source(1, "p", "0"),
                (port(9, "p", "inout"), vec![("P", "p")]),
            ]),
        ),
        ("local", labelled(vec![source(1, "n", "0")])),
    ]);
    let result = check(
        &views,
        vec![
            instance(1, "XP1", "port"),
            instance(2, "XP2", "port"),
            instance(3, "XL1", "local"),
            instance(4, "XL2", "local"),
        ],
    );
    assert!(
        of_type(&result, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        result.violations()
    );

    let views = buffers([(
        "pair",
        labelled(vec![source(1, "vdd!", "0"), source(2, "vdd!", "0")]),
    )]);
    let result = check(&views, vec![instance(1, "X1", "pair")]);
    assert_eq!(
        placed(&result, DrcViolationType::SourceToSource),
        vec![("/X1".to_owned(), Some("work/pair/schematic".to_owned()))],
        "the cell's own rule states it, and the hierarchy rule does not repeat it"
    );
    // Its sources are drawn where the loop is, at the same occurrence, and
    // named as that cellview draws them, as its message names them.
    let loops = of_type(&result, DrcViolationType::SourceToSource);
    let pair = CellViewRef::new("work", "pair", "schematic");
    assert_eq!(
        loops[0]
            .related
            .iter()
            .map(|source| &source.location)
            .collect::<Vec<_>>(),
        [(1, "V1"), (2, "V2")]
            .map(|(id, name)| DrcLocation::InsideInstance {
                path: InstancePath::parse("/X1").expect("path"),
                view: pair.clone(),
                inner: Box::new(DrcLocation::Component {
                    id,
                    name: name.to_owned(),
                }),
            })
            .iter()
            .collect::<Vec<_>>()
    );
    assert_eq!(loops[0].related_items(), ["V1", "V2"]);
}

/// Across the hierarchy, as within one cellview, sources conflict only where
/// they close a loop: sharing a global is an ordinary circuit, a ring through
/// three cellviews is a loop, and so is a path through a cell's own node once
/// the cell is placed twice.
#[test]
fn cross_cellview_sources_conflict_only_where_they_close_a_loop() {
    let source = |id: u64, plus: &'static str, minus: &'static str| {
        (
            part(id, ComponentType::VoltageSource, &format!("V{id}")),
            vec![("+", plus), ("-", minus)],
        )
    };
    let libraries = LibraryCatalog::default();
    let check = |views: &HashMap<String, SchematicDocument>, top: SchematicDocument| {
        let hierarchy = HierarchySource::from_workspace(&libraries, views);
        run_check_with_hierarchy(&top, &hierarchy, DrcConfig::default())
    };
    let cells = |instances: Vec<Component>| SchematicDocument {
        components: instances,
        ..SchematicDocument::default()
    };

    // V1 holds vdd! against ground; the other cell's V1 hangs a local node
    // off vdd!. The engine solves that.
    let views = buffers([
        ("supply", labelled(vec![source(1, "vdd!", "0")])),
        ("offset", labelled(vec![source(1, "vb", "vdd!")])),
    ]);
    let result = check(
        &views,
        cells(vec![
            instance(1, "XS", "supply"),
            instance(2, "XO", "offset"),
        ]),
    );
    assert!(
        of_type(&result, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        result.violations()
    );

    // vdd! to vss! in one cell, vss! to ground in another, and ground back to
    // vdd! in the top: one loop, stated in the top, which draws part of it.
    let views = buffers([
        ("upper", labelled(vec![source(1, "vdd!", "vss!")])),
        ("lower", labelled(vec![source(1, "vss!", "0")])),
    ]);
    let mut top = labelled(vec![source(3, "0", "vdd!")]);
    top.components.push(instance(1, "XU", "upper"));
    top.components.push(instance(2, "XL", "lower"));
    let result = check(&views, top);
    let loops = of_type(&result, DrcViolationType::SourceToSource);
    assert_eq!(loops.len(), 1, "{:?}", result.violations());
    assert!(
        loops[0]
            .message
            .starts_with("3 voltage sources form a closed loop through global node 'vdd!'"),
        "{}",
        loops[0].message
    );
    assert_eq!(
        placed(&result, DrcViolationType::SourceToSource),
        vec![("/".to_owned(), None)]
    );

    // A cell that holds vdd! against ground through a node of its own is
    // one path; placed twice, the two copies are a loop.
    let views = buffers([(
        "chain",
        labelled(vec![source(1, "vdd!", "mid"), source(2, "mid", "0")]),
    )]);
    let once = check(&views, cells(vec![instance(1, "X1", "chain")]));
    assert!(
        of_type(&once, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        once.violations()
    );
    let twice = check(
        &views,
        cells(vec![instance(1, "X1", "chain"), instance(2, "X2", "chain")]),
    );
    let loops = of_type(&twice, DrcViolationType::SourceToSource);
    assert_eq!(loops.len(), 1, "{:?}", twice.violations());
    assert_eq!(
        loops[0].related_items(),
        ["/X1/V1", "/X2/V1", "/X1/V2", "/X2/V2"].map(str::to_owned)
    );
}

/// A cell whose instance of `amp`'s `view` drives `node` from each of
/// `outputs`. The instance's pins are where `amp`'s symbol puts them.
fn driving(
    amp: &SchematicDocument,
    view: &str,
    node: &'static str,
    outputs: &[&'static str],
) -> SchematicDocument {
    let mut binding = LibraryCellInstance::new("work", "amp", view);
    binding.bind_interface(
        &outputs
            .iter()
            .map(|name| PortSpec {
                name: (*name).to_owned(),
                direction: PortDirection::Out,
            })
            .collect::<Vec<_>>(),
    );
    let instance = Component::new(1, ComponentType::CellInstance, Point::new(0, 0))
        .with_library_cell(binding)
        .with_name_value("X1", "amp");
    let views = buffers([("amp", amp.clone())]);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let terminals = terminal_positions_with_hierarchy(&instance, Some(&hierarchy));
    let mut document = SchematicDocument::default();
    for (id, output) in (100_u64..).zip(outputs) {
        let point = terminals
            .iter()
            .find_map(|(name, point)| (name == output).then_some(*point))
            .unwrap_or_else(|| panic!("amp's symbol has a pin {output}: {terminals:?}"));
        document.net_labels.push(NetLabel::new(id, point, node));
    }
    document.components.push(instance);
    document
}

/// The library a digital `amp` lives in: its only view is a Verilog module,
/// so its outputs are logic drivers.
fn digital_amp_library() -> LibraryCatalog {
    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("verilog", ViewType::Verilog));
    library.add_cell(amp);
    let mut drv = Cell::new("drv");
    drv.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(drv);
    let mut libraries = LibraryCatalog::default();
    libraries.add_library(library);
    libraries
}

/// Ground is the reference, not a contested net: one declared logic output
/// tied to ground in a cell placed twice is not two outputs fighting. On a
/// global it is, and the drivers are counted per instance, as the cell's own
/// rule counts them, not per pin.
#[test]
fn cross_cellview_shorted_outputs_count_instances_and_leave_ground_alone() {
    let amp = SchematicDocument::default();
    let libraries = digital_amp_library();
    let twice = SchematicDocument {
        components: vec![instance(1, "XA", "drv"), instance(2, "XB", "drv")],
        ..SchematicDocument::default()
    };

    let views = buffers([("drv", driving(&amp, "verilog", "0", &["o1"]))]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let result = run_check_with_hierarchy(&twice, &hierarchy, DrcConfig::default());
    assert!(
        of_type(&result, DrcViolationType::ShortedOutputs).is_empty(),
        "{:?}",
        result.violations()
    );

    let drv = driving(&amp, "verilog", "bus!", &["o1", "o2"]);
    let views = buffers([("drv", drv)]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let result = run_check_with_hierarchy(&twice, &hierarchy, DrcConfig::default());
    let shorted = of_type(&result, DrcViolationType::ShortedOutputs);
    assert_eq!(shorted.len(), 1, "{:?}", result.violations());
    assert!(
        shorted[0]
            .message
            .starts_with("Global node 'bus!' has 2 declared output drivers"),
        "{}",
        shorted[0].message
    );
}

/// Two analog outputs on one node are a circuit, as a current-summing stage
/// is: a schematic cell's output ports placed twice onto one global raise no
/// shorted outputs. Only logic drivers fight over a node, and a schematic
/// port typed logic is one.
#[test]
fn analog_outputs_on_one_node_are_not_shorted_outputs() {
    let shorted = |signal: &str| {
        let mut amp = SchematicDocument {
            components: vec![port(1, "o1", "out"), port(2, "o2", "out")],
            ..SchematicDocument::default()
        };
        for port in &mut amp.components {
            port.params.push_str(&format!(" signal_type={signal}"));
        }
        let twice = SchematicDocument {
            components: vec![instance(1, "XA", "drv"), instance(2, "XB", "drv")],
            ..SchematicDocument::default()
        };
        let drv = driving(&amp, "schematic", "bus!", &["o1", "o2"]);
        let views = buffers([("amp", amp), ("drv", drv)]);
        let libraries = LibraryCatalog::default();
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let result = run_check_with_hierarchy(&twice, &hierarchy, DrcConfig::default());
        of_type(&result, DrcViolationType::ShortedOutputs).len()
    };
    assert_eq!(shorted("analog"), 0);
    assert_eq!(shorted("logic"), 1);
}

/// A current-controlled source names its controlling element. The deck
/// writes the element a drawn name means under its emitted name, so a drawn
/// name is a reference that resolves; one that names nothing, or names two
/// instances, leaves the deck an element the engine does not have.
#[test]
fn a_controlling_reference_must_name_one_instance() {
    let check = |vref: &str, extra: Option<Component>| {
        let mut sensed =
            Component::new(1, ComponentType::Cccs, Point::new(0, 0)).with_name_value("F1", "2");
        sensed.params = format!("vref={vref}");
        let mut top = SchematicDocument::default();
        top.components.push(sensed);
        top.components
            .push(part(2, ComponentType::VoltageSource, "sense"));
        top.components.extend(extra);
        let views = buffers([]);
        let hierarchy = HierarchySource::from_buffers(&views);
        let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
        of_type(&result, DrcViolationType::UnresolvedReference)
            .into_iter()
            .map(|finding| (finding.severity, finding.message.clone()))
            .collect::<Vec<_>>()
    };

    // Drawn `sense`, written `Vsense`: either spelling names it.
    assert_eq!(check("sense", None), Vec::new());
    assert_eq!(check("VSENSE", None), Vec::new());
    assert_eq!(
        check("vbias", None),
        vec![(
            DrcSeverity::Error,
            "F1 vref='vbias' names no instance of this cellview".to_owned()
        )]
    );
    // A resistor drawn `sense` is written `Rsense`; the drawn name now names
    // two instances and neither written name.
    assert_eq!(
        check("sense", Some(part(3, ComponentType::Resistor, "sense"))),
        vec![(
            DrcSeverity::Error,
            "F1 vref='sense' names more than one instance of this cellview".to_owned()
        )]
    );
    // A source that names no controlling element of its own is written beside
    // the sense source the deck makes for it, and that card is an element the
    // engine has, whichever case names it.
    for vref in ["VSENSE_H1", "vsense_h1"] {
        assert_eq!(
            check(vref, Some(part(3, ComponentType::Ccvs, "H1"))),
            Vec::new(),
            "{vref}"
        );
    }
    // A transformer is written as its windings and their coupling, so its
    // drawn name is no element of the deck.
    assert_eq!(
        check("T1", Some(part(3, ComponentType::Transformer, "T1"))),
        vec![(
            DrcSeverity::Error,
            "F1 vref='T1' names no instance of this cellview".to_owned()
        )]
    );
}

mod electrical_rules;
mod ground_rules;
mod no_connect_rules;

/// A label exactly on a crossing of two wires with no junction names neither
/// wire. The check blocks the run and marks the crossing.
#[test]
fn a_label_on_an_unmarked_crossing_is_an_error_marked_at_the_crossing() {
    let mut top = grounded_resistor();
    top.wires.extend([
        Wire::segment(20, Point::new(-100, 500), Point::new(100, 500)),
        Wire::segment(21, Point::new(0, 400), Point::new(0, 600)),
    ]);
    top.net_labels
        .push(NetLabel::new(22, Point::new(0, 500), "OUT"));
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let crossings = of_type(&result, DrcViolationType::AmbiguousCrossing);
    assert_eq!(crossings.len(), 1, "{:?}", result.violations());
    assert!(crossings[0].severity >= DrcSeverity::Error);
    assert_eq!(
        crossings[0].location,
        DrcLocation::Point { x: 0.0, y: 500.0 }
    );
    assert_eq!(
        crossings[0].related,
        [20, 21]
            .map(|id| DrcRelated::new(DrcLocation::Wire { id }, DrcRelation::CrossingWire))
            .to_vec(),
        "the finding involves both wires that cross"
    );
    assert_eq!(crossings[0].related_items(), ["wire #20", "wire #21"]);
}

/// Two touching buses that declare different ranges: the finding is located on
/// one and involves the other, whose declaration it conflicts with.
#[test]
fn a_bus_range_conflict_involves_the_bus_it_conflicts_with() {
    use crate::schematic::bus::{Bus, BusDeclaration};
    let bus = |id, declared| {
        Bus::segment(
            id,
            Point::new(1000, 0),
            Point::new(1100, 0),
            Some(BusDeclaration::parse(declared).unwrap()),
        )
        .unwrap()
    };
    let mut top = grounded_resistor();
    top.buses
        .extend([bus(30, "DATA[7:0]"), bus(31, "DATA[15:0]")]);
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);

    let result = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());

    let conflicts = of_type(&result, DrcViolationType::BusRangeConflict);
    assert_eq!(conflicts.len(), 1, "{:?}", result.violations());
    assert_eq!(conflicts[0].location, DrcLocation::Bus { id: 31 });
    assert_eq!(
        conflicts[0].related,
        [DrcRelated::new(
            DrcLocation::Bus { id: 30 },
            DrcRelation::ConflictingBus
        )]
    );
    assert_eq!(conflicts[0].related_items(), ["bus #30"]);
}

/// A capacitor beside the grounded resistor, and the line through its two
/// pins, reaching one pin-pitch past each.
fn capacitor_on_its_own_line() -> (SchematicDocument, Point, Point, Point, Point) {
    let mut top = grounded_resistor();
    let capacitor =
        Component::new(3, ComponentType::Capacitor, Point::new(400, 0)).with_name_value("C1", "1n");
    let first = terminal_positions_with_hierarchy(&capacitor, None)[0].1;
    let second = terminal_positions_with_hierarchy(&capacitor, None)[1].1;
    let before = Point::new(2 * first.x - second.x, 2 * first.y - second.y);
    let after = Point::new(2 * second.x - first.x, 2 * second.y - first.y);
    top.components.push(capacitor);
    (top, before, first, second, after)
}

fn shorted_parts(top: &SchematicDocument) -> Vec<DrcViolation> {
    let views = buffers([]);
    let hierarchy = HierarchySource::from_buffers(&views);
    let result = run_check_with_hierarchy(top, &hierarchy, connectivity_only());
    of_type(&result, DrcViolationType::ShortedPart)
        .into_iter()
        .cloned()
        .collect()
}

/// A part dropped onto a wire has one conductor through both pins, so the
/// deck sees both its ends on one node. The check warns at the part.
#[test]
fn a_part_with_one_wire_running_through_both_pins_is_shorted() {
    let (mut top, before, _, _, after) = capacitor_on_its_own_line();
    assert_eq!(
        shorted_parts(&top),
        Vec::new(),
        "a part on its own is not shorted"
    );

    top.wires.push(Wire::segment(20, before, after));
    let shorted = shorted_parts(&top);

    assert_eq!(shorted.len(), 1, "{shorted:?}");
    assert_eq!(shorted[0].severity, DrcSeverity::Warning);
    assert_eq!(
        shorted[0].location,
        DrcLocation::Component {
            id: 3,
            name: "C1".to_owned()
        }
    );
    assert_eq!(
        shorted[0].related,
        [DrcRelated::new(
            DrcLocation::Wire { id: 20 },
            DrcRelation::ShortingWire
        )],
        "the finding involves the wire that shorts the part"
    );
}

/// Placement splits a wire at the pins it lands on. The piece left between
/// the pins still shorts the part; the pieces outside do not.
#[test]
fn the_piece_of_a_split_wire_between_the_pins_shorts_the_part() {
    let (mut top, before, first, second, after) = capacitor_on_its_own_line();
    top.wires.extend([
        Wire::segment(20, before, first),
        Wire::segment(21, second, after),
    ]);
    assert_eq!(
        shorted_parts(&top),
        Vec::new(),
        "a wire on each pin is a wired part"
    );

    top.wires.push(Wire::segment(22, first, second));

    let shorted = shorted_parts(&top);
    assert_eq!(shorted.len(), 1);
    assert_eq!(
        shorted[0].related,
        [DrcRelated::new(
            DrcLocation::Wire { id: 22 },
            DrcRelation::ShortingWire
        )],
        "only the piece between the pins shorts the part"
    );
}

/// A behavioral source reads each node its expression names in a `v()`
/// access, a differential access naming both, and no other word that ends
/// in a `v`; any other instance reads none.
#[test]
fn a_behavioral_source_reads_the_nodes_its_expression_names() {
    let mut source = Component::new(1, ComponentType::BehavioralSource, Point::origin());
    source.value = "V = v(b7)*(1.8-V( samp_d ))/1.8 + dev(x) + v(a, b) - v(B7)".to_owned();
    assert_eq!(expression_reads(&source), ["b7", "samp_d", "a", "b"]);

    let mut resistor = Component::new(2, ComponentType::Resistor, Point::origin());
    resistor.value = "v(b7)".to_owned();
    assert!(expression_reads(&resistor).is_empty());
}

/// A check told to stop states nothing and says it did not finish, so
/// nothing publishes it. Left to run, the same check finds both open legs.
#[test]
fn a_stopped_check_states_nothing_and_is_not_finished() {
    let mut top = SchematicDocument::default();
    top.components.push(open_resistor(1, "R1"));
    let views: HashMap<String, SchematicDocument> = HashMap::new();
    let hierarchy = HierarchySource::from_buffers(&views);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));

    let stopped = crate::interrupt::interruptible(&stop, || {
        run_check_with_hierarchy(&top, &hierarchy, connectivity_only())
    });
    assert!(!stopped.completed);
    assert_eq!(stopped.total_count(), 0);

    let finished = run_check_with_hierarchy(&top, &hierarchy, connectivity_only());
    assert!(finished.completed);
    assert_eq!(
        of_type(&finished, DrcViolationType::UnconnectedPin).len(),
        2
    );
}

/// A source following a stimulus holds none of what it drives, so its
/// stimulus's data file is not a field the source is missing; a local source
/// with no data file is.
#[test]
fn a_followers_driven_fields_are_its_stimulus_and_never_missing() {
    use crate::stimulus_library::definition::StimulusDefinition;
    let registry = PropertyCatalog::new();
    let mut table = StimulusDefinition::new("bench_table", ComponentType::VoltageSourcePwlFile)
        .expect("a stimulus");
    table.params = "file=bench_table.csv".to_owned();
    let mut follower = Component::new(1, ComponentType::VoltageSource, Point::origin())
        .with_name_value("VIN", "1");
    table
        .use_on(&mut follower)
        .expect("the source follows the table");
    assert!(
        missing_parameters(&follower, &registry).is_empty(),
        "{:?}",
        missing_parameters(&follower, &registry)
    );

    let local = Component::new(2, ComponentType::VoltageSourcePwlFile, Point::origin())
        .with_name_value("V2", "");
    assert_eq!(missing_parameters(&local, &registry), ["Data file"]);
}
