//! The Configuration page's selection, over a catalog built in place.

use super::*;
use crate::state::{
    ConfigurationBlackBoxPolicy, ConfigurationModelProfile, UnresolvedBindingPolicy,
};

fn definition(name: &str) -> ConfigurationSetDefinition {
    ConfigurationSetDefinition {
        name: name.to_owned(),
        root: CellViewRef::new("user", "top", "schematic"),
        dut_path: "/X1".to_owned(),
        executable_view_policy: vec!["schematic".to_owned(), "spice".to_owned()],
        stop_views: vec!["spice".to_owned()],
        unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
        black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
        overrides: Vec::new(),
        cell_bindings: Vec::new(),
        model_profile: ConfigurationModelProfile::ProjectRunSetSections,
        owner: "Local project".to_owned(),
    }
}

/// A catalog whose first configuration is the one used for runs.
fn catalog_with_active() -> (ConfigurationSetCatalog, ConfigurationSetId) {
    let mut catalog = ConfigurationSetCatalog::default();
    let active = catalog.create(definition("schematic")).unwrap();
    catalog.create(definition("extracted")).unwrap();
    (catalog, active)
}

#[test]
fn the_page_opens_on_what_runs_use_and_keeps_what_the_reader_picks() {
    let (catalog, active) = catalog_with_active();
    let mut page = ConfigurationPageState::default();
    assert_eq!(
        page.selection(&catalog),
        ConfigurationSelection::Configuration(active)
    );
    page.select(ConfigurationSelection::Default);
    assert_eq!(page.selection(&catalog), ConfigurationSelection::Default);
    page.select(ConfigurationSelection::Configuration(
        ConfigurationSetId::new(),
    ));
    assert_eq!(
        page.selection(&catalog),
        ConfigurationSelection::Configuration(active),
        "a configuration that no longer exists falls back to the one used for runs"
    );
    assert_eq!(
        ConfigurationPageState::default().selection(&ConfigurationSetCatalog::default()),
        ConfigurationSelection::Default
    );
    assert!(used_for_runs(
        &ConfigurationSetCatalog::default(),
        ConfigurationSelection::Default
    ));
    assert!(!used_for_runs(&catalog, ConfigurationSelection::Default));
}

#[test]
fn a_new_selection_clears_the_refusal_it_did_not_cause() {
    let mut page = ConfigurationPageState::default();
    page.select(ConfigurationSelection::Default);
    page.refusal = Some("refused".to_owned());
    page.select(ConfigurationSelection::Default);
    assert!(
        page.refusal.is_some(),
        "the same selection keeps its refusal"
    );
    page.select(ConfigurationSelection::Configuration(
        ConfigurationSetId::new(),
    ));
    assert!(page.refusal.is_none());
}

#[test]
fn an_edit_makes_the_page_dirty_and_putting_it_back_makes_it_clean() {
    let (catalog, active) = catalog_with_active();
    let mut page = ConfigurationPageState::default();
    assert!(!page.is_dirty(&catalog));
    page.edit(&catalog, active, |definition| {
        definition.stop_views.clear();
    });
    assert!(page.is_dirty(&catalog));
    assert_eq!(page.draft().unwrap().base_revision, 1);
    assert!(
        page.definition(&catalog, active)
            .unwrap()
            .stop_views
            .is_empty(),
        "the page shows the edits, not what the project holds"
    );
    page.edit(&catalog, active, |definition| {
        definition.stop_views = vec!["spice".to_owned()];
    });
    assert!(!page.is_dirty(&catalog));
    assert!(page.draft().is_none(), "an edit put back ends the draft");

    page.edit(&catalog, active, |definition| definition.stop_views.clear());
    page.revert();
    assert!(!page.is_dirty(&catalog));
    assert_eq!(
        page.definition(&catalog, active),
        Some(catalog.find(active).unwrap().definition())
    );
}

/// Each edit not applied is one step of Undo, and Redo puts it back; a new
/// edit, an apply and a revert end the steps they make stale.
#[test]
fn each_edit_not_applied_is_undone_and_redone_on_its_own() {
    let (catalog, active) = catalog_with_active();
    let committed = catalog.find(active).unwrap().definition().clone();
    let mut page = ConfigurationPageState::default();
    assert!(
        !page.takes_step(&catalog, true),
        "the project's step is next"
    );
    page.edit(&catalog, active, |definition| definition.stop_views.clear());
    let first = page.definition(&catalog, active).unwrap().clone();
    page.edit(&catalog, active, |definition| {
        definition.executable_view_policy.reverse();
        definition
            .executable_view_policy
            .push("extracted".to_owned());
    });
    let second = page.definition(&catalog, active).unwrap().clone();
    page.edit(&catalog, active, |_| {});

    page.step(&catalog, true);
    assert_eq!(page.definition(&catalog, active), Some(&first));
    page.step(&catalog, true);
    assert_eq!(page.definition(&catalog, active), Some(&committed));
    assert!(!page.is_dirty(&catalog));
    assert!(
        !page.takes_step(&catalog, true),
        "the project's step is next"
    );
    assert!(page.takes_step(&catalog, false));
    page.step(&catalog, false);
    page.step(&catalog, false);
    assert_eq!(page.definition(&catalog, active), Some(&second));
    assert!(
        page.takes_step(&catalog, false) && !page.can_step(&catalog, false),
        "a Redo with nothing left does not step the project past the edits"
    );

    page.step(&catalog, true);
    page.edit(&catalog, active, |definition| {
        definition.executable_view_policy.push("layout".to_owned());
    });
    assert!(!page.can_step(&catalog, false), "a new edit ends Redo");
    page.revert();
    assert!(!page.can_step(&catalog, true) && !page.can_step(&catalog, false));
}

#[test]
fn another_selection_waits_while_edits_are_not_applied() {
    let (catalog, active) = catalog_with_active();
    let mut page = ConfigurationPageState::default();
    page.edit(&catalog, active, |definition| definition.stop_views.clear());
    page.request_selection(&catalog, ConfigurationSelection::Default);
    assert_eq!(
        page.pending_selection,
        Some(ConfigurationSelection::Default)
    );
    assert_eq!(
        page.selection(&catalog),
        ConfigurationSelection::Configuration(active)
    );
    assert!(page.is_dirty(&catalog), "asking keeps the edits");

    // Discarding is selecting: the edits belong to the configuration left.
    page.select(ConfigurationSelection::Default);
    assert_eq!(page.pending_selection, None);
    assert!(page.draft().is_none());

    page.request_selection(&catalog, ConfigurationSelection::Configuration(active));
    assert_eq!(
        page.selection(&catalog),
        ConfigurationSelection::Configuration(active),
        "nothing unapplied, nothing to ask"
    );
}

#[test]
fn view_to_use_puts_a_view_first_and_inherited_keeps_the_rest_of_the_binding() {
    let mut definition = definition("schematic");
    definition.overrides.push(ConfigurationSetOverride {
        instance_path: "/*".to_owned(),
        executable_views: vec!["spice".to_owned()],
        stop_view: Some("spice".to_owned()),
        eligible_platforms: vec![crate::state::ConfigurationPlatform::Desktop],
        target: None,
    });

    set_instance_view(&mut definition, "/X1", Some("extracted"));
    let exact = instance_binding(&definition, "/x1").expect("bound by its exact path");
    assert_eq!(exact.instance_path, "/X1");
    assert_eq!(exact.executable_views, ["extracted"]);
    assert_eq!(exact.stop_view, None);
    assert_eq!(
        exact.eligible_platforms,
        crate::state::ConfigurationPlatform::ALL.to_vec(),
        "a new binding runs on every platform, not only the one drawing it"
    );
    assert!(is_pattern(&definition.overrides[0]));
    assert!(!is_pattern(exact));

    // Picking a view puts it first and keeps the others as fallbacks.
    definition.overrides[1].eligible_platforms = vec![crate::state::ConfigurationPlatform::Desktop];
    set_instance_view(&mut definition, "/X1", Some("schematic"));
    assert_eq!(
        instance_binding(&definition, "/X1")
            .unwrap()
            .executable_views,
        ["schematic", "extracted"]
    );
    set_instance_view(&mut definition, "/X1", Some("extracted"));
    let exact = instance_binding(&definition, "/X1").unwrap();
    assert_eq!(exact.executable_views, ["extracted", "schematic"]);
    assert_eq!(
        exact.eligible_platforms,
        [crate::state::ConfigurationPlatform::Desktop],
        "a change of view keeps the binding's other properties"
    );

    // Inherited stops naming views; the platform restriction stays bound.
    set_instance_view(&mut definition, "/X1", None);
    let exact = instance_binding(&definition, "/X1").unwrap();
    assert!(exact.executable_views.is_empty());
    assert_eq!(
        exact.eligible_platforms,
        [crate::state::ConfigurationPlatform::Desktop]
    );
    // A binding left setting nothing is no binding.
    apply_binding_change(
        &mut definition,
        "/X1",
        &[],
        BindingChange::OnlyOn(crate::state::ConfigurationPlatform::ALL.to_vec()),
    );
    assert!(instance_binding(&definition, "/X1").is_none());
    assert_eq!(definition.overrides.len(), 1, "the pattern binding stays");
}

/// What an instance inherits follows the resolver: a pattern binding that
/// names views, then its cell's binding, then the global list.
#[test]
fn an_instance_inherits_in_the_order_the_resolver_binds() {
    let mut definition = definition("schematic");
    let amp = ("user", "amp");
    assert_eq!(
        inherited_views(&definition, "/X1", amp),
        (vec!["schematic".to_owned(), "spice".to_owned()], None)
    );
    definition.cell_bindings.push(ConfigurationCellBinding {
        library: "user".to_owned(),
        cell: "amp".to_owned(),
        executable_views: vec!["extracted".to_owned(), "spice".to_owned()],
        stop_view: Some("extracted".to_owned()),
        target: None,
    });
    assert_eq!(
        inherited_views(&definition, "/X1", amp),
        (
            vec!["extracted".to_owned(), "spice".to_owned()],
            Some("extracted".to_owned())
        )
    );
    // A binding of its own that names no views inherits past itself.
    apply_binding_change(
        &mut definition,
        "/X1",
        &[],
        BindingChange::OnlyOn(vec![crate::state::ConfigurationPlatform::Desktop]),
    );
    assert_eq!(
        instance_binding(&definition, "/X1")
            .unwrap()
            .executable_views,
        Vec::<String>::new(),
        "a platform restriction set alone copies no view list"
    );
    assert_eq!(
        inherited_views(&definition, "/X1", amp).0,
        ["extracted", "spice"]
    );
    definition.overrides.insert(
        0,
        ConfigurationSetOverride {
            instance_path: "/*".to_owned(),
            executable_views: vec!["spice".to_owned()],
            stop_view: None,
            eligible_platforms: crate::state::ConfigurationPlatform::ALL.to_vec(),
            target: None,
        },
    );
    assert_eq!(
        inherited_views(&definition, "/X1", amp),
        (vec!["spice".to_owned()], Some("extracted".to_owned())),
        "a pattern binding beats the cell binding; the cell binding's stop still applies"
    );
}

/// The tree opens on the root and what it places; an instance shows what it
/// places once it is opened, and a closed root shows only itself.
#[test]
fn the_tree_puts_children_under_their_parents_and_opens_an_instance_at_a_time() {
    use rspice_design::hierarchy::{
        HierarchyBindingRule, HierarchyBindingStatus, HierarchyOccurrences,
        ResolvedHierarchyBinding, RowOccurrences,
    };

    let binding = |cell: &str, paths: &[&str]| ResolvedHierarchyBinding {
        reference: CellViewRef::new("user", cell, "schematic"),
        purpose: String::new(),
        view_search_order: vec!["schematic".to_owned()],
        stop_view: None,
        status: HierarchyBindingStatus::Resolved,
        rule: HierarchyBindingRule::ViewList,
        instance_count: paths.len(),
        occurrences: RowOccurrences::listed(
            paths
                .iter()
                .map(|path| InstancePath::parse(path).expect("a path")),
        ),
        used_review_fallback: false,
        diagnostic: None,
        warnings: Vec::new(),
        placed: None,
        placed_ports: Vec::new(),
    };
    let occurrences = HierarchyOccurrences::from_paths(
        [
            (1, "/"),
            (0, "/X1"),
            (2, "/X1/XF1"),
            (0, "/X2"),
            (2, "/X2/XF1"),
            (0, "/X3/XF1"),
        ]
        .map(|(row, path)| (row, InstancePath::parse(path).expect("a path"))),
    );
    let hierarchy = HierarchyResolution {
        bindings: vec![
            binding("amp", &["/X2", "/X1"]),
            binding("top", &["/"]),
            binding("filter", &["/X1/XF1", "/X2/XF1"]),
        ],
        occurrences: Arc::new(occurrences),
        total_instances: 6,
        resolved_instances: 5,
        configuration_id: None,
        configuration_revision: None,
        configuration_digest: None,
    };
    let mut page = ConfigurationPageState::default();
    page.resolution.value = Some(Arc::new(ConfigurationResolution {
        hierarchy: Ok(hierarchy),
        cells: Vec::new(),
        view_names: Vec::new(),
        tables: Default::default(),
    }));
    let shape = |page: &mut ConfigurationPageState| {
        page.visible_instances()
            .iter()
            .map(|row| (row.path.clone(), row.name.clone(), row.depth, row.children))
            .collect::<Vec<_>>()
    };
    let row = |path: &str, name: &str, depth: usize, children: usize| {
        (path.to_owned(), name.to_owned(), depth, children)
    };
    // A path the design does not place shows under the root, named whole.
    assert_eq!(
        shape(&mut page),
        [
            row("/", "", 0, 3),
            row("/X1", "X1", 1, 1),
            row("/X2", "X2", 1, 1),
            row("/X3/XF1", "/X3/XF1", 1, 0),
        ]
    );
    assert!(page.is_collapsed("/x1"));
    page.toggle_collapsed("/X1");
    assert!(!page.is_collapsed("/x1"));
    assert_eq!(
        shape(&mut page),
        [
            row("/", "", 0, 3),
            row("/X1", "X1", 1, 1),
            row("/X1/XF1", "XF1", 2, 0),
            row("/X2", "X2", 1, 1),
            row("/X3/XF1", "/X3/XF1", 1, 0),
        ]
    );
    page.toggle_collapsed("/");
    assert_eq!(shape(&mut page), [row("/", "", 0, 3)]);
}

#[test]
fn view_to_use_on_a_cell_writes_a_cell_binding_and_inherited_removes_it() {
    let mut definition = definition("schematic");
    set_cell_view(&mut definition, "vendor", "filter", Some("spice"));
    let binding = cell_binding(&definition, "VENDOR", "Filter").expect("bound case-insensitively");
    assert_eq!(binding.executable_views, ["spice"]);
    assert_eq!(binding.stop_view, None);

    apply_cell_binding_change(
        &mut definition,
        "vendor",
        "filter",
        &[],
        BindingChange::Views(crate::ui::widgets::OrderedChipsEdit::Add(
            "schematic".to_owned(),
        )),
    );
    apply_cell_binding_change(
        &mut definition,
        "vendor",
        "filter",
        &[],
        BindingChange::Stop(Some("spice".to_owned())),
    );
    let binding = cell_binding(&definition, "vendor", "filter").unwrap();
    assert_eq!(binding.executable_views, ["spice", "schematic"]);
    assert_eq!(binding.stop_view.as_deref(), Some("spice"));

    // Platforms belong to instance bindings.
    apply_cell_binding_change(
        &mut definition,
        "vendor",
        "filter",
        &[],
        BindingChange::OnlyOn(vec![crate::state::ConfigurationPlatform::Desktop]),
    );
    assert_eq!(definition.cell_bindings.len(), 1);

    set_cell_view(&mut definition, "vendor", "filter", None);
    assert!(definition.cell_bindings.is_empty());

    // Editing the view list of an unbound cell starts from what it inherits.
    apply_cell_binding_change(
        &mut definition,
        "user",
        "amp",
        &["schematic".to_owned(), "spice".to_owned()],
        BindingChange::Views(crate::ui::widgets::OrderedChipsEdit::Remove(1)),
    );
    assert_eq!(
        cell_binding(&definition, "user", "amp")
            .unwrap()
            .executable_views,
        ["schematic"]
    );
}

/// A cell bound to another cell keeps that binding through view edits:
/// inheriting the view list keeps the cell it runs, an edit to the list
/// starts from the views it inherits, and only removing the binding drops it.
#[test]
fn a_cell_bound_to_another_keeps_it_through_view_edits() {
    let mut definition = definition("schematic");
    definition.cell_bindings.push(ConfigurationCellBinding {
        library: "user".to_owned(),
        cell: "filter".to_owned(),
        executable_views: vec!["schematic".to_owned()],
        stop_view: None,
        target: Some(BindingTarget::new("vendor", "filter")),
    });
    let inherited = ["schematic".to_owned(), "spice".to_owned()];
    let target = |definition: &ConfigurationSetDefinition| {
        cell_binding(definition, "user", "filter")
            .and_then(|binding| binding.target.as_ref())
            .map(BindingTarget::display_path)
    };

    apply_cell_binding_change(
        &mut definition,
        "user",
        "filter",
        &inherited,
        BindingChange::Inherit,
    );
    let binding = cell_binding(&definition, "user", "filter").expect("the binding stays");
    assert!(binding.executable_views.is_empty());
    assert_eq!(target(&definition).as_deref(), Some("vendor/filter"));

    apply_cell_binding_change(
        &mut definition,
        "user",
        "filter",
        &inherited,
        BindingChange::Views(crate::ui::widgets::OrderedChipsEdit::Remove(0)),
    );
    let binding = cell_binding(&definition, "user", "filter").unwrap();
    assert_eq!(binding.executable_views, ["spice"]);
    assert_eq!(target(&definition).as_deref(), Some("vendor/filter"));

    set_cell_view(&mut definition, "user", "filter", None);
    assert_eq!(target(&definition).as_deref(), Some("vendor/filter"));
    apply_cell_binding_change(
        &mut definition,
        "user",
        "filter",
        &inherited,
        BindingChange::Remove,
    );
    assert!(definition.cell_bindings.is_empty());
}

#[test]
fn refusals_say_what_is_wrong_in_the_page_words() {
    let (mut catalog, active) = catalog_with_active();
    let mut broken = definition("schematic");
    broken.stop_views = vec!["extracted".to_owned()];
    let refusal = plain_refusal(&catalog.update(active, 1, broken).unwrap_err());
    assert_eq!(
        refusal,
        "Stop list: extracted is not in its view list. Add it to the view list or remove the stop."
    );
    let stale = plain_refusal(&catalog.update(active, 7, definition("other")).unwrap_err());
    assert!(
        stale.starts_with("It changed while you were editing."),
        "{stale}"
    );
    for banned in ["configuration-set", "revision", "catalog", "executable"] {
        assert!(
            !refusal.contains(banned) && !stale.contains(banned),
            "{banned}"
        );
    }
}

#[test]
fn default_resolves_with_no_configuration_and_revises_none() {
    let (catalog, active) = catalog_with_active();
    let revision = catalog.find(active).unwrap().revision();
    let candidate = candidate_catalog(&catalog, ConfigurationSelection::Default, None).unwrap();
    assert_eq!(candidate.active_configuration_id(), None);
    assert_eq!(candidate.find(active).unwrap().revision(), revision);
    assert!(used_for_runs(&candidate, ConfigurationSelection::Default));

    let mut edited = definition("schematic");
    edited.stop_views.clear();
    let candidate = candidate_catalog(
        &candidate,
        ConfigurationSelection::Configuration(active),
        Some(&edited),
    )
    .unwrap();
    assert_eq!(candidate.active_configuration_id(), Some(active));
    assert!(candidate.find(active).unwrap().stop_views().is_empty());
}
