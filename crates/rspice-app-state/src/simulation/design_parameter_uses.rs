//! Every parameter the design names, and where.
//!
//! A test's variables are the values a design's parameters take, so a page
//! that lists them owes the reader the other half: which names the design
//! reads, how often, and which of those the test leaves without a value. This
//! reads every component's value and parameters, and every SPICE directive
//! note, at every occurrence of the configured hierarchy, with the engine's own
//! expression parser ([`parameters_named_in`]), so a name here is a name the
//! run looks up.
//!
//! What counts as a use:
//!
//! - an expression in braces or single quotes anywhere in a value, a
//!   parameter or a directive card;
//! - a whole value of a part whose value is a number the engine reads, a
//!   passive's or a source's, which may be a bare name (`RLOAD`): a part whose
//!   value names a model (a diode, a transistor) names no parameter there;
//! - a whole parameter value (`W=W1`), but not a source's data file or
//!   pattern bits, which are a file's name and a bit string;
//! - the right-hand side of a `.param` card.
//!
//! A source is read as it drives in the test: one that follows a stimulus,
//! or that the test chooses a stimulus for, reads the stimulus's fields, so a
//! name only a stimulus reads is used at every source that plays it.
//!
//! What does not: a name a block declares as its own parameter, read inside
//! that block; a name a `.param` card on the same drawing defines; and a name
//! the engine knows with nothing defined. None of those is a test variable.
//!
//! The walk is retained against the projection it read and the stimuli it
//! read them with, as the placed excitations are: the projection is minted
//! afresh whenever any drawing moves, and the library takes a new stamp
//! whenever a stimulus changes, so a frame that changes nothing walks
//! nothing.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use rspice_design::library::metadata::cell_parameter_contract;
use rspice_design::parameters::parameter_entries;
use rspice_design::schematic::design_note::DesignNoteKind;
use rspice_design::stimulus_library::test_choice::TestStimuli;
use rspice_design_model::stimulus::StimulusChoice;
use rspice_simulation::netlist_gen::{defined_parameters, directive_cards};
use rspice_simulation_contract::design_variable_resolution::{
    is_known_to_the_engine, parameters_named_in,
};

use crate::state::workspace::DesignProjection;
use crate::state::{CellViewRef, Component, InstancePath, LibraryManager, SchematicState};

/// One place in the design that names a parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterUse {
    /// The occurrence the place is reached through.
    pub occurrence: InstancePath,
    /// The part whose value or parameter names it; `None` for a directive.
    pub component_id: Option<u64>,
    /// The place in words: `R3 value`, `M1 W`, `/XA/R3 value`, `.step`.
    pub place: String,
}

/// Every parameter the design names, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignParameterUses {
    /// Each name, folded to upper case as the engine folds it, with the
    /// spelling of its first use and every place, in the design's order.
    names: BTreeMap<String, (String, Vec<ParameterUse>)>,
}

impl DesignParameterUses {
    /// Every place the design names `name`, in any case.
    pub fn places(&self, name: &str) -> &[ParameterUse] {
        self.names
            .get(&name.to_ascii_uppercase())
            .map_or(&[], |(_, places)| places.as_slice())
    }

    /// Every name the design uses, as first spelled, in name order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.values().map(|(spelling, _)| spelling.as_str())
    }

    fn add(&mut self, name: String, place: ParameterUse) {
        self.names
            .entry(name.to_ascii_uppercase())
            .or_insert_with(|| (name, Vec::new()))
            .1
            .push(place);
    }
}

/// The stimuli a walk read the sources with: the library's stamp, and the
/// test's choices on its testbench.
struct StimuliRead {
    stamp: u64,
    test: Option<(CellViewRef, Vec<StimulusChoice>)>,
}

impl StimuliRead {
    fn of(stimuli: &TestStimuli<'_>) -> Self {
        Self {
            stamp: stimuli.library().stamp(),
            test: stimuli
                .testbench()
                .map(|testbench| (testbench.clone(), stimuli.choices().to_vec())),
        }
    }

    /// Whether `stimuli` drive every source as this reading did, asked
    /// without copying the test's choices.
    fn is(&self, stimuli: &TestStimuli<'_>) -> bool {
        self.stamp == stimuli.library().stamp()
            && match (&self.test, stimuli.testbench()) {
                (None, None) => true,
                (Some((testbench, choices)), Some(now)) => {
                    testbench == now && choices.as_slice() == stimuli.choices()
                }
                _ => false,
            }
    }
}

/// One walk and what it read: the projection, held weakly, and the stimuli.
type Retained = (
    Weak<DesignProjection>,
    StimuliRead,
    Arc<DesignParameterUses>,
);

thread_local! {
    /// The walk, against the projection and the stimuli it read. Keyed on the
    /// projection's identity through a `Weak`, as the placed excitations'
    /// walk is: equal pointers are one projection, never a later one minted
    /// at a freed address.
    static RETAINED: RefCell<Option<Retained>> = const { RefCell::new(None) };
}

/// Every parameter the configured design names, its sources read as they
/// drive under `stimuli`, or `None` when the design does not resolve: a page
/// then says nothing about uses rather than calling every variable unused.
pub fn design_parameter_uses(
    libraries: &LibraryManager,
    workspace: &crate::state::ProjectWorkspace,
    active_schematic: &SchematicState,
    stimuli: &TestStimuli<'_>,
) -> Option<Arc<DesignParameterUses>> {
    let projection = workspace
        .design_projection(libraries, &workspace.content.active_view, active_schematic)
        .ok()?;
    Some(parameter_uses_in(libraries, &projection, stimuli))
}

/// Every parameter `projection` names, its sources read as they drive under
/// `stimuli`, walked once per projection and stimuli.
pub fn parameter_uses_in(
    libraries: &LibraryManager,
    projection: &Arc<DesignProjection>,
    stimuli: &TestStimuli<'_>,
) -> Arc<DesignParameterUses> {
    let key: *const DesignProjection = Arc::as_ptr(projection);
    let retained = RETAINED.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(held, read, _)| std::ptr::eq(held.as_ptr(), key) && read.is(stimuli))
            .map(|(_, _, uses)| Arc::clone(uses))
    });
    if let Some(uses) = retained {
        return uses;
    }
    let uses = Arc::new(walk(libraries, projection, stimuli));
    RETAINED.with_borrow_mut(|slot| {
        *slot = Some((
            Arc::downgrade(projection),
            StimuliRead::of(stimuli),
            Arc::clone(&uses),
        ));
    });
    uses
}

fn walk(
    libraries: &LibraryManager,
    projection: &DesignProjection,
    stimuli: &TestStimuli<'_>,
) -> DesignParameterUses {
    #[cfg(any(test, feature = "test-support"))]
    WALKS.with(|walks| walks.set(walks.get() + 1));
    let mut uses = DesignParameterUses::default();
    for binding in projection.plan().bindings_where(|_| true) {
        let master = binding.resolved_reference();
        let Some(schematic) = materialized(projection, master) else {
            continue;
        };
        let occurrence = binding.instance_path().clone();
        let document = schematic.document();
        // Names this drawing gives a value itself: a block's own parameters,
        // read inside it, and what its `.param` cards define.
        let mut own = if occurrence.is_root() {
            BTreeSet::new()
        } else {
            block_parameters(libraries, master)
        };
        let cards = document
            .design_notes
            .iter()
            .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
            .flat_map(|note| directive_cards(&note.text))
            .map(|(_, keyword, card)| (keyword.to_ascii_lowercase(), card))
            .collect::<Vec<_>>();
        for (keyword, card) in &cards {
            if matches!(keyword.as_str(), ".param" | ".params") {
                own.extend(
                    defined_parameters(card)
                        .iter()
                        .map(|name| name.to_ascii_uppercase()),
                );
            }
        }
        let mut found = |name: String, component_id: Option<u64>, place: String| {
            let folded = name.to_ascii_uppercase();
            if !own.contains(&folded) && !is_known_to_the_engine(&folded) {
                let place = if occurrence.is_root() {
                    place
                } else {
                    format!("{occurrence}/{place}")
                };
                uses.add(
                    name,
                    ParameterUse {
                        occurrence: occurrence.clone(),
                        component_id,
                        place,
                    },
                );
            }
        };
        for component in &document.components {
            // A source reads what drives it in the test: a stimulus it
            // follows, or one the test chooses for it, gives it its fields.
            let driven = stimuli.driven(Some(master), component);
            let component: &Component = &driven;
            let reference = component.spice_instance_name();
            let value = component.value.trim();
            for name in names_in(value, reads_a_number(component)) {
                found(name, Some(component.id), format!("{reference} value"));
            }
            for entry in parameter_entries(&component.params).map_while(Result::ok) {
                let Some(text) = entry.value else {
                    continue;
                };
                for name in names_in(text, reads_a_whole_parameter(component, entry.key)) {
                    found(
                        name,
                        Some(component.id),
                        format!("{reference} {}", entry.key),
                    );
                }
            }
        }
        for (keyword, card) in &cards {
            for name in names_in_card(keyword, card) {
                found(name, None, keyword.clone());
            }
        }
    }
    // The root's places first, then each occurrence's, in path order.
    for (_, places) in uses.names.values_mut() {
        places.sort_by_cached_key(|place| place.occurrence.fold_key());
    }
    uses
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many walks this thread has made, for the test that pins the walk
    /// to one per projection.
    pub static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a part's whole value is a number the engine reads, which may be a
/// bare name, rather than a model's name.
fn reads_a_number(component: &Component) -> bool {
    use crate::state::ComponentType;
    component.kind.is_source()
        || matches!(
            component.kind,
            ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor
        )
}

/// Whether a part's whole parameter value is an expression the engine reads,
/// which may be a bare name (`W=W1`). A source's data file names a file and
/// its pattern's bits are a bit string, so there only an expression in braces
/// or quotes reads a name.
fn reads_a_whole_parameter(component: &Component, key: &str) -> bool {
    !(component.kind.is_source()
        && ["file", "data"]
            .iter()
            .any(|text| key.eq_ignore_ascii_case(text)))
}

/// The names `text` reads: those of each expression in braces or single
/// quotes, and, when `whole` and there is none, those of the whole text.
fn names_in(text: &str, whole: bool) -> Vec<String> {
    let delimited = delimited_expressions(text);
    if delimited.is_empty() {
        if whole && !text.is_empty() {
            parameters_named_in(text)
        } else {
            Vec::new()
        }
    } else {
        delimited
            .into_iter()
            .flat_map(parameters_named_in)
            .collect()
    }
}

/// The names one directive card reads: each `.param` right-hand side, and
/// any expression in braces or quotes. A note refuses analyses and sweeps,
/// which belong to the test.
fn names_in_card(keyword: &str, card: &str) -> Vec<String> {
    let body = card
        .split_once(char::is_whitespace)
        .map_or("", |(_, body)| body);
    match keyword {
        ".param" | ".params" => parameter_entries(body)
            .map_while(Result::ok)
            // A function's own arguments are its body's names, not the deck's.
            .filter(|entry| !entry.key.contains('('))
            .filter_map(|entry| entry.value)
            .flat_map(|value| names_in(value, true))
            .collect(),
        _ => names_in(body, false),
    }
}

/// The text inside each pair of braces, outermost only, and inside each pair
/// of single quotes.
fn delimited_expressions(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    let mut quote = None;
    for (at, character) in text.char_indices() {
        match (character, quote) {
            ('\'', None) if depth == 0 => quote = Some(at + 1),
            ('\'', Some(open)) => {
                found.push(&text[open..at]);
                quote = None;
            }
            ('{', None) => {
                if depth == 0 {
                    start = at + 1;
                }
                depth += 1;
            }
            ('}', None) if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    found.push(&text[start..at]);
                }
            }
            _ => {}
        }
    }
    found
}

/// The parameters one part's value and parameters read, as first spelled,
/// each once: the names a run must find a value for to write it. A name the
/// engine knows with nothing defined is not among them.
#[must_use]
pub fn names_read_by(component: &Component) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut take = |name: String| {
        if !is_known_to_the_engine(&name.to_ascii_uppercase())
            && !names.iter().any(|held| held.eq_ignore_ascii_case(&name))
        {
            names.push(name);
        }
    };
    for name in names_in(component.value.trim(), reads_a_number(component)) {
        take(name);
    }
    for entry in parameter_entries(&component.params).map_while(Result::ok) {
        for name in entry
            .value
            .map(|text| names_in(text, reads_a_whole_parameter(component, entry.key)))
            .unwrap_or_default()
        {
            take(name);
        }
    }
    names
}

/// The names the expressions in one source card's text read, as
/// [`names_read_by`] reads a part's fields: once each, in the order they are
/// read, and none the engine defines itself. A source that follows a stimulus
/// holds its fields in the library, so its card, not the part, says what it
/// reads.
pub fn names_read_in(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in names_in(text, false) {
        if !is_known_to_the_engine(&name.to_ascii_uppercase())
            && !names.iter().any(|held| held.eq_ignore_ascii_case(&name))
        {
            names.push(name);
        }
    }
    names
}

/// The names the `.param` cards of one drawing's notes define, folded to
/// upper case.
#[must_use]
pub fn parameters_defined_in(
    document: &rspice_design::schematic::document::SchematicDocument,
) -> BTreeSet<String> {
    document
        .design_notes
        .iter()
        .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
        .flat_map(|note| directive_cards(&note.text))
        .filter(|(_, keyword, _)| {
            matches!(keyword.to_ascii_lowercase().as_str(), ".param" | ".params")
        })
        .flat_map(|(_, _, card)| defined_parameters(&card))
        .map(|name| name.to_ascii_uppercase())
        .collect()
}

/// The names a block declares as its own parameters, folded to upper case.
fn block_parameters(libraries: &LibraryManager, master: &CellViewRef) -> BTreeSet<String> {
    let Some(cell) = libraries
        .get_library(&master.library)
        .and_then(|library| library.get_cell(&master.cell))
    else {
        return BTreeSet::new();
    };
    cell_parameter_contract(cell, cell.get_view(&master.view))
        .unwrap_or_default()
        .into_iter()
        .map(|parameter| parameter.name.to_ascii_uppercase())
        .collect()
}

/// The projection's buffer for one cell view, found in any case.
fn materialized<'a>(
    projection: &'a DesignProjection,
    reference: &CellViewRef,
) -> Option<&'a rspice_design::projection::ProjectedSchematic> {
    let key = reference.key();
    projection
        .schematic_buffers()
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .map(|(_, schematic)| schematic)
}

#[cfg(test)]
mod tests;
