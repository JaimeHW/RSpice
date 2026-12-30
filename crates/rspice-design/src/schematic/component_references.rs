//! Structural instance references when a selection is replicated, and the
//! names its expressions read.
//!
//! Names are allocated for the whole replica before its references change.
//! A target outside the copied selection keeps its authored reference.

use std::collections::HashMap;

use crate::parameters::{decode_parameter_value, parameter_entries, set_parameter_value};
use crate::references::WrittenNames;

use super::{
    component::{CardRole, Component, WrittenCard, written_cards},
    component_type::ComponentType,
    document::SchematicDocument,
    replacement::{format_replacement_parameters, parse_replacement_parameters_strict},
};

/// Validated source references, reusable for every member of an array.
pub struct PreparedCopyReferences {
    card_names: HashMap<String, Option<usize>>,
    winding_aliases: HashMap<String, Option<usize>>,
    parameters: Vec<Option<HashMap<String, String>>>,
    /// The cards the sources write, as their expressions name them: the
    /// source of each and its place among that source's cards. Empty when no
    /// source evaluates a probe.
    cards: HashMap<String, Option<(usize, usize)>>,
}

impl PreparedCopyReferences {
    pub fn new(sources: &[Component]) -> Result<Self, String> {
        Self::for_operation(sources, "copy", |_| true)
    }

    /// `renamed` says which sources get another name.
    fn for_operation(
        sources: &[Component],
        operation: &str,
        renamed: impl Fn(usize) -> bool,
    ) -> Result<Self, String> {
        let mut card_names = HashMap::new();
        let mut winding_aliases = HashMap::new();
        for (index, source) in sources.iter().enumerate() {
            let written = source.written_element_name();
            insert_alias(&mut card_names, &written, index);
            if matches!(
                source.kind,
                ComponentType::Inductor | ComponentType::SaturableInductor
            ) {
                for name in [source.name.trim(), &written] {
                    insert_alias(&mut winding_aliases, name, index);
                }
            }
        }
        let mut prepared = Self {
            card_names,
            winding_aliases,
            parameters: Vec::new(),
            cards: HashMap::new(),
        };
        prepared.read_expressions(sources, operation, renamed)?;
        let mut parameters = Vec::with_capacity(sources.len());
        for source in sources {
            if reference_keys(source.kind).is_empty() {
                parameters.push(None);
                continue;
            }
            let parsed = parse_replacement_parameters_strict(&source.params)
                .map_err(|error| format!("Cannot {operation} {}: {error}", source.name))?;
            for key in reference_keys(source.kind) {
                if let Some(value) = parsed.get(*key) {
                    for token in value
                        .split(reference_separator)
                        .filter(|token| !token.is_empty())
                    {
                        if prepared
                            .aliases(source.kind)
                            .get(&token.to_ascii_lowercase())
                            == Some(&None)
                        {
                            return Err(format!(
                                "Cannot {operation} {}: {key} reference '{token}' names more than one selected instance",
                                source.name
                            ));
                        }
                    }
                }
            }
            parameters.push(Some(parsed));
        }
        prepared.parameters = parameters;
        Ok(prepared)
    }

    /// List the cards the expressions of `sources` can name, and refuse an
    /// expression that names a renamed one in a way that cannot be read.
    fn read_expressions(
        &mut self,
        sources: &[Component],
        operation: &str,
        renamed: impl Fn(usize) -> bool,
    ) -> Result<(), String> {
        let probing = sources.iter().filter(|source| probes(source));
        let probing = probing.collect::<Vec<_>>();
        if probing.is_empty() {
            return Ok(());
        }
        let written = written_cards(sources);
        let mut names = WrittenNames::default();
        for (index, source) in sources.iter().enumerate() {
            for (place, card) in written.get(&source.id).into_iter().flatten().enumerate() {
                insert_alias(&mut self.cards, &card.name, (index, place));
                if renamed(index) {
                    names.rename_element(&card.name, &card.name);
                }
            }
        }
        for source in probing {
            let refused = |why: String| format!("Cannot {operation} {}: {why}", source.name);
            let mut unread = None;
            rewrite_expressions(&mut source.clone(), |expression| {
                if unread.is_none() {
                    unread = names.unread_in(expression).map(str::to_owned);
                }
                None
            })
            .map_err(refused)?;
            if let Some(call) = unread {
                return Err(refused(format!(
                    "\u{201c}{call}\u{201d} in its expression cannot be read, so the name in it \
                     cannot follow. Correct the expression first."
                )));
            }
        }
        Ok(())
    }

    fn aliases(&self, owner: ComponentType) -> &HashMap<String, Option<usize>> {
        if matches!(owner, ComponentType::Cccs | ComponentType::Ccvs) {
            &self.card_names
        } else {
            &self.winding_aliases
        }
    }

    /// `copies` has the source order and final identities for one replica.
    pub fn apply(&self, copies: &mut [Component]) {
        self.apply_selected(copies, |_| true);
    }

    fn apply_selected(&self, copies: &mut [Component], selected: impl Fn(usize) -> bool) {
        assert_eq!(copies.len(), self.parameters.len());
        let names: Vec<_> = copies.iter().map(Component::written_element_name).collect();
        for (copy, parameters) in copies.iter_mut().zip(&self.parameters) {
            let Some(parameters) = parameters else {
                continue;
            };
            let mut parameters = parameters.clone();
            let mut changed = false;
            for key in reference_keys(copy.kind) {
                let Some(value) = parameters.get_mut(*key) else {
                    continue;
                };
                let remapped = map_reference_tokens(value, |token| {
                    self.aliases(copy.kind)
                        .get(&token.to_ascii_lowercase())
                        .and_then(|index| index.filter(|index| selected(*index)))
                        .map(|index| names[index].as_str())
                });
                if *value != remapped {
                    *value = remapped;
                    changed = true;
                }
            }
            if changed {
                copy.params = format_replacement_parameters(&parameters);
            }
        }
        if self.cards.is_empty() {
            return;
        }
        let written = written_cards(copies);
        let mut renamed = WrittenNames::default();
        for (name, card) in &self.cards {
            if let Some((index, place)) = *card
                && selected(index)
                && let Some(card) = written
                    .get(&copies[index].id)
                    .and_then(|cards| cards.get(place))
            {
                renamed.rename_element(name, &card.name);
            }
        }
        for copy in copies.iter_mut().filter(|copy| probes(copy)) {
            rewrite_expressions(copy, |expression| renamed.carried_into(expression))
                .expect("the expressions were read when the edit was prepared");
        }
    }
}

/// Whether `component` evaluates an expression that may read a voltage or a
/// current by name.
fn probes(component: &Component) -> bool {
    let call = |text: &str| {
        text.match_indices('(')
            .any(|(at, _)| text[..at].trim_end().ends_with(['v', 'V', 'i', 'I']))
    };
    call(&component.value) || call(&component.params)
}

/// Rewrite every expression `component` evaluates: its value, and each of its
/// parameters but the ones that name a part.
pub(super) fn rewrite_expressions(
    component: &mut Component,
    mut rewrite: impl FnMut(&str) -> Option<String>,
) -> Result<(), String> {
    if let Some(value) = rewrite(&component.value) {
        component.value = value;
    }
    if !component.params.contains('(') {
        return Ok(());
    }
    let mut params = component.params.clone();
    for entry in parameter_entries(&component.params) {
        let entry = entry?;
        let names_a_part = reference_keys(component.kind)
            .iter()
            .any(|key| key.eq_ignore_ascii_case(entry.key));
        if !names_a_part
            && let Some(value) = entry.value
            && let Some(rewritten) = rewrite(&decode_parameter_value(value))
        {
            params = set_parameter_value(&params, entry.key, &rewritten)?;
        }
    }
    component.params = params;
    Ok(())
}

/// The components of a sheet after its nets, and the nets and parts inside the
/// cells it places, move as `paths` says; `None` when no expression of the
/// sheet reads one.
pub(super) fn follow_renames(
    components: &[Component],
    paths: &crate::references::PathMappings,
) -> Result<Option<Vec<Component>>, String> {
    let mut followed = components.to_vec();
    for component in followed.iter_mut().filter(|component| probes(component)) {
        let name = component.name.clone();
        rewrite_expressions(component, |expression| {
            crate::references::remap_written_paths(expression, paths)
        })
        .map_err(|why| format!("Cannot rename what {name} reads: {why}"))?;
    }
    Ok((followed != components).then_some(followed))
}

/// What the expressions of a sheet read once its parts `before` are `after`,
/// some of them, by the same id, parts of another kind under another name.
/// Only an expression can follow: a coupling and a current-controlled source
/// name a part that must be of the kind it was.
pub(super) fn follow_replaced_parts(before: &[Component], after: &mut [Component]) {
    let mut names = WrittenNames::default();
    let mut renamed = false;
    for old in before {
        let Some(new) = after.iter().find(|new| new.id == old.id) else {
            continue;
        };
        if new.name != old.name && !old.kind.spice_prefix().is_empty() {
            names.rename_element(&old.written_element_name(), &new.written_element_name());
            renamed = true;
        }
    }
    if !renamed {
        return;
    }
    for component in after.iter_mut().filter(|component| probes(component)) {
        // An expression that cannot be read names nothing that could follow.
        let _ = rewrite_expressions(component, |expression| names.carried_into(expression));
    }
}

/// Each of `components` whose expression reads a name `names` renames, by its
/// name, with the first such name.
pub fn parts_reading<'a>(
    components: impl IntoIterator<Item = &'a Component>,
    names: &WrittenNames,
) -> Vec<(String, String)> {
    let reading = |component: &Component| {
        let mut read = None;
        // A setting that cannot be read names nothing.
        let _ = rewrite_expressions(&mut component.clone(), |expression| {
            read = read
                .take()
                .or_else(|| names.first_read(expression).map(str::to_owned));
            None
        });
        Some((component.name.clone(), read?))
    };
    let components = components.into_iter();
    components
        .filter(|part| probes(part))
        .filter_map(reading)
        .collect()
}

/// Whether an expression on the sheet of `components` reads a name inside a
/// cell it places.
pub(super) fn reads_inside_a_cell(components: &[Component]) -> bool {
    components
        .iter()
        .filter(|component| probes(component))
        .any(|component| {
            let mut inside = false;
            // A setting that cannot be read names nothing that could follow.
            let _ = rewrite_expressions(&mut component.clone(), |expression| {
                inside |= crate::references::reads_inside_a_cell(expression);
                None
            });
            inside
        })
}

/// Prepare the complete local component/reference edit without publishing
/// geometry, history, or any project-level references.
pub fn prepare_component_edit(
    document: &SchematicDocument,
    expected: &Component,
    candidate: Component,
) -> Result<Vec<Component>, String> {
    prepare_component_edits(document, std::iter::once((expected, candidate)))
}

/// The components after several instances are each replaced by an edited
/// candidate, checked as one edit is: every expected instance unchanged, and
/// a type change only where it is a source's function.
pub fn prepare_several_component_edits(
    document: &SchematicDocument,
    edits: &[(Component, Component)],
) -> Result<Vec<Component>, String> {
    prepare_component_edits(
        document,
        edits
            .iter()
            .map(|(expected, candidate)| (expected, candidate.clone())),
    )
}

/// Whether a part of kind `from` becoming `to` changes only a source's
/// function: both independent sources of one quantity, whose pins stand in
/// the same places under the same names, so the part keeps its wires. A
/// source's function is a property, which its Properties dialog edits with
/// the rest of the part.
fn changes_only_function(from: ComponentType, to: ComponentType) -> bool {
    let independent =
        |kind: ComponentType| kind.is_source() && matches!(kind.spice_prefix(), "V" | "I");
    independent(from)
        && independent(to)
        && from.spice_prefix() == to.spice_prefix()
        && from.terminal_offsets() == to.terminal_offsets()
}

/// Resolve all targets from their original identities, then publish their
/// final names together. A swap must never pass through a duplicate name.
pub fn prepare_component_renames(
    document: &SchematicDocument,
    names: &std::collections::BTreeMap<u64, String>,
) -> Result<Vec<Component>, String> {
    let edits = document
        .components
        .iter()
        .filter_map(|expected| {
            let name = names.get(&expected.id)?;
            let mut candidate = expected.clone();
            candidate.name.clone_from(name);
            Some((expected, candidate))
        })
        .collect::<Vec<_>>();
    if edits.len() != names.len() {
        return Err("An annotated component no longer exists.".to_owned());
    }
    prepare_component_edits(document, edits)
}

fn prepare_component_edits<'a>(
    document: &SchematicDocument,
    edits: impl IntoIterator<Item = (&'a Component, Component)>,
) -> Result<Vec<Component>, String> {
    let mut components = document.components.clone();
    let indices: HashMap<_, _> = document
        .components
        .iter()
        .enumerate()
        .map(|(index, component)| (component.id, index))
        .collect();
    let mut renamed = std::collections::HashSet::new();
    for (expected, candidate) in edits {
        let index = *indices
            .get(&expected.id)
            .ok_or("The selected component no longer exists.")?;
        if &document.components[index] != expected {
            return Err("The selected component changed before commit.".to_owned());
        }
        if candidate.id != expected.id
            || (candidate.kind != expected.kind
                && !changes_only_function(expected.kind, candidate.kind))
        {
            return Err(
                "A property edit cannot replace the component's identity or type.".to_owned(),
            );
        }
        if candidate.name != expected.name && !expected.kind.spice_prefix().is_empty() {
            candidate.validate_reference_designator(&candidate.name)?;
            renamed.insert(index);
        }
        components[index] = candidate;
    }
    if renamed.is_empty() {
        return Ok(components);
    }
    let mut names = HashMap::new();
    let mut written_names = HashMap::new();
    for (index, component) in components.iter().enumerate() {
        insert_alias(&mut names, &component.name, index);
        insert_alias(&mut written_names, &component.written_element_name(), index);
    }
    for &index in &renamed {
        if names.get(&components[index].name.to_ascii_lowercase()) != Some(&Some(index))
            || written_names.get(
                &components[index]
                    .written_element_name()
                    .to_ascii_lowercase(),
            ) != Some(&Some(index))
        {
            return Err(
                "The renamed component would duplicate an existing SPICE designator.".to_owned(),
            );
        }
    }
    // Resolve references using the old identities, but keep the complete
    // edited parameter draft. Preparing from the old component would
    // overwrite simultaneous parameter edits when a reference is remapped.
    let names: Vec<_> = renamed
        .iter()
        .map(|&index| {
            (
                index,
                std::mem::replace(
                    &mut components[index].name,
                    document.components[index].name.clone(),
                ),
            )
        })
        .collect();
    let references = PreparedCopyReferences::for_operation(&components, "rename", |index| {
        renamed.contains(&index)
    })?;
    for (index, name) in names {
        components[index].name = name;
    }
    references.apply_selected(&mut components, |target| renamed.contains(&target));
    Ok(components)
}

/// What one authored instance reference names within its cellview.
#[derive(Debug, Clone, PartialEq)]
pub enum InstanceReference<'a> {
    /// The one card it names, and the instance that makes the deck write it.
    /// The deck writes the reference as `card`, which is the name the engine
    /// knows the element by.
    Names {
        instance: &'a Component,
        card: String,
    },
    /// More than one card answers to it: the instances that write them, once
    /// each, in the order they are drawn.
    Ambiguous(Vec<&'a Component>),
    /// No card the cellview writes answers to it.
    Unresolved,
}

/// Resolve a reference one instance makes to another — a current-controlled
/// source's controlling element, for one — the way the deck must write it.
///
/// The engine resolves the reference against the names the deck writes, and
/// those are the cards [`written_cards`] lists: a source drawn `sense` is
/// written `Vsense`, a limited VCVS drawn `E1` is written `B1`, and a
/// current-controlled source that names no controlling element of its own is
/// written beside a sense source `VSENSE_H1`, which another source may name.
/// So a reference that already is a written name names that card, and failing
/// that, a reference that is an instance's drawn name names the element the
/// deck writes for the instance the author drew. Both compare without case,
/// as the engine does. Writing a drawn name through unresolved would point the
/// engine at an element the deck does not have — which is also why an
/// instance the deck writes no element for, such as a transformer, is not
/// named by its drawn name.
pub fn resolve_instance_reference<'a>(
    components: &'a [Component],
    reference: &str,
) -> InstanceReference<'a> {
    let reference = reference.trim();
    if reference.is_empty() {
        return InstanceReference::Unresolved;
    }
    let cards = written_cards(components);
    let written = |matches: &dyn Fn(&Component, &WrittenCard) -> bool| {
        let mut found = Vec::new();
        for component in components {
            for card in cards.get(&component.id).into_iter().flatten() {
                if matches(component, card) {
                    found.push((component, card.name.clone()));
                }
            }
        }
        found
    };
    let mut candidates = written(&|_, card| card.name.eq_ignore_ascii_case(reference));
    if candidates.is_empty() {
        candidates = written(&|component, card| {
            card.role == CardRole::Element && component.name.trim().eq_ignore_ascii_case(reference)
        });
    }
    if candidates.len() > 1 {
        let mut instances = candidates
            .into_iter()
            .map(|(instance, _)| instance)
            .collect::<Vec<_>>();
        instances.dedup_by_key(|instance| instance.id);
        return InstanceReference::Ambiguous(instances);
    }
    match candidates.pop() {
        Some((instance, card)) => InstanceReference::Names { instance, card },
        None => InstanceReference::Unresolved,
    }
}

fn insert_alias<T: Copy + PartialEq>(
    aliases: &mut HashMap<String, Option<T>>,
    name: &str,
    index: T,
) {
    if !name.is_empty() {
        aliases
            .entry(name.to_ascii_lowercase())
            .and_modify(|owner| {
                if *owner != Some(index) {
                    *owner = None;
                }
            })
            .or_insert(Some(index));
    }
}

fn reference_keys(kind: ComponentType) -> &'static [&'static str] {
    match kind {
        ComponentType::CoupledInductor => {
            &["inductors", "l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8"]
        }
        ComponentType::Inductor | ComponentType::SaturableInductor => &["coupled_to"],
        ComponentType::Cccs | ComponentType::Ccvs => &["vref"],
        _ => &[],
    }
}

fn reference_separator(character: char) -> bool {
    character.is_ascii_whitespace() || matches!(character, ',' | '\'' | '"')
}

fn map_reference_tokens<'a>(raw: &str, replacement: impl Fn(&str) -> Option<&'a str>) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut start = 0;
    for (index, character) in raw.char_indices() {
        if reference_separator(character) {
            let token = &raw[start..index];
            result.push_str(replacement(token).unwrap_or(token));
            result.push(character);
            start = index + character.len_utf8();
        }
    }
    let token = &raw[start..];
    result.push_str(replacement(token).unwrap_or(token));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    /// A drawing of one part of `kind`, and that part.
    fn one_part(kind: ComponentType) -> (SchematicDocument, Component) {
        let mut part = Component::new(1, kind, Point::origin());
        part.name = format!("{}1", kind.spice_prefix());
        let mut document = SchematicDocument::default();
        document.components.push(part.clone());
        (document, part)
    }

    fn becoming(kind: ComponentType, to: ComponentType) -> Result<Vec<Component>, String> {
        let (document, part) = one_part(kind);
        let mut candidate = part.clone();
        candidate.kind = to;
        prepare_component_edit(&document, &part, candidate)
    }

    /// A drawing that reads its sources by name in a behavioural source, a
    /// switch's control and a parameter: V1 and `sense`, which the deck
    /// writes `Vsense`, and the cell instance `amp`, written `Xamp`.
    fn reading() -> SchematicDocument {
        let part = |id, kind, name: &str, value: &str, params: &str| {
            let mut part = Component::new(id, kind, Point::origin()).with_name_value(name, value);
            part.params = params.to_owned();
            part
        };
        SchematicDocument {
            components: vec![
                part(
                    1,
                    ComponentType::BehavioralSource,
                    "B1",
                    "V=I(V1)*2-I(Vsense)+V(xamp.V1)",
                    "tc1=\"1m * I(V1)\"",
                ),
                part(2, ComponentType::GenericSwitch, "S1", "V(a,V1)-I( v1 )", ""),
                part(3, ComponentType::VoltageSource, "V1", "5", ""),
                part(4, ComponentType::VoltageSource, "sense", "0", ""),
                part(5, ComponentType::CellInstance, "amp", "", ""),
            ],
            ..SchematicDocument::default()
        }
    }

    fn texts(components: &[Component]) -> [String; 3] {
        [
            components[0].value.clone(),
            components[0].params.clone(),
            components[1].value.clone(),
        ]
    }

    /// Two sources trade names and every expression goes on reading the
    /// source it read; a node called V1 stays that node.
    #[test]
    fn expressions_follow_the_parts_they_read_through_a_swap() {
        let names = [(3, "Vsense"), (4, "V1"), (5, "buf")]
            .map(|(id, name)| (id, name.to_owned()))
            .into();
        let renamed = prepare_component_renames(&reading(), &names).expect("the names are free");
        assert_eq!(
            texts(&renamed),
            [
                "V=I(Vsense)*2-I(V1)+V(Xbuf.V1)",
                "tc1=\"1m * I(Vsense)\"",
                "V(a,V1)-I( Vsense )",
            ]
        );
    }

    /// A copy reads the copies of what was copied with it, and what was not
    /// copied as the original does.
    #[test]
    fn a_copy_reads_the_sources_copied_with_it() {
        let sources = reading().components[..3].to_vec();
        let references = PreparedCopyReferences::new(&sources).expect("the names can be told");
        let mut copies = sources;
        for (copy, name) in copies.iter_mut().zip(["B2", "S2", "V2"]) {
            copy.name = name.to_owned();
        }
        references.apply(&mut copies);
        assert_eq!(
            texts(&copies),
            [
                "V=I(V2)*2-I(Vsense)+V(xamp.V1)",
                "tc1=\"1m * I(V2)\"",
                "V(a,V1)-I( V2 )",
            ]
        );
    }

    /// An expression whose probe never closes is named before anything is
    /// renamed, when it holds the name and only then.
    #[test]
    fn an_expression_that_cannot_be_read_stops_the_rename_it_would_miss() {
        let mut document = reading();
        document.components[1].value = "2*I(V1".to_owned();
        let rename =
            |id, name: &str| prepare_component_renames(&document, &[(id, name.to_owned())].into());
        assert_eq!(
            rename(3, "V9").expect_err("the switch reads V1"),
            "Cannot rename S1: \u{201c}I(V1\u{201d} in its expression cannot be read, so the \
             name in it cannot follow. Correct the expression first."
        );
        rename(4, "V9").expect("the switch does not read it");
    }

    #[test]
    fn a_property_edit_changes_a_sources_function_and_no_other_kind() {
        let sine = becoming(
            ComponentType::VoltageSource,
            ComponentType::VoltageSourceSin,
        )
        .expect("a voltage source takes another function");
        assert_eq!(sine[0].kind, ComponentType::VoltageSourceSin);
        assert!(
            becoming(
                ComponentType::CurrentSourcePulse,
                ComponentType::CurrentSource
            )
            .is_ok(),
            "so does a current source"
        );
        for (from, to) in [
            (ComponentType::VoltageSource, ComponentType::CurrentSource),
            (ComponentType::VoltageSource, ComponentType::Vcvs),
            (ComponentType::Resistor, ComponentType::Capacitor),
        ] {
            assert!(
                becoming(from, to).is_err(),
                "{from:?} does not become {to:?} in a property edit"
            );
        }
    }
}
