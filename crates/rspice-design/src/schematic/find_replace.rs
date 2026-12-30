//! Find and replace over one schematic document's instance names, net-label
//! names and property values, as Virtuoso's Edit > Search/Replace does. Find
//! also reads what each instance is placed from, bus names and note text, as
//! KiCad's Find reads every field and text item; those are found, never
//! replaced.
//!
//! A find that starts with a field word, `cell:`, `value:` or `label:`,
//! reads each field's whole text instead: `cell:analog/res value:1k` finds
//! the parts placed from that cell with that value, and `label:OUT` the
//! labels named OUT, as Virtuoso's Search matches a property's value. Select
//! same's "Find same in design" writes such a find.
//!
//! The query is compiled once; [`find_in_document`] lists what it would change
//! and a [`Replacement`] of them is exactly those changes, once every new
//! name is proved legal, every instance name still unique and every new value
//! one its field takes. The caller owns the scope (which objects, which documents) and
//! the undo step.

use super::component::{Component, instance_model_name};
use super::component_type::ComponentType;
use super::document::SchematicDocument;
use super::net_label::NetLabel;
use super::port::validate_pin_name;
use super::select_same::PartCell;
use crate::parameters::decode_parameter_value;
use crate::properties::component::{get_primary_property_name, parameter_field};
use crate::properties::field_edit::{FieldEdit, PartEditor, field_text};
use regex::{NoExpand, Regex};
use std::collections::HashMap;

/// How the find text is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptions {
    /// Only where the text stands as a whole word.
    pub whole_word: bool,
    /// Upper and lower case differ.
    pub match_case: bool,
    /// The find text is a regular expression, and the replacement may name
    /// its groups as `$1` or `${name}`.
    pub regex: bool,
}

/// What the query looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindTargets {
    pub instance_names: bool,
    /// Net labels' names and buses' names.
    pub net_labels: bool,
    /// Instances' values, parameters and what they are placed from.
    pub values: bool,
    pub notes: bool,
}

impl Default for FindTargets {
    fn default() -> Self {
        Self {
            instance_names: true,
            net_labels: true,
            values: true,
            notes: true,
        }
    }
}

/// A compiled find and replace.
#[derive(Debug, Clone)]
pub struct FindQuery {
    pattern: Regex,
    replacement: String,
    expand_groups: bool,
    targets: FindTargets,
    /// The fields a find of field words names, each with the pattern its
    /// whole text must match, in the order they were typed; empty for a
    /// find of plain text.
    fields: Vec<(FieldWord, Regex)>,
}

/// A field a find can name by a word before a colon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldWord {
    /// What a part is placed from: `library/cell`, the cell alone, or a
    /// built-in part's name.
    Cell,
    /// A part's value.
    Value,
    /// A net label's name.
    Label,
}

impl FieldWord {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Cell, "cell:"),
        (Self::Value, "value:"),
        (Self::Label, "label:"),
    ];

    /// The word that starts `text`, with its length.
    fn starting(text: &str) -> Option<(Self, usize)> {
        Self::ALL.into_iter().find_map(|(field, word)| {
            text.get(..word.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(word))
                .then_some((field, word.len()))
        })
    }
}

/// The text a match lives in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum FindField {
    InstanceName,
    NetLabel,
    /// The name of one of the cell's pins, which its net has too.
    Pin,
    Value,
    /// The value of the named instance parameter.
    Parameter(String),
    /// What the instance is placed from: the cell it places, the model card
    /// or module its instance line names, or the built-in code model.
    Master,
    /// A declared bus's name.
    Bus,
    /// A line of a note's text.
    Note,
}

impl FindField {
    /// How a row names the field: what a reader would call it.
    pub fn label(&self) -> String {
        match self {
            Self::InstanceName => "name".to_owned(),
            Self::NetLabel => "label".to_owned(),
            Self::Pin => "pin".to_owned(),
            Self::Value => "value".to_owned(),
            Self::Parameter(name) => name.clone(),
            Self::Master => "cell or model".to_owned(),
            Self::Bus => "bus".to_owned(),
            Self::Note => "note".to_owned(),
        }
    }

    /// Whether Replace can change the text: a master is the library's, and
    /// a bus or a note is renamed or edited where it is drawn.
    pub const fn replaceable(&self) -> bool {
        !matches!(self, Self::Master | Self::Bus | Self::Note)
    }
}

/// One text the replacement changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    /// The instance or net label that owns the text.
    pub object_id: u64,
    pub field: FindField,
    /// The instance's or the label's name, for the reader.
    pub owner: String,
    pub before: String,
    pub after: String,
}

impl FindQuery {
    /// Compile `find` under `options`. An empty find text, or a pattern that
    /// does not compile, is refused with the reason. A find that starts with
    /// a field word matches each named field's whole text.
    pub fn new(
        find: &str,
        replacement: &str,
        options: FindOptions,
        targets: FindTargets,
    ) -> Result<Self, String> {
        if find.is_empty() {
            return Err("Enter the text to find.".to_owned());
        }
        let mut fields = Vec::new();
        for (field, text) in field_words(find) {
            let text = text.trim();
            if text.is_empty() {
                return Err("Enter the text after each field word.".to_owned());
            }
            let body = if options.regex {
                text.to_owned()
            } else {
                regex::escape(text)
            };
            fields.push((field, compile(&format!("^(?:{body})$"), options)?));
        }
        let pattern = match fields.last() {
            Some((_, pattern)) => pattern.clone(),
            None => {
                let body = if options.regex {
                    find.to_owned()
                } else {
                    regex::escape(find)
                };
                let body = if options.whole_word {
                    format!(r"\b(?:{body})\b")
                } else {
                    body
                };
                compile(&body, options)?
            }
        };
        Ok(Self {
            pattern,
            replacement: replacement.to_owned(),
            expand_groups: options.regex,
            targets,
            fields,
        })
    }

    /// Whether a find of plain text matches `text`. A find of field words
    /// names the only texts it is for, and `text` is none of them.
    pub fn finds(&self, text: &str) -> bool {
        self.fields.is_empty() && self.pattern.is_match(text)
    }

    /// `text` with every match replaced, if anything matched.
    pub fn replace(&self, text: &str) -> Option<String> {
        if !self.pattern.is_match(text) {
            return None;
        }
        let replaced = if self.expand_groups {
            self.pattern.replace_all(text, self.replacement.as_str())
        } else {
            self.pattern
                .replace_all(text, NoExpand(self.replacement.as_str()))
        };
        Some(replaced.into_owned())
    }

    pub fn targets(&self) -> FindTargets {
        self.targets
    }
}

/// `body` as the pattern a find matches with, without regard to case unless
/// `options` asks for it; or why it cannot be one.
fn compile(body: &str, options: FindOptions) -> Result<Regex, String> {
    let body = if options.match_case {
        body.to_owned()
    } else {
        format!("(?i:{body})")
    };
    Regex::new(&body).map_err(|error| match error {
        regex::Error::Syntax(detail) => format!(
            "The pattern does not read as a regular expression: {}",
            detail
                .lines()
                .last()
                .unwrap_or_default()
                .trim()
                .trim_start_matches("error: ")
        ),
        other => format!("The pattern cannot be used: {other}"),
    })
}

/// The field words of `find` and the text after each, which runs to the
/// next word; nothing when `find` does not start with one, which makes it a
/// find of plain text. A word counts where it starts the find or follows a
/// space, so a value may hold spaces of its own.
fn field_words(find: &str) -> Vec<(FieldWord, &str)> {
    let find = find.trim_start();
    if FieldWord::starting(find).is_none() {
        return Vec::new();
    }
    let mut starts: Vec<(usize, FieldWord, usize)> = Vec::new();
    for (at, _) in find.char_indices() {
        let starts_a_word = at == 0 || find[..at].ends_with(char::is_whitespace);
        if let Some((field, length)) = FieldWord::starting(&find[at..]).filter(|_| starts_a_word) {
            starts.push((at, field, length));
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, &(at, field, length))| {
            let end = starts.get(index + 1).map_or(find.len(), |next| next.0);
            (field, &find[at + length..end])
        })
        .collect()
}

/// Every text `query` matches in `document`, among the objects `include`
/// admits, in document order.
pub fn find_in_document(
    document: &SchematicDocument,
    query: &FindQuery,
    include: impl Fn(u64) -> bool,
) -> Vec<FindMatch> {
    if !query.fields.is_empty() {
        return find_fields(document, query, include);
    }
    let mut matches = Vec::new();
    let targets = query.targets;
    for component in document
        .components
        .iter()
        .filter(|component| include(component.id))
    {
        let mut push = |field: FindField, before: &str| {
            if let Some(after) = query.replace(before) {
                matches.push(FindMatch {
                    object_id: component.id,
                    field,
                    owner: component.reader_name().to_owned(),
                    before: before.to_owned(),
                    after,
                });
            }
        };
        if targets.instance_names {
            push(FindField::InstanceName, &component.name);
        }
        if targets.values {
            push(value_field(component), &component.value);
            for (name, value) in parameters(&component.params) {
                push(FindField::Parameter(name.to_owned()), &value);
            }
            // One hit for the instance however many of its master's names
            // match, so stepping through the hits shows it once.
            if let Some(master) = masters(component)
                .into_iter()
                .find(|master| query.pattern.is_match(master))
            {
                push(FindField::Master, &master);
            }
        }
    }
    let mut push = |object_id: u64, field: FindField, owner: &str, before: &str| {
        if let Some(after) = query.replace(before) {
            matches.push(FindMatch {
                object_id,
                field,
                owner: owner.to_owned(),
                before: before.to_owned(),
                after,
            });
        }
    };
    if targets.net_labels {
        for label in document.net_labels.iter().filter(|label| include(label.id)) {
            push(label.id, FindField::NetLabel, &label.name, &label.name);
        }
        for bus in document.buses.iter().filter(|bus| include(bus.id)) {
            if let Some(declaration) = &bus.declaration {
                push(bus.id, FindField::Bus, &declaration.name, &declaration.name);
            }
        }
    }
    if targets.notes {
        for note in document.design_notes.iter().filter(|note| include(note.id)) {
            // The note's first line that matches: a row reads one line.
            if let Some(line) = note
                .text
                .lines()
                .map(str::trim)
                .find(|line| query.pattern.is_match(line))
            {
                push(note.id, FindField::Note, line, line);
            }
        }
    }
    matches
}

/// What a find of field words matches: each part whose named fields all
/// read as asked, or each label whose name does. A hit is the last field
/// named, so Replace after `cell:analog/res value:1k` changes those parts'
/// values.
fn find_fields(
    document: &SchematicDocument,
    query: &FindQuery,
    include: impl Fn(u64) -> bool,
) -> Vec<FindMatch> {
    let fields = &query.fields;
    let Some(&(last, _)) = fields.last() else {
        return Vec::new();
    };
    let found = |object_id: u64, field: FindField, owner: &str, before: &str| FindMatch {
        object_id,
        field,
        owner: owner.to_owned(),
        before: before.to_owned(),
        after: query.replace(before).unwrap_or_else(|| before.to_owned()),
    };
    if fields.iter().all(|(field, _)| *field == FieldWord::Label) {
        if !query.targets.net_labels {
            return Vec::new();
        }
        return document
            .net_labels
            .iter()
            .filter(|label| include(label.id))
            .filter(|label| {
                fields
                    .iter()
                    .all(|(_, pattern)| pattern.is_match(&label.name))
            })
            .map(|label| found(label.id, FindField::NetLabel, &label.name, &label.name))
            .collect();
    }
    if !query.targets.values || fields.iter().any(|(field, _)| *field == FieldWord::Label) {
        return Vec::new();
    }
    document
        .components
        .iter()
        .filter(|component| include(component.id))
        .filter(|component| {
            fields.iter().all(|(field, pattern)| match field {
                FieldWord::Cell => cell_names(component)
                    .iter()
                    .any(|name| pattern.is_match(name)),
                FieldWord::Value => pattern.is_match(&component.value),
                FieldWord::Label => false,
            })
        })
        .map(|component| match last {
            FieldWord::Value => found(
                component.id,
                value_field(component),
                component.reader_name(),
                &component.value,
            ),
            FieldWord::Cell | FieldWord::Label => found(
                component.id,
                FindField::Master,
                component.reader_name(),
                &PartCell::of(component).name(),
            ),
        })
        .collect()
}

/// What the text a part keeps as its value is: a pin keeps its name there.
fn value_field(component: &Component) -> FindField {
    if component.kind == ComponentType::Port {
        FindField::Pin
    } else {
        FindField::Value
    }
}

/// What a part's cell is called: `library/cell` and the cell alone, or a
/// built-in part's name.
fn cell_names(component: &Component) -> Vec<String> {
    match component.library_cell.as_ref() {
        Some(binding) => vec![
            format!("{}/{}", binding.library, binding.cell),
            binding.cell.clone(),
        ],
        None => vec![component.kind_name().into_owned()],
    }
}

/// What `component` is placed from, by every name a reader may know it by:
/// the cell it places, the model card or module its symbol letters, and the
/// functional part it binds. Empty for a primitive,
/// whose model is its value or a parameter.
fn masters(component: &Component) -> Vec<String> {
    let Some(binding) = component.library_cell.as_ref() else {
        return Vec::new();
    };
    let mut names = vec![binding.cell.clone()];
    names.extend(instance_model_name(component));
    names.extend(
        binding
            .builtin_functional
            .as_ref()
            .map(|functional| functional.subcircuit.clone()),
    );
    names.retain(|name| !name.trim().is_empty());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// The changes a replacement makes to one drawing, every one proved legal.
#[derive(Debug, Clone, Default)]
pub struct Replacement {
    /// The labels, the pins and the parts that take a new name.
    nets: Vec<FindMatch>,
    pins: Vec<FindMatch>,
    instances: Vec<FindMatch>,
    /// Each part whose values change, as it stands and with them changed.
    parts: Vec<(Component, Component)>,
    /// How many values change.
    values: usize,
}

impl Replacement {
    /// What `matches` makes of `document`, each new value typed into its
    /// part's field by `edit`; or why it cannot: a new name that is not a
    /// legal designator, net name or pin name, two instances or two pins that
    /// would share a name, or a value its field refuses. A match whose text has changed since it
    /// was found is left alone.
    pub fn prepare(
        document: &SchematicDocument,
        matches: &[FindMatch],
        edit: &PartEditor<'_>,
    ) -> Result<Self, String> {
        let mut prepared = Self::default();
        let mut hits: HashMap<u64, Vec<&FindMatch>> = HashMap::new();
        for found in matches {
            match &found.field {
                FindField::NetLabel => {
                    NetLabel::validate_name(&found.after, document.document_policy.net_naming)
                        .map_err(|reason| format!("Net label {}: {reason}.", found.after))?;
                    prepared.nets.push(found.clone());
                }
                FindField::Pin => {
                    validate_pin_name(&found.after, document.document_policy.net_naming).map_err(
                        |reason| format!("Pin {} cannot be renamed: {reason}.", found.before),
                    )?;
                    prepared.pins.push(found.clone());
                }
                FindField::Master | FindField::Bus | FindField::Note => {
                    return Err(format!(
                        "{} {} is found, not replaced.",
                        found.owner,
                        found.field.label()
                    ));
                }
                FindField::Value if found.after.trim().is_empty() => {
                    return Err(format!("{} would be left without a value.", found.owner));
                }
                FindField::InstanceName | FindField::Value | FindField::Parameter(_) => {
                    hits.entry(found.object_id).or_default().push(found);
                }
            }
        }
        prepared.keep_pins_apart(document)?;
        let mut names: Vec<String> = Vec::with_capacity(document.components.len());
        for component in &document.components {
            let mut name = &component.name;
            let mut edits = Vec::new();
            for &found in hits.get(&component.id).into_iter().flatten() {
                let field = match &found.field {
                    FindField::InstanceName => {
                        component
                            .validate_reference_designator(&found.after)
                            .map_err(|error| {
                                format!(
                                    "{} cannot be renamed {}: {error}",
                                    found.before, found.after
                                )
                            })?;
                        name = &found.after;
                        prepared.instances.push(found.clone());
                        continue;
                    }
                    FindField::Parameter(name) => parameter_field(component.kind, name),
                    _ => get_primary_property_name(component.kind),
                };
                if field_text(component, field) == found.before {
                    edits.push(FieldEdit::new(field, &found.after));
                }
            }
            names.push(name.to_ascii_lowercase());
            if !edits.is_empty() {
                let edited = edit(component, &edits)
                    .map_err(|reason| format!("{}: {reason}", component.name))?;
                prepared.values += edits.len();
                prepared.parts.push((component.clone(), edited));
            }
        }
        names.sort_unstable();
        match names
            .windows(2)
            .find(|pair| pair[0] == pair[1] && !pair[0].is_empty())
        {
            Some(pair) => Err(format!(
                "Two instances would both be named {}.",
                pair[0].to_ascii_uppercase()
            )),
            None => Ok(prepared),
        }
    }

    /// Refuse to give two pins one name. Two of one name, one on each of two
    /// sheets, are one pin, and stay it.
    fn keep_pins_apart(&self, document: &SchematicDocument) -> Result<(), String> {
        if self.pins.is_empty() {
            return Ok(());
        }
        let mut named: HashMap<String, &str> = HashMap::new();
        for component in &document.components {
            let Some(pin) = component.port_spec() else {
                continue;
            };
            let renamed = self.pins.iter().find(|pin| pin.object_id == component.id);
            let name = renamed.map_or(pin.name.as_str(), |pin| pin.after.trim());
            let old = component.value.trim();
            if (named.insert(name.to_ascii_lowercase(), old))
                .is_some_and(|other| !other.eq_ignore_ascii_case(old))
            {
                return Err(format!("Two pins would both be named {name}."));
            }
        }
        Ok(())
    }

    /// Whether an instance or a net takes a new name, which what reads it
    /// has to follow.
    pub fn changes_names(&self) -> bool {
        !(self.instances.is_empty() && self.nets.is_empty() && self.pins.is_empty())
    }

    /// The instances that take a new name.
    pub fn renames(&self) -> &[FindMatch] {
        &self.instances
    }

    /// `components` with the values changed, and how many changed. The
    /// instances keep their names, which other parts may refer to. A part
    /// this redraws takes its wires along only when the drawing's own edit
    /// of its parts puts it in place.
    pub fn with_values(&self, components: &[Component]) -> (Vec<Component>, usize) {
        let mut changed = 0;
        let mut components = components.to_vec();
        let parts: HashMap<u64, _> = (self.parts.iter())
            .map(|(expected, edited)| (expected.id, (expected, edited)))
            .collect();
        for component in &mut components {
            if let Some((expected, edited)) = parts.get(&component.id)
                && component == *expected
            {
                (*edited).clone_into(component);
                changed = self.values;
            }
        }
        (components, changed)
    }

    /// Change the net and pin names in `document`. Returns how many changed.
    pub fn rename_nets(&self, document: &mut SchematicDocument) -> usize {
        let mut changed = 0;
        for found in &self.nets {
            if let Some(label) = (document.net_labels.iter_mut())
                .find(|label| label.id == found.object_id && label.name == found.before)
            {
                label.name.clone_from(&found.after);
                changed += 1;
            }
        }
        for found in &self.pins {
            if let Some(pin) = (document.components.iter_mut())
                .find(|part| part.id == found.object_id && part.value == found.before)
            {
                found.after.trim().clone_into(&mut pin.value);
                changed += 1;
            }
        }
        changed
    }
}

/// Each parameter an instance sets, by name, and its value without quotes.
fn parameters(params: &str) -> impl Iterator<Item = (&str, String)> {
    crate::parameters::parameter_entries(params)
        .map_while(Result::ok)
        .filter_map(|entry| Some((entry.key, decode_parameter_value(entry.value?))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    fn resistor(id: u64, name: &str, value: &str, params: &str) -> Component {
        let mut component = Component::new(id, ComponentType::Resistor, Point::origin());
        component.name = name.to_owned();
        component.value = value.to_owned();
        component.params = params.to_owned();
        component
    }

    fn document() -> SchematicDocument {
        SchematicDocument {
            components: vec![
                resistor(1, "R1", "10k", "tc1=1m"),
                resistor(2, "R12", "rload", ""),
            ],
            net_labels: vec![NetLabel::new(3, Point::origin(), "vout_r1")],
            ..SchematicDocument::default()
        }
    }

    fn typed(part: &Component, edits: &[FieldEdit]) -> Result<Component, String> {
        let sheet = crate::properties::PropertyCatalog::shared().get(part.kind);
        crate::properties::field_edit::edited_part(part, sheet, edits, Default::default())
    }

    /// Why `matches` cannot be replaced, if they cannot.
    fn refusal(document: &SchematicDocument, matches: &[FindMatch]) -> Option<String> {
        Replacement::prepare(document, matches, &typed).err()
    }

    fn replace(document: &mut SchematicDocument, matches: &[FindMatch]) -> Result<usize, String> {
        let prepared = Replacement::prepare(document, matches, &typed)?;
        let (components, values) = prepared.with_values(&document.components);
        document.components = components;
        Ok(values + prepared.rename_nets(document))
    }

    fn query(find: &str, replace: &str, options: FindOptions) -> FindQuery {
        FindQuery::new(find, replace, options, FindTargets::default()).expect("query")
    }

    /// A pin's name is found as a pin, and replaced only by what the pin's
    /// own form takes: a netlist reads a space in it as two pins, GND as the
    /// ground, and the name of another pin joins the two.
    #[test]
    fn a_pin_is_renamed_as_a_pin_and_not_as_a_value() {
        let pin = |id: u64, name: &str| {
            let mut pin = Component::new(id, ComponentType::Port, Point::new(id as i32, 0));
            pin.value = name.to_owned();
            pin
        };
        let mut document = SchematicDocument {
            components: vec![pin(1, "IN"), pin(2, "OUT"), pin(3, "IN")],
            ..SchematicDocument::default()
        };
        let hits = |document: &SchematicDocument, find: &str, to: &str| {
            find_in_document(document, &query(find, to, FindOptions::default()), |_| true)
        };
        for find in ["IN", "value:IN"] {
            let found = hits(&document, find, "VIN");
            let fields = found
                .iter()
                .map(|found| (found.object_id, found.field.clone()));
            assert_eq!(
                fields.collect::<Vec<_>>(),
                [(1, FindField::Pin), (3, FindField::Pin)],
                "{find}"
            );
        }
        for (to, why) in [
            ("GND", "ground"),
            ("IN A", "space"),
            ("OUT", "Two pins would both be named OUT."),
        ] {
            let refused = refusal(&document, &hits(&document, "IN", to)).expect(to);
            assert!(refused.contains(why), "{to}: {refused}");
        }
        let renamed = hits(&document, "IN", "VIN");
        assert_eq!(replace(&mut document, &renamed), Ok(2));
        let names = document.components.iter().map(|pin| pin.value.as_str());
        assert_eq!(names.collect::<Vec<_>>(), ["VIN", "OUT", "VIN"]);
    }

    #[test]
    fn field_words_find_parts_by_cell_and_value_and_labels_by_name() {
        let mut document = document();
        document.components.push(resistor(4, "R4", "10K", ""));
        let mut capacitor = Component::new(5, ComponentType::Capacitor, Point::origin());
        capacitor.name = "C1".to_owned();
        capacitor.value = "10k".to_owned();
        document.components.push(capacitor);
        let cell = PartCell::of(&document.components[0]).name().into_owned();
        let hits = |find: &str| {
            find_in_document(
                &document,
                &query(find, "22k", FindOptions::default()),
                |_| true,
            )
            .into_iter()
            .map(|found| (found.object_id, found.field, found.after))
            .collect::<Vec<_>>()
        };

        // The resistors of that value, whatever its case, and a hit on each
        // value, which Replace changes whole.
        assert_eq!(
            hits(&format!("cell:{cell} value:10k")),
            [
                (1, FindField::Value, "22k".to_owned()),
                (4, FindField::Value, "22k".to_owned()),
            ]
        );
        // The cell alone: every resistor, found and not replaced.
        assert_eq!(
            hits(&format!("cell:{cell}"))
                .iter()
                .map(|(id, field, _)| (*id, field.clone()))
                .collect::<Vec<_>>(),
            [
                (1, FindField::Master),
                (2, FindField::Master),
                (4, FindField::Master)
            ]
        );
        // A value alone, of any cell; a field word reads the whole text.
        assert_eq!(
            hits("value:10k")
                .iter()
                .map(|(id, ..)| *id)
                .collect::<Vec<_>>(),
            [1, 4, 5]
        );
        assert_eq!(
            hits("label:VOUT_R1"),
            [(3, FindField::NetLabel, "22k".to_owned())]
        );
        assert!(hits("label:vout").is_empty());
        // Words that cannot both hold of one object find nothing.
        assert!(hits("label:vout_r1 value:10k").is_empty());
        // Text that does not start with a field word is plain text.
        assert_eq!(
            hits("rload value:")
                .iter()
                .map(|(id, ..)| *id)
                .collect::<Vec<_>>(),
            Vec::<u64>::new()
        );
        assert!(
            FindQuery::new(
                "cell: value:1k",
                "",
                FindOptions::default(),
                FindTargets::default()
            )
            .is_err()
        );
    }

    #[test]
    fn plain_text_finds_names_labels_values_and_parameters_without_case() {
        let found = find_in_document(
            &document(),
            &query("r1", "RX", FindOptions::default()),
            |_| true,
        );
        let fields: Vec<_> = found
            .iter()
            .map(|found| (found.object_id, found.after.as_str()))
            .collect();
        assert_eq!(fields, [(1, "RX"), (2, "RX2"), (3, "vout_RX")]);
    }

    #[test]
    fn whole_word_case_and_regex_narrow_the_match() {
        let whole = FindOptions {
            whole_word: true,
            ..FindOptions::default()
        };
        let found = find_in_document(&document(), &query("r1", "RX", whole), |_| true);
        assert_eq!(
            found
                .iter()
                .map(|found| found.object_id)
                .collect::<Vec<_>>(),
            [1]
        );

        let cased = FindOptions {
            match_case: true,
            ..FindOptions::default()
        };
        assert_eq!(
            find_in_document(&document(), &query("r1", "RX", cased), |_| true)
                .iter()
                .map(|found| found.object_id)
                .collect::<Vec<_>>(),
            [3]
        );

        let pattern = FindOptions {
            regex: true,
            ..FindOptions::default()
        };
        let found = find_in_document(&document(), &query(r"^R(\d+)$", "RB$1", pattern), |_| true);
        assert_eq!(
            found
                .iter()
                .map(|found| found.after.as_str())
                .collect::<Vec<_>>(),
            ["RB1", "RB12"]
        );
        let literal = find_in_document(
            &document(),
            &query("10k", "$1", FindOptions::default()),
            |_| true,
        );
        assert_eq!(
            literal[0].after, "$1",
            "a plain replacement is taken literally"
        );
        assert!(FindQuery::new("(", "", pattern, FindTargets::default()).is_err());
        assert!(FindQuery::new("", "x", FindOptions::default(), FindTargets::default()).is_err());
    }

    #[test]
    fn parameter_values_are_replaced_and_names_are_left_alone() {
        let mut document = document();
        let found = find_in_document(
            &document,
            &query("1m", "2m", FindOptions::default()),
            |_| true,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field, FindField::Parameter("tc1".to_owned()));
        assert_eq!(replace(&mut document, &found), Ok(1));
        assert_eq!(document.components[0].params, "tc1=2m");
    }

    /// A new value is held to the field it goes in, on every part it reaches.
    #[test]
    fn a_new_value_is_read_as_the_field_reads_it() {
        let mut document = document();
        let mut inverter = resistor(3, "U1", "10k", "output=\"Open drain\"");
        inverter.kind = ComponentType::CellInstance;
        document.components.push(inverter);
        let found = |document: &SchematicDocument, find: &str, new: &str| {
            find_in_document(document, &query(find, new, FindOptions::default()), |id| {
                id != 3 || find == "drain"
            })
        };
        let code = found(&document, "10k", "4k7");
        assert_eq!(refusal(&document, &code), None);
        assert_eq!(replace(&mut document, &code), Ok(1));
        assert_eq!(document.components[0].value, "4.7k");

        for (typed, stored) in [("1M", "1Meg"), ("1m", "1m")] {
            let mut edited = document.clone();
            let matches = found(&edited, "4.7k", typed);
            assert_eq!(replace(&mut edited, &matches), Ok(1));
            assert_eq!(edited.components[0].value, stored);
        }
        for refused in ["1M+", "10kk", ""] {
            let found = found(&document, "4.7k", refused);
            let reason = refusal(&document, &found).expect("it is refused");
            assert!(reason.starts_with("R1"), "{reason}");
        }

        let setting = found(&document, "drain", "source");
        assert_eq!(setting[0].before, "Open drain");
        assert_eq!(replace(&mut document, &setting), Ok(1));
        assert_eq!(document.components[2].params, "output=\"Open source\"");
    }

    #[test]
    fn a_replacement_that_would_duplicate_or_break_a_name_is_refused() {
        let document = document();
        let clash = find_in_document(
            &document,
            &query("R12", "R1", FindOptions::default()),
            |id| id == 2,
        );
        assert_eq!(
            refusal(&document, &clash).as_deref(),
            Some("Two instances would both be named R1.")
        );
        let broken = find_in_document(
            &document,
            &query("vout_r1", "a b", FindOptions::default()),
            |_| true,
        );
        assert!(refusal(&document, &broken).is_some());
        let fine = find_in_document(
            &document,
            &query("R12", "R2", FindOptions::default()),
            |_| true,
        );
        assert_eq!(refusal(&document, &fine), None);
    }

    /// A part is found by what its symbol letters it is placed from, a bus
    /// by its name and a note by its words; Replace changes none of them.
    #[test]
    fn masters_buses_and_notes_are_found_and_never_replaced() {
        use crate::schematic::bus::{Bus, BusDeclaration, BusNotation};
        use crate::schematic::component::LibraryCellInstance;
        use crate::schematic::design_note::{DesignNote, DesignNoteKind};

        let mut document = SchematicDocument::default();
        let mut amp = Component::new(1, ComponentType::CellInstance, Point::new(0, 0));
        amp.name = "X1".to_owned();
        let mut binding = LibraryCellInstance::new("vendor", "opamps", "symbol");
        binding.module_name = Some("LM358".to_owned());
        amp.library_cell = Some(binding);
        let mut stage = Component::new(2, ComponentType::CellInstance, Point::new(100, 0));
        stage.name = "X2".to_owned();
        stage.library_cell = Some(LibraryCellInstance::new("user", "amp_stage", "schematic"));
        document.components = vec![amp, stage];
        document.buses = vec![
            Bus::new(
                3,
                vec![Point::new(0, 100), Point::new(200, 100)],
                Some(BusDeclaration::new("DATA", 7, 0, BusNotation::Angle).expect("bus")),
            )
            .expect("bus"),
        ];
        document.design_notes = vec![
            DesignNote::new(
                4,
                Point::new(0, 200),
                DesignNoteKind::PlainText,
                "Gain stage\ncheck the bias of X1",
            )
            .expect("note"),
        ];
        let found = |find: &str| {
            find_in_document(&document, &query(find, "x", FindOptions::default()), |_| {
                true
            })
            .into_iter()
            .map(|found| (found.object_id, found.field, found.before))
            .collect::<Vec<_>>()
        };

        assert_eq!(found("lm358"), [(1, FindField::Master, "LM358".to_owned())]);
        assert_eq!(
            found("amp_stage"),
            [(2, FindField::Master, "amp_stage".to_owned())]
        );
        assert_eq!(found("data"), [(3, FindField::Bus, "DATA".to_owned())]);
        assert_eq!(
            found("bias"),
            [(4, FindField::Note, "check the bias of X1".to_owned())]
        );
        let notes = find_in_document(
            &document,
            &query("bias", "gain", FindOptions::default()),
            |_| true,
        );
        assert!(refusal(&document, &notes).is_some());
    }

    #[test]
    fn scope_and_targets_are_the_callers() {
        let only_labels = FindQuery::new(
            "r1",
            "x",
            FindOptions::default(),
            FindTargets {
                instance_names: false,
                net_labels: true,
                values: false,
                notes: false,
            },
        )
        .expect("query");
        assert_eq!(
            find_in_document(&document(), &only_labels, |_| true).len(),
            1
        );
        assert!(
            find_in_document(
                &document(),
                &query("r1", "x", FindOptions::default()),
                |_| false
            )
            .is_empty()
        );
    }
}
