//! Component-property drafts and parameter forms over canonical schemas and values.
//!
//! Document authority, component publication, and external services belong to
//! the host. This draft prepares a validated field delta without mutating a design.

mod context;
mod dialog;
mod evidence;
mod form;
pub use context::{
    ComponentEditorContext, ComponentPropertyDialogResult, SourceFollows, StimulusEditorContext,
};
pub use dialog::{
    ComponentPropertyDialogView, ComponentPropertyServices, render_component_property_dialog,
};
pub use form::{
    DrivenBy, InstanceIdentity, ParametersPane, PropertyBrowseRequest, PropertyForm, PropertyGroup,
    SOURCE_FUNCTION, advanced_fold_id, fold_id, folds_when_unset, function_keyword,
    inspector_label_width, is_identity_category, names_data_file, property_form,
    render_component_parameters, section_band, source_functions,
};

use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_vocabulary::property::{
    DisplayMode, PropertyDefinition, PropertySheet, PropertyType, PropertyValue,
};
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};
use std::collections::{HashMap, HashSet};

use crate::property_values::{editor_source_text, numeric_source_text};
use crate::pwl_editor::PwlEditorState;
use rspice_design::properties::component::{empty_reading, property_value_to_string};
use rspice_design::properties::field_edit::FieldEdit;
use rspice_design::properties::value::formula_result;
use rspice_design::schematic::electronic_load;

/// Editable values and lossless text for one component property sheet.
#[derive(Debug, Clone, Default)]
pub struct ComponentPropertyDraft {
    /// Type of the component being edited
    pub component_type: Option<ComponentType>,

    /// The kind the part has in the design. A source's Function row changes
    /// `component_type` in the draft alone; the part takes it on Apply or OK.
    applied_kind: Option<ComponentType>,

    /// The function the Function row chose this frame, for the host to remap
    /// the draft onto, since only the host holds the new function's sheet.
    function_request: Option<ComponentType>,

    /// Current property values being edited
    pub values: HashMap<String, PropertyValue>,

    /// Last accepted values for modification tracking and partial Apply
    pub original_values: HashMap<String, PropertyValue>,

    /// Set of property names that have been modified
    pub modified: HashSet<String>,

    /// Validation errors by property name
    pub validation_errors: HashMap<String, String>,
    /// The fields among them refused for what the fields hold together.
    conflicts: HashSet<String>,

    /// Lossless text drafts for numeric and expression-capable editors. These
    /// are intentionally separate from typed values so intermediate or
    /// invalid input survives repaint and remains isolated until valid.
    numeric_text_drafts: HashMap<String, String>,
    original_numeric_text_drafts: HashMap<String, String>,
    /// What each field that holds a formula of constants comes to.
    formula_results: HashMap<String, f64>,
    /// Whether `present_numeric_drafts` has already run for this open.
    numeric_drafts_presented: bool,
    numeric_draft_errors: HashMap<String, String>,

    /// Whether to show advanced properties
    pub show_advanced: bool,

    /// How many fields need fixing, in a few words.
    pub global_error: Option<String>,

    /// Host-level cross-field or topology validation failure from the most
    /// recent Apply/OK attempt. It remains visible until the draft changes.
    pub commit_error: Option<String>,

    /// Validated field delta prepared for the host's next atomic component
    /// mutation. Kept private so unvalidated draft values can never be
    /// mistaken for an authorized commit.
    prepared_commit: Vec<FieldEdit>,

    /// PWL editor state (for PWL sources)
    pub pwl_editor: PwlEditorState,

    /// The project's preferred-number series, which a resistor, capacitor or
    /// inductor's value field steps along. The host keeps it current.
    pub standard_series: rspice_vocabulary::quantity::ESeries,

    /// What an empty field shows in its value's place where the host knows
    /// it and the sheet does not, by field name: what a device with no model
    /// runs, for one. The host sets them as it opens the draft.
    pub empty_readings: HashMap<String, String>,

    /// What the host knows of a field's value, by field name: what the file
    /// it names holds, for one. The host keeps them current.
    pub field_notes: HashMap<String, FieldNote>,
}

/// A line under a field that is no error: the value is kept as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldNote {
    pub text: String,
    /// The value cannot be run as it stands, so the field is marked.
    pub marks: bool,
}

impl ComponentPropertyDraft {
    /// Start a clean draft from the host's current component values.
    pub fn reset(
        &mut self,
        component_type: ComponentType,
        sheet: &PropertySheet,
        current_values: HashMap<String, PropertyValue>,
    ) {
        self.component_type = Some(component_type);
        self.applied_kind = Some(component_type);
        self.function_request = None;
        self.values = current_values.clone();
        self.original_values = current_values;
        self.initialize_numeric_text_drafts(sheet);
        self.numeric_drafts_presented = false;
        self.modified.clear();
        self.validation_errors.clear();
        self.conflicts.clear();
        self.global_error = None;
        self.commit_error = None;
        self.prepared_commit.clear();
        self.field_notes.clear();
        self.show_advanced = false;

        self.pwl_editor = if component_type.is_pwl_source() {
            let source = self
                .values
                .get("pwl_data")
                .map(PropertyValue::display_string)
                .unwrap_or_default();
            PwlEditorState::from_string(
                &source,
                if component_type == ComponentType::CurrentSourcePwl {
                    "A"
                } else {
                    "V"
                },
            )
        } else if component_type == ComponentType::ElectronicLoad {
            // Whatever the Function, so choosing PWL shows the points the
            // load holds, else the table's default.
            let source = self
                .values
                .get(electronic_load::PWL_DATA)
                .map(PropertyValue::display_string)
                .unwrap_or_else(|| {
                    electronic_load::field_default(electronic_load::PWL_DATA).to_owned()
                });
            PwlEditorState::from_string(&source, self.load_mode().unit())
        } else {
            PwlEditorState::default()
        };
    }

    /// The mode a load's draft holds: the one chosen, else the default.
    pub fn load_mode(&self) -> electronic_load::LoadMode {
        self.values
            .get(electronic_load::MODE)
            .map(PropertyValue::display_string)
            .and_then(|token| electronic_load::LoadMode::from_token(&token))
            .unwrap_or(electronic_load::LoadMode::Current)
    }

    /// Whether the part edits a table of PWL points: a PWL source, and a
    /// load whose Function is PWL.
    pub fn edits_pwl_table(&self) -> bool {
        match self.component_type {
            Some(kind) if kind.is_pwl_source() => true,
            Some(ComponentType::ElectronicLoad) => {
                self.values
                    .get(electronic_load::FUNCTION)
                    .map(PropertyValue::display_string)
                    .and_then(|token| electronic_load::LoadFunction::from_token(&token))
                    == Some(electronic_load::LoadFunction::Pwl)
            }
            _ => false,
        }
    }

    /// Discard values, invalid text, and any prepared delta when the host closes.
    pub fn clear(&mut self) {
        self.component_type = None;
        self.applied_kind = None;
        self.function_request = None;
        self.values.clear();
        self.original_values.clear();
        self.modified.clear();
        self.validation_errors.clear();
        self.conflicts.clear();
        self.numeric_text_drafts.clear();
        self.formula_results.clear();
        self.original_numeric_text_drafts.clear();
        self.numeric_draft_errors.clear();
        self.global_error = None;
        self.commit_error = None;
        self.prepared_commit.clear();
        self.pwl_editor = PwlEditorState::default();
        self.empty_readings.clear();
        self.field_notes.clear();
    }

    /// Mark only the fields from a partial commit as the new baseline. Draft
    /// fields that failed validation remain modified and visible for repair.
    pub fn mark_fields_applied(&mut self, names: impl IntoIterator<Item = String>) {
        for name in names {
            if let Some(value) = self.values.get(&name).cloned() {
                self.original_values.insert(name.clone(), value);
            }
            self.modified.remove(&name);
            self.validation_errors.remove(&name);
            self.numeric_draft_errors.remove(&name);
            if let Some(text) = self.numeric_text_drafts.get(&name).cloned() {
                self.original_numeric_text_drafts.insert(name.clone(), text);
            }
        }
        // A commit applies the function the draft holds with its fields.
        self.applied_kind = self.component_type;
        self.prepared_commit.clear();
        self.refresh_validation_summary();
    }

    /// Rebase the accepted fields on what the host actually published, including
    /// normalized names and rewritten references. Rejected drafts stay isolated.
    pub fn rebase_applied_values(
        &mut self,
        values: HashMap<String, PropertyValue>,
        sheet: &PropertySheet,
        quantity_policy: QuantityPresentationPolicy,
        number_locale: UiNumberLocale,
    ) {
        self.original_values = values;
        self.values.retain(|name, _| self.modified.contains(name));
        for (name, value) in &self.original_values {
            if !self.modified.contains(name) {
                self.values.insert(name.clone(), value.clone());
            }
        }
        for def in sheet.iter().filter(|def| is_numeric(def)) {
            let text = self
                .original_values
                .get(&def.name)
                .map(|value| editor_source_text(def, value, quantity_policy, number_locale))
                .unwrap_or_default();
            self.original_numeric_text_drafts
                .insert(def.name.clone(), text.clone());
            if !self.modified.contains(&def.name) {
                self.hold_text(&def.name, text);
            }
        }
    }

    /// Show the part that the model the draft names makes, which holds
    /// `values` in the fields of `sheet`. The edits of its other fields were
    /// made to what the part was, so they go; the model stays an edit.
    pub fn show_model(
        &mut self,
        mut values: HashMap<String, PropertyValue>,
        sheet: &PropertySheet,
        quantity_policy: QuantityPresentationPolicy,
        number_locale: UiNumberLocale,
    ) {
        const KEPT: [&str; 3] = ["name", "model", "model_library"];
        for name in KEPT {
            match self.original_values.get(name) {
                Some(value) => values.insert(name.to_owned(), value.clone()),
                None => values.remove(name),
            };
        }
        self.modified.retain(|name| KEPT.contains(&name.as_str()));
        (self.validation_errors).retain(|name, _| KEPT.contains(&name.as_str()));
        self.conflicts.clear();
        self.commit_error = None;
        self.rebase_applied_values(values, sheet, quantity_policy, number_locale);
        self.refresh_validation_summary();
    }

    /// Hold `text` in the field `name`, with what it comes to where it is a
    /// formula of constants.
    fn hold_text(&mut self, name: &str, text: String) {
        match formula_result(&text) {
            Some(value) => self.formula_results.insert(name.to_owned(), value),
            None => self.formula_results.remove(name),
        };
        self.numeric_text_drafts.insert(name.to_owned(), text);
    }

    /// Set a property value.
    ///
    /// Tracks modifications and clears the field's prior validation error.
    /// Emptied again, a field the instance never set is unset, not edited.
    pub fn set_value(&mut self, name: &str, value: PropertyValue) {
        if is_blank(&value) && !self.original_values.contains_key(name) {
            self.values.remove(name);
            self.modified.remove(name);
            self.validation_errors.remove(name);
            self.settle_conflicts();
            self.commit_error = None;
            self.refresh_validation_summary();
            return;
        }
        self.values.insert(name.to_string(), value);
        self.track_modification(name);
        self.validation_errors.remove(name);
        self.settle_conflicts();
        self.commit_error = None;
        self.refresh_validation_summary();
    }

    /// Mark `name` modified while its value or its text differs from what the
    /// part holds.
    ///
    /// A parameter the instance never authored is absent from both maps. That
    /// is the schema default, not an edit.
    fn track_modification(&mut self, name: &str) {
        let same_value = match (self.values.get(name), self.original_values.get(name)) {
            (Some(value), Some(original)) => same_formula(value, original),
            (value, original) => value.is_none() && original.is_none(),
        };
        if same_value && !self.text_differs(name) {
            self.modified.remove(name);
        } else {
            self.modified.insert(name.to_owned());
        }
    }

    /// Whether the text in a number field is not the one it opened with.
    fn text_differs(&self, name: &str) -> bool {
        let text = |texts: &HashMap<String, String>| {
            texts
                .get(name)
                .map(|text| text.trim().to_owned())
                .unwrap_or_default()
        };
        text(&self.numeric_text_drafts) != text(&self.original_numeric_text_drafts)
    }

    /// The fields the draft changes, each with what is typed in it. A field
    /// whose text cannot be read yet stands at the last value it held.
    ///
    /// A part that takes another function starts empty, so every field the
    /// draft holds is one of them.
    pub fn edits(&self) -> Vec<FieldEdit> {
        let whole = self.changes_kind();
        self.values
            .iter()
            .filter(|(name, _)| whole || self.modified.contains(*name))
            .map(|(name, value)| {
                let typed = self
                    .numeric_text_drafts
                    .get(name)
                    .filter(|_| {
                        self.text_differs(name) && !self.numeric_draft_errors.contains_key(name)
                    })
                    .cloned()
                    .unwrap_or_else(|| property_value_to_string(value));
                FieldEdit::new(name, typed)
            })
            .collect()
    }

    /// `part` as the draft's edits find it: one that takes another function
    /// starts with nothing set but its name.
    pub fn edited_from(&self, part: &Component) -> Component {
        let mut part = part.clone();
        if self.changes_kind()
            && let Some(kind) = self.component_type
        {
            part.kind = kind;
            part.value.clear();
            part.params.clear();
            part.symbol_variant = None;
        }
        part
    }

    /// Say `reason` at the field `definition`, refused for what the part's
    /// fields hold together. The fields are read together when Apply is
    /// pressed, and an edit of any may settle it, so the next one takes it
    /// down.
    pub fn refuse_field(&mut self, definition: &PropertyDefinition, reason: String) {
        // The field the footer counts is one the reader can see.
        self.show_advanced |= definition.display_mode == DisplayMode::Advanced;
        self.hold_conflict(definition.name.clone(), reason);
        self.refresh_validation_summary();
    }

    /// Refuse the name the draft gives the instance, for `reason`.
    pub fn refuse_name(&mut self, reason: String) {
        self.validation_errors.insert("name".to_owned(), reason);
        self.refresh_validation_summary();
    }

    fn hold_conflict(&mut self, field: String, reason: String) {
        if let std::collections::hash_map::Entry::Vacant(free) =
            self.validation_errors.entry(field.clone())
        {
            free.insert(reason);
            self.conflicts.insert(field);
        }
    }

    fn settle_conflicts(&mut self) {
        for field in self.conflicts.drain() {
            self.validation_errors.remove(&field);
        }
    }

    /// Write the values a preset's chosen setting fills in, replacing each
    /// field's retained text as well, so the editor shows the filled value.
    pub fn fill_preset(&mut self, values: &[(String, PropertyValue)]) {
        for (name, value) in values {
            let text = match value {
                PropertyValue::Expression(expression) => expression.clone(),
                other => other.display_string(),
            };
            self.numeric_draft_errors.remove(name);
            self.hold_text(name, text);
            self.set_value(name, value.clone());
        }
    }

    /// Return retained source text for a numeric or expression editor.
    pub fn numeric_text_draft(&self, name: &str) -> Option<&str> {
        self.numeric_text_drafts.get(name).map(String::as_str)
    }

    /// What the formula in the field `name` comes to, where it names no
    /// parameter.
    pub fn formula_result(&self, name: &str) -> Option<f64> {
        self.formula_results.get(name).copied()
    }

    /// Publish the latest source text and parse status from one numeric or
    /// expression editor. Invalid source stays dirty without contaminating
    /// typed values.
    pub fn update_numeric_text_draft(
        &mut self,
        name: &str,
        text: String,
        parse_error: Option<String>,
    ) {
        let source_changed = self
            .numeric_text_drafts
            .get(name)
            .is_none_or(|current| current != &text);
        if source_changed {
            self.hold_text(name, text);
            self.settle_conflicts();
        }

        if let Some(error) = parse_error {
            self.numeric_draft_errors
                .insert(name.to_owned(), error.clone());
            self.validation_errors.insert(name.to_owned(), error);
            self.modified.insert(name.to_owned());
        } else {
            self.numeric_draft_errors.remove(name);
            // What Apply refused stands under the field until its text
            // changes; the editor reports its text every frame.
            if source_changed {
                self.validation_errors.remove(name);
            }
            self.track_modification(name);
        }

        if source_changed {
            self.commit_error = None;
        }
        self.refresh_validation_summary();
    }

    /// What `definition`'s field shows in its value's place while empty.
    pub fn empty_reading(&self, definition: &PropertyDefinition) -> String {
        if let Some(reading) = self.empty_readings.get(&definition.name) {
            return reading.clone();
        }
        let names_model = self.values.get("model").is_some_and(|name| !is_blank(name));
        self.component_type.map_or_else(
            || definition.empty_reading(),
            |kind| empty_reading(definition, kind, names_model),
        )
    }

    /// Get the current typed value of a property.
    pub fn get_value(&self, name: &str) -> Option<&PropertyValue> {
        self.values.get(name)
    }

    /// Check if a property has been modified
    pub fn is_modified(&self, name: &str) -> bool {
        self.modified.contains(name)
    }

    /// Check if any properties have been modified
    pub fn has_modifications(&self) -> bool {
        !self.modified.is_empty() || self.changes_kind()
    }

    /// Whether the draft holds a function the part does not have yet.
    pub fn changes_kind(&self) -> bool {
        self.component_type.is_some() && self.component_type != self.applied_kind
    }

    /// Ask the host to give the draft the function `kind`, as a source's
    /// Function row does when a function is chosen.
    pub fn request_function(&mut self, kind: ComponentType) {
        self.function_request = Some(kind);
    }

    /// The function chosen since the host last looked, if any.
    pub fn take_function_request(&mut self) -> Option<ComponentType> {
        self.function_request.take()
    }

    /// Give the draft the function `kind`, whose sheet is `sheet`: `original`
    /// is what the part holds as that function, and `carried` the draft's
    /// values the new function takes, each an edit where it differs. The
    /// part keeps its own kind until the draft is applied, and Cancel leaves
    /// it as it was.
    pub fn change_kind(
        &mut self,
        kind: ComponentType,
        sheet: &PropertySheet,
        original: HashMap<String, PropertyValue>,
        carried: &[(String, PropertyValue)],
    ) {
        let (applied_kind, show_advanced) = (self.applied_kind, self.show_advanced);
        let texts = std::mem::take(&mut self.numeric_text_drafts);
        self.reset(kind, sheet, original);
        self.applied_kind = applied_kind;
        self.show_advanced = show_advanced;
        for (name, value) in carried {
            // A number keeps the text it was shown in.
            if sheet.get(name).is_some_and(|definition| {
                matches!(
                    definition.prop_type,
                    PropertyType::Number | PropertyType::Expression
                )
            }) {
                let text = texts
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| numeric_source_text(value));
                self.hold_text(name, text);
            }
            self.set_value(name, value.clone());
        }
        // What a new source of the type is made with: a multi-tone sine's
        // added tone, so the table shows the tone the line will play.
        for (name, value) in rspice_design::stimulus_library::defaults::created_params(kind) {
            if self
                .get_value(&name)
                .is_none_or(|held| held.display_string().trim().is_empty())
            {
                self.set_value(&name, PropertyValue::String(value));
            }
        }
    }

    /// What a load's contract refuses in `values`, by field: a resistance,
    /// knee, slope or limit at or below zero. Each stands under its field.
    fn load_refusals(values: &HashMap<String, PropertyValue>) -> Vec<(String, String)> {
        use rspice_design::properties::{ContractStrength, load_findings};
        // An expression field holds its text bare; an empty one is unset.
        let text = |field: &str| {
            values
                .get(field)
                .filter(|value| !is_blank(value))
                .map(|value| match value {
                    PropertyValue::Expression(text) => text.trim().to_owned(),
                    other => other.display_string(),
                })
        };
        let number = |field: &str| {
            values.get(field).and_then(|value| {
                value.as_number().or_else(|| {
                    text(field).and_then(|text| {
                        rspice_vocabulary::quantity::parse_engineering_value(&text).ok()
                    })
                })
            })
        };
        let mut findings = Vec::new();
        load_findings(&text, &number, &mut findings);
        findings
            .into_iter()
            .filter(|finding| finding.strength == ContractStrength::Refusal)
            .map(|finding| (finding.field.to_owned(), finding.message))
            .collect()
    }

    /// Mirror the PWL editor's live validity into the parent transaction.
    ///
    /// The point editor retains invalid raw drafts independently of the typed
    /// property map, so the dialog must publish that status after every PWL
    /// interaction rather than waiting for an Apply attempt.
    pub fn sync_pwl_validation_error(&mut self) {
        if !self.edits_pwl_table() {
            // A load's table stops counting once its Function is not PWL.
            if self.component_type == Some(ComponentType::ElectronicLoad)
                && self.validation_errors.remove("pwl_data").is_some()
            {
                self.refresh_validation_summary();
            }
            return;
        }
        if self.pwl_editor.is_valid() {
            self.validation_errors.remove("pwl_data");
        } else {
            self.validation_errors.insert(
                "pwl_data".to_owned(),
                self.pwl_editor
                    .validation_error
                    .clone()
                    .unwrap_or_else(|| "PWL waveform data is invalid".to_owned()),
            );
        }
        self.refresh_validation_summary();
    }

    /// The values the form is laid out for.
    fn form_values(&self) -> form::Values<'_> {
        form::Values {
            now: &self.values,
            opened: &self.original_values,
        }
    }

    /// Put a refused field the form no longer shows back to what the part
    /// holds: another choice has taken its row away, and an error nobody can
    /// see is not one to fix.
    pub fn settle_hidden_fields(&mut self, sheet: &PropertySheet, model_reads: Option<&[&str]>) {
        let hidden: Vec<String> = (self.validation_errors.keys())
            .filter(|name| {
                sheet.get(name).is_some_and(|definition| {
                    // The table of points states its own errors.
                    definition.name != electronic_load::PWL_DATA
                        && !form::row_is_shown(definition, sheet, self.form_values(), model_reads)
                })
            })
            .cloned()
            .collect();
        if hidden.is_empty() {
            return;
        }
        for name in hidden {
            match self.original_values.get(&name).cloned() {
                Some(value) => self.values.insert(name.clone(), value),
                None => self.values.remove(&name),
            };
            if self.numeric_text_drafts.contains_key(&name) {
                let text = self.original_numeric_text_drafts.get(&name).cloned();
                self.hold_text(&name, text.unwrap_or_default());
            }
            self.numeric_draft_errors.remove(&name);
            self.validation_errors.remove(&name);
            self.conflicts.remove(&name);
            self.modified.remove(&name);
        }
        self.refresh_validation_summary();
    }

    /// Whether the draft can be applied: something changed and every field is
    /// valid. An edit applies whole or not at all.
    pub fn can_apply(&self) -> bool {
        self.has_modifications() && self.validation_errors.is_empty()
    }

    /// Validate what the draft changes against the sheet definitions. A
    /// value the part already held blocks no edit of another.
    ///
    /// Returns true if all validations pass.
    pub fn validate_all(&mut self, sheet: &PropertySheet) -> bool {
        self.validate_fields(sheet, false)
    }

    /// [`Self::validate_all`] of every field, those the draft leaves alone
    /// among them.
    pub fn validate_stored(&mut self, sheet: &PropertySheet) -> bool {
        self.validate_fields(sheet, true)
    }

    fn validate_fields(&mut self, sheet: &PropertySheet, stored: bool) -> bool {
        // A part that takes another function starts empty.
        let every = stored || self.changes_kind();
        self.settle_hidden_fields(sheet, None);
        self.validation_errors.clear();
        self.conflicts.clear();
        self.global_error = None;

        for def in sheet.iter() {
            if !(every || self.modified.contains(&def.name))
                || !form::row_is_shown(def, sheet, self.form_values(), None)
            {
                continue;
            }
            let value = self.values.get(&def.name).unwrap_or(&def.default_value);
            if let Err(error) = def
                .validate(value)
                .and_then(|()| validate_property_expression(def, value))
            {
                self.validation_errors.insert(def.name.clone(), error);
            }
        }
        self.validation_errors.extend(
            self.numeric_draft_errors
                .iter()
                .map(|(name, error)| (name.clone(), error.clone())),
        );
        if self.edits_pwl_table() && !self.pwl_editor.is_valid() {
            self.validation_errors.insert(
                "pwl_data".to_owned(),
                self.pwl_editor
                    .validation_error
                    .clone()
                    .unwrap_or_else(|| "PWL waveform data is invalid".to_owned()),
            );
        }
        if self.component_type == Some(ComponentType::ElectronicLoad) {
            let held = if every {
                Vec::new()
            } else {
                Self::load_refusals(&self.original_values)
            };
            for refusal in Self::load_refusals(&self.values) {
                if self.modified.contains(&refusal.0) || !held.contains(&refusal) {
                    self.hold_conflict(refusal.0, refusal.1);
                }
            }
        }
        // An Apply refused over an advanced field opens the section, so the
        // field the footer counts is one the reader can see.
        if sheet.iter().any(|def| {
            def.display_mode == DisplayMode::Advanced
                && self.validation_errors.contains_key(&def.name)
        }) {
            self.show_advanced = true;
        }

        self.refresh_validation_summary();
        self.validation_errors.is_empty()
    }

    /// Validate the draft and prepare its modified fields for the component
    /// bridge. Nothing is prepared unless every field is valid: an edit
    /// applies whole or not at all, and an invalid draft value stays in this
    /// dialog.
    pub fn prepare_commit(&mut self, sheet: &PropertySheet) -> bool {
        self.commit_error = None;
        self.prepared_commit.clear();
        if !self.validate_all(sheet) {
            return false;
        }

        self.prepared_commit = self.edits();
        if self.prepared_commit.is_empty() && !self.changes_kind() {
            self.global_error = Some("No modified properties to apply".to_owned());
            return false;
        }
        true
    }

    /// Transfer the already validated field delta to the component host.
    pub fn take_prepared_commit(&mut self) -> Vec<FieldEdit> {
        std::mem::take(&mut self.prepared_commit)
    }

    /// Re-present the untouched drafts in engineering notation, once, as soon
    /// as a render pass supplies the presentation policy.
    ///
    /// `reset` runs before any policy is in hand, so it seeds the
    /// exact decimal — correct but unreadable for a rise time
    /// (`0.000000001 s`). This cannot run every frame: it would snap a user
    /// who is deliberately typing that exact form back to `1ns` mid-edit.
    pub fn present_numeric_drafts(
        &mut self,
        sheet: &PropertySheet,
        quantity_policy: QuantityPresentationPolicy,
        number_locale: UiNumberLocale,
    ) {
        if self.numeric_drafts_presented {
            return;
        }
        self.numeric_drafts_presented = true;
        let presented = sheet
            .iter()
            .filter(|def| {
                matches!(
                    def.prop_type,
                    PropertyType::Number | PropertyType::Expression
                )
            })
            .filter(|def| {
                // Only re-present a draft nobody has touched. A caller can
                // write a draft between `reset` and the first
                // paint — a retained invalid entry, for instance — and
                // rewriting that would silently discard their edit.
                self.numeric_text_drafts.get(&def.name)
                    == self.original_numeric_text_drafts.get(&def.name)
            })
            // A field the instance does not set stays empty, its default
            // standing in for it.
            .filter_map(|def| {
                let value = self.values.get(&def.name)?;
                Some((
                    def.name.clone(),
                    editor_source_text(def, value, quantity_policy, number_locale),
                ))
            })
            .collect::<Vec<_>>();
        for (name, text) in presented {
            self.hold_text(&name, text.clone());
            self.original_numeric_text_drafts.insert(name, text);
        }
    }

    fn initialize_numeric_text_drafts(&mut self, sheet: &PropertySheet) {
        self.numeric_text_drafts.clear();
        self.formula_results.clear();
        self.original_numeric_text_drafts.clear();
        self.numeric_draft_errors.clear();
        for def in sheet.iter().filter(|def| {
            matches!(
                def.prop_type,
                PropertyType::Number | PropertyType::Expression
            )
        }) {
            // Empty where the instance sets nothing: the field shows its
            // default in that place, and nothing is written unless typed.
            let text = self
                .values
                .get(&def.name)
                .map(numeric_source_text)
                .unwrap_or_default();
            self.hold_text(&def.name, text.clone());
            self.original_numeric_text_drafts
                .insert(def.name.clone(), text);
        }
    }

    fn refresh_validation_summary(&mut self) {
        self.global_error = (!self.validation_errors.is_empty())
            .then(|| fields_need_fixing(self.validation_errors.len()));
    }
}

/// Whether `def`'s field is typed as a number or a formula.
fn is_numeric(def: &PropertyDefinition) -> bool {
    matches!(
        def.prop_type,
        PropertyType::Number | PropertyType::Expression
    )
}

/// Whether `value` is what the part holds, a formula in braces or not.
fn same_formula(value: &PropertyValue, held: &PropertyValue) -> bool {
    let bare = |value: &PropertyValue| match value {
        PropertyValue::Expression(text) => {
            let text = text.trim();
            let inner = text
                .strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'));
            Some(inner.unwrap_or(text).trim().to_owned())
        }
        _ => None,
    };
    value == held || bare(value).is_some_and(|value| Some(value) == bare(held))
}

/// Whether `value` is empty text: a field left empty.
fn is_blank(value: &PropertyValue) -> bool {
    matches!(value, PropertyValue::String(text) | PropertyValue::Expression(text) if text.trim().is_empty())
}

/// The footer line for fields the sheet rejects: what is wrong, counted, in
/// the words a reader would use.
fn fields_need_fixing(invalid: usize) -> String {
    if invalid == 1 {
        "1 field needs fixing".to_owned()
    } else {
        format!("{invalid} fields need fixing")
    }
}

/// Why the field cannot hold the formula it is given, if it cannot. A formula
/// that reaches the draft is one the simulator reads, as the part stores it.
fn validate_property_expression(
    definition: &PropertyDefinition,
    value: &PropertyValue,
) -> Result<(), String> {
    let PropertyValue::Expression(source) = value else {
        return Ok(());
    };
    if !matches!(
        definition.prop_type,
        PropertyType::Number | PropertyType::Expression
    ) {
        return Ok(());
    }
    let trimmed = source.trim();
    if trimmed.is_empty() {
        // Empty is unset, and the default applies, unless a value is required.
        return if definition.required {
            Err(format!("{} expression is empty", definition.display_name))
        } else {
            Ok(())
        };
    }
    rspice_design::properties::value::parse_stored_source(definition, source).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::properties::{PropertyCatalog, component::collect_properties_with_sheet};
    use rspice_design_model::Point;

    fn numeric(value: f64) -> PropertyValue {
        PropertyValue::Number { value, unit: None }
    }

    fn constrained_sheet() -> PropertySheet {
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("gain")
                .with_type(PropertyType::Number)
                .with_default(numeric(1.0))
                .with_range(0.0, 10.0),
        );
        sheet.add(
            PropertyDefinition::new("offset")
                .with_type(PropertyType::Number)
                .with_default(numeric(0.0))
                .with_range(-1.0, 1.0),
        );
        sheet
    }

    fn pwl_sheet() -> PropertySheet {
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("pwl_data")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::String("0 0 1n 1".to_owned()))
                .required(),
        );
        sheet
    }

    fn clean_draft(sheet: &PropertySheet) -> ComponentPropertyDraft {
        let mut values = HashMap::new();
        values.insert("gain".to_owned(), numeric(1.0));
        values.insert("offset".to_owned(), numeric(0.0));
        let mut state = ComponentPropertyDraft::default();
        state.reset(ComponentType::Resistor, sheet, values);
        state
    }

    fn edited_draft(sheet: &PropertySheet) -> ComponentPropertyDraft {
        let mut state = clean_draft(sheet);
        state.set_value("gain", numeric(2.0));
        state.set_value("offset", numeric(3.0));
        state
    }

    #[test]
    fn a_formula_of_constants_states_what_it_comes_to() {
        let mut draft = clean_draft(&constrained_sheet());
        let mut result = |text: &str| {
            draft.update_numeric_text_draft("gain", text.to_owned(), None);
            draft.formula_result("gain")
        };
        for (formula, value) in [("{3*2}", 6.0), ("2*4.7k", 9400.0), ("(1+2)", 3.0)] {
            assert_eq!(result(formula), Some(value), "{formula}");
        }
        for text in ["4.7k", "-1", "{10k}", "{2*rload}", "2*", ""] {
            assert_eq!(result(text), None, "{text}");
        }
    }

    #[test]
    fn choosing_a_preset_fills_its_fields_and_leaves_them_editable() {
        let process = |setting: &str| {
            PropertyValue::enumeration(setting, vec!["Bipolar".to_owned(), "CMOS".to_owned()])
        };
        let expression = |text: &str| PropertyValue::expression(text);
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("PROCESS")
                .with_type(PropertyType::Enum)
                .with_default(process("Bipolar"))
                .with_presets(vec![
                    (
                        "Bipolar".to_owned(),
                        vec![("ROUT".to_owned(), expression("5"))],
                    ),
                    (
                        "CMOS".to_owned(),
                        vec![("ROUT".to_owned(), expression("50"))],
                    ),
                ]),
        );
        sheet.add(
            PropertyDefinition::new("ROUT")
                .with_type(PropertyType::Expression)
                .with_default(expression("5")),
        );
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(ComponentType::CellInstance, &sheet, HashMap::new());

        let cmos = process("CMOS");
        let filled = sheet
            .get("PROCESS")
            .expect("preset")
            .preset_values(&cmos)
            .to_vec();
        draft.set_value("PROCESS", cmos);
        draft.fill_preset(&filled);
        assert_eq!(draft.get_value("ROUT"), Some(&expression("50")));
        assert_eq!(draft.numeric_text_draft("ROUT"), Some("50"));
        assert!(draft.is_modified("ROUT"));

        draft.update_numeric_text_draft("ROUT", "47".to_owned(), None);
        draft.set_value("ROUT", expression("47"));
        assert_eq!(draft.get_value("ROUT"), Some(&expression("47")));
        assert!(draft.validate_all(&sheet));
        assert!(
            sheet
                .get("ROUT")
                .expect("field")
                .preset_values(&expression("50"))
                .is_empty()
        );
    }

    #[test]
    fn a_refused_load_setting_stands_under_its_field_until_an_edit() {
        let registry = PropertyCatalog::new();
        let kind = ComponentType::ElectronicLoad;
        let mut component = Component::new(1, kind, Point::origin());
        component.name = "LOAD1".to_owned();
        component.params = "mode=CR cr=5".to_owned();
        let sheet = registry.get(kind).expect("the load's sheet");
        let values = collect_properties_with_sheet(&component, Some(sheet));
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(kind, sheet, values);
        // The field's editor reports its text on every frame it draws, and a
        // value when that was typed.
        let frame = |draft: &mut ComponentPropertyDraft, text: &str| {
            let typed = draft.numeric_text_draft("cr") != Some(text);
            draft.update_numeric_text_draft("cr", text.to_owned(), None);
            if typed {
                draft.set_value("cr", PropertyValue::Expression(text.to_owned()));
            }
        };

        frame(&mut draft, "0");
        assert!(!draft.prepare_commit(sheet));
        frame(&mut draft, "0");
        assert!(
            draft.validation_errors.contains_key("cr"),
            "the refusal stands while the field is unchanged"
        );
        frame(&mut draft, "5");
        assert!(draft.validation_errors.is_empty(), "an edit takes it down");
    }

    /// The rows a part's form shows, by property.
    fn shown_rows(kind: ComponentType, draft: &ComponentPropertyDraft) -> Vec<String> {
        let registry = PropertyCatalog::new();
        let sheet = registry.get(kind).expect("the part's sheet");
        (sheet.iter())
            .filter(|definition| form::row_is_shown(definition, sheet, draft.form_values(), None))
            .map(|definition| definition.name.clone())
            .collect()
    }

    /// A refused setpoint whose mode is no longer chosen is not on the form
    /// any more: it goes back to what the load holds, and OK stands free.
    #[test]
    fn a_refused_field_another_choice_takes_away_no_longer_blocks_ok() {
        let registry = PropertyCatalog::new();
        let kind = ComponentType::ElectronicLoad;
        let mut component = Component::new(1, kind, Point::origin());
        component.name = "LOAD1".to_owned();
        component.params = "mode=CC cc=2".to_owned();
        let sheet = registry.get(kind).expect("the load's sheet");
        let values = collect_properties_with_sheet(&component, Some(sheet));
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(kind, sheet, values);
        let held = draft.numeric_text_draft("cc").map(str::to_owned);
        draft.update_numeric_text_draft("cc", "abc".to_owned(), Some("Not a number".to_owned()));
        draft.settle_hidden_fields(sheet, None);
        assert!(draft.validation_errors.contains_key("cc"), "it is in view");

        let mode = PropertyValue::String("CR".to_owned());
        draft.set_value(electronic_load::MODE, mode);
        draft.settle_hidden_fields(sheet, None);
        assert!(!shown_rows(kind, &draft).contains(&"cc".to_owned()));
        assert!(draft.validation_errors.is_empty());
        assert_eq!(draft.numeric_text_draft("cc").map(str::to_owned), held);
        assert!(draft.prepare_commit(sheet), "{:?}", draft.validation_errors);
        assert_eq!(
            draft.take_prepared_commit(),
            [FieldEdit::new(electronic_load::MODE, "CR")]
        );
    }

    /// A length or a width the netlist writes is on the form with or without
    /// a model, so it can be removed, and its row stays while it is retyped.
    #[test]
    fn a_size_a_passive_still_sets_is_shown_without_a_model() {
        let registry = PropertyCatalog::new();
        for kind in [ComponentType::Resistor, ComponentType::Capacitor] {
            let sheet = registry.get(kind).expect("the passive's sheet");
            let opened = |params: &str| {
                let mut component = Component::new(1, kind, Point::origin());
                component.value = "1n".to_owned();
                component.params = params.to_owned();
                let values = collect_properties_with_sheet(&component, Some(sheet));
                let mut draft = ComponentPropertyDraft::default();
                draft.reset(kind, sheet, values);
                draft
            };
            let sizes = |draft: &ComponentPropertyDraft| {
                let mut rows = shown_rows(kind, draft);
                rows.retain(|row| row == "l" || row == "w");
                rows.sort();
                rows
            };
            assert!(sizes(&opened("")).is_empty());
            let mut draft = opened("l=10u w=1u");
            assert_eq!(sizes(&draft), ["l", "w"]);
            draft.update_numeric_text_draft("l", String::new(), None);
            draft.set_value("l", PropertyValue::Expression(String::new()));
            assert_eq!(sizes(&draft), ["l", "w"], "it went from under the typing");
            assert!(draft.prepare_commit(sheet));
            assert_eq!(draft.take_prepared_commit(), [FieldEdit::new("l", "")]);
        }
    }

    /// A transistor is as wide and as long as it is: a power device is
    /// metres wide, and only a size that is not above zero is refused. A
    /// value the part already held, however wrong, blocks no other edit.
    #[test]
    fn a_wide_transistor_is_taken_and_an_untouched_value_blocks_nothing() {
        let registry = PropertyCatalog::new();
        let kind = ComponentType::Nmos;
        let sheet = registry.get(kind).expect("the transistor's sheet");
        let opened = |params: &str| {
            let mut component = Component::new(1, kind, Point::origin());
            component.params = params.to_owned();
            let values = collect_properties_with_sheet(&component, Some(sheet));
            let mut draft = ComponentPropertyDraft::default();
            draft.reset(kind, sheet, values);
            draft
        };
        for (field, text, taken) in [
            ("w", "10m", true),
            ("w", "1.4", true),
            ("l", "0.5n", true),
            ("w", "0", false),
            ("l", "-1u", false),
        ] {
            let mut draft = opened("w=1u l=180n");
            draft.set_value(field, PropertyValue::Expression(text.to_owned()));
            assert_eq!(draft.prepare_commit(sheet), taken, "{field}={text}");
        }
        let mut draft = opened("w=0 l=180n");
        draft.set_value("l", PropertyValue::Expression("1u".to_owned()));
        assert!(draft.prepare_commit(sheet), "{:?}", draft.validation_errors);
        assert!(!draft.validate_stored(sheet), "its own check still says it");
        assert!(draft.validation_errors.contains_key("w"));
    }

    /// The passives take what the engine and the other simulators take: a
    /// resistance below zero, and no ceiling on any of them.
    #[test]
    fn a_passive_takes_a_negative_resistance_and_has_no_ceiling() {
        let registry = PropertyCatalog::new();
        for (kind, field, text) in [
            (ComponentType::Resistor, "r", "-50"),
            (ComponentType::Resistor, "r", "1e16"),
            (ComponentType::Capacitor, "c", "3k"),
            (ComponentType::Inductor, "l", "2Meg"),
            (ComponentType::VoltageSource, "cpar", "10m"),
        ] {
            let sheet = registry.get(kind).expect("the part's sheet");
            let mut draft = ComponentPropertyDraft::default();
            draft.reset(kind, sheet, HashMap::new());
            draft.set_value(field, PropertyValue::Expression(text.to_owned()));
            draft.validate_all(sheet);
            assert!(
                draft.validation_errors.is_empty(),
                "{field}={text}: {:?}",
                draft.validation_errors
            );
        }
    }

    #[test]
    fn a_missing_resistance_is_said_at_its_field_until_a_model_is_named() {
        let registry = PropertyCatalog::new();
        let kind = ComponentType::Resistor;
        let mut component = Component::new(1, kind, Point::origin());
        component.value = "1k".to_owned();
        let sheet = registry.get(kind).expect("the resistor's sheet");
        let values = collect_properties_with_sheet(&component, Some(sheet));
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(kind, sheet, values);
        let resistance = sheet.get("r").expect("its resistance");
        draft.update_numeric_text_draft("r", String::new(), None);
        draft.set_value("r", PropertyValue::Expression(String::new()));
        assert_eq!(draft.empty_reading(resistance), "");

        draft.refuse_field(resistance, "Resistance is required.".to_owned());
        assert!(draft.validation_errors.contains_key("r"));
        draft.set_value("model", PropertyValue::String("RMOD".to_owned()));
        assert!(draft.validation_errors.is_empty());
        assert_eq!(draft.empty_reading(resistance), "from the model");
    }

    #[test]
    fn a_partly_invalid_draft_prepares_nothing() {
        let sheet = constrained_sheet();
        let mut state = edited_draft(&sheet);

        assert!(!state.prepare_commit(&sheet));
        assert!(state.take_prepared_commit().is_empty());
        assert!(state.validation_errors.contains_key("offset"));
        assert!(state.is_modified("gain"));
    }

    #[test]
    fn new_pwl_component_opens_on_registry_default_as_a_clean_valid_transaction() {
        let registry = PropertyCatalog::new();
        let component = Component::new(9, ComponentType::VoltageSourcePwl, Point::origin());
        let sheet = registry.get(ComponentType::VoltageSourcePwl).unwrap();
        let values = collect_properties_with_sheet(&component, Some(sheet));
        let mut state = ComponentPropertyDraft::default();

        state.reset(component.kind, sheet, values);
        state.sync_pwl_validation_error();

        assert_eq!(
            state.get_value("pwl_data"),
            Some(&PropertyValue::String("0 0 1u 1 2u 0".to_owned()))
        );
        assert!(state.pwl_editor.is_valid());
        assert!(state.validation_errors.is_empty());
        assert!(!state.has_modifications());
    }

    #[test]
    fn explicitly_authored_empty_pwl_transaction_is_invalid() {
        let sheet = pwl_sheet();
        let mut values = HashMap::new();
        values.insert("pwl_data".to_owned(), PropertyValue::String(String::new()));
        let mut state = ComponentPropertyDraft::default();

        state.reset(ComponentType::VoltageSourcePwl, &sheet, values);
        state.sync_pwl_validation_error();

        assert_eq!(state.pwl_editor.text(), "");
        assert!(state.validation_errors.contains_key("pwl_data"));
        assert!(!state.pwl_editor.is_valid());
    }

    #[test]
    fn live_pwl_validation_blocks_apply_and_repair_clears_parent_error() {
        let sheet = pwl_sheet();
        let mut values = HashMap::new();
        values.insert(
            "pwl_data".to_owned(),
            PropertyValue::String("0 0 1n 1".to_owned()),
        );
        let mut state = ComponentPropertyDraft::default();
        state.reset(ComponentType::VoltageSourcePwl, &sheet, values);

        state.pwl_editor.commit_cell(3, "1e");
        assert!(!state.pwl_editor.is_valid());
        state.set_value(
            "pwl_data",
            PropertyValue::String(state.pwl_editor.to_string()),
        );
        state.sync_pwl_validation_error();
        assert!(state.validation_errors.contains_key("pwl_data"));
        assert!(!state.can_apply());

        state.pwl_editor.commit_cell(3, "2");
        assert!(state.pwl_editor.is_valid());
        state.set_value(
            "pwl_data",
            PropertyValue::String(state.pwl_editor.to_string()),
        );
        state.sync_pwl_validation_error();
        assert!(!state.validation_errors.contains_key("pwl_data"));
        assert!(state.can_apply());
    }

    #[test]
    fn invalid_numeric_source_is_retained_until_repaired() {
        let sheet = constrained_sheet();
        let mut state = clean_draft(&sheet);

        state.update_numeric_text_draft(
            "gain",
            "1e".to_owned(),
            Some("'1e' is not a number.".to_owned()),
        );

        assert_eq!(state.numeric_text_draft("gain"), Some("1e"));
        assert_eq!(state.get_value("gain"), Some(&numeric(1.0)));
        assert!(state.is_modified("gain"));
        assert!(!state.can_apply());
        assert!(!state.prepare_commit(&sheet));
        assert_eq!(state.numeric_text_draft("gain"), Some("1e"));
        assert!(state.validation_errors.contains_key("gain"));

        state.update_numeric_text_draft("gain", "2".to_owned(), None);
        state.set_value("gain", numeric(2.0));
        assert!(state.prepare_commit(&sheet));
        assert_eq!(state.take_prepared_commit(), [FieldEdit::new("gain", "2")]);
    }

    /// Renaming a source writes its name alone, and one level typed in it
    /// that level: its times keep the text they were given.
    #[test]
    fn a_commit_writes_only_the_edited_fields() {
        let registry = PropertyCatalog::new();
        let kind = ComponentType::VoltageSourcePulse;
        let sheet = registry.get(kind).unwrap();
        let mut source = Component::new(3, kind, Point::origin()).with_name_value("V1", "0");
        source.params = "v2=3.3 td=10n tr=1n tf=1n pw=5u per=10u".to_owned();
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            kind,
            sheet,
            collect_properties_with_sheet(&source, Some(sheet)),
        );
        draft.set_value("name", PropertyValue::String("V2".to_owned()));
        assert!(draft.prepare_commit(sheet));
        assert_eq!(draft.take_prepared_commit(), [FieldEdit::new("name", "V2")]);
    }

    /// What an imported part holds is the simulator's to read: a time written
    /// as a formula, a call of one of the design's own functions and a bare
    /// `10M` hold back no edit of another field.
    #[test]
    fn what_an_imported_part_holds_is_no_error() {
        let registry = PropertyCatalog::new();
        for (kind, value, params) in [
            (ComponentType::VoltageSourcePulse, "0", "td={2*10n} per=10u"),
            (ComponentType::Resistor, "{rt(0.1)}", ""),
            (ComponentType::Resistor, "10M", ""),
        ] {
            let sheet = registry.get(kind).unwrap();
            let mut part = Component::new(3, kind, Point::origin()).with_name_value("X1", value);
            part.params = params.to_owned();
            let mut draft = ComponentPropertyDraft::default();
            draft.reset(
                kind,
                sheet,
                collect_properties_with_sheet(&part, Some(sheet)),
            );
            assert!(draft.validation_errors.is_empty(), "{value} {params}");
            assert!(!draft.has_modifications(), "{value} {params}");
            draft.set_value("name", PropertyValue::String("X2".to_owned()));
            assert!(draft.prepare_commit(sheet), "{value} {params}");
            assert_eq!(draft.take_prepared_commit(), [FieldEdit::new("name", "X2")]);
        }
    }

    /// One invalid field holds back the valid one beside it, and the invalid
    /// text stays in its field until the draft is reset.
    #[test]
    fn an_invalid_numeric_source_holds_back_the_whole_edit_until_reset() {
        let sheet = constrained_sheet();
        let mut state = clean_draft(&sheet);
        state.update_numeric_text_draft("gain", "2".to_owned(), None);
        state.set_value("gain", numeric(2.0));
        state.update_numeric_text_draft(
            "offset",
            "-".to_owned(),
            Some("'-' is not a number.".to_owned()),
        );

        assert!(!state.can_apply());
        assert!(!state.prepare_commit(&sheet));
        assert!(state.take_prepared_commit().is_empty());
        assert_eq!(state.numeric_text_draft("offset"), Some("-"));
        assert!(state.is_modified("gain"));
        assert!(state.is_modified("offset"));

        state.reset(
            ComponentType::Resistor,
            &sheet,
            state.original_values.clone(),
        );
        assert_eq!(state.numeric_text_draft("gain"), Some("1"));
        assert_eq!(state.numeric_text_draft("offset"), Some("0"));
        assert!(!state.has_modifications());
    }

    /// An Apply refused over an advanced field opens the advanced section, so
    /// the field the footer counts is on screen.
    #[test]
    fn a_refused_advanced_field_opens_the_advanced_section() {
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("gain")
                .with_type(PropertyType::Number)
                .with_default(numeric(1.0))
                .with_range(0.0, 10.0)
                .advanced(),
        );
        let mut state = clean_draft(&sheet);
        assert!(!state.show_advanced);

        state.set_value("gain", numeric(20.0));
        assert!(!state.prepare_commit(&sheet));
        assert!(state.validation_errors.contains_key("gain"));
        assert!(state.show_advanced);
    }

    #[test]
    fn expression_drafts_are_syntax_checked_before_publication() {
        let definition = PropertyDefinition::new("value")
            .with_display_name("Value")
            .with_type(PropertyType::Expression)
            .with_default(PropertyValue::expression("gain"))
            .required();
        assert!(
            validate_property_expression(
                &definition,
                &PropertyValue::Expression("gain +".to_owned())
            )
            .is_err()
        );
        assert!(
            validate_property_expression(
                &definition,
                &PropertyValue::Expression("gain * 2".to_owned())
            )
            .is_ok()
        );

        let optional = PropertyDefinition::new("leakage")
            .with_type(PropertyType::Expression)
            .with_default(PropertyValue::expression(""));
        assert!(validate_property_expression(&optional, &PropertyValue::expression("")).is_ok());
    }

    /// A bare phase is in the degrees its well states; a phase is still held
    /// to its range and to an angle's units.
    #[test]
    fn real_registry_phase_expression_reads_degrees_and_holds_its_range() {
        let registry = PropertyCatalog::new();
        let phase = registry
            .get(ComponentType::VoltageSource)
            .and_then(|sheet| sheet.get("acphase"))
            .expect("voltage-source AC phase definition");

        assert!(validate_property_expression(phase, &PropertyValue::expression("90")).is_ok());
        assert!(validate_property_expression(phase, &PropertyValue::expression("400")).is_err());
        assert!(validate_property_expression(phase, &PropertyValue::expression("90 V")).is_err());
        assert!(
            validate_property_expression(phase, &PropertyValue::expression("400 deg")).is_err()
        );
        // The form reads a typed unit before the draft validates the
        // stored card word. An extra token in a stored value is invalid.
        let typed = |text| {
            rspice_design::properties::value::read_number_source(
                phase,
                text,
                Default::default(),
                Default::default(),
            )
        };
        assert!(typed("400 deg").is_err());
        assert!(typed("90 V").is_err());
        let source = typed("90 deg").expect("valid phase in the stated unit");
        let word = rspice_design::properties::value::stored_number_text(phase, "90 deg", &source);
        assert_eq!(
            rspice_design::properties::value::constant_value(&word),
            Some(90.0)
        );
        assert!(validate_property_expression(phase, &PropertyValue::expression(word)).is_ok());
        assert!(validate_property_expression(phase, &PropertyValue::expression("90 deg")).is_err());
        assert!(
            validate_property_expression(phase, &PropertyValue::expression("phase_parameter"))
                .is_ok()
        );
    }

    #[test]
    fn expression_capable_fields_initialize_a_lossless_retained_draft() {
        let registry = PropertyCatalog::new();
        let sheet = registry.get(ComponentType::VoltageSource).unwrap();
        let stored = 89.123_456_789_012_3;
        let values = HashMap::from([("acphase".to_owned(), PropertyValue::number(stored))]);
        let component = Component::new(12, ComponentType::VoltageSource, Point::origin());
        let mut state = ComponentPropertyDraft::default();

        state.reset(component.kind, sheet, values);

        let expected = stored.to_string();
        assert_eq!(state.numeric_text_draft("acphase"), Some(expected.as_str()));
    }

    /// A bare transistor's form opens with its unset fields empty, what each
    /// runs as standing in for it; a field typed and
    /// emptied again is unset, not an edit, and an authored value emptied is
    /// an edit that unsets it.
    #[test]
    fn an_unset_field_opens_empty_and_emptied_is_unset() {
        let registry = PropertyCatalog::new();
        let sheet = registry.get(ComponentType::Nmos).unwrap();
        let component =
            Component::new(3, ComponentType::Nmos, Point::origin()).with_name_value("M3", "");
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            component.kind,
            sheet,
            collect_properties_with_sheet(&component, Some(sheet)),
        );

        assert!(draft.get_value("model").is_none());
        draft
            .empty_readings
            .insert("model".to_owned(), "SPICE defaults".to_owned());
        let model = sheet.get("model").expect("a Model field");
        assert_eq!(
            draft.empty_reading(model),
            "SPICE defaults",
            "what the host says the part runs stands in for its empty Model field"
        );
        let width = sheet.get("w").expect("a Width field");
        assert_eq!(draft.empty_reading(width), "from the model");
        assert_eq!(draft.numeric_text_draft("w"), Some(""));
        assert_eq!(draft.numeric_text_draft("m"), Some(""));

        draft.set_value("m", numeric(2.0));
        draft.set_value("m", PropertyValue::Expression(String::new()));
        assert!(!draft.has_modifications(), "typed and emptied is unset");
        assert!(draft.validate_all(sheet));

        let authored = HashMap::from([
            ("name".to_owned(), PropertyValue::String("M3".to_owned())),
            ("m".to_owned(), numeric(2.0)),
        ]);
        draft.reset(component.kind, sheet, authored);
        draft.set_value("m", PropertyValue::Expression(String::new()));
        assert!(draft.prepare_commit(sheet), "emptied, the value is unset");
        assert_eq!(draft.take_prepared_commit(), [FieldEdit::new("m", "")]);
    }
}
