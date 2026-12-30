//! The Configuration page's inspector: the selected row's binding in full,
//! or, with no row selected, the configuration itself: whether runs use it,
//! its top cell and DUT, what a cell without a view does, and the views a
//! cell is looked for in, with the ones the netlister stops at. On Default
//! it states the same built-in facts and edits nothing. Nothing here is a
//! command: the bar, the row menu and the keys act.

use egui::{Key, TextEdit, Ui};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{
    fitted_label_column, property_row_choice, property_row_combo_showing, section_header,
    section_header_words,
};

use crate::state::{
    CellViewRef, ConfigurationPlatform, ConfigurationSetDefinition, DEFAULT_STOP_VIEW_TYPES,
    UnresolvedBindingPolicy, default_view_search_order,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    CheckState, OrderedList, OrderedListAction, OrderedListLead, OrderedListTick, Problem,
    name_control, problem_line, text_field,
};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{property_row, property_row_wrapped};
use crate::workbench::project::configuration_state::{
    BindingChange, ConfigurationPageState, ConfigurationResolution, ConfigurationRow,
    ConfigurationSelection, FieldEdit, ONLY_ON, apply_binding_change, apply_cell_binding_change,
    cell_binding, cell_name, cell_view_names, inherited_views, instance_binding, only_on_label,
    used_for_runs,
};

/// What an unset DUT reads as.
const NOT_SET: &str = "Not set";
/// What the Default configuration tries first, in words: it is no one view.
const OWN_VIEW: &str = "instance's own view";
const VIEWS_TITLE: &str = "Views, first match wins";
const UNRESOLVED_LABEL: &str = "Cell without a view";

/// What a cell that has none of the views does.
struct UnresolvedChoice {
    policy: UnresolvedBindingPolicy,
    words: &'static str,
    /// The words the closed field has the room for.
    short: &'static str,
}

const UNRESOLVED_CHOICES: [UnresolvedChoice; 2] = [
    UnresolvedChoice {
        policy: UnresolvedBindingPolicy::BlockNetlist,
        words: "Stop netlisting",
        short: "Stop netlisting",
    },
    UnresolvedChoice {
        policy: UnresolvedBindingPolicy::ExplicitFallbackWithReview,
        words: "Use Default's view list and flag it",
        short: "Use Default's view list",
    },
];

/// One change to the configuration itself.
enum DefinitionEdit {
    TopCell(CellViewRef),
    Dut(String),
    Unresolved(UnresolvedBindingPolicy),
    Views(OrderedListAction),
}

/// The text fields' state for one frame: what is being typed, the text a
/// field committed this frame, by field, so a refused commit can be put back
/// into the field that made it.
struct Fields {
    buffer: Option<FieldEdit>,
    committed: Option<(String, String)>,
}

/// What the inspector asked for this frame.
enum InspectorAction {
    Definition(DefinitionEdit),
    Binding {
        path: String,
        inherited: Vec<String>,
        change: BindingChange,
    },
    CellBinding {
        library: String,
        cell: String,
        inherited: Vec<String>,
        change: BindingChange,
    },
    Deselect,
}

/// The Configuration page's inspector over the page and the model. The
/// edits it asks for land on the page as it draws.
pub fn project_configuration(ui: &mut Ui, page: &mut ConfigurationPageState, model: &Model) {
    let catalog = &model.workspace.content.configuration_sets;
    let shown = &*page;
    let selection = shown.selection(catalog);
    let resolution = shown.last_resolution();
    let mut fields = Fields {
        buffer: shown.field_edit.clone(),
        committed: None,
    };
    let definition = match selection {
        ConfigurationSelection::Configuration(id) => shown.definition(catalog, id),
        ConfigurationSelection::Default => None,
    };
    let editable = definition.is_some() && !model.safe_mode.project_read_only();
    let action = match shown.row.clone() {
        Some(ConfigurationRow::Instance(path)) => instance(
            ui,
            model,
            definition,
            resolution.as_deref(),
            &path,
            editable,
        ),
        Some(ConfigurationRow::Cell { library, cell }) => cell_facts(
            ui,
            model,
            definition,
            resolution.as_deref(),
            (&library, &cell),
            editable,
        ),
        Some(ConfigurationRow::Pattern(pattern)) => definition.and_then(|definition| {
            pattern_binding(
                ui,
                definition,
                resolution.as_deref(),
                &pattern,
                editable,
                &mut fields,
            )
        }),
        None => fitted_label_column(ui, "configuration", |ui| {
            property_row(
                ui,
                "Used for runs",
                if used_for_runs(catalog, selection) {
                    "Yes"
                } else {
                    "No"
                },
            );
            match definition {
                Some(definition) => configuration(ui, definition, resolution.as_deref(), editable),
                None => {
                    default_facts(ui, model);
                    None
                }
            }
        })
        .map(InspectorAction::Definition),
    };
    page.field_edit = fields.buffer;
    let Some(action) = action else {
        return;
    };
    let taken = match action {
        InspectorAction::Deselect => {
            page.row = None;
            true
        }
        InspectorAction::Definition(asked) => edit(page, model, selection, |definition| {
            apply_definition_edit(definition, asked);
        }),
        InspectorAction::CellBinding {
            library,
            cell,
            inherited,
            change,
        } => edit(page, model, selection, |definition| {
            apply_cell_binding_change(definition, &library, &cell, &inherited, change);
        }),
        InspectorAction::Binding {
            path,
            inherited,
            change,
        } => {
            let renamed = match &change {
                BindingChange::Path(pattern) => Some(pattern.trim().to_owned()),
                _ => None,
            };
            let removed = change == BindingChange::Remove;
            let taken = edit(page, model, selection, |definition| {
                apply_binding_change(definition, &path, &inherited, change);
            });
            if taken {
                if let Some(pattern) = renamed {
                    page.row = Some(ConfigurationRow::Pattern(pattern));
                } else if removed && matches!(page.row, Some(ConfigurationRow::Pattern(_))) {
                    page.row = None;
                }
            }
            taken
        }
    };
    // A typed value the configuration refused stays in its field, with the
    // reason under it, rather than vanishing into a refusal elsewhere.
    if !taken && let Some((field, text)) = fields.committed {
        page.field_edit = Some(FieldEdit {
            field,
            text,
            refusal: page.refusal.take(),
        });
    }
}

fn edit(
    page: &mut ConfigurationPageState,
    model: &Model,
    selection: ConfigurationSelection,
    change: impl FnOnce(&mut ConfigurationSetDefinition),
) -> bool {
    match selection {
        ConfigurationSelection::Configuration(id) => {
            page.edit(&model.workspace.content.configuration_sets, id, change)
        }
        ConfigurationSelection::Default => false,
    }
}

fn apply_definition_edit(definition: &mut ConfigurationSetDefinition, edit: DefinitionEdit) {
    match edit {
        DefinitionEdit::TopCell(root) => definition.root = root,
        DefinitionEdit::Dut(path) => definition.dut_path = path,
        DefinitionEdit::Unresolved(policy) => definition.unresolved_policy = policy,
        DefinitionEdit::Views(action) => {
            match action {
                OrderedListAction::Edit(edit) => {
                    edit.apply(&mut definition.executable_view_policy);
                }
                OrderedListAction::Tick { index, on } => {
                    let Some(view) = definition.executable_view_policy.get(index).cloned() else {
                        return;
                    };
                    definition
                        .stop_views
                        .retain(|stop| !stop.eq_ignore_ascii_case(&view));
                    if on {
                        definition.stop_views.push(view);
                    }
                }
            }
            // The stops are views of the list, kept in its order: a view
            // taken out of it is no stop either.
            let stops = std::mem::take(&mut definition.stop_views);
            definition.stop_views = definition
                .executable_view_policy
                .iter()
                .filter(|view| stops.iter().any(|stop| stop.eq_ignore_ascii_case(view)))
                .cloned()
                .collect();
        }
    }
}

/// The built-in Default, stated row for row as a configuration is.
fn default_facts(ui: &mut Ui, model: &Model) {
    let top = model.workspace.content.project.top_reference().key();
    property_row(ui, "Top cell", &top);
    property_row(ui, "DUT", NOT_SET);
    property_row(ui, UNRESOLVED_LABEL, UNRESOLVED_CHOICES[0].words);
    // The built-in order tries the view the instance names, then these.
    let views = default_view_search_order("schematic", false)
        .into_iter()
        .skip(1)
        .collect::<Vec<_>>();
    let stops = DEFAULT_STOP_VIEW_TYPES.map(|view_type| view_type.display_name().to_owned());
    let own_view = format!(
        "The netlister goes no deeper at an instance's own view when that is a view of type {}.",
        one_of(&stops)
    );
    ui.add_space(tokens::SP_4);
    view_list(
        ui,
        "default-views",
        ViewList {
            lead: Some(OrderedListLead {
                words: OWN_VIEW,
                tick: CheckState::Mixed,
                tip: &own_view,
            }),
            views: &views,
            stops: &stops,
            stop_tip: STOPS_TIP,
            addable: &[],
            all_added: "",
            keeps_one: None,
        },
        false,
    );
    ui.add_space(tokens::SP_4);
    muted_inspector_copy(ui, &own_view);
}

/// `names` as a sentence lists alternatives: "a, b or c".
fn one_of(names: &[String]) -> String {
    match names {
        [first @ .., last] if !first.is_empty() => format!("{} or {last}", first.join(", ")),
        _ => names.concat(),
    }
}

/// The configuration itself, with no row selected, each value edited in its
/// place. The bar names it, and More > Rename… is the one way to rename it.
fn configuration(
    ui: &mut Ui,
    definition: &ConfigurationSetDefinition,
    resolution: Option<&ConfigurationResolution>,
    editable: bool,
) -> Option<DefinitionEdit> {
    let mut edit = None;
    let top = definition.root.display_path();
    let dut = |path: &str| {
        if path.is_empty() {
            NOT_SET.to_owned()
        } else {
            path.to_owned()
        }
    };
    let unresolved = UNRESOLVED_CHOICES
        .iter()
        .find(|choice| choice.policy == definition.unresolved_policy)
        .unwrap_or(&UNRESOLVED_CHOICES[0]);
    if editable {
        let picked =
            property_row_choice(ui, "Top cell", "configuration-top-cell", &top, true, || {
                resolution.map_or_else(Vec::new, |resolution| {
                    let tables = &resolution.tables;
                    let labels = tables.top_cell_labels.iter().cloned();
                    tables
                        .top_cell_choices
                        .iter()
                        .cloned()
                        .zip(labels)
                        .collect()
                })
            });
        edit = edit.or(picked
            .filter(|root| *root != definition.root)
            .map(DefinitionEdit::TopCell));
        let picked = property_row_choice(
            ui,
            "DUT",
            "configuration-dut-instance",
            &dut(&definition.dut_path),
            true,
            || {
                resolution.map_or_else(Vec::new, |resolution| {
                    let choices = resolution.tables.dut_choices.iter();
                    choices.map(|path| (path.clone(), dut(path))).collect()
                })
            },
        );
        edit = edit.or(picked
            .filter(|path| *path != definition.dut_path)
            .map(DefinitionEdit::Dut));
        let mut words = unresolved.words.to_owned();
        let options = UNRESOLVED_CHOICES
            .each_ref()
            .map(|choice| (choice.words.to_owned(), choice.words.to_owned()));
        if property_row_combo_showing(
            ui,
            UNRESOLVED_LABEL,
            "configuration-unresolved-cells",
            &mut words,
            &options,
            unresolved.short,
            true,
        ) {
            edit = UNRESOLVED_CHOICES
                .iter()
                .find(|choice| choice.words == words)
                .map(|choice| DefinitionEdit::Unresolved(choice.policy));
        }
    } else {
        property_row(ui, "Top cell", &top);
        property_row(ui, "DUT", &dut(&definition.dut_path));
        property_row(ui, UNRESOLVED_LABEL, unresolved.words);
    }
    ui.add_space(tokens::SP_4);
    let views = view_list(
        ui,
        "configuration-views",
        ViewList {
            lead: None,
            views: &definition.executable_view_policy,
            stops: &definition.stop_views,
            stop_tip: STOPS_TIP,
            addable: resolution.map_or(&[][..], |resolution| &resolution.view_names),
            all_added: "Every view in the project's libraries is in the list.",
            keeps_one: Some("A configuration needs at least one view."),
        },
        editable,
    );
    edit.or(views.map(DefinitionEdit::Views))
}

const STOPS_TIP: &str = "The netlister goes no deeper at a view that is ticked.";

/// The views one configuration or one binding looks a cell for, in order.
struct ViewList<'a> {
    lead: Option<OrderedListLead<'a>>,
    views: &'a [String],
    stops: &'a [String],
    stop_tip: &'a str,
    /// The views there are to add; the ones in the list are left out.
    addable: &'a [String],
    all_added: &'a str,
    /// Why the last view cannot be taken out, where the list needs one.
    keeps_one: Option<&'a str>,
}

fn view_list(
    ui: &mut Ui,
    id: &str,
    list: ViewList<'_>,
    editable: bool,
) -> Option<OrderedListAction> {
    OrderedList {
        id,
        title: VIEWS_TITLE,
        entry: "View",
        lead: list.lead,
        names: list.views,
        tick: OrderedListTick {
            head: "Stop",
            verb: "Stop at",
            tip: list.stop_tip,
        },
        ticked: list.stops,
        addable: list.addable,
        add: "Add view",
        all_added: list.all_added,
        keeps_one: list.keeps_one,
        editable,
    }
    .show(ui)
}

/// One instance: what it resolved to, and its own binding. While the shown
/// edits do not resolve, the binding is still edited from the definition, so
/// an edit that does not resolve can always be edited back.
fn instance(
    ui: &mut Ui,
    model: &Model,
    definition: Option<&ConfigurationSetDefinition>,
    resolution: Option<&ConfigurationResolution>,
    path: &str,
    editable: bool,
) -> Option<InspectorAction> {
    let resolved = resolution.and_then(|resolution| {
        let row = resolution.instance(path)?;
        let hierarchy = resolution.hierarchy.as_ref().ok()?;
        Some(&hierarchy.bindings[row.binding])
    });
    let unresolved = resolution.is_some_and(|resolution| resolution.hierarchy.is_err());
    section_header(ui, "Instance", None);
    property_row(ui, "Instance", path);
    let (library, cell) = match resolved {
        Some(resolved) => {
            // A binding to another cell runs `reference` in the placed
            // cell's place; the instance still inherits as the placed cell.
            let reference = &resolved.reference;
            let placed = resolved.placed.as_ref().unwrap_or(reference);
            let name = cell_name(&placed.library, &placed.cell);
            property_row(ui, "Cell", &format!("{}/{name}", placed.library));
            if resolved.placed.is_some() {
                property_row(
                    ui,
                    "Cell to use",
                    &format!("{}/{}", reference.library, reference.cell),
                );
            }
            property_row(
                ui,
                "View found",
                if resolved.status.is_resolved() {
                    &reference.view
                } else {
                    "\u{2014}"
                },
            );
            property_row_wrapped(ui, "Searched", &resolved.view_search_order.join(", then "));
            if let Some(diagnostic) = &resolved.diagnostic {
                property_row_wrapped(ui, "Problem", diagnostic);
            }
            for warning in &resolved.warnings {
                property_row_wrapped(ui, "Note", warning);
            }
            (placed.library.as_str(), placed.cell.as_str())
        }
        None if unresolved => {
            property_row_wrapped(
                ui,
                "Status",
                "The edits do not resolve, so what this instance binds to is not known.",
            );
            ("", "")
        }
        // An instance the design no longer holds, as after a Revert or an
        // edit of the top cell: the inspector goes back to the
        // configuration rather than describing nothing.
        None => return resolution.is_some().then_some(InspectorAction::Deselect),
    };
    let definition = definition?;
    let exact = instance_binding(definition, path);
    let own_views = exact.filter(|binding| !binding.executable_views.is_empty());
    let (inherited, inherited_stop) = inherited_views(definition, path, (library, cell));
    section_header_words(
        ui,
        "Binding",
        Some(if own_views.is_some() {
            "this instance"
        } else {
            "inherited"
        }),
    );
    // A binding that names views stops where it says, else where its cell's
    // binding does; one that names none follows the binding it inherits from.
    let (views, stop) = match own_views {
        Some(binding) => (
            binding.executable_views.clone(),
            binding.stop_view.clone().or_else(|| {
                cell_binding(definition, library, cell).and_then(|cell| cell.stop_view.clone())
            }),
        ),
        None => (inherited.clone(), inherited_stop),
    };
    let platforms = exact.map_or(ConfigurationPlatform::ALL.to_vec(), |binding| {
        binding.eligible_platforms.clone()
    });
    let addable = if let Some(resolved) = resolved {
        // The views offered are the ones of the cell the instance searches.
        let searched = &resolved.reference;
        cell_view_names(&model.library_manager, &searched.library, &searched.cell)
    } else {
        resolution.map_or_else(Vec::new, |resolution| resolution.view_names.clone())
    };
    let change = binding_fields(
        ui,
        &format!("instance-{path}"),
        BindingFields {
            views: &views,
            stops: stop.as_slice(),
            platforms: Some(&platforms),
            addable: &addable,
        },
        editable,
    );
    change.map(|change| InspectorAction::Binding {
        path: path.to_owned(),
        inherited,
        change,
    })
}

/// One library/cell: what its instances resolved to, and the cell binding
/// they all follow.
fn cell_facts(
    ui: &mut Ui,
    model: &Model,
    definition: Option<&ConfigurationSetDefinition>,
    resolution: Option<&ConfigurationResolution>,
    (library, cell): (&str, &str),
    editable: bool,
) -> Option<InspectorAction> {
    let row = resolution.and_then(|resolution| {
        resolution.cells.iter().find(|row| {
            row.library.eq_ignore_ascii_case(library) && row.cell.eq_ignore_ascii_case(cell)
        })
    });
    section_header(ui, "Cell", None);
    property_row(
        ui,
        "Cell",
        &format!("{library}/{}", cell_name(library, cell)),
    );
    match row {
        Some(row) => {
            property_row(ui, "Instances", &row.instances.to_string());
            property_row(
                ui,
                "View found",
                &if row.views_found.is_empty() {
                    "\u{2014}".to_owned()
                } else {
                    row.views_found.join(", ")
                },
            );
        }
        None => {
            property_row_wrapped(
                ui,
                "Instances",
                "None: this design does not instantiate the cell, so its binding binds nothing.",
            );
        }
    }
    let definition = definition?;
    let binding = cell_binding(definition, library, cell);
    // A binding to another cell searches that cell, with the views it names
    // or, naming none, the ones it inherits.
    let target = binding.and_then(|binding| binding.target.as_ref());
    if let Some(target) = target {
        property_row(ui, "Cell to use", &target.display_path());
    }
    let own_views = binding.filter(|binding| !binding.executable_views.is_empty());
    let inherited = definition.executable_view_policy.clone();
    section_header_words(
        ui,
        "Binding",
        Some(if own_views.is_some() {
            "this cell"
        } else {
            "inherited"
        }),
    );
    let views = own_views.map_or_else(
        || inherited.clone(),
        |binding| binding.executable_views.clone(),
    );
    let stop = binding.and_then(|binding| binding.stop_view.clone());
    let addable = match target {
        Some(target) => cell_view_names(&model.library_manager, &target.library, &target.cell),
        None => cell_view_names(&model.library_manager, library, cell),
    };
    let change = binding_fields(
        ui,
        &format!("cell-{library}-{cell}"),
        BindingFields {
            views: &views,
            stops: stop.as_slice(),
            platforms: None,
            addable: &addable,
        },
        editable,
    );
    change.map(|change| InspectorAction::CellBinding {
        library: library.to_owned(),
        cell: cell.to_owned(),
        inherited,
        change,
    })
}

/// One pattern binding.
fn pattern_binding(
    ui: &mut Ui,
    definition: &ConfigurationSetDefinition,
    resolution: Option<&ConfigurationResolution>,
    pattern: &str,
    editable: bool,
    fields: &mut Fields,
) -> Option<InspectorAction> {
    // Reverting can take away a pattern binding the edits added: the
    // inspector then goes back to the configuration rather than to nothing.
    let Some(binding) = definition
        .overrides
        .iter()
        .find(|binding| binding.instance_path == pattern)
    else {
        return Some(InspectorAction::Deselect);
    };
    section_header(ui, "Pattern binding", None);
    let mut change = committed_text(
        ui,
        fields,
        &format!("pattern-{pattern}"),
        "Pattern",
        &binding.instance_path,
        editable,
    )
    .map(BindingChange::Path);
    let edited = binding_fields(
        ui,
        &format!("pattern-binding-{pattern}"),
        BindingFields {
            views: &binding.executable_views,
            stops: binding.stop_view.as_slice(),
            platforms: Some(&binding.eligible_platforms),
            addable: resolution.map_or(&[][..], |resolution| &resolution.view_names),
        },
        editable,
    );
    change = change.or(edited);
    change.map(|change| InspectorAction::Binding {
        path: pattern.to_owned(),
        inherited: Vec::new(),
        change,
    })
}

/// A binding's editable properties, shared by instances and patterns.
struct BindingFields<'a> {
    views: &'a [String],
    /// The view the netlister stops at: one at most.
    stops: &'a [String],
    /// Instance and pattern bindings only: a cell binding binds on every
    /// platform its instances do.
    platforms: Option<&'a [ConfigurationPlatform]>,
    /// The views the view list can add: the bound cell's, or for a pattern,
    /// which binds no single cell, every view the project's libraries hold.
    addable: &'a [String],
}

/// The views of one binding, the one it stops at, and its platforms.
fn binding_fields(
    ui: &mut Ui,
    key: &str,
    fields: BindingFields<'_>,
    editable: bool,
) -> Option<BindingChange> {
    let mut change = None;
    if let Some(platforms) = fields.platforms {
        // A restriction, not a placement: a binding set to one platform binds
        // nothing on the other, so the instance does not resolve there.
        let only_on = only_on_label(platforms);
        if editable {
            let picked = property_row_choice(
                ui,
                "Only on",
                format!("{key}-only-on"),
                only_on,
                true,
                || {
                    vec![
                        (ConfigurationPlatform::ALL.to_vec(), ONLY_ON[0].to_owned()),
                        (vec![ConfigurationPlatform::Desktop], ONLY_ON[1].to_owned()),
                        (vec![ConfigurationPlatform::Browser], ONLY_ON[2].to_owned()),
                    ]
                },
            );
            change = picked
                .filter(|picked| only_on_label(picked) != only_on)
                .map(BindingChange::OnlyOn);
        } else {
            property_row(ui, "Only on", only_on);
        }
    }
    ui.add_space(tokens::SP_4);
    let views = view_list(
        ui,
        &format!("{key}-views"),
        ViewList {
            lead: None,
            views: fields.views,
            stops: fields.stops,
            stop_tip: "The netlister goes no deeper at the view that is ticked. A binding has \
                       one at most; with none, the configuration's own stops apply.",
            addable: fields.addable,
            all_added: "Every view there is to bind is in the list.",
            // With its last view taken out a binding inherits its views.
            keeps_one: None,
        },
        editable,
    );
    change.or(views.map(|action| match action {
        OrderedListAction::Edit(edit) => BindingChange::Views(edit),
        // One stop at most: a tick takes the place of the one before it.
        OrderedListAction::Tick { index, on } => {
            BindingChange::Stop(fields.views.get(index).filter(|_| on).cloned())
        }
    }))
}

fn field_label(ui: &mut Ui, label: &str, t: &Tokens) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(label)
                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                .color(t.color.text_dim),
        );
    });
}

/// A text field that commits on Enter or when it loses focus, and puts its
/// value back on Escape. What is typed in between stays in `buffer`, so no
/// keystroke edits the configuration or re-resolves the design.
fn committed_text(
    ui: &mut Ui,
    fields: &mut Fields,
    field: &str,
    label: &str,
    current: &str,
    editable: bool,
) -> Option<String> {
    if !editable {
        property_row(
            ui,
            label,
            if current.is_empty() {
                "\u{2014}"
            } else {
                current
            },
        );
        return None;
    }
    let t = Tokens::get(ui.ctx());
    field_label(ui, label, &t);
    let held = fields.buffer.as_ref().filter(|edit| edit.field == field);
    let refusal = held.and_then(|edit| edit.refusal.clone());
    let mut text = held.map_or_else(|| current.to_owned(), |edit| edit.text.clone());
    let mut committed = None;
    ui.horizontal(|ui| {
        let width = ui.available_width().max(80.0);
        let response = text_field(
            ui,
            TextEdit::singleline(&mut text)
                .id(egui::Id::new(("configuration-field", field)))
                .font(theme::field_mono()),
            width,
        );
        name_control(ui, &response, label);
        if response.changed() {
            fields.buffer = Some(FieldEdit {
                field: field.to_owned(),
                text: text.clone(),
                refusal: None,
            });
        }
        if response.lost_focus() {
            let escaped = ui.input(|input| input.key_pressed(Key::Escape));
            let typed = fields
                .buffer
                .take_if(|edit| edit.field == field)
                .map(|edit| edit.text);
            if !escaped && let Some(typed) = typed {
                committed = (typed != current).then_some(typed);
            }
        }
    });
    if let Some(refusal) = &refusal {
        problem_line(ui, Problem::Failure, refusal);
    }
    if let Some(typed) = &committed {
        fields.committed = Some((field.to_owned(), typed.clone()));
    }
    ui.add_space(4.0);
    committed
}
