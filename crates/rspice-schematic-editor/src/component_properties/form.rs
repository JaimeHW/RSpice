//! Schema-driven component parameters and typed host browse requests.

use egui::{Align, Id, Layout, Margin, Sense, Stroke, Ui, pos2, vec2};
use rspice_design::properties::SourceContractFinding;
use rspice_design::schematic::component_type::ComponentType;
use rspice_ui_kit::panels;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_vocabulary::property::{
    DisplayMode, PropertyDefinition, PropertySheet, PropertyType, PropertyValue,
};
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

use super::ComponentPropertyDraft;
use crate::property_values::{formula_result_text, render_value_editor};

/// A Browse interaction that the host handles before the field's hint is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyBrowseRequest<'a> {
    /// Open Choose model… for the current draft binding.
    Model,
    /// Attach data and write its reference to the named draft property.
    DataFile(&'a str),
}

/// Narrowest cell that still fits a caption, a value input, and a readable
/// hint. Below twice this the grid drops to a single column.
const MIN_CELL_WIDTH: f32 = 190.0;
/// Horizontal gap between grid columns.
const CELL_GAP: f32 = 14.0;
/// Vertical gap between grid rows.
const ROW_GAP: f32 = 10.0;
/// Caption track height (label, required marker, modified dot, unit).
const CAPTION_H: f32 = 15.0;
/// Gap between a field block's caption, control, and hint tracks.
const TRACK_GAP: f32 = 3.0;
/// Reserved hint track for a field whose micro-copy is a single line.
const HINT_LINE_H: f32 = 13.0;
/// Longest hint or validation message rendered before elision.
const HINT_MAX_ROWS: usize = 2;

/// Which instance a form edits, for the group that heads it.
#[derive(Debug, Clone, Copy)]
pub struct InstanceIdentity<'a> {
    /// The designator the instance had when the editor opened, for a draft
    /// that holds no name of its own.
    pub name: Option<&'a str>,
    /// What the part is, in one word: the device for a primitive.
    pub device: &'a str,
    /// The `library/cell/view` an instance of a master stands for; empty for
    /// a primitive, which the engine implements and no library holds.
    pub master: &'a str,
}

/// How the parameters sit in their dialog.
#[derive(Debug, Clone, Copy)]
pub struct ParametersPane<'a> {
    /// The instance the form edits.
    pub identity: InstanceIdentity<'a>,
    /// Whether the parameters share the body with another pane. A shared
    /// pane is headed with a section band and scrolls on its own; a form
    /// alone is the whole body, under the dialog's own title, and scrolls
    /// with it.
    pub beside_another: bool,
    /// The instance parameters the bound model reads, when the host knows
    /// them; see [`property_form`].
    pub model_reads: Option<&'a [&'a str]>,
    /// What a follower follows. Its function and every field the stimulus
    /// sets are shown read-only, and the fields the source keeps whatever
    /// drives it stay editable. `None` for a source that holds its own
    /// values, which keeps the whole form.
    pub driven_by: Option<DrivenBy<'a>>,
}

/// What a follower's driven fields are set by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrivenBy<'a> {
    /// The stimulus of this name.
    Stimulus(&'a str),
    /// A stimulus the project no longer has: the fields stay locked, and
    /// blank, until the source follows another or is made local.
    DeletedStimulus,
}

/// Whether a follower reads the property `name` from its stimulus rather
/// than holding it, by the one ownership table the netlister reads. The
/// instance's name and the symbol it is drawn with are its own.
fn set_by_stimulus(name: &str) -> bool {
    !matches!(name, "name" | "symbol")
        && rspice_design::stimulus_library::ownership::owner(name)
            == rspice_design::stimulus_library::ownership::Owner::Stimulus
}

/// Why a field the stimulus sets cannot be edited on its follower, and where
/// it can.
fn set_by_stimulus_reason(driven_by: DrivenBy<'_>) -> String {
    match driven_by {
        DrivenBy::Stimulus(stimulus) => format!(
            "Set by the stimulus {stimulus}. Change it in the Stimulus Library, or choose Make \
             local copy to give this source values of its own."
        ),
        DrivenBy::DeletedStimulus => "Its stimulus was deleted, so this source drives nothing. \
             Choose Use stimulus\u{2026} to follow another, or Make local copy to give it values \
             of its own."
            .to_owned(),
    }
}

/// One headed group of the property form: a category and its rows, both in
/// schema order.
#[derive(Debug, Clone)]
pub struct PropertyGroup {
    pub category: String,
    pub rows: Vec<PropertyDefinition>,
}

/// The rows the property form shows for one instance, grouped: the groups
/// shown open, then the groups folded under Advanced.
///
/// The component editor and the inspector both render this list, so the two
/// never disagree about which fields apply, how they are grouped, or which
/// are folded away.
#[derive(Debug, Clone, Default)]
pub struct PropertyForm {
    /// The rows that say what the instance is rather than how it behaves,
    /// the symbol it is drawn with: they stand with its name, before any
    /// parameter.
    pub identity: Vec<PropertyDefinition>,
    pub groups: Vec<PropertyGroup>,
    pub advanced: Vec<PropertyGroup>,
}

impl PropertyForm {
    /// How many rows the Advanced fold holds.
    #[must_use]
    pub fn advanced_count(&self) -> usize {
        self.advanced.iter().map(|group| group.rows.len()).sum()
    }

    /// Every row, the identity's first, then the open groups'.
    pub fn rows(&self) -> impl Iterator<Item = &PropertyDefinition> {
        self.identity.iter().chain(
            self.groups
                .iter()
                .chain(&self.advanced)
                .flat_map(|group| &group.rows),
        )
    }
}

/// The categories whose rows say what an instance is, not how it behaves.
const IDENTITY_CATEGORIES: &[&str] = &["Appearance", "Identity"];

/// Whether a row of `category` stands with the instance's name.
#[must_use]
pub fn is_identity_category(category: &str) -> bool {
    IDENTITY_CATEGORIES
        .iter()
        .any(|identity| identity.eq_ignore_ascii_case(category))
}

/// Whether `definition`, a property of a part of `kind`, names a file of data
/// the part reads, which is picked rather than typed: the waveform of a
/// source or an electronic load, or the network data of an S-parameter block.
#[must_use]
pub fn names_data_file(definition: &PropertyDefinition, kind: ComponentType) -> bool {
    definition.name == "file"
        && (definition.wide || kind.is_pwl_file_source() || kind == ComponentType::ElectronicLoad)
}

/// Where whether a group of a part's form is open is remembered: by the kind
/// of part and the group, so the inspector and the component editor open and
/// shut a group together, and every part of the kind shows it the same way.
#[must_use]
pub fn fold_id(
    kind: rspice_design::schematic::component_type::ComponentType,
    category: &str,
) -> Id {
    Id::new(("property-form-group", kind, category))
}

/// Where whether a part's Advanced fold is open is remembered.
#[must_use]
pub fn advanced_fold_id(kind: rspice_design::schematic::component_type::ComponentType) -> Id {
    Id::new(("property-form-advanced", kind))
}

/// The labels the design inspector sets beside a part's parameters on its
/// own: the identity rows and the binding's rows.
const INSPECTOR_LABELS: &[&str] = &[
    "Name",
    "Value",
    "Library cell",
    "View",
    "Sheet",
    "Function",
    "Model",
    "Module",
    "Section",
];

/// How wide the design inspector's label column is: as wide as the widest
/// label any built-in part's form shows, or one of the inspector's own rows,
/// or one of `own` where the panel names something wider. Every panel the
/// inspector shows (a part, a net, a selection, the sheet with nothing
/// selected) states it, so its fields start at one x for a given panel
/// width whatever is selected.
///
/// The catalog's widest is measured once for the row label's face at the
/// screen's pixel density, which the interface scale sets, so a change to
/// either is measured anew.
pub fn inspector_label_width<'a>(ui: &Ui, own: impl IntoIterator<Item = &'a str>) -> f32 {
    let font = panels::property_label_font();
    let key = Id::new((
        "design-inspector-label-column",
        font.size.to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
    ));
    let catalog = ui
        .data(|data| data.get_temp::<f32>(key))
        .unwrap_or_else(|| {
            let catalog = rspice_design::properties::PropertyCatalog::new();
            let labels = rspice_design::schematic::component_type::ComponentType::ALL
                .iter()
                .filter_map(|kind| catalog.get(*kind))
                .flat_map(|sheet| {
                    sheet
                        .iter()
                        .filter(|definition| {
                            definition.name != "name"
                                && definition.display_mode != DisplayMode::Hidden
                        })
                        .map(|definition| definition.display_name.clone())
                        .collect::<Vec<_>>()
                })
                .chain(INSPECTOR_LABELS.iter().map(|label| (*label).to_owned()))
                .collect::<Vec<_>>();
            let width = panels::property_label_width(ui, labels.iter().map(String::as_str));
            ui.data_mut(|data| data.insert_temp(key, width));
            width
        });
    catalog.max(panels::property_label_width(ui, own))
}

/// The property form of an instance of `kind`, over its `values` (what the
/// instance sets, as the property bridge collects them, or the draft an
/// editor holds).
///
/// A row is shown when the sheet does not hide it, its visibility condition
/// holds over `values` (a resistor's geometry waits on a model), and the
/// bound model reads it: `model_reads` is the instance parameters the model
/// reads, when the host knows them (a LEVEL=1 MOSFET reads no BSIM4 stress
/// distances), and a parameter the instance sets anyway is always shown. The
/// model binding is not a parameter any model reads but the choice of model,
/// so it is always shown. Rows marked advanced are folded. The name heads
/// the form on its own, and a PWL source's points are its own table, so
/// neither is a row here.
pub fn property_form(
    sheet: &PropertySheet,
    kind: rspice_design::schematic::component_type::ComponentType,
    values: &std::collections::HashMap<String, PropertyValue>,
    model_reads: Option<&[&str]>,
) -> PropertyForm {
    edited_form(sheet, kind, Values::held(values), model_reads)
}

/// The values a form is laid out for: those its fields hold now, and those
/// the part held when the form opened.
#[derive(Clone, Copy)]
pub(super) struct Values<'a> {
    pub now: &'a std::collections::HashMap<String, PropertyValue>,
    pub opened: &'a std::collections::HashMap<String, PropertyValue>,
}

impl<'a> Values<'a> {
    /// The values of a part no form is editing.
    const fn held(values: &'a std::collections::HashMap<String, PropertyValue>) -> Self {
        Self {
            now: values,
            opened: values,
        }
    }
}

/// Whether the form draws a row for `definition`: its condition holds, and
/// the model reads it or the instance sets it. The form and the check of its
/// fields both ask this, so no field that cannot be seen is counted.
pub(super) fn row_is_shown(
    definition: &PropertyDefinition,
    sheet: &PropertySheet,
    values: Values<'_>,
    model_reads: Option<&[&str]>,
) -> bool {
    let name = &definition.name;
    property_is_visible(definition, &definition.visibility_condition, sheet, values)
        && (name == "model"
            || model_reads
                .is_none_or(|reads| reads.iter().any(|read| read.eq_ignore_ascii_case(name)))
            || values.now.contains_key(name))
}

/// [`property_form`] of the fields as they stand in an open form.
fn edited_form(
    sheet: &PropertySheet,
    kind: rspice_design::schematic::component_type::ComponentType,
    values: Values<'_>,
    model_reads: Option<&[&str]>,
) -> PropertyForm {
    let (advanced, open): (Vec<_>, Vec<_>) = sheet
        .iter()
        .filter(|definition| definition.name != "name")
        .filter(|definition| !(kind.is_pwl_source() && definition.name == "pwl_data"))
        .filter(|definition| !(is_multi_tone(kind) && definition.name == "tones"))
        .filter(|definition| {
            !(is_transfer_source(kind)
                && definition.name == rspice_design::schematic::transfer::TABLE_FIELD)
        })
        .filter(|definition| definition.display_mode != DisplayMode::Hidden)
        .filter(|definition| row_is_shown(definition, sheet, values, model_reads))
        .cloned()
        .partition(|definition| definition.display_mode == DisplayMode::Advanced);
    let (identity, open): (Vec<_>, Vec<_>) = open
        .into_iter()
        .partition(|definition| is_identity_category(&definition.category));
    PropertyForm {
        identity,
        groups: lead_with_lone_rows(
            group_by_category(&open),
            Some(rspice_design::properties::component::get_primary_property_name(kind)),
        ),
        advanced: lead_with_lone_rows(group_by_category(&advanced), None),
    }
}

/// The categories whose fields a part rarely sets: a form shows such a group
/// folded while the instance sets none of its fields, and says how many it
/// holds.
const RARELY_SET: &[&str] = &[
    "Aging",
    "Distortion",
    "Initial conditions",
    "Mismatch",
    "Noise",
    "Overlap",
    "Parasitics",
    "Scaling",
    "Self-heating",
    "Stress",
    "Temperature",
    "Tolerance",
    "Window",
];

/// Whether a group of `category` is one a part rarely sets, and so is shown
/// folded while none of its fields is set.
#[must_use]
pub fn folds_when_unset(category: &str) -> bool {
    RARELY_SET
        .iter()
        .any(|rarely| rarely.eq_ignore_ascii_case(category))
}

/// The part's own value, the row named `value` (a resistor's resistance, a
/// transistor's model), leaves its group to lead the form unheaded, as
/// KiCad sets Value under Reference and a Virtuoso CDF opens on it. A
/// heading over one row says no more than the row's label: a group of one
/// row gives up its heading, and its row joins the unheaded rows after the
/// value, in schema order. The headed groups follow with their other rows.
fn lead_with_lone_rows(mut groups: Vec<PropertyGroup>, value: Option<&str>) -> Vec<PropertyGroup> {
    let value = value.and_then(|value| {
        groups.iter_mut().find_map(|group| {
            let at = group.rows.iter().position(|row| row.name == value)?;
            Some(group.rows.remove(at))
        })
    });
    groups.retain(|group| !group.rows.is_empty());
    let (lone, headed): (Vec<_>, Vec<_>) =
        groups.into_iter().partition(|group| group.rows.len() == 1);
    let rows = value
        .into_iter()
        .chain(lone.into_iter().flat_map(|group| group.rows))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return headed;
    }
    let lead = PropertyGroup {
        category: String::new(),
        rows,
    };
    std::iter::once(lead).chain(headed).collect()
}

/// Render the parameter form and return its first keyboard-focus target: the
/// field of the part's own value, such as a resistor's resistance or a
/// transistor's model, wherever its group stands, else the first control.
///
/// The host handles browse requests synchronously so file selection and model
/// routing retain their position between draft edits and validation-hint painting.
#[expect(
    clippy::too_many_arguments,
    reason = "the form's inputs, its two presentation policies, its pane and the host's browse handler"
)]
pub fn render_component_parameters(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    sheet: &PropertySheet,
    advisories: &[SourceContractFinding],
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    pane: ParametersPane<'_>,
    browse: &mut impl FnMut(PropertyBrowseRequest<'_>, &mut ComponentPropertyDraft),
) -> Option<Id> {
    if !pane.beside_another {
        return parameters_contents(
            ui,
            draft,
            sheet,
            advisories,
            quantity_policy,
            number_locale,
            pane,
            browse,
        );
    }
    let mut first_control = None;
    // Read before the scroll area, which is the last place the pane's own
    // width is legible: inside it every rect has the scrollbar gutter taken
    // off, and the section bands head the pane rather than the content.
    let pane_rect = ui.max_rect();
    // No fill of its own. The dialog body paints the editor's one surface, and
    // a pane that painted a second coat of the same token came out a shade off
    // the pane beside it, with the base colour showing between them — a seam
    // down the middle of what is one editor.
    egui::ScrollArea::vertical()
        .id_salt("component-editor-parameters")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Here rather than inside the contents, which is where the pane's
            // width would have to be another argument: the band belongs to
            // the scroll area, so that it scrolls, and to nothing narrower.
            if draft.component_type.is_some() {
                section_band(ui, "Parameters", pane_rect);
            }
            first_control = parameters_contents(
                ui,
                draft,
                sheet,
                advisories,
                quantity_policy,
                number_locale,
                pane,
                browse,
            );
        });
    first_control
}

#[expect(
    clippy::too_many_arguments,
    reason = "the form's inputs, its two presentation policies, the instance and the host's browse handler"
)]
fn parameters_contents(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    sheet: &PropertySheet,
    advisories: &[SourceContractFinding],
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    pane: ParametersPane<'_>,
    browse: &mut impl FnMut(PropertyBrowseRequest<'_>, &mut ComponentPropertyDraft),
) -> Option<Id> {
    let component_type = draft.component_type?;
    draft.present_numeric_drafts(sheet, quantity_policy, number_locale);
    // The advanced fields are judged by the same rules as the rest before the
    // two are told apart, so the section is offered only when opening it
    // would show something. A resistor's advanced fields all wait on a model,
    // and judging the schema alone offered a switch that showed nothing.
    let form = edited_form(sheet, component_type, draft.form_values(), pane.model_reads);
    let advanced_count = form.advanced_count();
    let PropertyForm {
        identity: identity_rows,
        mut groups,
        advanced: advanced_groups,
    } = form;
    // A load's points are the table drawn after the groups; the inspector,
    // which has no table, keeps them as a row of its Setting group.
    if component_type == ComponentType::ElectronicLoad {
        for group in &mut groups {
            group.rows.retain(|row| row.name != "pwl_data");
        }
    }

    // Every control the form draws, by property, in order: the form opens on
    // the part's own value (a resistor's resistance, a transistor's model)
    // wherever its group stands, else on the first control.
    let mut controls: Vec<(String, Id)> = Vec::new();
    let inset = if pane.beside_another {
        PANE_INSET
    } else {
        FORM_INSET
    };
    egui::Frame::NONE
        .inner_margin(Margin {
            left: inset,
            right: inset,
            top: FORM_TOP_AIR,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // The instance first and unheaded, as the dialog's title names
            // it; every group of parameters after it is headed, so a single
            // group is never left for the title alone to stand over.
            identity_row(ui, draft, pane.identity, pane.driven_by);
            // What the instance is drawn as stands with what it is, before
            // any parameter.
            if !identity_rows.is_empty() {
                ui.add_space(ROW_GAP);
                controls.extend(property_grid(
                    ui,
                    &identity_rows,
                    draft,
                    advisories,
                    quantity_policy,
                    number_locale,
                    pane.driven_by,
                    browse,
                ));
            }
            // A group's band reaches the pane's edges, past the form's inset,
            // as the section band above it does.
            let reach = ui.max_rect().x_range().expand(f32::from(inset));
            // A closed group or the last rule of a full-width table can
            // meet the next band or footer directly.
            let mut flush_edge = false;
            // A multi-tone's added tones stand under the group their field is
            // in, the sine's own, rather than after the whole form.
            let tones_group = is_multi_tone(component_type)
                .then(|| sheet.get("tones").map(|tones| tones.category.clone()))
                .flatten();
            let tones_in_a_group = groups
                .iter()
                .any(|group| tones_group.as_deref() == Some(group.category.as_str()));
            // An E or G source's frequency table stands under its group too,
            // while its Mode is the frequency table.
            let table_group = is_transfer_source(component_type)
                .then(|| sheet.get(rspice_design::schematic::transfer::TABLE_FIELD))
                .flatten()
                .filter(|table| row_is_shown(table, sheet, draft.form_values(), None))
                .map(|table| table.category.clone());
            for group in &groups {
                ui.add_space(if flush_edge { 0.0 } else { GROUP_GAP });
                let open = group.category.is_empty()
                    || form_group_fold(ui, draft, component_type, group, reach);
                flush_edge = !open;
                if !open {
                    continue;
                }
                if !group.category.is_empty() {
                    ui.add_space(FOLD_ROWS_GAP);
                }
                controls.extend(property_grid(
                    ui,
                    &group.rows,
                    draft,
                    advisories,
                    quantity_policy,
                    number_locale,
                    pane.driven_by,
                    browse,
                ));
                if tones_group.as_deref() == Some(group.category.as_str()) {
                    ui.add_space(ROW_GAP);
                    // A follower's tones are its stimulus's.
                    flush_edge = added_tones(
                        ui,
                        draft,
                        component_type,
                        advisories,
                        pane.driven_by.is_some(),
                        reach,
                    );
                }
                if table_group.as_deref() == Some(group.category.as_str()) {
                    ui.add_space(ROW_GAP);
                    flush_edge =
                        frequency_table(ui, draft, component_type, pane.driven_by.is_some(), reach);
                }
            }

            if draft.edits_pwl_table() {
                if component_type == ComponentType::ElectronicLoad {
                    // The points are in the setpoint's unit, which the Mode sets.
                    draft.pwl_editor.value_unit = draft.load_mode().unit().to_owned();
                }
                flush_edge = false;
                // No heading here: the point table heads itself, and two
                // stacked headings over one table read as two tables.
                ui.add_space(GROUP_GAP);
                // A follower's points are its stimulus's.
                let read_only = pane.driven_by.is_some();
                let pwl_result = ui
                    .add_enabled_ui(!read_only, |ui| {
                        crate::pwl_editor::render_pwl_editor(
                            ui,
                            &mut draft.pwl_editor,
                            read_only,
                            reach,
                        )
                    })
                    .inner;
                if pwl_result == crate::pwl_editor::PwlEditorResult::Modified {
                    draft.set_value(
                        "pwl_data",
                        PropertyValue::String(draft.pwl_editor.to_string()),
                    );
                }
                draft.sync_pwl_validation_error();
            }

            if is_multi_tone(component_type) && !tones_in_a_group {
                ui.add_space(GROUP_GAP);
                // A follower's tones are its stimulus's.
                flush_edge = added_tones(
                    ui,
                    draft,
                    component_type,
                    advisories,
                    pane.driven_by.is_some(),
                    reach,
                );
            }

            // After everything else and opening downward, so showing the
            // advanced fields moves nothing already on screen. They used to
            // join their categories in schema order, which reflowed the grid
            // and put whole groups between the switch and what it sat under.
            if advanced_count > 0 {
                ui.add_space(if flush_edge { 0.0 } else { GROUP_GAP });
                let open = advanced_fold(
                    ui,
                    draft,
                    component_type,
                    &advanced_groups,
                    advanced_count,
                    reach,
                );
                flush_edge = !open;
                if open {
                    for (index, group) in advanced_groups.iter().enumerate() {
                        // The band's rows start clear of it; the groups after
                        // the first are spaced as the ones above it are.
                        ui.add_space(if index == 0 { FOLD_ROWS_GAP } else { GROUP_GAP });
                        property_group_heading(ui, &group.category);
                        controls.extend(property_grid(
                            ui,
                            &group.rows,
                            draft,
                            advisories,
                            quantity_policy,
                            number_locale,
                            pane.driven_by,
                            browse,
                        ));
                    }
                }
            }

            // Fields, validation messages and the split pane keep their inset.
            if pane.beside_another || !flush_edge {
                ui.add_space(FORM_BOTTOM_AIR);
            }
        });
    let primary = rspice_design::properties::component::get_primary_property_name(component_type);
    controls
        .iter()
        .find(|(name, _)| name == primary)
        .or(controls.first())
        .map(|(_, id)| *id)
}

/// The form's inset above its first row. The first row is captions, whose
/// ink starts [`CAPTION_INK_TOP`] below their line's top.
const FORM_TOP_AIR: i8 = 10;
/// How far below its line's top a caption's ink starts.
const CAPTION_INK_TOP: f32 = 3.0;
/// The air under the form's last row: the same as over its first caption's
/// ink, so the body is padded alike above and below. It was 13 above and 25
/// under a touch-high row of checks.
const FORM_BOTTOM_AIR: f32 = FORM_TOP_AIR as f32 + CAPTION_INK_TOP;

/// Air above a group's heading, between it and the last row of the group
/// before.
const GROUP_GAP: f32 = 22.0;
/// The form's side inset inside a pane, on its section band's inset.
const PANE_INSET: i8 = 16;
/// The form's side inset alone in its dialog, on the dialog title's inset, so
/// the title, every field and the footer's buttons share one left edge.
const FORM_INSET: i8 = 12;

/// The instance's own row, on the grid the parameters use: the name,
/// which the form edits, and what the part is. What an independent source
/// is, is its function, which the row edits as the inspector's Function row
/// does.
///
/// It used to be a band of its own above the form, `Instance [R1]` over a
/// `Resistor` line, standing where the dialog's title belongs and setting the
/// name in a well a third of a field wide.
fn identity_row(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    identity: InstanceIdentity<'_>,
    driven_by: Option<DrivenBy<'_>>,
) {
    let available = ui.available_width();
    let two_columns = available >= MIN_CELL_WIDTH * 2.0 + CELL_GAP;
    let width = if two_columns {
        ((available - CELL_GAP) * 0.5).max(MIN_CELL_WIDTH)
    } else {
        available.max(MIN_CELL_WIDTH)
    };
    let height = CAPTION_H + TRACK_GAP + Tokens::get(ui.ctx()).metrics.ctl_h;
    let name_cell = |ui: &mut Ui, draft: &mut ComponentPropertyDraft| {
        ui.allocate_ui_with_layout(vec2(width, height), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = TRACK_GAP;
            caption(
                ui,
                "Name",
                theme::sans(tokens::FS_0, FontWeight::Regular),
                draft.is_modified("name"),
                false,
                width,
            );
            let mut name = draft
                .get_value("name")
                .map(PropertyValue::display_string)
                .or_else(|| identity.name.map(str::to_owned))
                .unwrap_or_default();
            // In the value tone the fields below set a typed value in.
            if rspice_ui_kit::widgets::mono_input_with_hint(ui, "Name", &mut name, "", width, None)
                .changed()
            {
                draft.set_value("name", PropertyValue::String(name));
            }
        });
    };
    let functions = draft
        .component_type
        .filter(|_| identity.master.is_empty())
        .and_then(source_functions);
    let kind_cell = |ui: &mut Ui, draft: &mut ComponentPropertyDraft| {
        if let Some(functions) = &functions {
            // A follower's function is its stimulus's.
            let cell = ui.add_enabled_ui(driven_by.is_none(), |ui| {
                ui.allocate_ui_with_layout(
                    vec2(width, height),
                    Layout::top_down(Align::Min),
                    |ui| {
                        function_choice(ui, draft, functions, width);
                    },
                );
            });
            if let Some(stimulus) = driven_by {
                cell.response
                    .on_disabled_hover_text(set_by_stimulus_reason(stimulus));
            }
            return;
        }
        let (label, value, font) = if identity.master.is_empty() {
            (
                "Device",
                identity.device,
                theme::sans(tokens::FS_1, FontWeight::Regular),
            )
        } else {
            (
                "Master",
                identity.master,
                theme::mono(tokens::FS_1, FontWeight::Regular),
            )
        };
        ui.allocate_ui_with_layout(vec2(width, height), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = TRACK_GAP;
            caption(
                ui,
                label,
                theme::sans(tokens::FS_0, FontWeight::Regular),
                false,
                false,
                width,
            );
            fact_value(ui, label, value, font, width);
        });
    };
    if two_columns {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = CELL_GAP;
            name_cell(ui, draft);
            kind_cell(ui, draft);
        });
    } else {
        name_cell(ui, draft);
        ui.add_space(ROW_GAP);
        kind_cell(ui, draft);
    }
}

/// What an independent source's Function row is called.
pub const SOURCE_FUNCTION: &str = "Function";

/// The functions a source of `kind`'s quantity can take, each as the part it
/// is and its type's plain name, as the Stimulus Library names the type;
/// `None` for anything that is not an independent source. The keyword the
/// source's netlist line carries is [`function_keyword`]'s.
pub fn source_functions(kind: ComponentType) -> Option<Vec<(ComponentType, &'static str)>> {
    use rspice_design::stimulus_library::definition::{StimulusFamily, StimulusKind};
    let current = StimulusFamily::of(kind)?;
    let quantity = StimulusKind::of(kind)?;
    Some(
        StimulusFamily::ALL
            .iter()
            // A wave file is a PWL FILE source that names its channel: one
            // function, not a second entry for the same type.
            .filter(|family| **family != StimulusFamily::WaveFile)
            .map(|family| {
                // DC and AC palette parts share a family. Keep the placed
                // part's identity so both editors can select its row.
                let target = if *family == current {
                    kind
                } else {
                    family.component_type(quantity)
                };
                (target, family.plain_name())
            })
            .collect(),
    )
}

/// The keyword a source of `kind` spells its function with on its netlist
/// line, shown beside the plain name where the two differ: SIN beside
/// Sinusoidal, nothing beside PWL.
#[must_use]
pub fn function_keyword(kind: ComponentType) -> Option<&'static str> {
    rspice_design::stimulus_library::definition::StimulusFamily::of(kind)?.keyword()
}

/// A source's function, as a choice among `functions` in a cell `width`
/// wide, each named by its type's plain name with its netlist keyword beside
/// it, as the Stimulus Library names a type. The draft takes the chosen
/// function, through the host, which holds its sheet; the part takes it with
/// the rest of the draft on Apply or OK.
fn function_choice(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    functions: &[(ComponentType, &'static str)],
    width: f32,
) {
    let kind = draft.component_type;
    ui.spacing_mut().item_spacing.y = TRACK_GAP;
    // Captioned as the name beside it is.
    caption(
        ui,
        SOURCE_FUNCTION,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        draft.changes_kind(),
        false,
        width,
    );
    // The box holds its value at the height every field of the form does,
    // the value centred in it.
    let field = Tokens::get(ui.ctx()).metrics.ctl_h;
    let text = ui.fonts_mut(|fonts| fonts.row_height(&theme::field_sans()));
    ui.spacing_mut().interact_size.y = field;
    ui.spacing_mut().button_padding.y = ((field - text) * 0.5).max(0.0);
    let closed = functions
        .iter()
        .find(|(function, _)| Some(*function) == kind)
        .map_or_else(egui::text::LayoutJob::default, |(function, name)| {
            rspice_ui_kit::widgets::noted(ui, name, function_keyword(*function))
        });
    let mut picked = None;
    let output = rspice_ui_kit::widgets::Combo::from_id_salt("component-properties-function")
        .width(width)
        .truncate()
        .selected_text(closed)
        .show_ui(ui, |ui| {
            let entries = functions
                .iter()
                .map(|(function, name)| {
                    (
                        *function,
                        rspice_ui_kit::widgets::noted(ui, name, function_keyword(*function)),
                    )
                })
                .collect::<Vec<_>>();
            rspice_ui_kit::widgets::fit_list(ui, entries.iter().map(|(_, entry)| entry));
            for (function, entry) in entries {
                if ui.selectable_label(Some(function) == kind, entry).clicked() {
                    picked = Some(function);
                }
            }
        });
    ui.ctx()
        .accesskit_node_builder(output.response.id, |node| node.set_label(SOURCE_FUNCTION));
    if let Some(function) = picked.filter(|function| Some(*function) != kind) {
        draft.request_function(function);
    }
}

/// A value the form states and does not edit, on a field's control track: at
/// the caption's left edge rather than a well's text inset, since no well
/// surrounds it.
fn fact_value(ui: &mut Ui, label: &str, value: &str, font: egui::FontId, width: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(width, t.metrics.ctl_h), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, value));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_value(value);
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let mut job = egui::text::LayoutJob::single_section(
        value.to_owned(),
        egui::TextFormat {
            font_id: font,
            color: t.color.text,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 1,
        // A part's name has spaces: a cut at a word would leave room unused.
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        t.color.text,
    );
}

/// Partition the visible sheet into its authored categories, keeping both the
/// categories and their members in schema order.
fn group_by_category(properties: &[PropertyDefinition]) -> Vec<PropertyGroup> {
    let mut groups: Vec<PropertyGroup> = Vec::new();
    for definition in properties {
        match groups
            .iter_mut()
            .find(|group| group.category == definition.category)
        {
            Some(group) => group.rows.push(definition.clone()),
            None => groups.push(PropertyGroup {
                category: definition.category.clone(),
                rows: vec![definition.clone()],
            }),
        }
    }
    groups
}

/// Lay one category out on the two-column field grid, from its first row's
/// top to its last row's bottom. Returns each control it drew, by property.
///
/// Rows are packed first, then measured, so every field block on a row shares
/// one height and the columns below it stay aligned no matter how long an
/// individual description or validation message runs.
///
/// On a follower of `driven_by`, a field the stimulus sets is drawn read-only
/// with the reason in its hover, in its place on the grid: the reader sees
/// what drives the source where they would edit it.
#[expect(
    clippy::too_many_arguments,
    reason = "the form's inputs, its two presentation policies, the follower's stimulus and the host's browse handler"
)]
fn property_grid(
    ui: &mut Ui,
    definitions: &[PropertyDefinition],
    draft: &mut ComponentPropertyDraft,
    advisories: &[SourceContractFinding],
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    driven_by: Option<DrivenBy<'_>>,
    browse: &mut impl FnMut(PropertyBrowseRequest<'_>, &mut ComponentPropertyDraft),
) -> Vec<(String, Id)> {
    let available = ui.available_width();
    let columns = if available >= MIN_CELL_WIDTH * 2.0 + CELL_GAP {
        2
    } else {
        1
    };
    let single_width = available.max(MIN_CELL_WIDTH);
    let column_width = ((available - CELL_GAP) * 0.5).max(MIN_CELL_WIDTH);

    let mut controls = Vec::new();
    for (index, row) in pack_rows(definitions, columns).into_iter().enumerate() {
        // Between rows, and not after the last: the space after a group is
        // its caller's, so the form ends on its last field.
        if index > 0 {
            ui.add_space(ROW_GAP);
        }
        let widths = row
            .iter()
            .map(|definition| {
                if columns == 1 || property_span(definition) >= columns {
                    single_width
                } else {
                    column_width
                }
            })
            .collect::<Vec<_>>();
        // What is said under a field alone on its row runs on under the
        // empty column beside it.
        let alone = row.len() == 1;
        let note_width = |width: f32| if alone { single_width } else { width };
        let height = row
            .iter()
            .zip(&widths)
            .map(|(definition, width)| {
                field_block_height(ui, definition, draft, advisories, note_width(*width))
            })
            .fold(0.0_f32, f32::max);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = CELL_GAP;
            for (definition, width) in row.iter().zip(&widths) {
                let locked = driven_by.filter(|_| set_by_stimulus(&definition.name));
                let control = ui
                    .push_id(("component-editor-property", &definition.name), |ui| {
                        let cell = ui.add_enabled_ui(locked.is_none(), |ui| {
                            ui.allocate_ui_with_layout(
                                vec2(*width, height),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    render_property_field(
                                        ui,
                                        definition,
                                        note_width(*width),
                                        draft,
                                        advisories,
                                        quantity_policy,
                                        number_locale,
                                        browse,
                                    )
                                },
                            )
                            .inner
                        });
                        if let Some(stimulus) = locked {
                            cell.response
                                .on_disabled_hover_text(set_by_stimulus_reason(stimulus));
                        }
                        cell.inner
                    })
                    .inner;
                controls.extend(control.map(|id| (definition.name.clone(), id)));
            }
        });
    }
    controls
}

/// Pack definitions into grid rows, honoring each field's column span.
fn pack_rows(definitions: &[PropertyDefinition], columns: usize) -> Vec<Vec<PropertyDefinition>> {
    let mut rows: Vec<Vec<PropertyDefinition>> = Vec::new();
    let mut used = columns;
    for definition in definitions {
        let span = property_span(definition).min(columns);
        if used + span > columns {
            rows.push(Vec::new());
            used = 0;
        }
        used += span;
        rows.last_mut()
            .expect("a row was just opened")
            .push(definition.clone());
    }
    rows
}

/// Columns one field occupies.
///
/// Composite values — a model binding with its Browse action, or a vector
/// coefficient list — are unreadable in a half-width well, so they take the
/// full grid width. The span is derived from the schema rather than the live
/// draft so typing can never reflow the grid under the cursor.
fn property_span(definition: &PropertyDefinition) -> usize {
    if definition.name == "model" || definition.wide {
        return 2;
    }
    let composite_default = matches!(
        &definition.default_value,
        PropertyValue::String(text) | PropertyValue::Expression(text)
            if text.starts_with('[') || text.starts_with('<')
    );
    if composite_default { 2 } else { 1 }
}

/// The part `draft` edits, as far as a value editor asks of it: its kind and
/// the drawing its Symbol row holds, which together say what an empty model
/// field runs.
fn drafted_part(
    draft: &ComponentPropertyDraft,
) -> Option<rspice_design::schematic::component::Component> {
    let kind = draft.component_type?;
    let mut part = rspice_design::schematic::component::Component::new(
        0,
        kind,
        rspice_design_model::Point::origin(),
    );
    part.symbol_variant = match draft.get_value("symbol") {
        Some(PropertyValue::Enum { selected, .. })
            if !selected.is_empty() && selected != "default" =>
        {
            Some(selected.clone())
        }
        _ => None,
    };
    Some(part)
}

/// Total height of one field block at `width`, including however many hint
/// rows its longest current message needs.
fn field_block_height(
    ui: &Ui,
    definition: &PropertyDefinition,
    draft: &ComponentPropertyDraft,
    advisories: &[SourceContractFinding],
    width: f32,
) -> f32 {
    let control_h = Tokens::get(ui.ctx()).metrics.ctl_h;
    // A switch is captioned as every other field is, so its control stands on
    // the row line the fields beside it stand on.
    let caption_h = CAPTION_H + TRACK_GAP;
    let hint = field_hint(definition, draft, advisories);
    // A field with nothing to report takes no hint track at all. Reserving
    // one kept a blank line under every field for the few that ever use it.
    if hint.is_empty() {
        return caption_h + control_h;
    }
    let hint_h = ui
        .fonts_mut(|fonts| fonts.layout_job(hint_layout_job(&hint, width)))
        .size()
        .y
        .max(HINT_LINE_H);
    caption_h + control_h + TRACK_GAP + hint_h
}

/// The micro-copy under one field: its validation error when it has one, and
/// otherwise what its formula comes to, what the engine will do with the value
/// it currently holds and what the host knows of it.
///
/// The schema description is not among them. It states what the field is for,
/// which does not change and which the label already carries, and a permanent
/// faint line under every field in a two-column grid was most of this
/// dialog's height. It is the field's tooltip and its accessible description
/// instead, so the track under the control belongs to the two things that do
/// change: a value the sheet rejects, and a value the run will not use as
/// written.
fn field_hint(
    definition: &PropertyDefinition,
    draft: &ComponentPropertyDraft,
    advisories: &[SourceContractFinding],
) -> String {
    if let Some(error) = draft.validation_errors.get(&definition.name) {
        return error.clone();
    }
    let result = draft
        .formula_result(&definition.name)
        .map(|value| formula_result_text(definition, value));
    result
        .as_deref()
        .into_iter()
        .chain(
            advisories
                .iter()
                .filter(|finding| finding.field == definition.name)
                .map(|finding| finding.message.as_str()),
        )
        .chain(
            draft
                .field_notes
                .get(&definition.name)
                .map(|note| note.text.as_str()),
        )
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// Wrapped, row-capped layout for a hint track. The cap keeps one verbose
/// message from pushing the rest of the sheet off screen.
fn hint_layout_job(hint: &str, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        hint.to_owned(),
        egui::TextFormat {
            font_id: theme::sans(tokens::FS_0, FontWeight::Regular),
            color: egui::Color32::PLACEHOLDER,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: HINT_MAX_ROWS,
        overflow_character: Some('…'),
        ..Default::default()
    };
    job
}

/// Whether `def` is the value of a part drawn from a preferred-number series.
fn takes_standard_value(draft: &ComponentPropertyDraft, def: &PropertyDefinition) -> bool {
    use rspice_design::schematic::component_type::ComponentType;
    draft.component_type.is_some_and(|kind| {
        matches!(
            kind,
            ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor
        ) && def.name == rspice_design::properties::component::get_primary_property_name(kind)
    })
}

/// Whether `condition` holds for `definition`'s row over `values`. A
/// property the instance does not set holds its default: a part placed at its
/// defaults stores none of them. A row shown because the part set its value
/// stays while the form is open, so it does not go from under the typing.
fn property_is_visible(
    definition: &PropertyDefinition,
    condition: &rspice_vocabulary::property::VisibilityCondition,
    sheet: &PropertySheet,
    values: Values<'_>,
) -> bool {
    use rspice_vocabulary::property::VisibilityCondition;
    let value_of = |property: &str| {
        values
            .now
            .get(property)
            .or_else(|| sheet.get(property).map(|other| &other.default_value))
    };
    match condition {
        VisibilityCondition::Always => true,
        VisibilityCondition::WhenNonDefault => {
            [values.now, values.opened].into_iter().any(|held| {
                held.get(&definition.name)
                    .is_some_and(|value| value != &definition.default_value)
            })
        }
        VisibilityCondition::WhenPropertyEquals { property, value } => value_of(property)
            .is_some_and(|current| current.display_string().eq_ignore_ascii_case(value)),
        VisibilityCondition::WhenPropertySet(property) => {
            value_of(property).is_some_and(|current| {
                !super::is_blank(current) && !current.display_string().trim().is_empty()
            })
        }
        VisibilityCondition::WhenAll(conditions) => conditions
            .iter()
            .all(|condition| property_is_visible(definition, condition, sheet, values)),
        VisibilityCondition::WhenAny(conditions) => conditions
            .iter()
            .any(|condition| property_is_visible(definition, condition, sheet, values)),
    }
}

/// One field block: caption, fixed control track, and a micro-copy track that
/// validation can replace without moving its neighbors.
///
/// The caller has already sized this block for the tallest field on its row,
/// so each track is allocated explicitly rather than left to flow. The line
/// under the control is `note_width` wide.
#[expect(
    clippy::too_many_arguments,
    reason = "the field's inputs, its two presentation policies and the host's browse handler"
)]
fn render_property_field(
    ui: &mut Ui,
    def: &PropertyDefinition,
    note_width: f32,
    draft: &mut ComponentPropertyDraft,
    advisories: &[SourceContractFinding],
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    browse: &mut impl FnMut(PropertyBrowseRequest<'_>, &mut ComponentPropertyDraft),
) -> Option<egui::Id> {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    ui.spacing_mut().item_spacing.y = TRACK_GAP;
    let width = ui.available_width();
    let is_modified = draft.is_modified(&def.name);
    let error = draft.validation_errors.get(&def.name).cloned();
    let marked = error.is_some()
        || draft
            .field_notes
            .get(&def.name)
            .is_some_and(|note| note.marks);
    // A typed field the instance does not set is empty, its default faint in
    // its place, as the inspector's row shows it; a choice or a switch shows
    // its default as its state.
    let takes_text = matches!(
        def.prop_type,
        PropertyType::String | PropertyType::Number | PropertyType::Expression
    );
    let current_value = draft.get_value(&def.name).cloned().unwrap_or_else(|| {
        if takes_text {
            PropertyValue::String(String::new())
        } else {
            def.default_value.clone()
        }
    });
    let hint = if takes_text {
        draft.empty_reading(def)
    } else {
        String::new()
    };
    let numeric_text_draft = draft.numeric_text_draft(&def.name).map(str::to_owned);
    let picks_data_file = draft
        .component_type
        .is_some_and(|kind| names_data_file(def, kind));
    let has_browser = def.name == "model" || picks_data_file;
    let part = drafted_part(draft);

    ui.set_width(width);
    field_caption(ui, def, is_modified, marked, width);

    let mut changed_value = None;
    let mut numeric_text = None;
    let mut numeric_parse_error = None;
    let mut browse_clicked = false;
    let mut editor_id = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        // A model is chosen among those that fit, as the inspector's Model
        // row chooses one; a data file is browsed for.
        let browse_button = rspice_ui_kit::widgets::Button::new(if picks_data_file {
            "Browse"
        } else {
            "Choose\u{2026}"
        });
        // The button as it will be drawn, measured. A 58-point allowance for
        // it was eight short, so the row ran past the column's edge and every
        // grid after it was laid out that much wider than the ones above.
        let editor_width = if has_browser {
            (ui.available_width() - browse_button.measured_width(ui) - ui.spacing().item_spacing.x)
                .max(60.0)
        } else {
            ui.available_width().max(60.0)
        };
        let editor = render_value_editor(
            ui,
            def,
            &current_value,
            numeric_text_draft.as_deref(),
            &hint,
            editor_width,
            quantity_policy,
            number_locale,
            part.as_ref(),
        );
        changed_value = editor.changed;
        numeric_text = editor.numeric_text;
        numeric_parse_error = editor.parse_error;
        editor_id = editor.control_id;
        if has_browser && browse_button.show(ui).clicked() {
            browse_clicked = true;
        }
    });

    if let Some(control_id) = editor_id {
        ui.ctx().accesskit_node_builder(control_id, |node| {
            node.set_label(def.display_name.clone());
            if !def.description.is_empty() {
                node.set_description(def.description.clone());
            }
            if marked {
                node.set_invalid(egui::accesskit::Invalid::True);
            } else {
                node.clear_invalid();
            }
        });
        if marked && let Some(response) = ui.ctx().read_response(control_id) {
            ui.painter().rect_stroke(
                response.rect,
                3.0,
                Stroke::new(1.0, c.err),
                egui::StrokeKind::Inside,
            );
        }
        // What the field is for, on the field, for the reader who wants it.
        if !def.description.is_empty()
            && let Some(response) = ui.ctx().read_response(control_id)
        {
            response.on_hover_text(def.description.clone());
        }
    }
    // A resistor, capacitor or inductor's value steps along the project's
    // series from the keyboard and the wheel, as a typed edit would; an empty
    // field steps from the default standing in for it.
    let mut stepped = numeric_text.as_deref().map(|text| {
        if text.is_empty() {
            hint.clone()
        } else {
            text.to_owned()
        }
    });
    if let (Some(control_id), Some(candidate)) = (editor_id, stepped.as_mut())
        && takes_standard_value(draft, def)
        && crate::property_values::step_standard_value(
            ui,
            control_id,
            draft.standard_series,
            candidate,
        )
        && let Some(text) = numeric_text.as_mut()
    {
        text.clone_from(candidate);
        match rspice_design::properties::value::parse_expression_source(
            def,
            text,
            quantity_policy,
            number_locale,
        ) {
            Ok(value) => {
                changed_value = Some(value);
                numeric_parse_error = None;
            }
            Err(error) => numeric_parse_error = Some(error),
        }
    }
    // Emptied, a field the instance never set is unset again, its default
    // applying, even where the sheet requires a value.
    if numeric_text
        .as_deref()
        .is_some_and(|text| text.trim().is_empty())
        && !draft.original_values.contains_key(&def.name)
    {
        numeric_parse_error = None;
        if draft.get_value(&def.name).is_some() {
            changed_value = Some(PropertyValue::Expression(String::new()));
        }
    }
    if let Some(text) = numeric_text {
        draft.update_numeric_text_draft(&def.name, text, numeric_parse_error);
    }
    if let Some(value) = changed_value {
        if def.name == "model" {
            draft.set_value(&def.name, value);
            // A manually typed name has no proven catalog identity. Clear the
            // prior exact binding so a duplicate name cannot silently retain
            // the wrong library.
            draft.set_value("model_library", PropertyValue::String(String::new()));
        } else {
            let filled = def.preset_values(&value).to_vec();
            draft.set_value(&def.name, value);
            draft.fill_preset(&filled);
        }
    }
    if browse_clicked {
        let request = if picks_data_file {
            PropertyBrowseRequest::DataFile(&def.name)
        } else {
            PropertyBrowseRequest::Model
        };
        browse(request, draft);
    }

    // The unit is presented once, inside the well after the value.
    let hint = field_hint(def, draft, advisories);
    if !hint.is_empty() {
        let hint_height = (ui.available_height() - TRACK_GAP).max(HINT_LINE_H);
        let (rect, response) =
            ui.allocate_exact_size(vec2(note_width, hint_height), Sense::hover());
        if ui.is_rect_visible(rect) {
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(hint_layout_job(&hint, note_width)));
            let tone = if error.is_some() { c.err } else { c.text_faint };
            ui.painter().galley(rect.left_top(), galley, tone);
        }
        response.on_hover_text(hint);
    }
    editor_id
}

/// Whether `kind` is a multi-tone sine, whose added tones the form edits in
/// their table rather than as one field.
fn is_multi_tone(kind: rspice_design::schematic::component_type::ComponentType) -> bool {
    use rspice_design::schematic::component_type::ComponentType;
    matches!(
        kind,
        ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone
    )
}

/// Whether `kind` is an E or G source, whose frequency table the form edits
/// in its table rather than as one field.
fn is_transfer_source(kind: rspice_design::schematic::component_type::ComponentType) -> bool {
    use rspice_design::schematic::component_type::ComponentType;
    matches!(kind, ComponentType::Vcvs | ComponentType::Vccs)
}

/// A frequency table's words, its columns named for the units its entries
/// are stated in.
struct FrequencyWords {
    columns: [(&'static str, &'static str); 3],
}

impl crate::tones_table::ToneTableWords for FrequencyWords {
    fn title(&self, entries: usize) -> String {
        format!("Frequency table \u{b7} {entries}")
    }

    fn add(&self) -> String {
        "Add row".to_owned()
    }

    fn column(&self, column: usize) -> String {
        self.columns[column.min(2)].0.to_owned()
    }

    fn cell(&self, head: &str, entry: usize) -> String {
        format!("{head} of entry {entry}")
    }

    fn row(&self, entry: usize, [frequency, first, second]: [&str; 3]) -> String {
        format!("Entry {entry}: {frequency}, {first}, {second}")
    }

    fn remove(&self, entry: usize) -> String {
        format!("Remove entry {entry}")
    }

    fn paste(&self) -> Option<String> {
        Some("Paste table".to_owned())
    }
}

/// An E or G source's frequency table, in the table the added tones of a
/// multi-tone sine are edited in: one entry a row, its frequency and the two
/// parts of its response, each column headed with the unit the Table units
/// setting states it in. A cell left writes the table back in order of
/// frequency; a cell whose text is no value keeps the text, with the reason
/// under the table, and holds Apply back until it is put right. Paste
/// replaces the table with three columns from the clipboard. Returns whether
/// a table rule is the last thing drawn.
fn frequency_table(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    kind: rspice_design::schematic::component_type::ComponentType,
    read_only: bool,
    reach: egui::Rangef,
) -> bool {
    use crate::tones_table::{ToneTable, ToneTableEvent};
    use rspice_design::properties::field_text_problem;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::transfer::{
        DEFAULT_TABLE, TABLE_FIELD, TABLE_UNITS, TABLE_UNITS_FIELD, new_table_row,
        pasted_table_rows, table_columns, table_problem, table_rows, table_text,
    };

    let text_of = |value: Option<&PropertyValue>| match value {
        Some(PropertyValue::String(text) | PropertyValue::Expression(text)) => Some(text.clone()),
        Some(PropertyValue::Enum { selected, .. }) => Some(selected.clone()),
        _ => None,
    };
    let text = text_of(draft.get_value(TABLE_FIELD)).unwrap_or_else(|| DEFAULT_TABLE.to_owned());
    let units =
        text_of(draft.get_value(TABLE_UNITS_FIELD)).unwrap_or_else(|| TABLE_UNITS[0].to_owned());
    let gain_unit = if kind == ComponentType::Vccs { "S" } else { "" };
    let columns = table_columns(&units, gain_unit);
    let rows = table_rows(&text);
    let cell = |slot: usize| format!("{TABLE_FIELD}.{slot}");
    let definition = |slot: usize| {
        let (name, unit) = columns[slot % 3];
        PropertyDefinition::new(cell(slot))
            .with_display_name(format!("{name} of entry {}", slot / 3 + 1))
            .with_type(PropertyType::Number)
            .with_unit(unit)
    };
    let problem = table_problem(&rows);
    let kept = |slot: usize| {
        let name = cell(slot);
        draft
            .validation_errors
            .contains_key(&name)
            .then(|| draft.numeric_text_draft(&name).map(str::to_owned))
            .flatten()
    };
    let refused = |slot: usize, _: &str| {
        draft.validation_errors.contains_key(&cell(slot))
            || problem
                .as_ref()
                .is_some_and(|(entry, _)| slot.is_multiple_of(3) && slot / 3 == *entry)
    };
    let words = FrequencyWords { columns };
    let events = ToneTable::new("component_properties.frequency_table", &rows, "", &words)
        .units(columns.map(|(_, unit)| unit))
        .read_only(read_only)
        .show_in_form(ui, reach, &kept, &refused);

    let paste_refusal = ui.make_persistent_id("component_properties.frequency_table.paste");
    let mut next = rows.clone();
    let mut changed = false;
    // Cells first, then the presses that move rows, so a cell left by the
    // same press is written into the entry it was typed into.
    for event in &events {
        if let ToneTableEvent::Left {
            slot,
            text,
            escaped: false,
        } = event
        {
            let problem = field_text_problem(&definition(*slot), text);
            draft.update_numeric_text_draft(&cell(*slot), text.clone(), problem.clone());
            if problem.is_none()
                && let Some(row) = next.get_mut(slot / 3)
            {
                row[slot % 3] = text.trim().to_owned();
                changed = true;
            }
        }
    }
    for event in events {
        match event {
            ToneTableEvent::Add => {
                next.push(new_table_row(&next, &units));
                changed = true;
            }
            ToneTableEvent::Remove(index) if index < next.len() => {
                next.remove(index);
                changed = true;
            }
            ToneTableEvent::Paste(text) => match pasted_table_rows(&text) {
                Ok(pasted) => {
                    next = pasted;
                    changed = true;
                    ui.data_mut(|data| data.remove::<String>(paste_refusal));
                }
                Err(reason) => ui.data_mut(|data| {
                    data.insert_temp(paste_refusal, format!("Nothing was pasted: {reason}."));
                }),
            },
            _ => {}
        }
    }
    if changed {
        // The rows move to their frequency's place, so a cell's kept text
        // no longer belongs to its slot.
        for slot in 0..(rows.len().max(next.len()) + 1) * 3 {
            if draft.validation_errors.contains_key(&cell(slot)) {
                draft.update_numeric_text_draft(&cell(slot), String::new(), None);
            }
        }
        draft.set_value(TABLE_FIELD, PropertyValue::String(table_text(&next)));
    }

    // The table's problems under it: a cell's text that is no value, what
    // the engine refuses in the entries, and a paste that was refused.
    let cells = (0..rows.len().max(next.len()) * 3)
        .filter_map(|slot| draft.validation_errors.get(&cell(slot)).cloned());
    let refusals = cells.clone().count() + usize::from(problem.is_some());
    let hint = cells
        .chain(problem.map(|(_, message)| message))
        .chain(ui.data(|data| data.get_temp::<String>(paste_refusal)))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let flush_edge = !rows.is_empty() && hint.is_empty();
    if !hint.is_empty() {
        let width = ui.available_width();
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(hint_layout_job(&hint, width)));
        let (rect, response) = ui.allocate_exact_size(
            vec2(
                ui.available_width(),
                galley.size().y.max(HINT_LINE_H) + TRACK_GAP,
            ),
            Sense::hover(),
        );
        let palette = Tokens::get(ui.ctx()).color;
        ui.painter().galley(
            egui::pos2(rect.left(), rect.top() + TRACK_GAP),
            galley,
            if refusals > 0 {
                palette.err
            } else {
                palette.text_faint
            },
        );
        response.on_hover_text(hint);
    }
    flush_edge
}

/// The table's words.
struct ToneWords;

impl crate::tones_table::ToneTableWords for ToneWords {
    fn title(&self, tones: usize) -> String {
        format!("Added tones \u{b7} {tones}")
    }

    fn add(&self) -> String {
        "Add".to_owned()
    }

    fn column(&self, column: usize) -> String {
        ["Amplitude", "Frequency", "Phase"][column.min(2)].to_owned()
    }

    fn cell(&self, head: &str, tone: usize) -> String {
        format!("{head} of added tone {tone}")
    }

    fn row(&self, tone: usize, [amplitude, frequency, phase]: [&str; 3]) -> String {
        format!("Added tone {tone}: {amplitude}, {frequency}, {phase}")
    }

    fn remove(&self, tone: usize) -> String {
        format!("Remove added tone {tone}")
    }
}

/// A multi-tone sine's added tones, in the table the stimulus editor edits
/// them in. A cell left writes its tone back into the `tones` field; a cell
/// whose text is no value keeps the text, with the reason under the table,
/// and holds Apply back until it is put right. Returns whether the last
/// table rule can meet the next band or footer.
fn added_tones(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    kind: rspice_design::schematic::component_type::ComponentType,
    advisories: &[SourceContractFinding],
    read_only: bool,
    reach: egui::Rangef,
) -> bool {
    use crate::tones_table::{ToneTable, ToneTableEvent};
    use rspice_design::properties::{
        field_text_problem, tone_cell_definition, tone_frequency_refused, tones_table, tones_text,
    };

    let text = match draft.get_value("tones") {
        Some(PropertyValue::String(text) | PropertyValue::Expression(text)) => text.clone(),
        _ => String::new(),
    };
    let rows = tones_table(&text);
    let unit = if matches!(
        kind,
        rspice_design::schematic::component_type::ComponentType::CurrentSourceMultiTone
    ) {
        "A"
    } else {
        "V"
    };
    let cell = |slot: usize| format!("tones.{slot}");
    let kept = |slot: usize| {
        let name = cell(slot);
        draft
            .validation_errors
            .contains_key(&name)
            .then(|| draft.numeric_text_draft(&name).map(str::to_owned))
            .flatten()
    };
    let refused = |slot: usize, text: &str| {
        draft.validation_errors.contains_key(&cell(slot))
            || (slot % 3 == 1 && (text.trim().is_empty() || tone_frequency_refused(text)))
    };
    let events = ToneTable::new("component_properties.tones", &rows, unit, &ToneWords)
        .read_only(read_only)
        .show_in_form(ui, reach, &kept, &refused);

    let mut next = rows.clone();
    let mut changed = false;
    // Cells first, then the presses that move rows, so a cell left by the
    // same press is written into the tone it was typed into.
    for event in &events {
        if let ToneTableEvent::Left {
            slot,
            text,
            escaped: false,
        } = event
        {
            let problem = field_text_problem(&tone_cell_definition(*slot, unit), text);
            draft.update_numeric_text_draft(&cell(*slot), text.clone(), problem.clone());
            if problem.is_none()
                && let Some(row) = next.get_mut(slot / 3)
            {
                row[slot % 3] = text.trim().to_owned();
                changed = true;
            }
        }
    }
    for event in events {
        match event {
            ToneTableEvent::Add => {
                if let Some(tone) = rspice_design::stimulus_library::defaults::new_tone(kind) {
                    next.push(tone.map(str::to_owned));
                    changed = true;
                }
            }
            ToneTableEvent::Remove(index) if index < next.len() => {
                next.remove(index);
                changed = true;
                // A kept cell's text belongs to the slot it was typed into.
                for slot in 0..(next.len() + 1) * 3 {
                    if draft.validation_errors.contains_key(&cell(slot)) {
                        let value = next
                            .get(slot / 3)
                            .map_or_else(String::new, |row| row[slot % 3].clone());
                        draft.update_numeric_text_draft(&cell(slot), value, None);
                    }
                }
            }
            _ => {}
        }
    }
    if changed {
        draft.set_value("tones", PropertyValue::String(tones_text(&next)));
    }

    // The table's problems under it: a cell's text that is no value, then
    // what the tones' contract says of them.
    let cells = (0..rows.len().max(next.len()) * 3)
        .filter_map(|slot| draft.validation_errors.get(&cell(slot)).cloned());
    let contract = advisories.iter().filter(|finding| finding.field == "tones");
    let refusals = cells.clone().count()
        + contract
            .clone()
            .filter(|finding| {
                matches!(
                    finding.strength,
                    rspice_design::properties::ContractStrength::Refusal
                )
            })
            .count();
    let hint = cells
        .chain(contract.map(|finding| finding.message.clone()))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let flush_edge = !rows.is_empty() && hint.is_empty();
    if !hint.is_empty() {
        let width = ui.available_width();
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(hint_layout_job(&hint, width)));
        let (rect, response) = ui.allocate_exact_size(
            vec2(
                ui.available_width(),
                galley.size().y.max(HINT_LINE_H) + TRACK_GAP,
            ),
            Sense::hover(),
        );
        let palette = Tokens::get(ui.ctx()).color;
        ui.painter().galley(
            egui::pos2(rect.left(), rect.top() + TRACK_GAP),
            galley,
            if refusals > 0 {
                palette.err
            } else {
                palette.text_faint
            },
        );
        response.on_hover_text(hint);
    }
    flush_edge
}

/// The caption track: label, required marker and unsaved-edit dot.
///
/// The unit is not here. It used to be pinned to the right of the label's
/// line, where it read as part of the label and sat a field's height away from
/// the value it qualifies; the well states it after the value now, as the
/// inspector's rows do.
fn field_caption(
    ui: &mut Ui,
    def: &PropertyDefinition,
    is_modified: bool,
    invalid: bool,
    width: f32,
) {
    let label = if def.required {
        format!("{} *", def.display_name)
    } else {
        def.display_name.clone()
    };
    caption(ui, &label, label_font(def), is_modified, invalid, width);
}

/// One caption line: `label` in `font`, and the unsaved-edit dot after it.
fn caption(
    ui: &mut Ui,
    label: &str,
    font: egui::FontId,
    is_modified: bool,
    invalid: bool,
    width: f32,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, _) = ui.allocate_exact_size(vec2(width, CAPTION_H), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let dot_width = if is_modified { 9.0 } else { 0.0 };
    let label_width = (rect.width() - dot_width).max(0.0);
    let mut job = egui::text::LayoutJob::single_section(
        label.to_owned(),
        egui::TextFormat {
            font_id: font,
            color: if invalid { c.err } else { c.text_dim },
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: label_width,
        max_rows: 1,
        overflow_character: Some('…'),
        ..Default::default()
    };
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let label_end = rect.left() + galley.size().x;
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        if invalid { c.err } else { c.text_dim },
    );
    if is_modified {
        ui.painter()
            .circle_filled(pos2(label_end + 5.0, rect.center().y), 2.5, c.accent);
    }
}

/// A sheet whose labels are the device's exact parameter keys renders them in
/// the mono face, matching the deck the user will read back.
fn label_font(def: &PropertyDefinition) -> egui::FontId {
    if def.display_name == def.name {
        theme::mono(tokens::FS_0, FontWeight::Regular)
    } else {
        theme::sans(tokens::FS_0, FontWeight::Regular)
    }
}

/// Paint a section heading shared by the parameter and evidence panes.
/// The height of a section's head.
///
/// Sized to the one line it holds. The band used to be laid out by a frame
/// around a row, which came to 38 points for a 12-point word because the row
/// took the style's own interact height before its margins were added.
const SECTION_BAND_HEIGHT: f32 = 26.0;
/// Where a band's title starts, matching the inset of the content under it.
const SECTION_BAND_INSET: f32 = 16.0;

/// One section's head: the title, and nothing else.
///
/// Sentence case, as written. It used to upper-case the title and carry a
/// right-aligned caption beside it, and the caption was never worth its line:
/// `typed · unit-checked` states a property of the editor rather than of this
/// instance, and the model binding's word repeated the status its own card
/// prints underneath. What one of them said and nothing else did — which
/// definition a source copied — is a row in that section now, where an
/// identifier is set in mono and not folded to `SENSOR_DRIVE · R2`.
pub fn section_band(ui: &mut Ui, title: &str, pane: egui::Rect) {
    let t = Tokens::get(ui.ctx());
    let (row, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), SECTION_BAND_HEIGHT),
        Sense::hover(),
    );
    // The band spans the pane, which is handed in because nothing inside a
    // scroll area can work it out. A vertical `ScrollArea` sets its content's
    // clip rect to `clip_rect().max.x - current_bar_use.x`, deliberately, so
    // every rect in reach here — `max_rect`, `clip_rect`, `available_width` —
    // already has the bar's gutter taken off it.
    //
    // Two expressions written from inside were tried and both left the gutter
    // bare: the content width, and the content width plus a constant standing
    // in for the gutter, which the narrowed clip rect then cut back anyway.
    // The notch they left is small on one band and obvious between two panes,
    // where the two of them read as a gap chopped out of the header bar.
    let band = egui::Rect::from_x_y_ranges(pane.left()..=pane.right(), row.y_range());
    // The pane's own clip, not the content's: the fill has to cross the gutter
    // that the content's clip rect stops at. `with_clip_rect` cannot do this —
    // it *intersects* with the clip already in force, so asking it for the
    // pane gave back the content's rect and painted exactly the notch this is
    // here to remove.
    let mut painter = ui.painter().clone();
    painter.set_clip_rect(pane);
    painter.rect_filled(band, 0.0, t.color.bg_panel_2);
    let mut inner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(
                pos2(band.left() + SECTION_BAND_INSET, band.top()),
                band.max,
            ))
            .layout(Layout::left_to_right(Align::Center)),
    );
    inner.label(
        egui::RichText::new(title)
            .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
            .color(t.color.text_dim),
    );
    painter.hline(
        band.x_range(),
        band.bottom(),
        Stroke::new(1.0, t.color.border),
    );
}

/// A group of fields inside the form: its name in the kit's subsection face
/// (the section title's face, in the faint tone) with no band and no rule.
///
/// It was a monospace caption with a hairline run out to the right edge, a
/// second header style beside the section band above it; monospace is for
/// values and identifiers, not for headings.
fn property_group_heading(ui: &mut Ui, label: &str) {
    // The rows that lead a form stand under no heading.
    if label.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, GROUP_HEADING_H), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(label);
        node.set_level(4);
    });
    if ui.is_rect_visible(rect) {
        let galley = ui.fonts_mut(|fonts| {
            fonts.layout_no_wrap(
                label.to_owned(),
                theme::sans(tokens::FS_0, FontWeight::SemiBold),
                t.color.text_faint,
            )
        });
        ui.painter().galley(
            pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
            galley,
            t.color.text_faint,
        );
    }
    ui.add_space(GROUP_HEADING_GAP);
}

/// The height of a group's heading line.
const GROUP_HEADING_H: f32 = 16.0;
/// Air between a group's heading and its first row of fields.
const GROUP_HEADING_GAP: f32 = 5.0;

/// Air between a group's band and its first row of fields.
const FOLD_ROWS_GAP: f32 = ROW_GAP;

/// One headed group's band, and whether its rows show: the inspector's fold,
/// remembered under the same key so the two open and shut a group together.
/// The group is open unless the part rarely sets it and the draft sets none
/// of it; a group holding a refused value is always open.
fn form_group_fold(
    ui: &mut Ui,
    draft: &ComponentPropertyDraft,
    kind: rspice_design::schematic::component_type::ComponentType,
    group: &PropertyGroup,
    reach: egui::Rangef,
) -> bool {
    let set = group
        .rows
        .iter()
        .filter(|row| {
            draft
                .values
                .get(&row.name)
                .is_some_and(|value| !value.display_string().trim().is_empty())
        })
        .count();
    let needs_open = group
        .rows
        .iter()
        .any(|row| draft.validation_errors.contains_key(&row.name));
    let id = fold_id(kind, &group.category);
    let rarely = folds_when_unset(&group.category);
    let open = panels::fold_is_open(ui, id, !rarely || set > 0) || needs_open;
    let meta = (!open).then(|| {
        if set > 0 {
            format!("{set} of {} set", group.rows.len())
        } else {
            group.rows.len().to_string()
        }
    });
    let response = panels::group_fold_across(ui, &group.category, meta.as_deref(), open, reach);
    if panels::fold_pressed(&response) && !needs_open {
        panels::remember_fold(ui, id, !open);
        return !open;
    }
    open
}

/// The band over the advanced fields, and whether they show: shut until
/// opened, remembered per kind of part as the inspector's Advanced fold is,
/// and open while the draft holds a refused advanced value. Opening it brings
/// the band to the pane's top, since the fields open below it and a band near
/// the pane's foot would open them out of sight.
fn advanced_fold(
    ui: &mut Ui,
    draft: &mut ComponentPropertyDraft,
    kind: rspice_design::schematic::component_type::ComponentType,
    groups: &[PropertyGroup],
    count: usize,
    reach: egui::Rangef,
) -> bool {
    let id = advanced_fold_id(kind);
    let needs_open = groups
        .iter()
        .flat_map(|group| &group.rows)
        .any(|row| draft.validation_errors.contains_key(&row.name));
    let open = panels::fold_is_open(ui, id, false) || draft.show_advanced || needs_open;
    let meta = (!open).then(|| count.to_string());
    let response = panels::group_fold_across(ui, "Advanced", meta.as_deref(), open, reach);
    let open = if panels::fold_pressed(&response) && !needs_open {
        panels::remember_fold(ui, id, !open);
        if !open {
            response.scroll_to_me(Some(Align::Min));
        }
        !open
    } else {
        open
    };
    draft.show_advanced = open;
    open
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rspice_design::properties::{PropertyCatalog, component::collect_properties_with_sheet};
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design_model::Point;
    use rspice_ui_kit::raster::HeadlessContext as _;

    #[test]
    fn every_placed_source_has_one_matching_function_choice() {
        use rspice_design::stimulus_library::definition::StimulusFamily;
        for kind in ComponentType::ALL {
            let Some(family) = StimulusFamily::of(kind) else {
                continue;
            };
            let choices = source_functions(kind).expect("source menu");
            let selected = choices
                .into_iter()
                .filter(|(target, _)| *target == kind)
                .collect::<Vec<_>>();
            assert_eq!(selected, [(kind, family.plain_name())]);
        }
    }

    /// Every text the parameter form paints for a freshly opened `kind`, and
    /// where, after `prepare` has had the draft. The pane is tall enough that
    /// nothing scrolls out of it, so a field missing from the list was not
    /// drawn at all rather than drawn out of sight.
    fn painted_texts(
        kind: ComponentType,
        prepare: impl FnOnce(&mut ComponentPropertyDraft),
    ) -> Vec<(String, egui::Rect)> {
        let (sheet, mut draft) = opened(kind);
        prepare(&mut draft);
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        // Fonts on the first pass, measured rows on the second.
        for _ in 0..2 {
            drop(form_frame(&ctx, &sheet, &mut draft, true, Vec::new()));
        }
        texts(form_frame(&ctx, &sheet, &mut draft, true, Vec::new()))
    }

    /// A draft freshly opened on the catalog's sheet for `kind`.
    fn opened(kind: ComponentType) -> (PropertySheet, ComponentPropertyDraft) {
        let sheet = PropertyCatalog::new()
            .get(kind)
            .expect("catalog sheet")
            .clone();
        let component = Component::new(1, kind, Point::origin());
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            kind,
            &sheet,
            collect_properties_with_sheet(&component, Some(&sheet)),
        );
        (sheet, draft)
    }

    /// One frame of the form, in a `Ui` that is `enabled` or not.
    fn form_frame(
        ctx: &egui::Context,
        sheet: &PropertySheet,
        draft: &mut ComponentPropertyDraft,
        enabled: bool,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        form_frame_reading(ctx, sheet, draft, enabled, events, None)
    }

    /// One frame of the form for a bound model that reads `model_reads`.
    fn form_frame_reading(
        ctx: &egui::Context,
        sheet: &PropertySheet,
        draft: &mut ComponentPropertyDraft,
        enabled: bool,
        events: Vec<egui::Event>,
        model_reads: Option<&[&str]>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(460.0, 3000.0),
            )),
            events,
            ..Default::default()
        };
        ctx.run_headless(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    render_component_parameters(
                        ui,
                        draft,
                        sheet,
                        &[],
                        QuantityPresentationPolicy::default(),
                        UiNumberLocale::default(),
                        ParametersPane {
                            driven_by: None,
                            identity: InstanceIdentity {
                                name: Some("X1"),
                                device: "Device",
                                master: "",
                            },
                            beside_another: true,
                            model_reads,
                        },
                        &mut |_, _| {},
                    );
                });
            });
        })
    }

    /// A bare transistor's form opens with nothing to fix: its Width and
    /// Length, which the sheet requires, are unset, empty with their defaults
    /// standing in, not refused as empty.
    #[test]
    fn a_bare_transistors_form_opens_with_nothing_to_fix() {
        let (sheet, mut draft) = opened(ComponentType::Nmos);
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        form_frame(&ctx, &sheet, &mut draft, true, Vec::new());
        form_frame(&ctx, &sheet, &mut draft, true, Vec::new());

        assert!(
            !draft.validation_errors.contains_key("w")
                && !draft.validation_errors.contains_key("l"),
            "{:?}",
            draft.validation_errors
        );
        assert!(!draft.has_modifications());
    }

    /// Up in a focused resistance field steps to the next value of the
    /// project's series, and the wheel over it steps back down, as typed
    /// edits of the draft.
    #[test]
    fn a_focused_value_field_steps_along_the_project_series() {
        let (sheet, mut draft) = opened(ComponentType::Resistor);
        // An unvalued resistor needs a value or a model. Start the stepping
        // test with the nominal value stated on the part.
        assert!(draft.numeric_text_draft("r").is_none_or(str::is_empty));
        let part =
            Component::new(1, ComponentType::Resistor, Point::origin()).with_name_value("R1", "1k");
        draft.reset(
            part.kind,
            &sheet,
            collect_properties_with_sheet(&part, Some(&sheet)),
        );
        draft.standard_series = rspice_vocabulary::quantity::ESeries::E12;
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let output = form_frame(&ctx, &sheet, &mut draft, true, Vec::new());
        let well = texts(output)
            .into_iter()
            .find(|(text, _)| text == "1k")
            .expect("the resistance well shows the authored value")
            .1
            .center();
        let modifiers = egui::Modifiers::NONE;
        let press = |pressed| egui::Event::PointerButton {
            pos: well,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        };
        form_frame(
            &ctx,
            &sheet,
            &mut draft,
            true,
            vec![egui::Event::PointerMoved(well), press(true), press(false)],
        );
        // egui takes a focus lock from the second frame a widget holds the
        // keyboard; a key in the very next frame would still navigate.
        form_frame(&ctx, &sheet, &mut draft, true, Vec::new());
        let resistance = |draft: &ComponentPropertyDraft| match draft.get_value("r") {
            Some(PropertyValue::Number { value, .. }) => *value,
            other => panic!("resistance is {other:?}"),
        };

        let up = egui::Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        form_frame(&ctx, &sheet, &mut draft, true, vec![up]);
        assert!((resistance(&draft) - 1200.0).abs() < 1e-9);

        let wheel_down = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            modifiers,
        };
        form_frame(&ctx, &sheet, &mut draft, true, vec![wheel_down]);
        assert!((resistance(&draft) - 1000.0).abs() < 1e-9);
    }

    fn texts(output: egui::FullOutput) -> Vec<(String, egui::Rect)> {
        output
            .shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn paste_table_replaces_frequency_rows_and_rejects_incomplete_input() {
        use rspice_design::schematic::transfer::{FREQUENCY_TABLE, MODE, TABLE_FIELD};
        let (sheet, mut draft) = opened(ComponentType::Vcvs);
        draft.set_value(MODE, PropertyValue::string(FREQUENCY_TABLE));
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut frame = |events| form_frame(&ctx, &sheet, &mut draft, true, events);
        drop(frame(Vec::new()));
        let painted = texts(frame(Vec::new()));
        let center = |label: &str| {
            painted
                .iter()
                .find(|(text, _)| text == label)
                .unwrap()
                .1
                .center()
        };
        let pos = center("Paste table");
        assert_eq!(pos.y, center("Add row").y);
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for values in ["100\t-1\t-10\n2k\t-4\t-60", "1k -3"] {
            let out = frame(vec![
                egui::Event::PointerMoved(pos),
                click(true),
                click(false),
            ]);
            assert!(
                out.viewport_output
                    .values()
                    .any(|v| v.commands.contains(&egui::ViewportCommand::RequestPaste))
            );
            drop(frame(vec![egui::Event::Paste(values.to_owned())]));
            drop(frame(Vec::new()));
        }
        assert_eq!(
            draft.get_value(TABLE_FIELD),
            Some(&PropertyValue::string("(100, -1, -10) (2k, -4, -60)"))
        );
    }

    /// Pressed inside a disabled `Ui`, the head leaves the section as it was.
    /// egui withholds the click from a disabled response; the head relies on
    /// that rather than reading the enabled bit itself, and this holds it to it.
    #[test]
    fn a_disabled_advanced_head_does_not_open_when_pressed() {
        fn press(enabled: bool) -> bool {
            let (sheet, mut draft) = opened(ComponentType::VoltageSourceSin);
            let ctx = egui::Context::default();
            rspice_ui_kit::Theme::default().apply(&ctx);
            drop(form_frame(&ctx, &sheet, &mut draft, enabled, Vec::new()));
            let painted = texts(form_frame(&ctx, &sheet, &mut draft, enabled, Vec::new()));
            let at = painted
                .iter()
                .find(|(text, _)| text == "Advanced")
                .map(|(_, rect)| rect.center())
                .expect("a source offers its advanced fields");
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            drop(form_frame(
                &ctx,
                &sheet,
                &mut draft,
                enabled,
                vec![egui::Event::PointerMoved(at), button(true), button(false)],
            ));
            draft.show_advanced
        }

        assert!(press(true), "an enabled head opens on the press that asked");
        assert!(!press(false), "a disabled one does not");
    }

    fn position_of(texts: &[(String, egui::Rect)], wanted: &str) -> Option<egui::Pos2> {
        texts
            .iter()
            .find(|(text, _)| text == wanted)
            .map(|(_, rect)| rect.min)
    }

    /// A resistor's advanced fields all wait on a model. With none bound the
    /// section is not offered, because opening it would show nothing; the
    /// switch it replaced was offered anyway and did nothing when pressed.
    #[test]
    fn the_advanced_section_is_offered_only_when_it_has_a_field_to_show() {
        let unbound = painted_texts(ComponentType::Resistor, |_| {});
        assert!(
            position_of(&unbound, "Advanced").is_none(),
            "an unbound resistor offers an empty advanced section"
        );

        let bound = painted_texts(ComponentType::Resistor, |draft| {
            draft.set_value("model", PropertyValue::String("rpoly".to_owned()));
        });
        assert!(
            position_of(&bound, "Advanced").is_some(),
            "a resistor bound to a model has self-heating fields to offer"
        );
    }

    /// A sheet of two groups of two rows, a group of one row, and a group a
    /// part rarely sets.
    fn grouped_sheet() -> PropertySheet {
        let mut sheet = PropertySheet::new();
        // Each row states its place, as a catalog sheet's do: rows of one
        // order have no order among themselves.
        for (order, (name, label, category)) in (10..).zip([
            ("a", "Alpha", "Electrical"),
            ("b", "Beta", "Electrical"),
            ("lone", "Lone", "Solo"),
            ("rs", "Series resistance", "Parasitics"),
            ("cp", "Parallel capacitance", "Parasitics"),
        ]) {
            sheet.add(
                PropertyDefinition::new(name)
                    .with_display_name(label)
                    .with_type(PropertyType::Expression)
                    .with_default(PropertyValue::Expression(String::new()))
                    .with_order(order)
                    .with_category(category),
            );
        }
        sheet
    }

    /// A draft open on `sheet`, with `values` set.
    fn draft_on(sheet: &PropertySheet, values: &[(&str, &str)]) -> ComponentPropertyDraft {
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            ComponentType::Resistor,
            sheet,
            values
                .iter()
                .map(|(key, value)| {
                    (
                        (*key).to_owned(),
                        PropertyValue::Expression((*value).to_owned()),
                    )
                })
                .collect(),
        );
        draft
    }

    /// The texts the form paints over `draft` once its rows are measured.
    fn settled(
        ctx: &egui::Context,
        sheet: &PropertySheet,
        draft: &mut ComponentPropertyDraft,
    ) -> Vec<(String, egui::Rect)> {
        drop(form_frame(ctx, sheet, draft, true, Vec::new()));
        texts(form_frame(ctx, sheet, draft, true, Vec::new()))
    }

    fn painted(texts: &[(String, egui::Rect)], wanted: &str) -> bool {
        position_of(texts, wanted).is_some()
    }

    /// A group of one row gives up its heading: its row leads the form,
    /// before every headed group, and the heading over one row is not drawn.
    #[test]
    fn a_one_row_group_leads_the_form_without_a_heading() {
        let sheet = grouped_sheet();
        let form = property_form(
            &sheet,
            ComponentType::Resistor,
            &std::collections::HashMap::new(),
            None,
        );
        let categories = form
            .groups
            .iter()
            .map(|group| group.category.as_str())
            .collect::<Vec<_>>();
        assert_eq!(categories, ["", "Electrical", "Parasitics"]);
        assert_eq!(form.groups[0].rows[0].name, "lone");

        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut draft = draft_on(&sheet, &[]);
        let texts = settled(&ctx, &sheet, &mut draft);
        assert!(!painted(&texts, "Solo"), "{texts:?}");
        let lone = position_of(&texts, "Lone").expect("the lone row");
        let electrical = position_of(&texts, "Electrical").expect("the headed group");
        assert!(lone.y < electrical.y, "the lone row leads: {texts:?}");
    }

    /// A transistor bound to a model that reads only a few instance
    /// parameters still offers the binding itself: the Model row is the
    /// choice of model, not a parameter the model reads, so the dialog can
    /// set it as the inspector does.
    #[test]
    fn a_model_reading_few_parameters_leaves_the_model_row_in_the_form() {
        let (sheet, mut draft) = opened(ComponentType::Nmos);
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let reads: &[&str] = &["w", "l", "m"];
        for _ in 0..2 {
            drop(form_frame_reading(
                &ctx,
                &sheet,
                &mut draft,
                true,
                Vec::new(),
                Some(reads),
            ));
        }
        let texts = texts(form_frame_reading(
            &ctx,
            &sheet,
            &mut draft,
            true,
            Vec::new(),
            Some(reads),
        ));
        assert!(painted(&texts, "Model"), "{texts:?}");
    }

    /// A resistor's form opens on its resistance, unheaded, before the model
    /// and the noise switch; the rest of its electrical rows keep their
    /// heading after them.
    #[test]
    fn the_parts_own_value_leads_the_form_before_the_lone_rows() {
        let texts = painted_texts(ComponentType::Resistor, |_| {});
        let at = |wanted: &str| {
            position_of(&texts, wanted).unwrap_or_else(|| panic!("{wanted}: {texts:?}"))
        };
        let resistance = at("Resistance");
        let model = at("Resistor model");
        let electrical = at("Electrical");
        assert!(resistance.y < model.y, "{texts:?}");
        assert!(model.y < electrical.y, "{texts:?}");
        assert!(at("Multiplier").y > electrical.y, "{texts:?}");
    }

    /// A group a part rarely sets is shut while the draft sets none of it,
    /// saying how many rows it holds, and open once one of them is set.
    #[test]
    fn a_rarely_set_group_is_shut_until_one_of_its_rows_is_set() {
        let sheet = grouped_sheet();
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut draft = draft_on(&sheet, &[]);
        let texts = settled(&ctx, &sheet, &mut draft);
        assert!(painted(&texts, "Parasitics"), "{texts:?}");
        assert!(painted(&texts, "2"), "the shut group counts its rows");
        assert!(!painted(&texts, "Series resistance"), "{texts:?}");
        assert!(painted(&texts, "Alpha"), "a common group is open");

        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut draft = draft_on(&sheet, &[("rs", "10")]);
        let texts = settled(&ctx, &sheet, &mut draft);
        assert!(painted(&texts, "Series resistance"), "{texts:?}");
        assert!(painted(&texts, "Parallel capacitance"), "{texts:?}");
    }

    /// A press on a group's band shuts it, and the group stays shut when the
    /// part is opened again: the reader's choice is remembered by the kind of
    /// part and the group, under the key the inspector reads too.
    #[test]
    fn a_shut_group_stays_shut_when_the_part_is_opened_again() {
        let sheet = grouped_sheet();
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut draft = draft_on(&sheet, &[]);
        let texts = settled(&ctx, &sheet, &mut draft);
        let band = position_of(&texts, "Electrical").expect("the band") + vec2(2.0, 4.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: band,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        drop(form_frame(
            &ctx,
            &sheet,
            &mut draft,
            true,
            vec![egui::Event::PointerMoved(band), button(true), button(false)],
        ));
        assert!(!painted(&settled(&ctx, &sheet, &mut draft), "Alpha"));

        let mut reopened = draft_on(&sheet, &[]);
        let texts = settled(&ctx, &sheet, &mut reopened);
        assert!(!painted(&texts, "Alpha"), "still shut: {texts:?}");
        assert_eq!(
            ctx.data_mut(|data| {
                data.get_persisted::<bool>(fold_id(ComponentType::Resistor, "Electrical"))
            }),
            Some(false)
        );
    }
}
