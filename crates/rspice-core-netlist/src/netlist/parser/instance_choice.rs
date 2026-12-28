//! The `.if` blocks of a subcircuit that each of its instances decides.
//!
//! A condition is decided as its card is read when nothing it reads can
//! differ between instances. Otherwise every branch is read, each once and
//! apart from the others, and the block keeps its place in the body for the
//! flattener to decide with each instance's own values, known at the point
//! where the condition stands. In a subcircuit the deck has no instance of,
//! nobody knows what the parameters of its `.SUBCKT` line would be.
//!
//! Such a branch holds what an instance can have of its own. A card there
//! that sets something for the whole deck, or that cannot be read, is refused
//! to the instances that take the branch, and is nothing to a deck of which
//! none does.

use rustc_hash::FxHashSet;

use super::state::{FrameRole, OpenBranch};
use super::*;
use crate::netlist::element_origin_key;
use crate::netlist::expr::{BehavioralPreparationError, draws_random_sample};
use crate::netlist::local_names::{
    BranchPath, ConditionalNames, LocalNames, Surrounding, local_names_mut, resolve,
};
use crate::netlist::subcircuit_body::{BodyBranch, ConditionalBlock, filed_in};

/// Names, in upper case, whose meaning an instance can change.
#[derive(Debug, Clone, Default)]
pub(super) struct VaryingNames {
    parameters: FxHashSet<String>,
    functions: FxHashSet<String>,
}

/// What a condition reads that an instance can change.
#[derive(Debug, Clone)]
pub(super) enum InstanceValue {
    Parameter(String),
    Function(String),
    RandomFunction(String),
}

impl std::fmt::Display for InstanceValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parameter(name) => write!(f, "the parameter {name}"),
            Self::Function(name) => write!(f, "the function {name}"),
            Self::RandomFunction(name) => write!(f, "the random function {name}"),
        }
    }
}

/// An open `.if` block that each instance decides.
#[derive(Debug, Clone)]
pub(super) struct InstanceBlock {
    pub(super) depends_on: InstanceValue,
    /// The branches read so far.
    pub(super) branches: Vec<BodyBranch>,
}

impl InstanceBlock {
    pub(super) fn on(value: InstanceValue) -> Self {
        Self {
            depends_on: value,
            branches: Vec::new(),
        }
    }
}

impl ParseState {
    /// The first thing `expression` reads, where the next card stands, that
    /// an instance of the subcircuit around it can change.
    pub(super) fn instance_value_read_by(
        &self,
        expression: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Option<InstanceValue>, ParseWithAbortError> {
        let (Some(instances), Some(subcircuit)) = (&self.instance_names, self.open_subcircuit())
        else {
            return Ok(None);
        };
        let scope = self.condition_scope();
        let is_placed = instances.places(&subcircuit.def.name);
        let mut found = None;
        scope
            .expression_reads_with_abort(
                expression,
                |name, is_call| {
                    let name = name.to_ascii_uppercase();
                    // `LIMIT` draws with two arguments and clamps with three;
                    // taking a clamp for a draw changes no instance's answer.
                    let draws = is_call
                        && !scope.has_function(&name)
                        && [0, 2].iter().any(|&argc| draws_random_sample(&name, argc));
                    let varies = draws
                        || instances.gives(&subcircuit.def.name, &name)
                        || self.subckt_stack.iter().any(|frame| {
                            if is_call {
                                frame.varying.functions.contains(&name)
                            } else {
                                frame.varying.parameters.contains(&name)
                                    || (!is_placed
                                        && line::subckt_formal_param_contains(&frame.def, &name))
                            }
                        });
                    if varies {
                        found = Some(match (draws, is_call) {
                            (true, _) => InstanceValue::RandomFunction(name),
                            (false, true) => InstanceValue::Function(name),
                            (false, false) => InstanceValue::Parameter(name),
                        });
                    }
                    varies
                },
                abort,
            )
            .map_err(|error| match error {
                BehavioralPreparationError::Aborted => ParseWithAbortError::Aborted,
                BehavioralPreparationError::Semantic(error) => {
                    ParseError::InvalidValue(error.to_string()).into()
                }
            })?;
        Ok(found)
    }

    /// Note which parameters of the `.SUBCKT` line just read have a default
    /// that an instance can change. The names its X lines set are known
    /// without this.
    pub(super) fn note_varying_defaults(
        &mut self,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        if self.instance_names.is_none() {
            return Ok(());
        }
        let Some(frame) = self.subckt_stack.last() else {
            return Ok(());
        };
        // A default may read one written after it.
        let mut fixed = frame.def.expr_params.clone();
        loop {
            let undecided = fixed.len();
            let mut still_fixed = Vec::with_capacity(undecided);
            for (name, text) in fixed {
                if self.instance_value_read_by(&text, abort)?.is_none() {
                    still_fixed.push((name, text));
                } else if let Some(frame) = self.subckt_stack.last_mut() {
                    frame.varying.parameters.insert(name.to_ascii_uppercase());
                }
            }
            if still_fixed.len() == undecided {
                return Ok(());
            }
            fixed = still_fixed;
        }
    }

    /// Note which of the parameters `names`, just defined by a card of the
    /// innermost open body, take their values from something an instance can
    /// change.
    pub(super) fn note_varying_parameters(
        &mut self,
        names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        if self.instance_names.is_none() {
            return Ok(());
        }
        for name in names {
            let Some(frame) = self.subckt_stack.last_mut() else {
                break;
            };
            let cards = frame.def.body.open();
            let Some((_, text)) = cards
                .expr_params
                .iter()
                .find(|(defined, _)| defined.eq_ignore_ascii_case(name))
            else {
                continue;
            };
            let text = text.clone();
            if self.instance_value_read_by(&text, abort)?.is_some()
                && let Some(frame) = self.subckt_stack.last_mut()
            {
                frame.varying.parameters.insert(name.to_ascii_uppercase());
            }
        }
        Ok(())
    }

    /// Start reading a branch of the innermost block, opened by the
    /// directive at `origin`.
    pub(super) fn open_instance_branch(
        &mut self,
        condition: Option<String>,
        origin: &NetlistSourceLocation,
    ) {
        let around = self
            .subckt_stack
            .last()
            .expect("only a subcircuit's `.if` is left to its instances");
        // Named by where it is written, as the deck's own names cannot be.
        let first = format!("{}@{}", around.qualified_name, origin.line);
        let scope = std::iter::once(first.clone())
            .chain((2..).map(|number| format!("{first}_{number}")))
            .find(|scope| self.branch_scopes.insert(scope.to_ascii_uppercase()))
            .expect("the numbers do not run out");
        let owner = &around.def;
        let frame = SubcktFrame {
            role: FrameRole::Branch(OpenBranch {
                condition,
                unread: None,
                warnings: Vec::new(),
            }),
            text: Default::default(),
            def: SubcircuitDef {
                name: owner.name.clone(),
                ports: owner.ports.clone(),
                optional_ports: owner.optional_ports.clone(),
                body: {
                    let mut body = crate::netlist::SubcircuitBody::default();
                    body.reading = owner.body.reading;
                    body
                },
                params: owner.params.clone(),
                expr_params: owner.expr_params.clone(),
                string_params: owner.string_params.clone(),
                local_options: Default::default(),
                library_ref: None,
                nested_subcircuits: Vec::new(),
            },
            qualified_name: scope,
            opened_at: origin.clone(),
            // What a branch draws as it is read is drawn again for each
            // instance that takes it, so it moves no other card's draws.
            local_params: around.local_params.isolated_random_clone(),
            element_names: Default::default(),
            varying: VaryingNames::default(),
        };
        self.scopes.open();
        self.subckt_stack.push(frame);
    }

    /// Finish the branch being read at the directive `closed_at`.
    pub(super) fn close_instance_branch(
        &mut self,
        closed_at: &NetlistSourceLocation,
        line: usize,
    ) -> Result<BodyBranch, ParseError> {
        let error = |message: String| ParseError::Syntax { line, message };
        if let Some(machine) = &self.open_machine {
            return Err(error(format!(
                "the .machine block opened at line {} has no .endmachine before the end of its \
                 .if branch",
                machine.opened_at()
            )));
        }
        let frame = self
            .subckt_stack
            .pop()
            .expect("an open branch has a frame of its own");
        let FrameRole::Branch(branch) = frame.role else {
            return Err(error(format!(
                "the .subckt '{}' opened at {} has no .ends before the end of its .if branch",
                frame.def.name, frame.opened_at
            )));
        };
        self.scopes.close(frame.local_params);
        let SubcircuitDef {
            body,
            nested_subcircuits,
            ..
        } = frame.def;
        if let Some(around) = self.subckt_stack.last_mut() {
            around.def.nested_subcircuits.extend(nested_subcircuits);
        }
        Ok(BodyBranch {
            condition: branch.condition,
            opened_at: frame.opened_at,
            closed_at: closed_at.clone(),
            scope: frame.qualified_name,
            body,
            unread: branch.unread,
            warnings: branch.warnings,
        })
    }

    /// Leave `error`, a refusal of the card at `origin`, to the instances
    /// that take the branch the card is in. It is given back when the card
    /// is in no such branch, and when it is about the deck's size.
    pub(super) fn leave_to_instances(
        &mut self,
        error: ParseError,
        line_num: usize,
        origin: &NetlistSourceLocation,
        included: bool,
    ) -> Result<(), ParseError> {
        match self.open_branch() {
            Some(branch) if !matches!(error, ParseError::ResourceLimit(_)) => {
                branch
                    .unread
                    .get_or_insert_with(|| UnreadCard::new(error, origin, line_num, included));
                Ok(())
            }
            _ => Err(error),
        }
    }

    /// Whether the branch being read already has a card that could not be
    /// read, which may be the `.subckt` an `.ends` closes.
    pub(super) fn branch_is_unreadable(&mut self) -> bool {
        self.open_branch()
            .is_some_and(|branch| branch.unread.is_some())
    }

    /// Keep the warnings after the first `earlier`, those of the card just
    /// read, with the branch the card is in.
    pub(super) fn keep_warnings_with_branch(&mut self, earlier: usize) {
        if self.diagnostics.len() <= earlier || self.open_branch().is_none() {
            return;
        }
        let warnings = self.diagnostics.split_off(earlier);
        if let Some(branch) = self.open_branch() {
            branch.warnings.extend(warnings);
        }
    }

    /// The innermost branch being read that each instance decides.
    fn open_branch(&mut self) -> Option<&mut OpenBranch> {
        let frames = self.subckt_stack.iter_mut().rev();
        frames
            .filter_map(|frame| match &mut frame.role {
                FrameRole::Branch(branch) => Some(branch),
                FrameRole::Subcircuit => None,
            })
            .next()
    }

    /// Put a block whose `.endif` was read in its place in the body.
    pub(super) fn finish_instance_block(&mut self, block: InstanceBlock) {
        let around = self
            .subckt_stack
            .last_mut()
            .expect("the block stands in a subcircuit");
        // What a branch defines is unknown after the block: it depends on
        // the branch taken.
        for cards in block.branches.iter().flat_map(|branch| branch.body.cards()) {
            for name in cards.parameter_names() {
                around.local_params.forget_parameter(name);
                around.varying.parameters.insert(name.to_ascii_uppercase());
            }
            for function in &cards.functions {
                around
                    .local_params
                    .leave_function_to_instances(&function.name);
                around
                    .varying
                    .functions
                    .insert(function.name.to_ascii_uppercase());
            }
        }
        around.def.body.push_block(ConditionalBlock {
            branches: block.branches,
        });
    }

    /// The refusal of the card `head` starts, when it sets something for the
    /// whole deck and stands in a branch that each instance decides.
    pub(super) fn whole_deck_card_refusal(&self, head: &str, line: usize) -> Option<ParseError> {
        if self.conditionals_suppress() {
            return None;
        }
        let block = self.open_instance_block()?;
        if !applies_to_whole_deck(head) {
            return None;
        }
        let subcircuit = self
            .open_subcircuit()
            .map(|frame| frame.def.name.as_str())
            .unwrap_or_default();
        Some(ParseError::Syntax {
            line,
            message: format!(
                "{} applies to the whole deck, so it cannot stand in an .if branch that depends \
                 on {} of subcircuit '{subcircuit}', which can differ between instances. Move it \
                 outside the .if.",
                head.to_ascii_uppercase(),
                block.depends_on,
            ),
        })
    }

    /// The subcircuits around the next card, innermost first, and what each
    /// has declared so far.
    fn surroundings(&self) -> Vec<Surrounding<'_>> {
        let mut around: Vec<Surrounding<'_>> = Vec::new();
        let mut blocks = 0;
        let mut open_blocks = self.open_instance_blocks();
        for frame in &self.subckt_stack {
            if frame.role == FrameRole::Subcircuit {
                around.push(Surrounding {
                    subcircuit: &frame.qualified_name,
                    stretches: Vec::new(),
                    place: BranchPath::new(),
                });
            }
            let Some(subcircuit) = around.last_mut() else {
                continue;
            };
            if frame.role != FrameRole::Subcircuit
                && let Some(block) = open_blocks.next()
            {
                let number = blocks;
                blocks += 1;
                for (index, branch) in block.branches.iter().enumerate() {
                    let mut place = subcircuit.place.clone();
                    place.push((number, index));
                    let stretches = &mut subcircuit.stretches;
                    branch.body.place_names(&place, &mut blocks, stretches);
                }
                subcircuit.place.push((number, block.branches.len()));
            }
            let place = subcircuit.place.clone();
            let stretches = &mut subcircuit.stretches;
            frame.def.body.place_names(&place, &mut blocks, stretches);
        }
        around.reverse();
        around
    }

    /// Point every element of `subcircuit`, whose `.ends` was read, at the
    /// models and subcircuits its names mean there.
    pub(super) fn bind_local_names(&self, qualified_name: &str, subcircuit: &mut SubcircuitDef) {
        let declared = subcircuit
            .body
            .placed_cards_mut()
            .into_iter()
            .map(|(place, cards)| (place, std::mem::take(&mut cards.declared)))
            .collect::<Vec<(BranchPath, LocalNames)>>();
        let mut around = vec![Surrounding {
            subcircuit: qualified_name,
            stretches: declared
                .iter()
                .map(|(place, names)| (place.clone(), names))
                .collect(),
            place: BranchPath::new(),
        }];
        around.extend(self.surroundings());
        for (place, cards) in subcircuit.body.placed_cards_mut() {
            around[0].place = place;
            for element in &mut cards.elements {
                for (reference, name) in local_names_mut(&mut element.kind) {
                    let key = name.to_ascii_uppercase();
                    if let Some(local) = resolve(&around, 0, reference, &key) {
                        *name = local;
                    }
                }
            }
        }
        if !subcircuit.body.has_blocks() {
            return;
        }
        subcircuit.body.conditional_names = Some(Box::new(ConditionalNames::gather(&around)));
        let cards = subcircuit.body.placed_cards_mut();
        for ((_, cards), (_, names)) in cards.into_iter().zip(declared) {
            cards.declared = names;
        }
    }
}

/// A card refused once every card is read.
pub(in crate::netlist) struct LateRefusal {
    /// What the card's names are filed under; `None` at the top level.
    pub(in crate::netlist) scope: Option<String>,
    /// The element the card wrote, when it wrote one.
    pub(in crate::netlist) element: Option<String>,
    pub(in crate::netlist) origin: Option<NetlistSourceLocation>,
    pub(in crate::netlist) error: ParseError,
}

impl LateRefusal {
    /// The refusal `error` of `element`, written in `scope`.
    pub(in crate::netlist) fn of_element(
        error: ParseError,
        scope: &str,
        element: &Element,
        origins: &crate::netlist::ElementOrigins,
    ) -> Self {
        let key = element_origin_key(Some(scope), &element.name);
        Self {
            scope: Some(scope.to_owned()),
            element: Some(element.name.clone()),
            origin: origins.get(&key).cloned(),
            error,
        }
    }
}

/// Leave each of `refusals` that is about a card in an `.if` branch to the
/// instances that take the branch, without the element the card wrote, and
/// return the first that is not.
pub(in crate::netlist) fn leave_late_refusals(
    subcircuits: &mut [SubcircuitDef],
    refusals: Vec<LateRefusal>,
) -> Result<(), ParseError> {
    for refusal in refusals {
        let around = refusal
            .scope
            .as_deref()
            .and_then(|scope| branch_around(subcircuits, scope));
        let Some((branch, opened_at)) = around else {
            return Err(refusal.error);
        };
        let origin = refusal.origin.unwrap_or(opened_at);
        let card = UnreadCard::new(refusal.error, &origin, origin.line, false);
        keep_unread(subcircuits, &branch, &card);
        if let (Some(scope), Some(element)) = (&refusal.scope, &refusal.element) {
            remove_element(subcircuits, scope, element);
        }
    }
    Ok(())
}

fn remove_element(subcircuits: &mut [SubcircuitDef], scope: &str, name: &str) {
    for definition in subcircuits {
        for (found, cards) in definition.scoped_cards_mut() {
            if found == scope {
                cards
                    .elements
                    .retain(|element| !element.name.eq_ignore_ascii_case(name));
            }
        }
        remove_element(&mut definition.nested_subcircuits, scope, name);
    }
}

/// Check that every coupling names inductors its scope has. A coupling in
/// an `.if` branch that names another is left to the instances.
pub(super) fn check_couplings(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    while let Err(error) =
        validate_mutual_inductor_semantic_records_with_abort(&state.mutual_inductor_records, abort)
    {
        let ParseWithAbortError::Parse(ParseError::UndefinedMutualInductorReference(refused)) =
            error
        else {
            return Err(error);
        };
        let (name, origin) = (
            refused.authored_coupling_name.clone(),
            refused.origin.clone(),
        );
        // An element is filed by its scope, so its origin tells which.
        let origins = &state.element_origins;
        let scope = state
            .subcircuits
            .iter()
            .flat_map(SubcircuitDef::scoped_cards)
            .map(|(scope, _)| scope)
            .find(|scope| origins.get(&element_origin_key(Some(scope), &name)) == Some(&origin))
            .map(str::to_owned);
        let refusal = LateRefusal {
            scope,
            element: Some(name.clone()),
            origin: Some(origin.clone()),
            error: ParseError::UndefinedMutualInductorReference(refused),
        };
        leave_late_refusals(&mut state.subcircuits, vec![refusal])?;
        state.mutual_inductor_records.retain(|record| {
            !matches!(record, MutualInductorSemanticRecord::Coupling { authored_name, origin: at, .. }
                if *authored_name == name && *at == origin)
        });
    }
    Ok(())
}

/// The innermost branch that what is filed under `scope` is in: its own
/// scope, and the directive that opens it.
fn branch_around(
    subcircuits: &[SubcircuitDef],
    scope: &str,
) -> Option<(String, NetlistSourceLocation)> {
    subcircuits
        .iter()
        .flat_map(|definition| definition.body.branches())
        .filter(|branch| branch.holds(scope))
        .max_by_key(|branch| branch.scope.len())
        .map(|branch| (branch.scope.clone(), branch.opened_at.clone()))
}

impl ParseState {
    /// Whether what is filed under `scope` is in a branch that each instance
    /// decides, read already or being read.
    pub(super) fn is_in_branch(&self, scope: &str) -> bool {
        let read = self.subcircuits.iter().map(|definition| &definition.body);
        let reading = self.subckt_stack.iter().map(|frame| &frame.def.body);
        let earlier = self
            .open_instance_blocks()
            .flat_map(|block| &block.branches);
        read.chain(reading)
            .flat_map(|body| body.branches())
            .chain(earlier)
            .any(|branch| branch.holds(scope))
            || self.subckt_stack.iter().any(|frame| {
                frame.role != FrameRole::Subcircuit && filed_in(&frame.qualified_name, scope)
            })
    }
}

fn keep_unread(subcircuits: &mut [SubcircuitDef], branch: &str, card: &UnreadCard) {
    for definition in subcircuits {
        definition.body.keep_unread(branch, card);
        keep_unread(&mut definition.nested_subcircuits, branch, card);
    }
}

/// Refuse the deck when an instance takes a branch with a card that could
/// not be read, and add what the parser warned of in the branches that are
/// taken to what it says of the deck.
pub(super) fn settle_branches(netlist: &mut Netlist) -> Result<(), ParseError> {
    let branches = || {
        let definitions = netlist.subcircuits.iter();
        definitions.flat_map(|definition| definition.body.branches())
    };
    if !branches().any(|branch| branch.unread.is_some() || !branch.warnings.is_empty()) {
        return Ok(());
    }
    let bodies = InstanceBodies::new(netlist);
    if let Some(refusal) = bodies.unreadable_branch() {
        return Err(refusal);
    }
    let warnings = branches()
        .filter(|branch| bodies.reads(&branch.scope))
        .flat_map(|branch| branch.warnings.clone())
        .collect::<Vec<_>>();
    netlist.diagnostics.extend(warnings);
    Ok(())
}

/// Refuse a device whose model card settles what the device is made of, or
/// how, as the deck is read, when an `.if` branch the device stands outside
/// declares the card: which card it is differs between instances.
pub(super) fn refuse_models_read_before_the_choice(state: &ParseState) -> Result<(), ParseError> {
    let with_choice = state
        .subcircuits
        .iter()
        .filter(|definition| definition.body.has_blocks());
    for (scope, element) in with_choice.flat_map(|definition| {
        let cards = definition.scoped_cards();
        cards
            .into_iter()
            .flat_map(|(scope, cards)| cards.elements.iter().map(move |element| (scope, element)))
    }) {
        let ElementKind::Xspice {
            model,
            pspice_u_timing,
            ..
        } = &element.kind
        else {
            continue;
        };
        let reads_its_card = pspice_u_timing.is_some()
            || elements::is_recorded_yadc(element)
            || state.urc_lines.holds(element, Some(scope));
        if !reads_its_card {
            continue;
        }
        let timing = pspice_u_timing.iter().flat_map(|timing| {
            [&timing.timing_model, &timing.io_model]
                .into_iter()
                .flatten()
        });
        let Some((_, model)) = std::iter::once(model)
            .chain(timing)
            .find_map(|name| ConditionalNames::split(name))
        else {
            continue;
        };
        let name = element
            .name
            .strip_prefix(elements::YADC_PREFIX)
            .unwrap_or(&element.name);
        let message = format!(
            "'{name}' uses the model '{model}', which an .if branch that can differ between \
             instances defines. Put '{name}' in that branch, or define the model outside the .if."
        );
        let origin = state
            .element_origins
            .get(&element_origin_key(Some(scope), &element.name));
        return Err(match origin {
            Some(origin) => ParseError::Syntax {
                line: origin.line,
                message: format!("{origin}: {message}"),
            },
            None => ParseError::InvalidValue(message),
        });
    }
    Ok(())
}

/// Whether the dot card `head` starts sets something for the whole deck
/// wherever it stands. What a subcircuit has of its own, elements,
/// parameters, functions, models, nested subcircuits and starting voltages,
/// does not; nor does a card nothing reads, which is reported where it is
/// read.
fn applies_to_whole_deck(head: &str) -> bool {
    const CARDS: &[&str] = &[
        ".ASSERT",
        ".CODEMODEL",
        ".CONNECTRULES",
        ".DATA",
        ".ENDDATA",
        ".ESAVE",
        ".GLOBAL",
        ".INITCOND",
        ".LOADBIAS",
        ".MEAS",
        ".MEASURE",
        ".PLOT",
        ".PREPROCESS",
        ".PRINT",
        ".PROBE",
        ".RSPICE_AUTO_BRIDGE_FAMILY",
        ".RSPICE_AUTO_BRIDGE_PARAM",
        ".RSPICE_AUTO_BRIDGE_TEMPLATE",
        ".SAVE",
        ".SAVEBIAS",
        ".SPEF_INCLUDE",
        ".TEMP",
        ".TOLERANCE",
        ".VEC",
        ".WAVE",
    ];
    head.starts_with('.')
        && (CARDS.iter().any(|card| card.eq_ignore_ascii_case(head))
            || commands::analysis::is_analysis_directive(head)
            || option_names::is_options_card(head)
            || is_veriloga_source_command(head))
}
