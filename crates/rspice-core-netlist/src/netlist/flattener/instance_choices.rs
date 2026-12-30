//! Which of its subcircuit's cards each instance of a deck has.
//!
//! Every instance of a subcircuit has the same cards, unless the body holds
//! `.if` blocks that each instance decides. A reader that follows the
//! hierarchy by instance name, rather than reading the flattened deck, asks
//! [`InstanceBodies`] for the cards of the instance it stands in.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::super::subcircuit_body::{BodyBranch, SubcircuitBody, UnreadCard, around};
use super::super::{
    BranchLines, CardPlace, Element, ElementKind, InstanceBranches, InstanceReading, Netlist,
    NetlistSourceLocation, ParamContext, ParseError, SubcircuitDef, UnreadSourceRegion,
    element_origin_key, name_without_branches,
};
use super::{Flattener, FlattenerConfig};
use crate::abort_signal::{AbortSignal, NoAbort};

/// What one instance made of the choices its subcircuit leaves.
#[derive(Debug, Default, Clone)]
pub(super) struct InstanceChoice {
    /// The scopes of the branches it takes.
    pub(super) taken: HashSet<String>,
    /// What an X line of its body instances, where the line names something
    /// an `.if` branch declares, by the line's name in upper case.
    pub(super) masters: HashMap<String, String>,
}

/// The choices of a deck's instances.
#[derive(Debug, Default, Clone)]
pub struct InstanceChoices {
    /// Whether the expansion reads no element but the instances.
    pub(super) instances_only: bool,
    /// By the instance's full name in upper case; one that has no choice is
    /// left out.
    instances: HashMap<String, Arc<InstanceChoice>>,
    /// The branches each instance and those around it take, by the
    /// instance's full name in upper case.
    around: HashMap<String, BranchSet>,
    /// Each subcircuit an instance expands, with each such set.
    readings: HashSet<(String, BranchSet)>,
    /// The scopes of the branches some instance takes.
    taken: HashSet<String>,
    /// The subcircuits with a choice that some instance expands.
    pub(super) expanded: HashSet<String>,
    /// The first instance to take a branch with a card that could not be
    /// read, and the card.
    pub(super) unreadable: Option<(String, UnreadCard)>,
    /// Whether an instance could not be expanded, so that nobody knows what
    /// it, and what is inside it, would take.
    pub(super) incomplete: Cell<bool>,
}

/// The scopes of branches one instance reads through.
type BranchSet = Arc<BTreeSet<String>>;

impl InstanceChoices {
    /// Note the branches `taken` by the instance `path` of `definition`, which
    /// the instance `parent`, or the deck when that is empty, holds.
    pub(super) fn take(
        &mut self,
        parent: &str,
        path: &str,
        definition: &str,
        taken: &[&BodyBranch],
    ) {
        let parent = self.around.get(&parent.to_ascii_uppercase());
        let mut around = parent.cloned().unwrap_or_default();
        if !taken.is_empty() {
            let scopes = || taken.iter().map(|branch| branch.scope.clone());
            Arc::make_mut(&mut around).extend(scopes());
            self.taken.extend(scopes());
            self.of(path).taken.extend(scopes());
        }
        self.readings
            .insert((definition.to_owned(), around.clone()));
        self.around.insert(path.to_ascii_uppercase(), around);
    }

    pub(super) fn of(&mut self, instance: &str) -> &mut InstanceChoice {
        let choice = self.instances.entry(instance.to_ascii_uppercase());
        Arc::make_mut(choice.or_default())
    }
}

/// The cards each instance of a deck has.
pub struct InstanceBodies<'n> {
    netlist: &'n Netlist,
    /// Worked out by the first question about the deck as a whole.
    choices: OnceCell<InstanceChoices>,
    /// Worked out by the first question about one instance.
    lines: RefCell<Option<LineByLine<'n>>>,
    /// The scopes of every branch.
    branches: OnceCell<HashSet<&'n str>>,
    /// The X lines of the deck's top level, by name in upper case.
    top_level: OnceCell<HashMap<String, &'n Element>>,
    /// Whether any subcircuit of the deck leaves its instances a choice.
    choosing: bool,
}

impl<'n> InstanceBodies<'n> {
    pub fn new(netlist: &'n Netlist) -> Self {
        Self {
            netlist,
            choices: OnceCell::new(),
            lines: RefCell::new(None),
            branches: OnceCell::new(),
            top_level: OnceCell::new(),
            choosing: netlist.instances_choose(),
        }
    }

    /// The bodies of `netlist` as an expansion of it took them, whose
    /// `choices` are those of its [`FlattenedNetlist`](super::FlattenedNetlist).
    pub fn expanded(netlist: &'n Netlist, choices: Option<InstanceChoices>) -> Self {
        let bodies = Self::new(netlist);
        if let Some(choices) = choices {
            let _ = bodies.choices.set(choices);
        }
        bodies
    }

    pub fn netlist(&self) -> &'n Netlist {
        self.netlist
    }

    /// The X line `name` of the deck's top level. A caller that follows many
    /// names down the hierarchy starts here, not at the list of the elements.
    pub fn top_level_instance(&self, name: &str) -> Option<&'n Element> {
        let lines = self.top_level.get_or_init(|| {
            let mut lines = HashMap::new();
            for element in &self.netlist.elements {
                if matches!(element.kind, ElementKind::Subcircuit { .. }) {
                    let name = element.name.to_ascii_uppercase();
                    lines.entry(name).or_insert(element);
                }
            }
            lines
        });
        lines.get(&name.to_ascii_uppercase()).copied()
    }

    /// The elements the instance `path` (`X1.X2`) has of `definition`, the
    /// subcircuit it is an instance of. An instance the deck does not expand
    /// has those outside every `.if` block.
    pub fn elements<'s>(
        &'s self,
        path: &str,
        definition: &'n SubcircuitDef,
    ) -> impl Iterator<Item = Cow<'n, Element>> + use<'s, 'n> {
        self.numbered_elements(path, definition)
            .map(|(_, element)| element)
    }

    /// [`Self::elements`], each with its number among
    /// [`SubcircuitDef::elements`].
    pub fn numbered_elements<'s>(
        &'s self,
        path: &str,
        definition: &'n SubcircuitDef,
    ) -> impl Iterator<Item = (usize, Cow<'n, Element>)> + use<'s, 'n> {
        let choice = self.choice(path);
        let of_branches = choice.clone();
        let has = move |scope: &str| {
            let choice = of_branches.as_ref();
            scope == definition.name || choice.is_some_and(|choice| choice.taken.contains(scope))
        };
        definition
            .scoped_cards()
            .into_iter()
            .flat_map(move |(scope, cards)| {
                let taken = has(scope);
                cards.elements.iter().map(move |element| (taken, element))
            })
            .enumerate()
            .filter(|(_, (taken, _))| *taken)
            .map(move |(number, (_, element))| {
                let masters = choice.as_ref().map(|choice| &choice.masters);
                let master = masters
                    .filter(|masters| !masters.is_empty())
                    .and_then(|masters| masters.get(&element.name.to_ascii_uppercase()));
                let element = match (master, &element.kind) {
                    (Some(master), ElementKind::Subcircuit { params, .. }) => {
                        let mut bound = element.clone();
                        bound.kind = ElementKind::Subcircuit {
                            subckt_name: master.clone(),
                            params: params.clone(),
                        };
                        Cow::Owned(bound)
                    }
                    _ => Cow::Borrowed(element),
                };
                (number, element)
            })
    }

    /// Every element of `definition`, each with whether it counts in the
    /// deck: one in an `.if` branch does when some instance takes the branch.
    /// So does every element while what some instance takes is not known.
    pub fn elements_and_use<'s>(
        &'s self,
        definition: &'n SubcircuitDef,
    ) -> impl Iterator<Item = (&'n Element, bool)> + use<'s, 'n> {
        definition
            .scoped_cards()
            .into_iter()
            .flat_map(|(scope, cards)| {
                let in_use = self.reads(scope);
                cards.elements.iter().map(move |element| (element, in_use))
            })
    }

    /// Each `.if` branch that no instance takes of a subcircuit the deck has
    /// instances of, with the subcircuit's name. None while what some
    /// instance takes is not known.
    pub(crate) fn branches_not_taken(&self) -> Vec<(&'n str, &'n BodyBranch)> {
        fn gather<'n>(
            name: &'n str,
            body: &'n SubcircuitBody,
            taken: &HashSet<String>,
            found: &mut Vec<(&'n str, &'n BodyBranch)>,
        ) {
            let (_, blocks) = body.stretches();
            for branch in blocks.iter().flat_map(|(block, _)| &block.branches) {
                if taken.contains(&branch.scope) {
                    gather(name, &branch.body, taken, found);
                } else {
                    found.push((name, branch));
                }
            }
        }
        let choices = self.choices();
        let mut found = Vec::new();
        if choices.incomplete.get() {
            return found;
        }
        for definition in &self.netlist.subcircuits {
            if choices.expanded.contains(&definition.name) {
                gather(
                    &definition.name,
                    &definition.body,
                    &choices.taken,
                    &mut found,
                );
            }
        }
        found
    }

    /// The branches, among the lines of the file `source`, that the
    /// instances of a subcircuit decide, and which of them they take
    /// together. No instance takes any while what some take is not known.
    pub(crate) fn branches_in(&self, source: Option<&Path>) -> InstanceBranches {
        let mut found = InstanceBranches::default();
        let mut numbers = HashMap::new();
        let mut blocks = 0;
        for definition in &self.netlist.subcircuits {
            for block in definition.body.blocks() {
                for branch in &block.branches {
                    let lines = branch
                        .lines(&definition.name)
                        .filter(|region| region.source.as_deref() == source)
                        .map(|region| region.lines);
                    if let Some(lines) = lines {
                        numbers.insert(branch.scope.as_str(), found.branches.len());
                        found.branches.push(BranchLines {
                            block: blocks,
                            lines,
                        });
                    }
                }
                blocks += 1;
            }
        }
        if numbers.is_empty() || self.choices().incomplete.get() {
            return found;
        }
        for (definition, around) in &self.choices().readings {
            let numbers = around
                .iter()
                .filter_map(|scope| numbers.get(scope.as_str()));
            let mut taken = numbers.copied().collect::<Vec<_>>();
            taken.sort_unstable();
            let reading = InstanceReading {
                subcircuit: name_without_branches(definition).into_owned(),
                taken,
            };
            if !found.readings.contains(&reading) {
                found.readings.push(reading);
            }
        }
        found
            .readings
            .sort_by(|one, two| (&one.subcircuit, &one.taken).cmp(&(&two.subcircuit, &two.taken)));
        found
    }

    /// The lines of each branch that stands in no other, of the subcircuits
    /// the deck has no instance of. None while that is not known.
    pub(crate) fn branches_without_instance(&self) -> Vec<UnreadSourceRegion> {
        let choices = self.choices();
        if choices.incomplete.get() {
            return Vec::new();
        }
        let definitions = self.netlist.subcircuits.iter();
        definitions
            .filter(|definition| !choices.expanded.contains(&definition.name))
            .flat_map(|definition| {
                let (_, blocks) = definition.body.stretches();
                let branches = blocks.iter().flat_map(|(block, _)| &block.branches);
                branches.filter_map(|branch| branch.lines(&definition.name))
            })
            .collect()
    }

    /// The refusal of the first instance that takes a branch with a card
    /// that could not be read.
    pub(crate) fn unreadable_branch(&self) -> Option<ParseError> {
        let (instance, card) = self.choices().unreadable.as_ref()?;
        Some(card.refused_to(instance))
    }

    /// Whether what is filed under `scope` counts in the deck: it is in no
    /// branch, or in one that an instance takes. So does everything while
    /// what some instance takes is not known.
    pub(crate) fn reads(&self, scope: &str) -> bool {
        if !self.choosing {
            return true;
        }
        let branches = self.branches.get_or_init(|| {
            let definitions = self.netlist.subcircuits.iter();
            definitions
                .flat_map(|definition| definition.body.branches())
                .map(|branch| branch.scope.as_str())
                .collect()
        });
        let innermost = around(scope).find(|around| branches.contains(around));
        innermost.is_none_or(|branch| {
            let choices = self.choices();
            choices.incomplete.get() || choices.taken.contains(branch)
        })
    }

    /// The card of the part `part` of the expanded deck (`X1.X2.R1`), and for
    /// a part in a subcircuit the instance that holds it. A part that the
    /// expansion or the build made of a card (`X1.D1:RS`) is at that card.
    pub(crate) fn place_of(&self, part: &str) -> Option<CardPlace> {
        let without_copies;
        let part = if part.contains("#M") {
            without_copies = without_copy_numbers(part);
            &without_copies
        } else {
            part
        };
        let origins = &self.netlist.element_origins;
        if let Some(card) = origins.get(&element_origin_key(None, part)) {
            return Some(CardPlace {
                card: card.clone(),
                used_by: None,
            });
        }
        part.rmatch_indices(['.', ':']).find_map(|(end, _)| {
            let (owner, name) = (&part[..end], &part[end + 1..]);
            let whole = self.place_of(owner)?;
            let card = self
                .definition_of(owner)
                .and_then(|definition| self.card_in(owner, definition, name));
            Some(match card {
                Some(card) => CardPlace {
                    card,
                    used_by: Some((owner.to_owned(), whole.card)),
                },
                None => whole,
            })
        })
    }

    /// The card `name` of the body the instance `path` has of `definition`.
    fn card_in(
        &self,
        path: &str,
        definition: &SubcircuitDef,
        name: &str,
    ) -> Option<NetlistSourceLocation> {
        let choice = self.choice(path);
        let has = |scope: &str| {
            scope == definition.name
                || choice
                    .as_ref()
                    .is_some_and(|choice| choice.taken.contains(scope))
        };
        let origins = &self.netlist.element_origins;
        let mut scopes = definition.scoped_cards().into_iter();
        scopes.find_map(|(scope, _)| {
            let card = has(scope).then(|| origins.get(&element_origin_key(Some(scope), name)));
            card.flatten().cloned()
        })
    }

    /// The subcircuit the instance `path` is an instance of.
    fn definition_of(&self, path: &str) -> Option<&'n SubcircuitDef> {
        let master = |element: &Element| match &element.kind {
            ElementKind::Subcircuit { subckt_name, .. } => Some(subckt_name.clone()),
            _ => None,
        };
        let name = match self.top_level_instance(path) {
            Some(instance) => master(instance),
            None => path.rmatch_indices(['.', ':']).find_map(|(end, _)| {
                let (holder, name) = (&path[..end], &path[end + 1..]);
                self.elements(holder, self.definition_of(holder)?)
                    .find(|element| element.name.eq_ignore_ascii_case(name))
                    .and_then(|element| master(&element))
            }),
        }?;
        // A name defined twice binds its first definition.
        self.netlist
            .subcircuits
            .iter()
            .find(|definition| definition.name.eq_ignore_ascii_case(&name))
    }

    /// What the instance `path` chose, if it had a choice. Only the X line at
    /// the top level that holds it is expanded, unless values drawn at random
    /// are read there: those follow what the other cards draw.
    fn choice(&self, path: &str) -> Option<Arc<InstanceChoice>> {
        if !self.choosing {
            return None;
        }
        let path = path.to_ascii_uppercase();
        if self.choices.get().is_none() {
            let mut lines = self.lines.borrow_mut();
            let lines = lines.get_or_insert_with(|| LineByLine::new(self.netlist));
            if let Some(choices) = lines.up_to(&path) {
                return choices.instances.get(&path).cloned();
            }
        }
        self.choices().instances.get(&path).cloned()
    }

    fn choices(&self) -> &InstanceChoices {
        self.choices.get_or_init(|| {
            if self.choosing {
                instance_choices(self.netlist, &NoAbort)
            } else {
                InstanceChoices::default()
            }
        })
    }
}

/// `path` without the numbers of the extra copies an instance of several is
/// expanded into: `X1#M2.R1` is written where `X1.R1` is.
fn without_copy_numbers(path: &str) -> String {
    let mut copies = path.split("#M");
    let mut written = copies.next().unwrap_or_default().to_owned();
    for copy in copies {
        written.push_str(copy.trim_start_matches(|digit: char| digit.is_ascii_digit()));
    }
    written
}

/// The choices of a deck's instances, worked out for one X line of its top
/// level at a time.
struct LineByLine<'n> {
    netlist: &'n Netlist,
    flattener: Flattener<'n>,
    /// The parameters of the top level.
    scope: ParamContext,
    /// The lines not expanded yet, by name in upper case.
    waiting: HashMap<String, Vec<&'n Element>>,
}

impl<'n> LineByLine<'n> {
    fn new(netlist: &'n Netlist) -> Self {
        let mut flattener = for_choices(netlist, true);
        let scope = flattener.begin(netlist);
        let mut waiting = HashMap::<_, Vec<_>>::new();
        for element in &netlist.elements {
            if !flattener.passes_over(element) {
                let lines = waiting.entry(element.name.to_ascii_uppercase());
                lines.or_default().push(element);
            }
        }
        Self {
            netlist,
            flattener,
            scope,
            waiting,
        }
    }

    /// The choices once the lines that hold the instance `path`, in upper
    /// case, are expanded. None when one of those read so far makes a random
    /// draw.
    fn up_to(&mut self, path: &str) -> Option<&InstanceChoices> {
        let _numbers = crate::spice_number::read_numbers_as(self.netlist.number_reading());
        let lines = around(path).filter_map(|name| self.waiting.remove(name));
        for line in lines.flatten() {
            let origins = &self.netlist.element_origins;
            let mut placed = Vec::new();
            if let Err(error) = self.flattener.flatten_root_element(
                line,
                &self.scope,
                origins,
                &mut placed,
                &NoAbort,
            ) {
                log::debug!(
                    "the .if branches in {} are known in part: {error}",
                    line.name
                );
            }
        }
        (draws_of(&self.flattener, self.netlist) == 0)
            .then_some(self.flattener.instance_choices.as_ref())
            .flatten()
    }
}

/// Expand `netlist` for what its instances choose alone. An instance that
/// cannot be expanded is left out: the run that expands it reports why.
fn instance_choices(netlist: &Netlist, abort: &dyn AbortSignal) -> InstanceChoices {
    let (choices, draws) = expand_for_choices(netlist, true, abort);
    if draws == 0 {
        return choices;
    }
    // A choice can follow a value drawn after those of the other elements.
    expand_for_choices(netlist, false, abort).0
}

/// What the instances of `netlist` choose, and how many random draws that
/// took. The other elements are read too unless `instances_only`.
fn expand_for_choices(
    netlist: &Netlist,
    instances_only: bool,
    abort: &dyn AbortSignal,
) -> (InstanceChoices, u64) {
    let mut flattener = for_choices(netlist, instances_only);
    let expanded = flattener.flatten_with_abort(netlist, abort);
    let choices = flattener.instance_choices.take().unwrap_or_default();
    if let Err(error) = expanded {
        log::debug!("the instances' .if branches are known in part: {error}");
        choices.incomplete.set(true);
    }
    (choices, draws_of(&flattener, netlist))
}

fn for_choices(netlist: &Netlist, instances_only: bool) -> Flattener<'_> {
    let mut flattener = Flattener::with_models_config(
        &netlist.subcircuits,
        &netlist.models,
        FlattenerConfig::default(),
    );
    flattener.diagnostic_best_effort = true;
    flattener.choices_alone = true;
    flattener.instance_choices = Some(InstanceChoices {
        instances_only,
        ..InstanceChoices::default()
    });
    flattener
}

/// How many random draws the expansion of `netlist` by `flattener` made.
fn draws_of(flattener: &Flattener<'_>, netlist: &Netlist) -> u64 {
    flattener.random.position() - netlist.params.draws_of_the_parse()
}
