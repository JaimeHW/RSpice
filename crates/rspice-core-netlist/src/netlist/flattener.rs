//! Subcircuit flattening - converts hierarchical netlists to flat element lists
//!
//! This module handles the expansion of X (subcircuit instance) elements by:
//! 1. Looking up the subcircuit definition
//! 2. Renaming internal nodes to prevent collisions
//! 3. Mapping external ports to instance connections
//! 4. Recursively handling nested subcircuits
//!
//! # Hierarchy Path Tracking
//!
//! The flattener now uses `HierarchyPath` to track the current position in
//! the design hierarchy. This enables:
//! - Fully-qualified element names (X1.X2.R1)
//! - Hierarchical node naming for waveform access
//! - Proper parameter scoping with precedence resolution

mod bin_families;
mod instance_body;
mod instance_choices;
mod instance_scope;

use super::expr::{
    behavioral_expression_references_runtime_quantity,
    prepare_behavioral_expression_preserving_parameters_with_abort,
    prepare_behavioral_expression_preserving_spelling_with_abort,
    prepare_behavioral_expression_with_abort, validate_prepared_behavioral_runtime_expression,
};
use super::hierarchy_path::HierarchyPath;
use super::local_names::{TakenNames, bind_taken_names};
use super::model_bin::bin_family_names;
use super::param_scope::ParamResolver;
use super::parser::grouped_source_expression;
use super::part_cards::{part_cards, unknown_instance_setting, unusable_setting};
use super::remove_unused::filter_elements_with_abort as filter_removeunused_elements_with_abort;
use super::startup::{
    StartupTarget, UnownedEntries, applied_entries, keep_last_writers, unowned_scoped_entries,
};
use super::{
    BodyCards, ElementParameterDirection, NetlistSourceLocation, ParameterDirectionCapture,
    StartupDirectiveKind,
};
use super::{
    CardError, CardPlace, DeviceInitialConditionDirective, DeviceInitialConditionError,
    DeviceInitialConditionSource, DuplicateSubcircuitPortBindingError, Element, ElementKind,
    GlobalSubcircuitPortBindingError, InitialCondition, ModelDef, ModelValueError, Netlist,
    NodeSet, ParamContext, ParametricValue, ParseError, ParseWithAbortError, RandomState,
    SimulationOptions, SourceMultiplicity, SourceSpec, StartupDirectiveDisposition,
    StartupDirectiveEntry, StartupDirectiveRecord, StartupDirectiveScope, StateMachine,
    SubcircuitDef, ToleranceTrial, UndefinedInstanceValueError, UndefinedSubcircuitError,
    ensure_parse_not_aborted, finish_non_aborting_parse, poll_parse_abort,
    validate_mutual_inductor_references,
};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::config::ExpressionDialect;
use crate::expr::Derivative;
use crate::resource::{ResourceKind, ResourceLimitError};
use bin_families::{BinFamily, BinSize, ExpressionReads, elements_by_family};
use instance_body::{BranchChooser, InstanceBody, name_untaken_definition};
pub use instance_choices::{InstanceBodies, InstanceChoices};
use instance_scope::{InstanceLine, InstanceScope};
use rspice_core_base::statistical_draws;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

// Add source context only to semantic failures. Cancellation must bypass
// diagnostics and deferred-expression recovery without polling the signal again.
fn map_resolution_error(
    error: ParseWithAbortError,
    context: impl FnOnce(ParseError) -> ParseError,
) -> ParseWithAbortError {
    match error {
        ParseWithAbortError::Aborted => ParseWithAbortError::Aborted,
        ParseWithAbortError::Parse(error) => context(error).into(),
    }
}

fn map_preparation_error(
    error: super::expr::BehavioralPreparationError,
    context: impl FnOnce(String) -> ParseError,
) -> ParseWithAbortError {
    match error {
        super::expr::BehavioralPreparationError::Aborted => ParseWithAbortError::Aborted,
        super::expr::BehavioralPreparationError::Semantic(error) => context(error).into(),
    }
}

// Raw scalar syntax preserves complex values and function bindings. Symbolic
// parameter definitions and behavioral-only syntax require prepared expansion.
fn scalar_expression_preserves_bindings(
    expression: &str,
    scope: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<bool, ParseWithAbortError> {
    if scope.has_retained_parameter_expressions() {
        return Ok(false);
    }
    match super::expr::parse_expression_with_abort(expression, abort) {
        Ok(_) => Ok(true),
        Err(super::expr::ParseExpressionWithAbortError::Parse(_)) => Ok(false),
        Err(super::expr::ParseExpressionWithAbortError::Aborted) => {
            Err(ParseWithAbortError::Aborted)
        }
    }
}

#[derive(Clone, Copy)]
struct ScopedModelParameter<'a> {
    model: &'a str,
    parameter: &'a str,
}

fn format_xspice_complex_component(value: Value) -> String {
    let formatted = value.to_string();
    formatted
        .strip_suffix(".0")
        .unwrap_or(formatted.as_str())
        .to_string()
}

//=============================================================================
// Flattener Configuration
//=============================================================================

/// Configuration options for subcircuit flattening
#[derive(Debug, Clone)]
pub struct FlattenerConfig {
    /// Maximum recursion depth to prevent infinite loops
    pub max_depth: usize,
    /// Maximum number of leaf device records emitted after expansion.
    pub max_elements: usize,
    /// Separator character for hierarchical names (default: '.')
    pub hierarchy_separator: char,
    /// Collect expanded instance metadata and resolved real parameter scopes
    pub collect_metadata: bool,
    /// Scope every card of a transistor's bin family to it, not only those
    /// its size can land in: for a study that moves the flattened sizes.
    pub every_bin_card: bool,
}

impl Default for FlattenerConfig {
    fn default() -> Self {
        Self {
            max_depth: 100,
            max_elements: crate::resource::ResourceLimits::default().max_flattened_elements,
            hierarchy_separator: '.',
            collect_metadata: false,
            every_bin_card: false,
        }
    }
}

impl FlattenerConfig {
    /// Create a config optimized for debugging (full hierarchical names)
    pub fn debug() -> Self {
        Self {
            max_depth: 100,
            max_elements: crate::resource::ResourceLimits::default().max_flattened_elements,
            hierarchy_separator: '.',
            collect_metadata: true,
            every_bin_card: false,
        }
    }
}

//=============================================================================
// Hierarchy Metadata
//=============================================================================

/// Metadata about a flattened instance for hierarchy navigation
#[derive(Debug, Clone)]
pub struct InstanceMetadata {
    /// Full hierarchical path to this instance
    pub path: HierarchyPath,
    /// Subcircuit definition name
    pub subcircuit_name: String,
    /// Materialized real instance overrides, in authored order. Symbolic,
    /// string and complex values are omitted; physical M retains its multiplier.
    pub instance_params: Vec<(String, Value)>,
    /// Fully qualified paths of direct expanded child instances
    pub children: Vec<String>,
}

/// Result of flattening a netlist, including any instance-scoped model cards
/// needed by parameterized subcircuits.
#[derive(Debug, Clone)]
pub struct FlattenedNetlist {
    pub elements: Vec<Element>,
    pub scoped_models: Vec<ModelDef>,
    pub scoped_initial_conditions: Vec<InitialCondition>,
    pub scoped_node_sets: Vec<NodeSet>,
    /// Per-instance startup provenance with concrete qualified nodes.
    pub scoped_startup_directives: Vec<StartupDirectiveRecord>,
    /// Which of the deck's startup cards each of those is.
    pub(super) scoped_startup_cards: Vec<usize>,
    pub xspice_auto_bridge_node_hints: Vec<XspiceAutoBridgeNodeHint>,
    /// The nets functional logic parts drive, at the levels each instance
    /// drives, in expansion order.
    pub functional_drive_hints: Vec<FunctionalDriveHint>,
    /// Independently stamped parallel sources, keyed by flattened name.
    /// A sweep of the authored card drives every copy of that card.
    #[doc(hidden)]
    pub parallel_sources: HashMap<String, String>,
    /// The `.model` cards of functional parts the instances were placed from,
    /// each once: those of the deck by their own names, and those read in an
    /// instance's scope by the names they have in `scoped_models`.
    pub part_cards: Vec<String>,
    /// Where each instance hierarchy expansion leaves to the builder (a
    /// Verilog-A module, a generated or shipped compact model) was written,
    /// keyed by its flattened name in upper case, so a refusal raised while
    /// binding it can name the card that wrote it.
    pub external_instance_origins: HashMap<String, NetlistSourceLocation>,
    /// Which `.if` branches each instance took, for
    /// [`InstanceBodies::expanded`]; `None` when no instance has a choice.
    #[doc(hidden)]
    pub instance_choices: Option<InstanceChoices>,
}

/// Scope-derived parameter hint for one flattened XSPICE digital node.
#[derive(Debug, Clone)]
pub struct XspiceAutoBridgeNodeHint {
    pub node: String,
    pub depth: usize,
    pub vcc: Option<Value>,
    pub family: Option<String>,
}

/// One net a functional logic part's output drives, at the levels that
/// instance drives. See [`super::functional_logic_outputs`].
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionalDriveHint {
    /// The net, as the flattened elements name it.
    pub node: String,
    /// The instance, by its flattened name.
    pub part: String,
    /// The instance's `VHIGH`, in volts.
    pub high: Value,
    /// The instance's `VLOW`, in volts.
    pub low: Value,
}

//=============================================================================
// Flattener
//=============================================================================

/// Validate one subcircuit invocation after its actual nodes have been mapped
/// through the parent scope. Both hierarchy flattening and selective interface
/// alias projection use this routine so duplicate/global/arity diagnostics
/// retain identical ordering and typed error payloads.
///
/// `ngspice_global_ports` accepts a `.global` port bound to another node, as
/// ngspice does: the port stays the global net and the parser has already
/// warned that the X line's connection there is not made.
pub(super) fn validate_subcircuit_port_bindings(
    subcircuit: &SubcircuitDef,
    names: SubcircuitInstanceNames<'_>,
    actual_count: usize,
    mapped_ports: &[(&String, String)],
    global_nodes: &HashSet<String>,
    ngspice_global_ports: bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let SubcircuitInstanceNames {
        invoked_subcircuit_name,
        instance_name,
        qualified_instance_name,
    } = names;
    let mut first_bindings = HashMap::<String, (usize, &str)>::new();
    for (index, (formal, actual)) in mapped_ports.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        let canonical_formal = formal.to_ascii_uppercase();
        if let Some((first_index, first_actual)) = first_bindings.get(&canonical_formal) {
            if !first_actual.eq_ignore_ascii_case(actual) {
                return Err(ParseError::DuplicateSubcircuitPortBinding(Box::new(
                    DuplicateSubcircuitPortBindingError {
                        subcircuit_name: subcircuit.name.clone(),
                        canonical_subcircuit_name: subcircuit.name.to_ascii_uppercase(),
                        instance_name: instance_name.to_string(),
                        canonical_instance_name: instance_name.to_ascii_uppercase(),
                        qualified_instance_name: qualified_instance_name.to_string(),
                        formal_port: formal.to_string(),
                        first_position: first_index + 1,
                        conflicting_position: index + 1,
                        first_actual_node: (*first_actual).to_string(),
                        conflicting_actual_node: actual.clone(),
                    },
                ))
                .into());
            }
        } else {
            let formal_is_global = global_nodes.contains(&canonical_formal)
                || formal
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("$G"));
            if formal_is_global && !ngspice_global_ports && !formal.eq_ignore_ascii_case(actual) {
                return Err(ParseError::GlobalSubcircuitPortBinding(Box::new(
                    GlobalSubcircuitPortBindingError {
                        subcircuit_name: subcircuit.name.clone(),
                        canonical_subcircuit_name: subcircuit.name.to_ascii_uppercase(),
                        instance_name: instance_name.to_string(),
                        canonical_instance_name: instance_name.to_ascii_uppercase(),
                        qualified_instance_name: qualified_instance_name.to_string(),
                        formal_port: formal.to_string(),
                        position: index + 1,
                        actual_node: actual.clone(),
                    },
                ))
                .into());
            }
            first_bindings.insert(canonical_formal, (index, actual.as_str()));
        }
    }

    // Xyce validates every available duplicate/global binding before
    // connection count and recursion.
    if !subcircuit.accepts_node_count(actual_count) {
        return Err(ParseError::Syntax {
            line: 0,
            message: connection_count_refusal(
                subcircuit,
                invoked_subcircuit_name,
                qualified_instance_name,
                actual_count,
            ),
        }
        .into());
    }
    Ok(())
}

/// `count` of a thing whose name is `one`: "1 node", "3 nodes".
fn counted(count: usize, one: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {one}{more}")
}

/// Why the instance `instance` of `subcircuit`, invoked as `invoked`, is
/// refused for connecting `count` nodes.
fn connection_count_refusal(
    subcircuit: &SubcircuitDef,
    invoked: &str,
    instance: &str,
    count: usize,
) -> String {
    let optional = if subcircuit.optional_ports.is_empty() {
        String::new()
    } else {
        let names = subcircuit
            .optional_ports
            .iter()
            .map(|(port, _)| port.as_str())
            .collect::<Vec<_>>();
        format!(
            ", and {}: {}",
            counted(names.len(), "optional port"),
            names.join(" ")
        )
    };
    let declared = if subcircuit.ports.is_empty() {
        "no ports".to_owned()
    } else {
        format!(
            "{}: {}",
            counted(subcircuit.ports.len(), "port"),
            subcircuit.ports.join(" ")
        )
    };
    format!(
        "Subcircuit instance '{instance}' connects {} but '{invoked}' declares {declared}{optional}",
        counted(count, "node")
    )
}

impl Netlist {
    /// Every instance an expansion of the deck reaches whose nodes are not as
    /// many as its subcircuit has ports: where it is written, and what the
    /// expansion refuses it for. An instance of a subcircuit the deck does
    /// not define is none.
    pub fn connection_count_refusals(&self) -> Vec<(NetlistSourceLocation, String)> {
        let mut definitions = HashMap::with_capacity(self.subcircuits.len());
        for definition in &self.subcircuits {
            // A name defined twice binds its first definition.
            definitions
                .entry(definition.name.to_ascii_uppercase())
                .or_insert(definition);
        }
        let mut bodies = None;
        let mut refusals = Vec::new();
        let mut reached = HashSet::new();
        let mut cards = vec![(None, self.elements.as_slice())];
        while let Some((scope, elements)) = cards.pop() {
            let read = scope.is_none_or(|scope| {
                bodies
                    .get_or_insert_with(|| InstanceBodies::new(self))
                    .reads(scope)
            });
            if !read {
                continue;
            }
            for element in elements {
                let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                    continue;
                };
                let Some(definition) = definitions.get(&subckt_name.to_ascii_uppercase()) else {
                    continue;
                };
                if reached.insert(definition.name.as_str()) {
                    let body = definition.scoped_cards().into_iter();
                    cards.extend(
                        body.map(|(scope, cards)| (Some(scope), cards.elements.as_slice())),
                    );
                }
                if definition.accepts_node_count(element.nodes.len()) {
                    continue;
                }
                let key = super::element_origin_key(scope, &element.name);
                if let Some(origin) = self.element_origins.get(&key) {
                    refusals.push((
                        origin.clone(),
                        connection_count_refusal(
                            definition,
                            subckt_name,
                            &element.name,
                            element.nodes.len(),
                        ),
                    ));
                }
            }
        }
        refusals
            .sort_by(|(one, _), (other, _)| (&one.path, one.line).cmp(&(&other.path, other.line)));
        refusals
    }
}

/// The three names one subcircuit instantiation carries: the `.SUBCKT` it
/// invokes, the instance's own name, and the fully qualified name it takes in
/// the flattened deck. Diagnostics read all three, and passing them as bare
/// `&str`s made a swapped pair invisible.
#[derive(Clone, Copy)]
pub(super) struct SubcircuitInstanceNames<'a> {
    pub invoked_subcircuit_name: &'a str,
    pub instance_name: &'a str,
    pub qualified_instance_name: &'a str,
}

/// Where the flattener currently is: the name prefix it prepends, the node
/// renaming in force, the parameter scope, and how deep the instantiation
/// stack is.
#[derive(Clone, Copy)]
struct FlattenScope<'a> {
    metadata: Option<MetadataScope<'a>>,
    prefix: &'a str,
    node_map: &'a HashMap<String, String>,
    scope: &'a ParamContext,
    /// Parallel copies represented by a single set of branch unknowns.
    /// This is independent of any parameter the author calls `M`.
    copies: Value,
    copy_direction: Derivative,
    /// For an extra physical copy, the path of the authored instance.
    authored_prefix: Option<&'a str>,
    depth: usize,
    /// The flattened netlist's card origins, which locate an expansion
    /// error at the card that raised it.
    origins: &'a super::ElementOrigins,
    /// The subcircuit whose body holds the card being flattened, as
    /// `origins` files it; `None` for the root deck.
    holder: Option<&'a str>,
    /// The X line of the instance `prefix`: what holds it, and its name.
    instance: Option<(Option<&'a str>, &'a str)>,
}

#[derive(Clone, Copy)]
struct MetadataScope<'a> {
    path: &'a HierarchyPath,
    parent_index: Option<usize>,
}

/// The subcircuits and model cards a flattener reads for the names a deck
/// does not define.
enum FlattenerLibrary {
    /// The embedded RSpice libraries, parsed only once a deck reaches them.
    Builtin,
    /// A library a test parses itself.
    #[cfg(test)]
    Given {
        subcircuits: HashMap<String, &'static SubcircuitDef>,
        models: &'static [ModelDef],
    },
}

impl FlattenerLibrary {
    fn subcircuit(&self, name: &str) -> Option<&'static SubcircuitDef> {
        match self {
            Self::Builtin => super::builtin_subcircuit(name),
            #[cfg(test)]
            Self::Given { subcircuits, .. } => subcircuits.get(name).copied(),
        }
    }

    fn models(&self) -> &'static [ModelDef] {
        match self {
            Self::Builtin => super::builtin_models(),
            #[cfg(test)]
            Self::Given { models, .. } => models,
        }
    }

    /// The starting voltages the body `holder` of one of its subcircuits
    /// gives.
    fn startup_entries(&self, holder: &str) -> Option<&'static UnownedEntries> {
        match self {
            Self::Builtin => super::builtin_startup_entries().get(holder),
            #[cfg(test)]
            Self::Given { .. } => None,
        }
    }
}

/// Flattens a hierarchical netlist into a flat element list
///
/// This is the core hierarchy processor that converts subcircuit instances
/// into their constituent elements while managing:
/// - Unique node naming
/// - Parameter inheritance and override
/// - Local options propagation
pub struct Flattener<'a> {
    /// The deck's subcircuit definitions indexed by upper-case name
    subcircuits: HashMap<String, &'a SubcircuitDef>,
    /// Original model definitions, used to clone parameterized local models
    /// when subcircuits are expanded with instance-specific parameter scopes.
    models: &'a [ModelDef],
    /// Where the cards of functional parts are in `models`, by name in upper
    /// case.
    part_cards: rustc_hash::FxHashMap<String, usize>,
    /// Those an instance was placed from, by the names they were read under.
    placed_part_cards: Vec<String>,
    /// The Monte Carlo trial those cards take their spreads from, with the
    /// deck's options, which name its distributions; none where no card
    /// states a spread. Then the spreads it has recorded a number for.
    part_card_trial: Option<(ToleranceTrial, Box<SimulationOptions>)>,
    recorded_spreads: HashSet<(String, String)>,
    /// Where a subcircuit or model card the deck does not define comes from.
    library: FlattenerLibrary,
    /// Configuration options
    config: FlattenerConfig,
    /// Parameter resolver for scoped parameter lookup
    param_resolver: ParamResolver,
    /// Collected instance metadata (if collect_metadata is enabled)
    instance_metadata: Vec<InstanceMetadata>,
    /// External subcircuit/model names backed by out-of-line implementations
    /// (for example `.VERILOGA` includes).
    external_subckts: HashSet<String>,
    /// Unselected Verilog-A imports may supply additional names at binding.
    defer_external_module_binding: bool,
    /// The run temperature and nominal temperature the deck stated, in
    /// Celsius, for external-master arguments and XSPICE model fallback
    /// bindings. These contexts must use the same run options as construction.
    options_temperature_celsius: Option<f64>,
    options_nominal_temperature_celsius: Option<f64>,
    options_gmin: Option<Value>,
    /// Global nodes that must not be renamed while flattening hierarchy.
    global_nodes: HashSet<String>,
    /// ngspice dialect: a `.global` port stays the global net whatever the X
    /// line connects there (the parser warns), rather than being refused.
    ngspice_global_ports: bool,
    /// ngspice dialect: an X-line parameter the subcircuit does not declare
    /// is refused rather than bound.
    refuse_undeclared_instance_params: bool,
    deferred_readings: super::subcircuit_body::DeferredReadings,
    root_source_rules: super::SourceRules,
    /// See [`crate::netlist::SimulationOptions::undeclared_subcircuit_m_is_ignored`].
    undeclared_subcircuit_m_is_ignored: bool,
    /// Xyce's explicit ground-synonym preprocessing policy.
    ground_policy: super::GroundPolicy,
    /// Definitions currently being expanded, outermost first. A definition
    /// re-entered while still on this stack is a recursive instantiation,
    /// reported with the full cycle instead of running into `max_depth`.
    expansion_stack: Vec<String>,
    /// Netlist-wide statistical-function stream (shared draw counter), so
    /// per-instance expression draws are distinct yet reproducible.
    random: RandomState,
    /// Model cards cloned while flattening parameterized subcircuit instances.
    scoped_models: Vec<ModelDef>,
    /// Exact source-model index for each scoped clone, none for a card from
    /// an embedded library, kept in lockstep with `scoped_models` so
    /// diagnostics never infer provenance from a generated hierarchy suffix
    /// or conflate duplicate names.
    scoped_model_sources: Vec<Option<usize>>,
    /// Where each name's first card is in `scoped_models`, and every family
    /// name that reaches one there, in upper case.
    scoped_model_names: HashMap<String, usize>,
    scoped_bin_families: HashSet<String>,
    /// The hierarchy each scoped card or family name was given to, both in
    /// upper case: `X1.M` and `X1_M` would spell one name.
    scoped_name_owners: HashMap<String, String>,
    /// Where each name's first card is in `models`, by its name in upper
    /// case, and the bin families subcircuits name there. Both are worked
    /// out once for every instance that asks.
    deck_model_names: Option<HashMap<String, usize>>,
    bin_families: HashMap<String, Rc<BinFamily>>,
    elements_by_family: Option<HashMap<String, usize>>,
    /// The deck's `.OPTIONS SCALE`, where it changes a size.
    options_scale: Option<Value>,
    /// Diagnostic-only mode that isolates ordinary hierarchy failures between
    /// sibling instances while still propagating cancellation and resource
    /// limits. Normal circuit flattening always leaves this disabled.
    diagnostic_best_effort: bool,
    /// Startup directives scoped while flattening subcircuit instances.
    scoped_initial_conditions: Vec<InitialCondition>,
    scoped_node_sets: Vec<NodeSet>,
    startup_directives: Vec<StartupDirectiveRecord>,
    /// Where the startup cards of each subcircuit body, and of each of its
    /// `.if` branches, are among those of the deck, by the name they are
    /// filed under in upper case.
    startup_cards_of: HashMap<String, Vec<usize>>,
    /// The starting voltages there that no card wrote, by the same name.
    unowned_startup_entries: HashMap<String, UnownedEntries>,
    scoped_startup_directives: Vec<StartupDirectiveRecord>,
    scoped_startup_cards: Vec<usize>,
    /// Digital XSPICE nodes with the effective scope-local VCC value.
    xspice_auto_bridge_node_hints: Vec<XspiceAutoBridgeNodeHint>,
    /// See [`FlattenedNetlist::functional_drive_hints`].
    functional_drive_hints: Vec<FunctionalDriveHint>,
    parallel_sources: HashMap<String, String>,
    /// See [`FlattenedNetlist::external_instance_origins`].
    external_instance_origins: HashMap<String, NetlistSourceLocation>,
    /// Scope parameter used for digital auto-bridge voltage levels.
    xspice_auto_bridge_digital_param_name: String,
    /// Directory of the parsed deck, used to resolve scoped XSPICE file params.
    source_base_dir: Option<PathBuf>,
    /// Case-insensitive element identities already emitted during the current
    /// flatten operation. This also protects names generated by deferred
    /// per-instance lowering from colliding with authored elements.
    /// Fx-hashed: every flattened element is keyed here once.
    flattened_element_names: rustc_hash::FxHashSet<String>,
    /// Qualified paths of the subcircuit instances expanded by the current
    /// flatten operation, spelled as expansion prefixes them onto internal
    /// node names. See [`Self::canonicalize_node_spellings`].
    expanded_instance_paths: HashSet<String>,
    parameter_direction: Option<Box<ParameterDirectionCapture>>,
    /// What the names declared in `.if` branches are in the instances being
    /// expanded, outermost first.
    taken_names: Vec<TakenNames<'a>>,
    /// What each instance chose of its body, when a reader asked for it.
    instance_choices: Option<InstanceChoices>,
    /// Whether that is all the expansion is for.
    choices_alone: bool,
}

impl<'a> Flattener<'a> {
    /// Create a new flattener with the given subcircuit definitions
    pub fn new(subcircuits: &'a [SubcircuitDef]) -> Self {
        Self::with_config(subcircuits, FlattenerConfig::default())
    }

    /// Create a flattener with custom configuration
    pub fn with_config(subcircuits: &'a [SubcircuitDef], config: FlattenerConfig) -> Self {
        Self::with_models_config(subcircuits, &[], config)
    }

    /// Create a flattener with model definitions available for scoped cloning.
    pub fn with_models_config(
        subcircuits: &'a [SubcircuitDef],
        models: &'a [ModelDef],
        config: FlattenerConfig,
    ) -> Self {
        Self::with_library_source(subcircuits, models, FlattenerLibrary::Builtin, config)
    }

    /// Create a flattener that resolves the subcircuits and model cards a
    /// deck does not define from a library's.
    #[cfg(test)]
    pub(crate) fn with_library(
        subcircuits: &'a [SubcircuitDef],
        models: &'a [ModelDef],
        library_subcircuits: &'static [SubcircuitDef],
        library_models: &'static [ModelDef],
        config: FlattenerConfig,
    ) -> Self {
        let library = FlattenerLibrary::Given {
            subcircuits: library_subcircuits
                .iter()
                .map(|s| (s.name.to_ascii_uppercase(), s))
                .collect(),
            models: library_models,
        };
        Self::with_library_source(subcircuits, models, library, config)
    }

    fn with_library_source(
        subcircuits: &'a [SubcircuitDef],
        models: &'a [ModelDef],
        library: FlattenerLibrary,
        config: FlattenerConfig,
    ) -> Self {
        // A name defined twice binds its first definition: the netlister
        // writes model files in lookup order, so the first is the one the
        // lookup chose.
        let mut by_name = HashMap::with_capacity(subcircuits.len());
        for subcircuit in subcircuits {
            by_name
                .entry(subcircuit.name.to_ascii_uppercase())
                .or_insert(subcircuit);
        }
        Self {
            subcircuits: by_name,
            models,
            part_cards: part_cards(models),
            placed_part_cards: Vec::new(),
            part_card_trial: None,
            recorded_spreads: HashSet::new(),
            library,
            config,
            param_resolver: ParamResolver::new(),
            instance_metadata: Vec::new(),
            external_subckts: HashSet::new(),
            defer_external_module_binding: false,
            options_temperature_celsius: None,
            options_nominal_temperature_celsius: None,
            options_gmin: None,
            global_nodes: HashSet::new(),
            ngspice_global_ports: false,
            refuse_undeclared_instance_params: false,
            deferred_readings: Default::default(),
            root_source_rules: Default::default(),
            undeclared_subcircuit_m_is_ignored: false,
            ground_policy: super::GroundPolicy::OnlyZero,
            expansion_stack: Vec::new(),
            random: RandomState::default(),
            scoped_models: Vec::new(),
            scoped_model_sources: Vec::new(),
            scoped_model_names: HashMap::new(),
            scoped_bin_families: HashSet::new(),
            scoped_name_owners: HashMap::new(),
            deck_model_names: None,
            bin_families: HashMap::new(),
            elements_by_family: None,
            options_scale: None,
            diagnostic_best_effort: false,
            scoped_initial_conditions: Vec::new(),
            scoped_node_sets: Vec::new(),
            startup_directives: Vec::new(),
            startup_cards_of: HashMap::new(),
            unowned_startup_entries: HashMap::new(),
            scoped_startup_directives: Vec::new(),
            scoped_startup_cards: Vec::new(),
            xspice_auto_bridge_node_hints: Vec::new(),
            functional_drive_hints: Vec::new(),
            parallel_sources: HashMap::new(),
            external_instance_origins: HashMap::new(),
            xspice_auto_bridge_digital_param_name: "vcc".to_string(),
            source_base_dir: None,
            flattened_element_names: rustc_hash::FxHashSet::default(),
            expanded_instance_paths: HashSet::new(),
            parameter_direction: None,
            taken_names: Vec::new(),
            instance_choices: None,
            choices_alone: false,
        }
    }

    /// `error`, met as the card `name` was expanded, at that card: `holder`
    /// is the subcircuit that holds it, or none for the root deck, and `part`
    /// its name in the expanded deck. An error already located deeper in the
    /// hierarchy keeps its card.
    fn locate_expansion_error(
        origins: &super::ElementOrigins,
        error: ParseWithAbortError,
        holder: Option<&str>,
        name: &str,
        part: String,
    ) -> ParseWithAbortError {
        let error = match error {
            ParseWithAbortError::Parse(error)
                if matches!(error, ParseError::Syntax { line: 0, .. })
                    || !matches!(error, ParseError::ResourceLimit(_) | ParseError::Io(_))
                        && error.source_location().is_none() =>
            {
                error
            }
            error => return error,
        };
        match (origins.get(&super::element_origin_key(holder, name)), error) {
            (Some(origin), ParseError::Syntax { message, .. }) => ParseError::Syntax {
                line: origin.line,
                message: format!("{origin}: {message}"),
            },
            (Some(origin), error) => ParseError::AtCard(Box::new(CardError {
                place: CardPlace {
                    card: origin.clone(),
                    used_by: None,
                },
                part,
                error,
            })),
            (None, error) => error,
        }
        .into()
    }

    /// `error` of a card in the body of the instance `instance`, which
    /// `written` holds, saying which instance that is unless an instance
    /// deeper in the hierarchy is named already.
    fn name_the_instance(
        origins: &super::ElementOrigins,
        mut error: ParseWithAbortError,
        instance: &str,
        written: Option<(Option<&str>, &str)>,
    ) -> ParseWithAbortError {
        if let ParseWithAbortError::Parse(ParseError::AtCard(at)) = &mut error
            && at.place.used_by.is_none()
            && let Some((holder, name)) = written
            && let Some(origin) = origins.get(&super::element_origin_key(holder, name))
        {
            at.place.used_by = Some((instance.to_owned(), origin.clone()));
        }
        error
    }

    /// Expanded instances in depth-first declaration order, when collection is
    /// enabled. Empty before flattening or after a failed/cancelled expansion.
    pub fn instance_metadata(&self) -> &[InstanceMetadata] {
        &self.instance_metadata
    }

    /// Inspect real parameter values from the latest successful expansion.
    /// Instance scopes are captured only when `collect_metadata` is enabled.
    pub fn param_resolver(&self) -> &ParamResolver {
        &self.param_resolver
    }

    /// Resolved instance-scoped models paired with their source definitions
    /// in the deck.
    pub(crate) fn scoped_models_with_sources(&self) -> impl Iterator<Item = (&ModelDef, usize)> {
        debug_assert_eq!(self.scoped_models.len(), self.scoped_model_sources.len());
        self.scoped_models
            .iter()
            .zip(&self.scoped_model_sources)
            .filter_map(|(model, source)| source.map(|source| (model, source)))
    }

    /// Collect instance-scoped model resolutions for parser diagnostics.
    ///
    /// Ordinary hierarchy errors are isolated to the failing branch so a
    /// broken sibling cannot hide diagnostics from a concrete, valid model
    /// route. Cancellation and configured resource limits remain hard errors.
    /// This mode deliberately reuses the production scope/substitution logic;
    /// it does not alter the behavior of normal flattening.
    pub(crate) fn collect_scoped_models_for_diagnostics_with_abort(
        &mut self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let previous_mode = self.diagnostic_best_effort;
        self.diagnostic_best_effort = true;
        let result = self.flatten_with_abort(netlist, abort).map(|_| ());
        self.diagnostic_best_effort = previous_mode;
        result
    }

    fn handle_branch_error(
        &self,
        error: ParseWithAbortError,
        context: &str,
    ) -> Result<(), ParseWithAbortError> {
        match error {
            error @ ParseWithAbortError::Aborted
            | error @ ParseWithAbortError::Parse(ParseError::ResourceLimit(_)) => Err(error),
            ParseWithAbortError::Parse(error) if self.diagnostic_best_effort => {
                if let Some(choices) = &self.instance_choices {
                    choices.incomplete.set(true);
                }
                log::debug!(
                    "skipping invalid hierarchy branch while collecting scoped model diagnostics ({context}): {error}"
                );
                Ok(())
            }
            error => Err(error),
        }
    }

    /// Flatten a netlist, expanding all subcircuit instances
    pub fn flatten(&mut self, netlist: &Netlist) -> Result<Vec<Element>, ParseError> {
        finish_non_aborting_parse(self.flatten_with_abort(netlist, &NoAbort))
    }

    /// Flatten a netlist with cooperative cancellation between hierarchy
    /// records and recursive expansion steps.
    pub(crate) fn flatten_with_abort(
        &mut self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Element>, ParseWithAbortError> {
        #[cfg(any(test, feature = "test-support"))]
        FLATTENINGS.with(|count| count.set(count.get() + 1));
        self.instance_metadata.clear();
        self.param_resolver.clear_expansion();
        // Every instance of a subcircuit evaluates the same body expressions;
        // parse each text once for the whole expansion.
        let _parsed_texts = super::expr::ParseMemo::enter();
        // A refusal names the deck's definitions as the deck does.
        let result = self
            .flatten_impl(netlist, abort)
            .map_err(|error| match error {
                ParseWithAbortError::Parse(error) => netlist
                    .at_the_wrong_card(error)
                    .saying(&|text| netlist.text_without_branches(text))
                    .into(),
                ParseWithAbortError::Aborted => error,
            });
        if result.is_err() {
            self.instance_metadata.clear();
            self.param_resolver.clear_expansion();
        }
        result
    }

    /// Forget what an earlier expansion left and take the settings of
    /// `netlist`. Returns the scope of its top level.
    fn begin(&mut self, netlist: &Netlist) -> ParamContext {
        self.parameter_direction = netlist.parameter_direction.clone();
        self.external_subckts = Self::collect_external_subckts(netlist);
        self.defer_external_module_binding = netlist.needs_veriloga_module_discovery();
        self.options_temperature_celsius = netlist.options.temp;
        self.options_nominal_temperature_celsius = netlist.options.tnom;
        self.options_gmin = netlist.options.gmin;
        self.options_scale = netlist
            .options
            .scale
            .filter(|scale| scale.is_finite() && *scale > 0.0 && *scale != 1.0);
        self.global_nodes = netlist
            .global_nodes
            .iter()
            .map(|node| node.to_ascii_uppercase())
            .collect();
        self.ngspice_global_ports = netlist.parse_dialect == crate::config::SpiceDialect::Ngspice;
        self.refuse_undeclared_instance_params = self.ngspice_global_ports;
        self.deferred_readings = netlist.deferred_readings.clone();
        self.root_source_rules = netlist.params.source_rules;
        self.undeclared_subcircuit_m_is_ignored =
            netlist.options.undeclared_subcircuit_m_is_ignored;
        self.ground_policy = netlist.ground_policy();
        self.expansion_stack.clear();
        self.scoped_models.clear();
        self.scoped_model_sources.clear();
        self.scoped_model_names.clear();
        self.scoped_bin_families.clear();
        self.scoped_name_owners.clear();
        self.scoped_initial_conditions.clear();
        self.scoped_node_sets.clear();
        self.startup_directives = netlist.startup_directives.clone();
        self.startup_cards_of.clear();
        for (card, record) in self.startup_directives.iter().enumerate() {
            if let StartupDirectiveScope::Subcircuit {
                qualified_definition,
                ..
            } = &record.scope
            {
                let cards = self
                    .startup_cards_of
                    .entry(qualified_definition.to_ascii_uppercase());
                cards.or_default().push(card);
            }
        }
        self.unowned_startup_entries =
            unowned_scoped_entries(&netlist.subcircuits, &netlist.startup_directives);
        self.scoped_startup_directives.clear();
        self.scoped_startup_cards.clear();
        self.xspice_auto_bridge_node_hints.clear();
        self.functional_drive_hints.clear();
        self.parallel_sources.clear();
        self.placed_part_cards.clear();
        let states_a_spread = |&card: &usize| !self.models[card].tolerances.is_empty();
        self.part_card_trial = netlist
            .drawn_tolerance_trial()
            .filter(|_| self.part_cards.values().any(states_a_spread))
            .map(|trial| (trial, Box::new(netlist.options.clone())));
        self.recorded_spreads.clear();
        self.external_instance_origins.clear();
        self.flattened_element_names.clear();
        self.flattened_element_names.reserve(netlist.elements.len());
        self.expanded_instance_paths.clear();
        self.taken_names.clear();
        if !self.choices_alone {
            self.instance_choices = netlist.instances_choose().then(InstanceChoices::default);
        }
        self.xspice_auto_bridge_digital_param_name = netlist
            .options
            .auto_bridge_param_name("d")
            .unwrap_or("vcc")
            .to_string();
        self.source_base_dir = netlist
            .source_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf);
        // Continue the netlist's statistical draw sequence (seeded at parse
        // time) so flatten-time draws are distinct per instance. Which cards
        // an instance has can follow what it draws, so a deck whose instances
        // choose is expanded from the same draw each time, to read its names
        // as to build it. Reading what they choose alone takes no draw from a
        // build in progress.
        let global_scope = if self.choices_alone {
            netlist.params.isolated_random_clone()
        } else {
            netlist.params.clone()
        };
        if netlist.instances_choose() {
            global_scope.restart_statistical_stream();
        }
        self.random = global_scope.random().clone();
        global_scope
    }

    fn flatten_impl(
        &mut self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Element>, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        // Deferred subcircuit expressions are read in the deck's dialect.
        let _numbers = crate::spice_number::read_numbers_as(netlist.number_reading());
        if !self.choices_alone
            && let Err(error) = validate_mutual_inductor_references(netlist)
        {
            self.handle_branch_error(error.into(), "mutual-inductor validation")?;
        }
        let mut flat_elements = Vec::with_capacity(netlist.elements.len());
        let global_scope = self.begin(netlist);

        // Set global parameters from netlist
        {
            let _metadata = netlist.params.suspend_parameter_reach();
            for (name, value) in netlist.params.all_params() {
                self.param_resolver.set_global(&name, value);
            }
        }

        for (element_index, element) in netlist.elements.iter().enumerate() {
            poll_parse_abort(abort, element_index)?;
            if !self.passes_over(element) {
                let origins = &netlist.element_origins;
                self.flatten_root_element(
                    element,
                    &global_scope,
                    origins,
                    &mut flat_elements,
                    abort,
                )?;
            }
        }

        if self.choices_alone {
            return Ok(flat_elements);
        }
        self.canonicalize_node_spellings(&mut flat_elements, abort)?;

        if self.diagnostic_best_effort {
            return Ok(flat_elements);
        }

        self.validate_generated_internal_node_collisions(&flat_elements, abort)?;

        if let Some(policy) = netlist.options.remove_unused.as_ref() {
            flat_elements = filter_removeunused_elements_with_abort(&flat_elements, policy, abort)?;
        }

        // Set the selected instance's fields after its own M and every
        // enclosing multiplier have resolved. An inner .DC sets bias last.
        let overlay = netlist.ast_overlay();
        let fields = overlay
            .flattened_source_parameters
            .iter()
            .map(|((name, field), &value)| {
                (
                    self.canonicalize_hierarchy_name(name),
                    Some(field.as_str()),
                    value,
                )
            });
        let levels = overlay
            .flattened_dc_sources
            .iter()
            .map(|(name, &value)| (name.clone(), None, value));
        for (name, field, value) in fields.chain(levels) {
            let mut found = false;
            for (index, element) in flat_elements.iter_mut().enumerate() {
                poll_parse_abort(abort, index)?;
                if !element.name.eq_ignore_ascii_case(&name)
                    && !self
                        .parallel_sources
                        .get(&element.name)
                        .is_some_and(|owner| owner.eq_ignore_ascii_case(&name))
                {
                    continue;
                }
                let multiplier = element.current_source_multiplier();
                match &mut element.kind {
                    ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
                        if let Some(field) = field {
                            spec.set_step_field(field, value, multiplier)
                                .map_err(|error| {
                                    ParseError::InvalidValue(format!("{name}: {error}"))
                                })?;
                        } else {
                            spec.set_dc_value(value * multiplier);
                        }
                    }
                    _ => {
                        return Err(ParseError::InvalidValue(format!(
                            "DC sweep target '{name}' must be an independent source"
                        ))
                        .into());
                    }
                }
                found = true;
                if self.parallel_sources.is_empty() {
                    break;
                }
            }
            if !found {
                return Err(
                    ParseError::InvalidValue(format!("DC sweep source not found: {name}")).into(),
                );
            }
        }

        apply_device_initial_conditions(
            netlist.device_initial_conditions.as_ref(),
            &mut flat_elements,
        )?;
        netlist.ensure_bias_loads_resolved()?;
        Ok(flat_elements)
    }

    /// What the instances chose in the expansion just made.
    pub(super) fn take_instance_choices(&mut self) -> Option<InstanceChoices> {
        self.instance_choices.take()
    }

    /// Flatten an element of the deck's top level, whose scope is `scope`.
    fn flatten_root_element(
        &mut self,
        element: &Element,
        scope: &ParamContext,
        origins: &super::ElementOrigins,
        output: &mut Vec<Element>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        // A forward reference on a parasitic is the generated device's
        // primary value, not an entry in its instance parameter list.
        let binding = match &element.kind {
            ElementKind::Resistor {
                value_expr: Some(expr),
                ..
            }
            | ElementKind::Capacitor {
                value_expr: Some(expr),
                ..
            }
            | ElementKind::Inductor {
                value_expr: Some(expr),
                ..
            } if matches!(
                element.provenance,
                super::ElementProvenance::GeneratedPassiveHelper { .. }
            ) && !scope.expression_references_spectre_statistics(expr) =>
            {
                self.substitute_params(element, scope, &element.name, "", abort)
                    .map(Some)
            }
            _ => self.bind_root_forward_instance_params(element, scope, abort),
        };
        let bound = match binding {
            Ok(bound) => bound,
            Err(error) => {
                let part = element.name.clone();
                let error = Self::locate_expansion_error(origins, error, None, &element.name, part);
                return self
                    .handle_branch_error(error, &format!("top-level element {}", element.name));
            }
        };
        let element = bound.as_ref().unwrap_or(element);
        let root_path = HierarchyPath::root_with_separator(self.config.hierarchy_separator);
        let stack_len = self.expansion_stack.len();
        if let Err(error) = self.flatten_element(
            element,
            FlattenScope {
                metadata: self.config.collect_metadata.then_some(MetadataScope {
                    path: &root_path,
                    parent_index: None,
                }),
                prefix: "",
                node_map: &HashMap::new(),
                scope,
                copies: 1.0,
                copy_direction: Derivative::from(0.0),
                authored_prefix: None,
                depth: 0,
                origins,
                holder: None,
                instance: None,
            },
            output,
            abort,
        ) {
            self.expansion_stack.truncate(stack_len);
            self.taken_names.clear();
            let part = element.name.clone();
            let error = Self::locate_expansion_error(origins, error, None, &element.name, part);
            self.handle_branch_error(error, &format!("top-level element {}", element.name))?;
        }
        Ok(())
    }

    /// Whether `element` is nothing to a reader of the instances' choices.
    fn passes_over(&self, element: &Element) -> bool {
        self.instance_choices
            .as_ref()
            .is_some_and(|choices| choices.instances_only)
            && !matches!(element.kind, ElementKind::Subcircuit { .. })
    }

    /// Flatten a single element, recursively expanding subcircuits. Under a
    /// parameter-reach observation the element is one statement: an
    /// instance that read the parameter stands for all it expands to.
    fn flatten_element(
        &mut self,
        element: &Element,
        scope: FlattenScope<'_>,
        output: &mut Vec<Element>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let Some(statement) = scope.scope.reach_statement_begin() else {
            return self.flatten_element_in_scope(element, scope, output, abort);
        };
        let path = self.qualify_hierarchy_name(scope.prefix, &element.name);
        let flattened = self.flatten_element_in_scope(element, scope, output, abort);
        if let Some(read) = statement.end() {
            let names = read.names.clone();
            read.record(super::expr::ParameterReachSite::Element { path, names });
        }
        flattened
    }

    fn flatten_element_in_scope(
        &mut self,
        element: &Element,
        scope: FlattenScope<'_>,
        output: &mut Vec<Element>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let FlattenScope {
            metadata,
            prefix,
            node_map,
            scope,
            copies,
            copy_direction,
            authored_prefix,
            depth,
            origins,
            holder,
            instance: _,
        } = scope;
        ensure_parse_not_aborted(abort)?;
        ResourceLimitError::ensure(ResourceKind::HierarchyDepth, depth, self.config.max_depth)
            .map_err(ParseError::from)?;

        match &element.kind {
            ElementKind::RfPortDeferred {
                source,
                line,
                multiplicity,
            } => {
                let generated =
                    super::parser::lower_deferred_rf_port(element, source, *line, scope, abort)?;
                for mut generated in generated {
                    ensure_parse_not_aborted(abort)?;
                    apply_element_multiplicity(&mut generated, *multiplicity);
                    let flattened = self.remap_element(&generated, prefix, node_map, copies);
                    self.push_flattened_element(output, flattened)?;
                }
            }
            ElementKind::UrcLine(line) => {
                let value = |value: &ParametricValue| {
                    resolve_parametric_value(value, scope, &self.random, abort)
                };
                let length = value(&line.length)?;
                let lumps = line.lumps.as_ref().map(value).transpose()?;
                let diode_model =
                    self.scoped_name(&super::parser::diode_model_name(&element.name), prefix);
                let (sections, diode) =
                    super::parser::realize_urc_line(element, line, length, lumps, diode_model)
                        .map_err(|error| in_instance(prefix, error.into()))?;
                if let Some(diode) = diode {
                    self.push_scoped_model(diode, None);
                }
                for mut section in sections {
                    ensure_parse_not_aborted(abort)?;
                    apply_element_multiplicity(&mut section, line.multiplicity);
                    let flattened = self.remap_element(&section, prefix, node_map, copies);
                    self.push_flattened_element(output, flattened)?;
                }
            }
            ElementKind::DeferredTransfer {
                input_expression,
                multiplicity,
                ..
            } => {
                let element_path = self.qualify_hierarchy_name(prefix, &element.name);
                let input = self.prepare_scoped_behavioral_expression(
                    input_expression,
                    scope,
                    &element_path,
                    abort,
                )?;
                let multiplicity = self.resolve_source_multiplicity(
                    multiplicity,
                    scope,
                    &element_path,
                    None,
                    abort,
                )?;
                // The card's line is found as every expansion error's is; the
                // instance is what tells its transfer from its siblings'.
                let realized = super::parser::realize_deferred_transfer(
                    element,
                    &input,
                    &multiplicity,
                    &|value| resolve_parametric_value(value, scope, &self.random, abort),
                )
                .map_err(|error| in_instance(prefix, error))?;
                for generated in realized {
                    let flattened = self.remap_element(&generated, prefix, node_map, copies);
                    self.push_flattened_element(output, flattened)?;
                }
            }
            ElementKind::Subcircuit {
                subckt_name,
                params,
            } => {
                let local = self.deferred_readings.enter(holder, &element.name, scope);
                let scope = local.as_ref().map_or(scope, |(params, _)| params.as_ref());
                let part_card = self.part_card(subckt_name);
                let master = match part_card {
                    Some(card) => self.find_subcircuit(&self.models[card].model_type),
                    None => self.find_subcircuit(subckt_name),
                };
                if let Some(subckt) = master {
                    let card = match part_card {
                        Some(card) => Some(
                            self.part_card_values(card, subckt, element, scope, prefix, abort)?,
                        ),
                        None => None,
                    };
                    self.expand_subcircuit(
                        element,
                        subckt_name,
                        subckt,
                        params,
                        card.as_ref(),
                        FlattenScope {
                            metadata,
                            prefix,
                            node_map,
                            scope,
                            copies,
                            copy_direction,
                            authored_prefix,
                            depth,
                            origins,
                            holder,
                            instance: None,
                        },
                        output,
                        abort,
                    )?;
                } else if self.is_external_subckt(subckt_name) || self.defer_external_module_binding
                {
                    // External modules are linked after hierarchy expansion.
                    // An unselected import may declare a name absent from the
                    // deck; the builder must resolve every preserved leaf.
                    let element_path = self.qualify_hierarchy_name(prefix, &element.name);
                    let mut leaf = self.remap_element(element, prefix, node_map, copies);
                    if copies != 1.0 {
                        apply_element_multiplicity(&mut leaf, copies);
                    }
                    let mut new_element =
                        self.resolve_external_subcircuit_params(leaf, scope, &element_path, abort)?;
                    // A `.model` card written inside a subcircuit takes that
                    // instance's parameter values, as any scoped card does.
                    if let ElementKind::Subcircuit { subckt_name, .. } = &mut new_element.kind {
                        *subckt_name = self.resolve_scoped_model(
                            subckt_name,
                            None,
                            scope,
                            &element_path,
                            prefix,
                            ScopedModelKind::External,
                            abort,
                        )?;
                    }
                    if let Some(origin) =
                        origins.get(&super::element_origin_key(holder, &element.name))
                    {
                        self.external_instance_origins
                            .insert(new_element.name.to_ascii_uppercase(), origin.clone());
                    }
                    self.push_flattened_element(output, new_element)?;
                } else {
                    return Err(ParseError::UndefinedSubcircuit(Box::new(
                        UndefinedSubcircuitError {
                            subcircuit_name: subckt_name.clone(),
                            canonical_subcircuit_name: subckt_name.to_ascii_uppercase(),
                            instance_name: element.name.clone(),
                            canonical_instance_name: element.name.to_ascii_uppercase(),
                            qualified_instance_name: self
                                .qualify_hierarchy_name(prefix, &element.name),
                        },
                    ))
                    .into());
                }
            }
            _ => {
                if let super::ElementProvenance::GeneratedPassiveHelper { owner, role } =
                    &element.provenance
                    && !role.is_present(owner, &element.kind).map_err(|message| {
                        in_instance(prefix, ParseError::Syntax { line: 0, message }.into())
                    })?
                {
                    return Ok(());
                }
                // Regular element - remap nodes and add to output
                let new_element = self.remap_element(element, prefix, node_map, copies);
                if let Some(authored) = authored_prefix
                    && matches!(
                        new_element.kind,
                        ElementKind::VoltageSource(_) | ElementKind::CurrentSource(_)
                    )
                {
                    self.parallel_sources.insert(
                        new_element.name.clone(),
                        self.qualify_hierarchy_name(authored, &element.name),
                    );
                }
                if let ElementKind::Xspice { model, .. } = &new_element.kind {
                    let model_type = self.xspice_model_type(model);
                    if let Some(reason) = crate::codemodels::outside_program_refusal(&model_type) {
                        return Err(ParseError::UnsupportedCapability {
                            origin: origins
                                .get(&super::element_origin_key(holder, &element.name))
                                .cloned()
                                .unwrap_or_else(|| super::NetlistSourceLocation::in_memory(0)),
                            capability: "netlist.code_model.outside_program",
                            instance: Some(new_element.name.clone()),
                            detail: reason.to_owned(),
                        }
                        .into());
                    }
                }
                self.record_xspice_auto_bridge_node_hints(&new_element, scope, depth);
                self.push_flattened_element(output, new_element)?;
            }
        }

        Ok(())
    }

    fn push_flattened_element(
        &mut self,
        output: &mut Vec<Element>,
        mut element: Element,
    ) -> Result<(), ParseWithAbortError> {
        let requested = output.len().saturating_add(1);
        ResourceLimitError::ensure(
            ResourceKind::FlattenedElements,
            requested,
            self.config.max_elements,
        )
        .map_err(ParseError::from)?;
        materialize_passive_initial_condition(&mut element)?;
        let canonical_name = element.name.to_ascii_uppercase();
        if !self.flattened_element_names.insert(canonical_name) {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "flattened element name '{}' collides with an existing element in the same hierarchical expansion",
                    element.name
                ),
            }
            .into());
        }
        output.push(element);
        Ok(())
    }

    /// Validate the private node namespace created by dynamic-source
    /// lowering after every hierarchy has been expanded. Generated state
    /// storage and derivative elements may legitimately share their owner's
    /// private nodes; no authored element (or different generated owner) may
    /// use the same case-insensitive flattened identity.
    fn validate_generated_internal_node_collisions(
        &self,
        elements: &[Element],
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        #[derive(Debug)]
        struct Reservation {
            spelling: String,
            owner: String,
            series: bool,
        }

        let mut reservations = HashMap::<String, Reservation>::new();
        let mut reserve = |node: &str,
                           owner: &str,
                           series: bool|
         -> Result<(), ParseWithAbortError> {
            if self.ground_policy.is_ground(node) {
                return Err(ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "generated element '{}' attempted to reserve ground as an internal node",
                        owner
                    ),
                }
                .into());
            }
            let canonical = node.to_ascii_uppercase();
            if let Some(existing) = reservations.get(&canonical) {
                if !existing.owner.eq_ignore_ascii_case(owner) {
                    return Err(ParseError::Syntax {
                        line: 0,
                        message: format!(
                            "generated internal node '{}' owned by '{}' collides with node '{}' owned by '{}'",
                            node, owner, existing.spelling, existing.owner
                        ),
                    }
                    .into());
                }
            } else {
                reservations.insert(
                    canonical,
                    Reservation {
                        spelling: node.to_string(),
                        owner: owner.to_string(),
                        series,
                    },
                );
            }
            Ok(())
        };

        for (index, element) in elements.iter().enumerate() {
            poll_parse_abort(abort, index)?;
            match &element.provenance {
                super::ElementProvenance::GeneratedPassiveHelper {
                    owner,
                    role:
                        super::GeneratedPassiveHelperRole::SeriesResistance
                        | super::GeneratedPassiveHelperRole::SeriesInductance,
                } => {
                    // A series helper runs from the external terminal to
                    // the private node shared with its authored owner.
                    if let [outside, inside] = element.nodes.as_slice() {
                        if outside.eq_ignore_ascii_case(inside) {
                            return Err(ParseError::Syntax {
                                line: 0,
                                message: format!("internal series node '{inside}' collides with a terminal of '{owner}'"),
                            }.into());
                        }
                        reserve(inside, owner, true)?;
                    }
                }
                super::ElementProvenance::GeneratedDynamicInternalNode { owner, node, .. }
                | super::ElementProvenance::GeneratedFrequencyResponseInput {
                    owner, node, ..
                }
                | super::ElementProvenance::GeneratedFrequencyResponseOutput {
                    owner, node, ..
                }
                | super::ElementProvenance::GeneratedVariableDelay { owner, node, .. } => {
                    if !element
                        .nodes
                        .iter()
                        .any(|terminal| terminal.eq_ignore_ascii_case(node))
                    {
                        return Err(ParseError::Syntax {
                            line: 0,
                            message: format!(
                                "generated internal-node metadata for element '{}' does not identify one of its terminals",
                                element.name
                            ),
                        }
                        .into());
                    }
                    reserve(node, owner, false)?;
                }
                super::ElementProvenance::GeneratedDynamicStateDerivative { owner, .. } => {
                    for node in &element.nodes {
                        if !self.ground_policy.is_ground(node) {
                            reserve(node, owner, false)?;
                        }
                    }
                }
                // A translated code model's private nodes are created by the
                // circuit builder after flattening, so no flattened element
                // can name one.
                super::ElementProvenance::TranslatedCodeModel { .. } => {}
                _ => {}
            }
        }
        // Nothing reserved, nothing to collide with.
        if reservations.is_empty() {
            return ensure_parse_not_aborted(abort);
        }

        for (element_index, element) in elements.iter().enumerate() {
            poll_parse_abort(abort, elements.len().saturating_add(element_index))?;
            let generated_owner = match &element.provenance {
                super::ElementProvenance::GeneratedPassiveHelper { owner, .. }
                | super::ElementProvenance::GeneratedDynamicInternalNode { owner, .. }
                | super::ElementProvenance::GeneratedDynamicStateDerivative { owner, .. }
                | super::ElementProvenance::GeneratedFrequencyResponseInput { owner, .. }
                | super::ElementProvenance::GeneratedFrequencyResponseOutput { owner, .. }
                | super::ElementProvenance::GeneratedVariableDelay { owner, .. }
                | super::ElementProvenance::TranslatedCodeModel { owner, .. } => {
                    Some(owner.as_str())
                }
                _ => None,
            };
            Self::visit_element_electrical_nodes(element, &mut |node| -> Result<
                (),
                ParseWithAbortError,
            > {
                let Some(reservation) = reservations.get(&node.to_ascii_uppercase()) else {
                    return Ok(());
                };
                if reservation.series
                    && element.name.eq_ignore_ascii_case(&reservation.owner)
                    && element
                        .nodes
                        .first()
                        .is_some_and(|pos| pos.eq_ignore_ascii_case(node))
                    && element
                        .nodes
                        .get(1)
                        .is_some_and(|neg| !neg.eq_ignore_ascii_case(node))
                {
                    return Ok(());
                }
                if generated_owner
                    .is_some_and(|owner| owner.eq_ignore_ascii_case(&reservation.owner))
                {
                    return Ok(());
                }
                Err(ParseError::Syntax {
                    line: 0,
                    message: format!(
                        "flattened node '{}' on element '{}' collides with generated internal node '{}' owned by '{}'",
                        node, element.name, reservation.spelling, reservation.owner
                    ),
                }
                .into())
            })?;
        }
        ensure_parse_not_aborted(abort)?;
        Ok(())
    }

    /// Visit the same electrical node-bearing fields used by topology
    /// construction. XSPICE ports and explicit controlled-source terminals
    /// are not stored in `Element::nodes`, but can still drive or constrain a
    /// generated private node and therefore participate in collision checks.
    fn visit_element_electrical_nodes<E>(
        element: &Element,
        visit: &mut impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        for node in &element.nodes {
            visit(node)?;
        }
        match &element.kind {
            ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
                visit(&control_nodes.0)?;
                visit(&control_nodes.1)?;
            }
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                ..
            } => {
                visit(control_pos)?;
                visit(control_neg)?;
            }
            ElementKind::Xspice { ports, .. } => {
                for port in ports {
                    for node in port.node_names() {
                        visit(node)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Visit every node name a flattened element carries: the fields
    /// [`Self::visit_element_electrical_nodes`] reads, plus the PSpice digital
    /// power pins and an RF port's reference plane, which expansion remaps the
    /// same way.
    fn visit_element_node_names_mut(element: &mut Element, visit: &mut impl FnMut(&mut String)) {
        if let super::ElementProvenance::GeneratedPspiceHdl(device) = &mut element.provenance
            && let Some((dpwr, dgnd)) = device.timing.power_pins.as_mut()
        {
            visit(dpwr);
            visit(dgnd);
        }
        use super::XspicePort;

        for node in &mut element.nodes {
            visit(node);
        }
        match &mut element.kind {
            ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
                visit(&mut control_nodes.0);
                visit(&mut control_nodes.1);
            }
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                ..
            } => {
                visit(control_pos);
                visit(control_neg);
            }
            ElementKind::VoltageSource(spec) => {
                if let Some(plane) = spec
                    .rf_port_mut()
                    .and_then(|port| port.reference_plane.as_mut())
                {
                    visit(plane);
                }
            }
            ElementKind::Xspice {
                ports,
                pspice_u_timing,
                ..
            } => {
                if let Some(timing) = pspice_u_timing.as_mut() {
                    if let Some((dpwr, dgnd)) = timing.power_pins.as_mut() {
                        visit(dpwr);
                        visit(dgnd);
                    }
                    timing
                        .xyce_y_rail_nodes
                        .iter_mut()
                        .flatten()
                        .for_each(&mut *visit);
                }
                for port in ports {
                    match port {
                        XspicePort::Analog(node)
                        | XspicePort::ExplicitVoltage(node)
                        | XspicePort::Digital(node)
                        | XspicePort::ExplicitDigital(node)
                        | XspicePort::DigitalInverted(node)
                        | XspicePort::Conductance(node)
                        | XspicePort::Current(node)
                        | XspicePort::Hybrid(node) => visit(node),
                        XspicePort::AnalogVector(nodes) | XspicePort::DigitalVector(nodes) => {
                            nodes.iter_mut().for_each(&mut *visit);
                        }
                        XspicePort::DigitalVectorMixed(nodes) => {
                            for node in nodes {
                                visit(&mut node.name);
                            }
                        }
                        XspicePort::DifferentialVoltage { pos, neg }
                        | XspicePort::DifferentialCurrent { pos, neg }
                        | XspicePort::DifferentialConductance { pos, neg }
                        | XspicePort::DifferentialHybrid { pos, neg } => {
                            visit(pos);
                            visit(neg);
                        }
                        // A voltage-source name, not a node.
                        XspicePort::VoltageName(_) | XspicePort::Null => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Give every flattened node exactly one spelling.
    ///
    /// SPICE node names are case-insensitive. The lexer folds every node token
    /// to upper case, but expansion composes an internal node's name from the
    /// instance path as authored: `xOut.xIn.MID`. A reference to that node
    /// from another scope (`rload xout.xin.mid 0`, the way ngspice decks probe
    /// a counter inside a filter) arrives folded, as `XOUT.XIN.MID`. Circuit
    /// construction interns node names exactly, so the reference became a
    /// second node that differs from the first only in case: silently
    /// disconnected from the subcircuit, and reported twice by every analysis.
    /// ngspice names the flattened node by the same string, so there the two
    /// are one node.
    ///
    /// Each case-insensitive class of hierarchical node names is therefore
    /// rewritten to one spelling: the name expansion generated, `<expanded
    /// instance path><separator><local node>`, when the class has one, and
    /// otherwise the first spelling in element order. A name without the
    /// separator is a lexer token, folded already, and cannot be a variant.
    /// Every other consumer (behavioral probes, `.ic`/`.nodeset`, output
    /// requests and measurements) already resolves names case-insensitively,
    /// so one spelling here is one node and one signal everywhere.
    fn canonicalize_node_spellings(
        &mut self,
        elements: &mut [Element],
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        // Without expansion every node name is a lexer token, already folded.
        if self.expanded_instance_paths.is_empty() {
            return Ok(());
        }
        let separator = self.config.hierarchy_separator;
        let expanded = &self.expanded_instance_paths;
        let ground_policy = self.ground_policy;
        let generated = |node: &str| {
            node.rfind(separator)
                .is_some_and(|at| expanded.contains(&node[..at]))
        };

        // Upper-case identity -> (canonical spelling, spelled by expansion).
        let mut spellings = HashMap::<String, (String, bool)>::new();
        let mut variants = false;
        for (index, element) in elements.iter_mut().enumerate() {
            poll_parse_abort(abort, index)?;
            Self::visit_element_node_names_mut(element, &mut |node| {
                if !node.contains(separator) || ground_policy.is_ground(node) {
                    return;
                }
                let is_generated = generated(node);
                match spellings.entry(node.to_ascii_uppercase()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert((node.clone(), is_generated));
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        let (spelling, spelling_generated) = entry.get_mut();
                        if spelling != node {
                            variants = true;
                            if is_generated && !*spelling_generated {
                                *spelling = node.clone();
                                *spelling_generated = true;
                            }
                        }
                    }
                }
            });
        }
        if !variants {
            return Ok(());
        }

        let mut rewrite = |node: &mut String| {
            if node.contains(separator)
                && let Some((spelling, _)) = spellings.get(&node.to_ascii_uppercase())
                && spelling != node
            {
                node.clone_from(spelling);
            }
        };
        let visited = elements.len();
        for (index, element) in elements.iter_mut().enumerate() {
            poll_parse_abort(abort, visited.saturating_add(index))?;
            Self::visit_element_node_names_mut(element, &mut rewrite);
        }
        for hint in &mut self.xspice_auto_bridge_node_hints {
            rewrite(&mut hint.node);
        }
        for hint in &mut self.functional_drive_hints {
            rewrite(&mut hint.node);
        }
        Ok(())
    }

    fn record_xspice_auto_bridge_node_hints(
        &mut self,
        element: &Element,
        scope: &ParamContext,
        depth: usize,
    ) {
        let ElementKind::Xspice {
            ports,
            string_params,
            ..
        } = &element.kind
        else {
            return;
        };
        let vcc = scope
            .get(&self.xspice_auto_bridge_digital_param_name)
            .filter(|value| value.is_finite());
        let family = xspice_auto_bridge_family(string_params, scope);
        if vcc.is_none() && family.is_none() {
            return;
        }

        let mut push_node = |node: &str| {
            if !self.ground_policy.is_ground(node) {
                self.xspice_auto_bridge_node_hints
                    .push(XspiceAutoBridgeNodeHint {
                        node: node.to_string(),
                        depth,
                        vcc,
                        family: family.clone(),
                    });
            }
        };

        for port in ports {
            match port {
                super::XspicePort::Digital(node)
                | super::XspicePort::ExplicitDigital(node)
                | super::XspicePort::DigitalInverted(node) => push_node(node),
                super::XspicePort::DigitalVector(nodes) => {
                    for node in nodes {
                        push_node(node);
                    }
                }
                super::XspicePort::DigitalVectorMixed(nodes) => {
                    for node in nodes {
                        push_node(&node.name);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn collect_external_subckts(netlist: &Netlist) -> HashSet<String> {
        let mut names = HashSet::new();
        for include in &netlist.veriloga_includes {
            names.extend(include.declared_model_names().map(str::to_ascii_uppercase));
        }
        // A `.model` card of a Verilog-A module is a master as the module is.
        let cards: Vec<_> = netlist
            .models
            .iter()
            .filter(|card| names.contains(&card.model_type.to_ascii_uppercase()))
            .map(|card| card.name.to_ascii_uppercase())
            .collect();
        names.extend(cards);
        names.extend(super::generated_builtin_masters().keys().cloned());
        names
    }

    /// Whether `name` is a master hierarchy expansion leaves to the builder:
    /// a Verilog-A module or card, a generated model this build compiles, or
    /// a shipped compact model it does not, which the builder refuses by name.
    fn is_external_subckt(&self, name: &str) -> bool {
        self.external_subckts.contains(&name.to_ascii_uppercase())
            || rspice_core_base::family_features::shipped_compact_model_feature(name).is_some()
    }

    fn find_subcircuit(&self, name: &str) -> Option<&'a SubcircuitDef> {
        let name = name.to_ascii_uppercase();
        self.subcircuits
            .get(&name)
            .copied()
            .or_else(|| self.library.subcircuit(&name))
    }

    /// Where the card of a functional part is that an `X` line naming `name`
    /// places, unless a subcircuit of the deck has the name.
    fn part_card(&self, name: &str) -> Option<usize> {
        if self.part_cards.is_empty() {
            return None;
        }
        let name = name.to_ascii_uppercase();
        (self.part_cards.get(&name).copied()).filter(|_| !self.subcircuits.contains_key(&name))
    }

    /// What the card at `card` among the deck's gives `part` in the place of
    /// its defaults, for the instance `instance` stands for. An expression is
    /// read where the instance stands, as any other card's is, and a Monte
    /// Carlo trial moves each value by the spread the card states for it.
    fn part_card_values(
        &mut self,
        card: usize,
        part: &SubcircuitDef,
        instance: &Element,
        scope: &ParamContext,
        prefix: &str,
        abort: &dyn AbortSignal,
    ) -> Result<ResolvedParams, ParseWithAbortError> {
        let models = self.models;
        let source = &models[card];
        let path = self.qualify_hierarchy_name(prefix, &instance.name);
        // The parser has looked at the cards; a sweep may have changed one.
        if let Some(message) = unusable_setting(source, part) {
            return Err(ParseError::Syntax { line: 0, message }.into());
        }
        let has_expressions = !source.expr_params.is_empty()
            || (source.tolerances.iter())
                .any(|tolerance| matches!(tolerance.value, ParametricValue::Expression(_)));
        let mut read = source.clone();
        if has_expressions {
            let scoped_name = self.scoped_name(&source.name, prefix);
            let held = self
                .scoped_model_names
                .get(&scoped_name.to_ascii_uppercase());
            read = match held {
                Some(&held) => self.scoped_models[held].clone(),
                None => {
                    let read = self.scoped_model_card(
                        source,
                        &source.name,
                        scoped_name,
                        scope,
                        &path,
                        ScopedModelKind::Native,
                        abort,
                    )?;
                    self.push_scoped_model(read.clone(), Some(card));
                    read
                }
            };
        }
        if !self.placed_part_cards.contains(&read.name) {
            self.placed_part_cards.push(read.name.clone());
        }
        // The values reach the part's elements through its expressions, whose
        // derivatives are not kept.
        if let Some(capture) = &mut self.parameter_direction {
            capture.has_uncaptured_dependencies = true;
        }
        if let Some((trial, options)) = &self.part_card_trial {
            trial
                .draw_into(&mut read, options, &path, &mut self.recorded_spreads)
                .map_err(ParseError::InvalidValue)?;
        }
        let mut values = ResolvedParams::default();
        values.0.reserve(read.params.len());
        for (name, value) in read.params {
            let value = NumericParameterBinding {
                value: value.into(),
                direction: None,
            };
            upsert_numeric_param_value(&mut values.0, name, value);
        }
        for (name, text) in read.string_params {
            if (part.string_params.iter()).any(|(declared, _)| declared.eq_ignore_ascii_case(&name))
            {
                upsert_string_param_value(&mut values.1, name, text);
            }
        }
        // What follows the temperature is read at the instance's own, and what
        // a Spectre statistics block varies stays the expression that says so.
        // No value of the card reads another.
        for (name, expression) in read.expr_params {
            let value = [(name, ParametricValue::Expression(expression))];
            let (numbers, strings, expressions) = resolve_subcircuit_instance_params(
                part,
                &path,
                scope,
                &value,
                &self.random,
                abort,
            )?;
            values.0.extend(numbers);
            values.1.extend(strings);
            values.2.extend(expressions);
        }
        Ok(values)
    }

    /// Expand an instance of `subckt` into its constituent elements. The
    /// instance names it `subckt_name`; where that is the card of a functional
    /// part, `card` is what the card sets.
    #[allow(clippy::too_many_arguments)]
    fn expand_subcircuit(
        &mut self,
        instance: &Element,
        subckt_name: &str,
        subckt: &'a SubcircuitDef,
        instance_params: &[(String, ParametricValue)],
        card: Option<&ResolvedParams>,
        scope: FlattenScope<'_>,
        output: &mut Vec<Element>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let FlattenScope {
            metadata,
            prefix,
            node_map: parent_node_map,
            scope: caller_scope,
            copies: inherited,
            copy_direction: inherited_direction,
            authored_prefix,
            depth,
            origins,
            holder,
            instance: _,
        } = scope;
        ensure_parse_not_aborted(abort)?;

        // Build new prefix for this instance
        let new_prefix = self.qualify_hierarchy_name(prefix, &instance.name);
        let authored =
            authored_prefix.map(|prefix| self.qualify_hierarchy_name(prefix, &instance.name));

        // Resolve every actual through the parent context before validating
        // repeated formal ports. Duplicate formals are legal only when every
        // occurrence maps to the same effective node for this invocation.
        let mapped_ports = subckt
            .formal_ports()
            .zip(subckt.instance_nodes(&instance.nodes).iter())
            .map(|(port, actual)| (port, self.remap_node(actual, prefix, parent_node_map)))
            .collect::<Vec<_>>();
        validate_subcircuit_port_bindings(
            subckt,
            SubcircuitInstanceNames {
                invoked_subcircuit_name: subckt_name,
                instance_name: &instance.name,
                qualified_instance_name: &new_prefix,
            },
            instance.nodes.len(),
            &mapped_ports,
            &self.global_nodes,
            self.ngspice_global_ports,
            abort,
        )?;

        // The definitions being expanded are kept by their own names.
        let definition = card.map_or(subckt_name, |_| subckt.name.as_str());
        if self
            .expansion_stack
            .iter()
            .any(|name| name.eq_ignore_ascii_case(definition))
        {
            let start = self
                .expansion_stack
                .iter()
                .position(|name| name.eq_ignore_ascii_case(definition))
                .unwrap_or(0);
            let mut chain: Vec<&str> = self.expansion_stack[start..]
                .iter()
                .map(String::as_str)
                .collect();
            chain.push(definition);
            return Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "Recursive subcircuit instantiation at '{}': {}",
                    new_prefix,
                    chain.join(" -> ")
                ),
            }
            .into());
        }
        self.expanded_instance_paths.insert(new_prefix.clone());

        // Preserve the first mapping, matching Xyce. Repeated identical
        // bindings are compatibility aliases and never replace it.
        let mut node_map = HashMap::new();
        let mut mapped_formals = HashSet::new();
        for (formal, actual) in mapped_ports {
            if mapped_formals.insert(formal.to_ascii_uppercase()) {
                node_map.insert(formal.clone(), actual);
            }
        }

        // X-line multiplicity composes through nested hierarchy. Xyce treats
        // `M=` as a reserved physical multiplier even when the subcircuit has
        // an ordinary formal parameter with the same name.
        // Other dialects keep the existing policy in which a declared formal
        // `M` owns the name and remains an ordinary parameter. A deck drawn in
        // QSPICE or LTspice has no multiplier at all: both programs leave an
        // undeclared `m=` as a parameter that scales nothing.
        let formal_declares_m = subckt
            .params
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("M"))
            || subckt
                .expr_params
                .iter()
                .chain(&subckt.string_params)
                .any(|(name, _)| name.eq_ignore_ascii_case("M"));
        let xyce_implicit_multiplier = caller_scope.expression_dialect() == ExpressionDialect::Xyce;
        let applies_as_physical_multiplier = xyce_implicit_multiplier
            || (!formal_declares_m && !self.undeclared_subcircuit_m_is_ignored);
        // QSPICE, LTspice and Xyce bind an X-line parameter the subcircuit
        // never declares ("Subcircuit instance parameters do not have to be
        // prototyped on the .subckt line", N_IO_CircuitContext.C). ngspice
        // stops on one its subcircuit has no formal for.
        if card.is_some() {
            let refusal =
                unknown_instance_setting(&instance.name, subckt_name, subckt, instance_params);
            if let Some(message) = refusal {
                return Err(ParseError::Syntax { line: 0, message }.into());
            }
        } else if self.refuse_undeclared_instance_params {
            refuse_undeclared_subcircuit_instance_params(subckt, &instance.name, instance_params)?;
        }
        let mut multiplicity = 1.0;
        let mut dm = Derivative::from(0.0);
        if applies_as_physical_multiplier {
            for (param_index, (name, value)) in instance_params.iter().enumerate() {
                poll_parse_abort(abort, param_index)?;
                if name.eq_ignore_ascii_case("M") {
                    let binding = resolve_numeric_parameter_binding(
                        value,
                        caller_scope,
                        &self.random,
                        abort,
                    )?;
                    let resolved = super::expr::require_real(binding.value)
                        .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
                    if let Some(capture) = &mut self.parameter_direction {
                        dm = match binding.direction {
                            Some(Ok(direction))
                                if !caller_scope.has_retained_parameter_expressions() =>
                            {
                                direction.re
                            }
                            None if matches!(value, ParametricValue::Resolved(_)) => {
                                Derivative::from(0.0)
                            }
                            _ => {
                                capture.has_uncaptured_dependencies = true;
                                Derivative::from(0.0)
                            }
                        };
                    }
                    if !resolved.is_finite() || resolved <= 0.0 {
                        return Err(ParseError::Syntax {
                            line: 0,
                            message: format!(
                                "Subcircuit instance '{}' has invalid multiplicity M={}",
                                instance.name, resolved
                            ),
                        }
                        .into());
                    }
                    multiplicity = resolved;
                }
            }
        }

        let copies = inherited * multiplicity;
        if !copies.is_finite() || copies <= 0.0 {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!("Subcircuit instance '{new_prefix}' has unrepresentable multiplicity {inherited} * {multiplicity}"),
            }.into());
        }

        let scoped_instance_params = if applies_as_physical_multiplier {
            instance_params
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("M"))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            instance_params.to_vec()
        };
        let mut unread = None;
        let (first, blocks) = subckt.body.stretches();
        let line = InstanceLine {
            name: &instance.name,
            path: &new_prefix,
            params: &scoped_instance_params,
            card,
        };
        let scope = InstanceScope::new(subckt, first, line, caller_scope, &self.random, abort);
        let _numbers = subckt
            .body
            .reading
            .and_then(|reading| reading.number_scope());
        let chosen = scope.and_then(|scope| {
            BranchChooser {
                instance: &new_prefix,
                abort,
                scope,
                cards: vec![(&subckt.name, first)],
                taken: Vec::new(),
                unread: &mut unread,
            }
            .choose(blocks, &subckt.name)
        });
        if let (Some(choices), Some(card)) = (&mut self.instance_choices, unread) {
            choices
                .unreadable
                .get_or_insert_with(|| (new_prefix.clone(), card.clone()));
        }
        let selected = chosen?;
        let param_scope = &selected.scope;
        if let Some(choices) = &mut self.instance_choices {
            choices.take(prefix, &new_prefix, &subckt.name, &selected.taken);
            if subckt.body.has_blocks() {
                choices.expanded.insert(subckt.name.clone());
            }
        }

        // The levels a functional logic part's outputs drive, for a converter
        // that meets one of their nets. An output stage that lets go of one
        // level drives no level of its own.
        let outputs = super::functional_logic_outputs(&subckt.name);
        if !outputs.is_empty() {
            let _reach = param_scope.suspend_parameter_reach();
            let declared = |name: &str| {
                subckt
                    .params
                    .iter()
                    .any(|(declared, _)| declared.eq_ignore_ascii_case(name))
            };
            let lets_go =
                declared("OUTPUT") && param_scope.get("OUTPUT").is_some_and(|stage| stage != 0.0);
            if let (false, Some(high), Some(low)) =
                (lets_go, param_scope.get("VHIGH"), param_scope.get("VLOW"))
                && high.is_finite()
                && low.is_finite()
            {
                for port in outputs {
                    if let Some(node) = node_map
                        .iter()
                        .find(|(formal, _)| formal.eq_ignore_ascii_case(port))
                        .map(|(_, node)| node)
                        && !self.ground_policy.is_ground(node)
                    {
                        self.functional_drive_hints.push(FunctionalDriveHint {
                            node: node.clone(),
                            part: new_prefix.clone(),
                            high,
                            low,
                        });
                    }
                }
            }
        }

        let instance_path = metadata.map(|parent| {
            parent
                .path
                .child(self.qualify_hierarchy_name("", &instance.name))
        });
        let instance_metadata = if let (Some(parent), Some(path)) = (metadata, &instance_path) {
            let _metadata = param_scope.suspend_parameter_reach();
            let values = param_scope
                .all_params()
                .into_iter()
                .filter(|(name, _)| param_scope.get_complex(name).is_some_and(|v| v.im == 0.0))
                .collect();
            self.param_resolver.set_resolved_scope(path, values);
            let mut overrides = Vec::new();
            for (index, (name, _)) in instance_params.iter().enumerate() {
                poll_parse_abort(abort, index)?;
                let value = if applies_as_physical_multiplier && name.eq_ignore_ascii_case("M") {
                    Some(multiplicity)
                } else {
                    param_scope
                        .get_complex(name)
                        .filter(|v| v.im == 0.0)
                        .map(|v| v.re)
                };
                if let Some(value) = value {
                    overrides.push((name.clone(), value));
                }
            }
            let index = self.instance_metadata.len();
            if let Some(parent_index) = parent.parent_index {
                self.instance_metadata[parent_index]
                    .children
                    .push(path.to_string());
            }
            self.instance_metadata.push(InstanceMetadata {
                path: path.clone(),
                subcircuit_name: super::name_without_branches(&subckt.name).into_owned(),
                instance_params: overrides,
                children: Vec::new(),
            });
            Some(MetadataScope {
                path,
                parent_index: Some(index),
            })
        } else {
            None
        };

        let count = selected.expansions(&new_prefix, copies, abort)?;
        // A change in the number of separately instantiated owners is structural.
        if count != 1
            && let Some(capture) = &mut self.parameter_direction
        {
            capture.has_uncaptured_dependencies = true;
        }
        let scope = FlattenScope {
            metadata: instance_metadata,
            prefix: &new_prefix,
            node_map: &node_map,
            scope: param_scope,
            copies: if count == 1 { copies } else { 1.0 },
            copy_direction: inherited_direction * multiplicity + dm * inherited,
            authored_prefix: authored.as_deref(),
            depth: depth + 1,
            origins,
            holder: None,
            instance: Some((holder, &instance.name)),
        };
        self.expand_cards(subckt, &selected, scope, output, abort)?;
        if count > 1 && !self.choices_alone {
            // Every additional copy has at least one non-scalable leaf.
            ResourceLimitError::ensure(
                ResourceKind::FlattenedElements,
                output.len().saturating_add(count - 1),
                self.config.max_elements,
            )
            .map_err(ParseError::from)?;
            for index in 2..=count {
                ensure_parse_not_aborted(abort)?;
                let prefix = format!("{new_prefix}#M{index}");
                self.expanded_instance_paths.insert(prefix.clone());
                // Only the original path is an authored instance.
                self.expand_cards(
                    subckt,
                    &selected,
                    FlattenScope {
                        prefix: &prefix,
                        metadata: None,
                        authored_prefix: Some(authored.as_deref().unwrap_or(&new_prefix)),
                        ..scope
                    },
                    output,
                    abort,
                )?;
            }
        }
        Ok(())
    }

    fn expand_cards(
        &mut self,
        subckt: &'a SubcircuitDef,
        selected: &InstanceBody<'a>,
        scope: FlattenScope<'_>,
        output: &mut Vec<Element>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let new_prefix = scope.prefix;
        let param_scope = scope.scope;
        let origins = scope.origins;
        let body = &selected.cards;
        self.expansion_stack.push(subckt.name.clone());
        let enclosing_names = self.taken_names.len();
        if let Some(names) = subckt.body.conditional_names.as_deref() {
            self.taken_names.push(TakenNames {
                names,
                declared: body.iter().map(|(_, cards)| &cards.declared).collect(),
            });
        }
        let elements = body.iter().flat_map(|(holder, cards)| {
            cards.elements.iter().map(move |element| (*holder, element))
        });
        for (element_index, (holder, sub_element)) in elements.enumerate() {
            poll_parse_abort(abort, element_index)?;
            if self.passes_over(sub_element) {
                continue;
            }
            let stack_len = self.expansion_stack.len();
            let named_here;
            let sub_element = if self.taken_names.is_empty() {
                sub_element
            } else {
                let mut element = sub_element.clone();
                bind_taken_names(&mut element, &self.taken_names);
                if let Some(choices) = &mut self.instance_choices
                    && let (
                        ElementKind::Subcircuit { subckt_name, .. },
                        ElementKind::Subcircuit {
                            subckt_name: written,
                            ..
                        },
                    ) = (&element.kind, &sub_element.kind)
                    && subckt_name != written
                {
                    choices
                        .of(new_prefix)
                        .masters
                        .insert(element.name.to_ascii_uppercase(), subckt_name.clone());
                }
                named_here = element;
                &named_here
            };
            let names_len = self.taken_names.len();
            let branch_result = (|| -> Result<(), ParseWithAbortError> {
                // Apply parameter substitution to element values.
                let element_path = self.qualify_hierarchy_name(new_prefix, &sub_element.name);
                let label = statistical_draws::label(
                    statistical_draws::DrawOwner::Instance(element_path.clone()),
                    "value",
                    statistical_draws::DrawKind::Mismatch,
                );
                let deferred = matches!(
                    sub_element.kind,
                    ElementKind::VoltageSourceDeferred(_) | ElementKind::CurrentSourceDeferred(_)
                );
                let local = if deferred {
                    self.deferred_readings
                        .enter(Some(holder), &sub_element.name, param_scope)
                } else {
                    None
                };
                let readings = local
                    .as_ref()
                    .map_or(param_scope, |(params, _)| params.as_ref());
                // The instance's statement is open here, and what this one
                // element draws is not what the whole instance reads.
                let own = param_scope.random_value_statement_begin();
                let mut substituted = self.substitute_params(
                    sub_element,
                    readings,
                    &element_path,
                    new_prefix,
                    abort,
                )?;
                if let Some(read) = own.and_then(|own| own.end_apart()) {
                    read.record(super::expr::ParameterReachSite::Element {
                        path: element_path.clone(),
                        names: read.names.clone(),
                    });
                }
                if deferred {
                    super::source_defaults::bind_local_defaults(
                        &mut substituted.kind,
                        readings.source_rules,
                        self.root_source_rules,
                        &element_path,
                        0,
                    )?;
                }
                if let Some(label) = label {
                    label.commit();
                }
                // At M=1 the nominal card is unchanged, but its derivative
                // still includes the motion of the instance multiplier.
                if let Some(capture) = &mut self.parameter_direction
                    && let Some(field) = capture.elements.get_mut(&element_path)
                {
                    scale_parameter_direction(
                        field,
                        &substituted.kind,
                        scope.copies,
                        scope.copy_direction,
                    );
                }
                if scope.copies != 1.0
                    && !matches!(substituted.kind, ElementKind::Subcircuit { .. })
                {
                    apply_element_multiplicity(&mut substituted, scope.copies);
                }
                self.flatten_element(
                    &substituted,
                    FlattenScope {
                        holder: Some(holder),
                        ..scope
                    },
                    output,
                    abort,
                )
            })();
            if let Err(error) = branch_result {
                self.expansion_stack.truncate(stack_len);
                self.taken_names.truncate(names_len);
                let error = name_untaken_definition(error, subckt, new_prefix, &sub_element.name);
                let part = self.qualify_hierarchy_name(new_prefix, &sub_element.name);
                let name = &sub_element.name;
                let error = Self::locate_expansion_error(origins, error, Some(holder), name, part);
                let error = Self::name_the_instance(origins, error, new_prefix, scope.instance);
                self.handle_branch_error(
                    error,
                    &format!(
                        "element {element_path}",
                        element_path = self.qualify_hierarchy_name(new_prefix, &sub_element.name)
                    ),
                )?;
            }
        }
        self.expansion_stack.pop();
        self.taken_names.truncate(enclosing_names);
        let branches = selected.taken.iter().map(|branch| branch.scope.as_str());
        let startup = param_scope.random_value_statement_begin();
        self.collect_scoped_startup_directives(
            std::iter::once(subckt.name.as_str()).chain(branches),
            new_prefix,
            scope.node_map,
            param_scope,
            abort,
        )?;
        if let Some(read) = startup.and_then(|startup| startup.end_apart()) {
            read.record(super::expr::ParameterReachSite::Element {
                path: String::new(),
                names: read.names.clone(),
            });
        }
        Ok(())
    }

    /// Add the starting voltages the instance `prefix` has: those filed under
    /// `holders`, its subcircuit and the `.if` branches it takes, each card
    /// once and in the order the deck writes them.
    fn collect_scoped_startup_directives<'h>(
        &mut self,
        holders: impl Iterator<Item = &'h str>,
        prefix: &str,
        node_map: &HashMap<String, String>,
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let holders = holders.map(str::to_ascii_uppercase).collect::<Vec<_>>();
        // A subcircuit of the deck stands in for the library's of its name.
        let of_library = !self.subcircuits.contains_key(&holders[0]);
        if !of_library
            && self.startup_cards_of.is_empty()
            && self.unowned_startup_entries.is_empty()
        {
            return Ok(());
        }
        let of_holders = holders
            .iter()
            .filter_map(|holder| self.startup_cards_of.get(holder));
        let mut cards = of_holders.flatten().copied().collect::<Vec<_>>();
        cards.sort_unstable();
        cards.retain(|&card| {
            let disposition = self.startup_directives[card].disposition;
            !matches!(disposition, StartupDirectiveDisposition::Ignored(_))
        });

        for kind in [StartupDirectiveKind::Ic, StartupDirectiveKind::NodeSet] {
            let records = cards.iter().map(|&card| &self.startup_directives[card]);
            let authored = records
                .filter(|record| record.kind == kind)
                .flat_map(applied_entries)
                .map(|entry| StartupTarget {
                    node: &entry.execution_node,
                    reference: entry.execution_reference.as_deref(),
                    voltage: entry.voltage,
                    expression: entry.voltage_expr.as_deref(),
                });
            let added = holders
                .iter()
                .filter_map(|holder| match of_library {
                    true => self.library.startup_entries(holder),
                    false => self.unowned_startup_entries.get(holder),
                })
                .flat_map(|entries| entries.of(kind));
            for (index, target) in authored.chain(added).enumerate() {
                poll_parse_abort(abort, index)?;
                let node = self.remap_node(target.node, prefix, node_map);
                let reference = target
                    .reference
                    .map(|reference| self.remap_node(reference, prefix, node_map));
                let voltage = self.resolve_startup_voltage(
                    target.voltage,
                    target.expression,
                    scope,
                    kind.as_spice_directive(),
                    target.node,
                    abort,
                )?;
                match kind {
                    StartupDirectiveKind::Ic => {
                        self.scoped_initial_conditions.push(InitialCondition {
                            node,
                            reference,
                            voltage,
                            voltage_expr: None,
                        });
                    }
                    StartupDirectiveKind::NodeSet => self.scoped_node_sets.push(NodeSet {
                        node,
                        reference,
                        voltage,
                        voltage_expr: None,
                    }),
                }
            }
        }

        for (index, card) in cards.into_iter().enumerate() {
            poll_parse_abort(abort, index)?;
            let record = &self.startup_directives[card];
            // The card is rebuilt for this one instance rather than cloned: a
            // card that an earlier elaboration already expanded carries every
            // instance and target of the deck, and copying those lists into
            // each instance makes elaboration quadratic in the instance count.
            let entries = record
                .entries
                .iter()
                .map(|entry| {
                    Ok(StartupDirectiveEntry {
                        authored_node: entry.authored_node.clone(),
                        execution_node: entry.execution_node.clone(),
                        authored_reference: entry.authored_reference.clone(),
                        execution_reference: entry.execution_reference.clone(),
                        canonical_node: entry.canonical_node.clone(),
                        canonical_reference: entry.canonical_reference.clone(),
                        qualified_nodes: vec![
                            self.remap_node(&entry.execution_node, prefix, node_map)
                                .replace(':', "."),
                        ],
                        qualified_references: vec![entry.execution_reference.as_ref().map(
                            |reference| {
                                self.remap_node(reference, prefix, node_map)
                                    .replace(':', ".")
                            },
                        )],
                        disposition: entry.disposition,
                        voltage: self.resolve_startup_voltage(
                            entry.voltage,
                            entry.voltage_expr.as_deref(),
                            scope,
                            record.kind.as_spice_directive(),
                            &entry.execution_node,
                            abort,
                        )?,
                        voltage_expr: None,
                    })
                })
                .collect::<Result<Vec<_>, ParseWithAbortError>>()?;
            let StartupDirectiveScope::Subcircuit {
                qualified_definition,
                ..
            } = &record.scope
            else {
                continue;
            };
            let elaborated = StartupDirectiveRecord {
                kind: record.kind,
                origin: record.origin.clone(),
                scope: StartupDirectiveScope::Subcircuit {
                    qualified_definition: qualified_definition.clone(),
                    qualified_instances: vec![prefix.replace(':', ".")],
                },
                entries,
                disposition: record.disposition,
            };
            self.scoped_startup_directives.push(elaborated);
            self.scoped_startup_cards.push(card);
        }

        Ok(())
    }

    fn resolve_startup_voltage(
        &self,
        voltage: Value,
        voltage_expr: Option<&str>,
        scope: &ParamContext,
        directive: &str,
        node: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        let value = match voltage_expr {
            Some(expr) => resolve_parametric_value(
                &ParametricValue::Expression(expr.to_string()),
                scope,
                &self.random,
                abort,
            )
            .map_err(|err| {
                map_resolution_error(err, |err| {
                    ParseError::InvalidValue(format!(
                        "{directive} for node '{node}' could not resolve expression '{expr}': {err}"
                    ))
                })
            })?,
            None => voltage,
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ParseError::InvalidValue(format!(
                "{directive} for node '{node}' resolved to non-finite voltage {value}"
            ))
            .into())
        }
    }

    /// Remap an element's nodes using the current prefix and node map
    /// Also remaps CCCS/CCVS control element names
    fn remap_element(
        &self,
        element: &Element,
        prefix: &str,
        node_map: &HashMap<String, String>,
        copies: Value,
    ) -> Element {
        let new_name = self.qualify_hierarchy_name(prefix, &element.name);
        let remap = |expr: &str| self.remap_behavioral_expression(expr, prefix, node_map, copies);

        let new_nodes: Vec<String> = element
            .nodes
            .iter()
            .map(|n| self.remap_node(n, prefix, node_map))
            .collect();

        // Remap the element kind, handling CCCS/CCVS control element names
        let new_kind = match &element.kind {
            ElementKind::VoltageSource(spec) => {
                let mut spec = spec.clone();
                if let Some(port) = spec.rf_port_mut()
                    && let Some(plane) = &mut port.reference_plane
                {
                    *plane = self.remap_node(plane, prefix, node_map);
                }
                ElementKind::VoltageSource(spec)
            }
            ElementKind::Resistor {
                value,
                value_expr,
                model,
                instance_params,
                deferred_params,
            } => ElementKind::Resistor {
                value: *value,
                value_expr: value_expr.as_deref().map(remap),
                model: model.clone(),
                instance_params: instance_params.clone(),
                deferred_params: deferred_params.clone(),
            },
            ElementKind::Capacitor {
                value,
                value_expr,
                initial_voltage,
                model,
                instance_params,
                deferred_params,
            } => ElementKind::Capacitor {
                value: *value,
                value_expr: value_expr.as_deref().map(remap),
                initial_voltage: *initial_voltage,
                model: model.clone(),
                instance_params: instance_params.clone(),
                deferred_params: deferred_params.clone(),
            },
            ElementKind::Inductor {
                value,
                value_expr,
                initial_current,
                model,
                instance_params,
                deferred_params,
            } => ElementKind::Inductor {
                value: *value,
                value_expr: value_expr.as_deref().map(remap),
                initial_current: *initial_current,
                model: model.clone(),
                instance_params: instance_params.clone(),
                deferred_params: deferred_params.clone(),
            },
            ElementKind::StateMachine(machine) => {
                let mut machine = machine.clone();
                for rule in &mut machine.rules {
                    rule.condition = remap(&rule.condition);
                }
                for output in &mut machine.outputs {
                    *output = remap(output);
                }
                ElementKind::StateMachine(machine)
            }
            ElementKind::BehavioralVoltage {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralVoltage {
                expression: remap(expression),
                tc1: *tc1,
                tc2: *tc2,
                multiplicity: multiplicity.clone(),
                jacobian: *jacobian,
            },
            ElementKind::BehavioralCurrent {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralCurrent {
                expression: remap(expression),
                tc1: *tc1,
                tc2: *tc2,
                multiplicity: multiplicity.clone(),
                jacobian: *jacobian,
            },
            ElementKind::Vcvs {
                gain,
                gain_expr,
                control_nodes,
            } => ElementKind::Vcvs {
                gain: *gain,
                gain_expr: gain_expr.clone(),
                control_nodes: (
                    self.remap_node(&control_nodes.0, prefix, node_map),
                    self.remap_node(&control_nodes.1, prefix, node_map),
                ),
            },
            ElementKind::Vccs {
                transconductance,
                transconductance_expr,
                multiplicity,
                control_nodes,
            } => ElementKind::Vccs {
                transconductance: *transconductance,
                transconductance_expr: transconductance_expr.clone(),
                multiplicity: multiplicity.clone(),
                control_nodes: (
                    self.remap_node(&control_nodes.0, prefix, node_map),
                    self.remap_node(&control_nodes.1, prefix, node_map),
                ),
            },
            ElementKind::Cccs {
                gain,
                gain_expr,
                control_element,
            } => {
                // Remap control element name with prefix (like element names)
                let new_ctrl = self.remap_local_element_reference(control_element, prefix);
                ElementKind::Cccs {
                    gain: *gain,
                    gain_expr: gain_expr.clone(),
                    control_element: new_ctrl,
                }
            }
            ElementKind::Ccvs {
                transresistance,
                transresistance_expr,
                control_element,
            } => {
                let new_ctrl = self.remap_local_element_reference(control_element, prefix);
                ElementKind::Ccvs {
                    transresistance: *transresistance,
                    transresistance_expr: transresistance_expr.clone(),
                    control_element: new_ctrl,
                }
            }
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                model,
                initial_state,
            } => ElementKind::VSwitch {
                control_pos: self.remap_node(control_pos, prefix, node_map),
                control_neg: self.remap_node(control_neg, prefix, node_map),
                model: model.clone(),
                initial_state: *initial_state,
            },
            ElementKind::ISwitch {
                control_element,
                model,
                initial_state,
            } => ElementKind::ISwitch {
                control_element: self.remap_local_element_reference(control_element, prefix),
                model: model.clone(),
                initial_state: *initial_state,
            },
            ElementKind::GenericSwitch {
                model,
                control_expression,
                initial_state,
            } => ElementKind::GenericSwitch {
                model: model.clone(),
                control_expression: remap(control_expression),
                initial_state: *initial_state,
            },
            ElementKind::Coupling {
                inductors,
                coefficient,
                coefficient_expr,
                model,
            } => ElementKind::Coupling {
                inductors: inductors
                    .iter()
                    .map(|name| self.remap_local_element_reference(name, prefix))
                    .collect(),
                coefficient: *coefficient,
                coefficient_expr: coefficient_expr.clone(),
                model: model.clone(),
            },
            ElementKind::Xspice {
                model,
                pspice_u_timing,
                ports,
                params,
                expr_params,
                string_params,
                string_expr_params,
                string_vector_params,
                string_vector_expr_params,
                real_vector_params,
                real_vector_expr_params,
            } => {
                let pspice_u_timing = pspice_u_timing.as_ref().map(|timing| {
                    let mut timing = timing.clone();
                    if let Some((dpwr, dgnd)) = timing.power_pins.as_mut() {
                        *dpwr = self.remap_node(dpwr, prefix, node_map);
                        *dgnd = self.remap_node(dgnd, prefix, node_map);
                    }
                    for node in timing.xyce_y_rail_nodes.iter_mut().flatten() {
                        *node = self.remap_node(node, prefix, node_map);
                    }
                    timing
                });
                ElementKind::Xspice {
                    model: model.clone(),
                    pspice_u_timing,
                    ports: ports
                        .iter()
                        .map(|port| self.remap_xspice_port(port, prefix, node_map))
                        .collect(),
                    params: params.clone(),
                    expr_params: expr_params.clone(),
                    string_params: string_params
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.clone(),
                                super::normalize_model_string_path_value(
                                    name,
                                    value,
                                    self.source_base_dir.as_deref(),
                                ),
                            )
                        })
                        .collect(),
                    string_expr_params: string_expr_params.clone(),
                    string_vector_params: string_vector_params.clone(),
                    string_vector_expr_params: string_vector_expr_params.clone(),
                    real_vector_params: real_vector_params.clone(),
                    real_vector_expr_params: real_vector_expr_params.clone(),
                }
            }
            ElementKind::SpecialFunction {
                function,
                instance_params,
                deferred_params,
            } => ElementKind::SpecialFunction {
                function: *function,
                instance_params: instance_params.clone(),
                deferred_params: deferred_params
                    .iter()
                    .map(|(name, expression)| (name.clone(), remap(expression)))
                    .collect(),
            },
            // All other kinds - clone as-is
            other => other.clone(),
        };

        Element {
            name: new_name,
            kind: new_kind,
            nodes: new_nodes,
            provenance: match &element.provenance {
                super::ElementProvenance::Authored
                | super::ElementProvenance::MultipliedCurrentSource(_) => {
                    element.provenance.clone()
                }
                super::ElementProvenance::ImportedSpef {
                    net,
                    record_id,
                    line,
                } => super::ElementProvenance::ImportedSpef {
                    net: net.clone(),
                    record_id: *record_id,
                    line: *line,
                },
                super::ElementProvenance::GeneratedPassiveHelper { owner, role } => {
                    super::ElementProvenance::GeneratedPassiveHelper {
                        owner: self.remap_local_element_reference(owner, prefix),
                        role: *role,
                    }
                }
                super::ElementProvenance::GeneratedDynamicStateDerivative {
                    owner,
                    form,
                    dc_determined,
                } => super::ElementProvenance::GeneratedDynamicStateDerivative {
                    owner: self.remap_local_element_reference(owner, prefix),
                    form: *form,
                    dc_determined: *dc_determined,
                },
                super::ElementProvenance::GeneratedDynamicInternalNode { owner, form, node } => {
                    super::ElementProvenance::GeneratedDynamicInternalNode {
                        owner: self.remap_local_element_reference(owner, prefix),
                        form: *form,
                        // This is the private identity promised by lowering,
                        // not an ordinary authored node reference. Keeping it
                        // independent of the port/global map lets final
                        // validation detect a formal or `.GLOBAL` name that
                        // attempts to capture the generated node.
                        node: self.qualify_hierarchy_name(prefix, node),
                    }
                }
                super::ElementProvenance::GeneratedXyceAddResistor { mode } => {
                    super::ElementProvenance::GeneratedXyceAddResistor { mode: *mode }
                }
                super::ElementProvenance::SynthesizedTransferState { owner, form } => {
                    super::ElementProvenance::SynthesizedTransferState {
                        owner: self.remap_local_element_reference(owner, prefix),
                        form: *form,
                    }
                }
                super::ElementProvenance::GeneratedFrequencyResponseInput {
                    owner,
                    node,
                    response,
                } => super::ElementProvenance::GeneratedFrequencyResponseInput {
                    owner: self.remap_local_element_reference(owner, prefix),
                    node: self.qualify_hierarchy_name(prefix, node),
                    response: response.clone(),
                },
                super::ElementProvenance::GeneratedFrequencyResponseOutput {
                    owner,
                    node,
                    input,
                    fitted,
                } => super::ElementProvenance::GeneratedFrequencyResponseOutput {
                    owner: self.remap_local_element_reference(owner, prefix),
                    node: self.qualify_hierarchy_name(prefix, node),
                    input: self.qualify_hierarchy_name(prefix, input),
                    fitted: self.qualify_hierarchy_name(prefix, fitted),
                },
                super::ElementProvenance::GeneratedVariableDelay {
                    owner,
                    node,
                    input,
                    delay,
                    maximum,
                } => super::ElementProvenance::GeneratedVariableDelay {
                    owner: self.remap_local_element_reference(owner, prefix),
                    node: self.qualify_hierarchy_name(prefix, node),
                    input: self.qualify_hierarchy_name(prefix, input),
                    delay: self.qualify_hierarchy_name(prefix, delay),
                    maximum: maximum
                        .as_ref()
                        .map(|maximum| self.qualify_hierarchy_name(prefix, maximum)),
                },
                super::ElementProvenance::TranslatedCodeModel {
                    owner,
                    model_type,
                    role,
                } => super::ElementProvenance::TranslatedCodeModel {
                    owner: self.remap_local_element_reference(owner, prefix),
                    model_type: model_type.clone(),
                    role: *role,
                },
                super::ElementProvenance::GeneratedPspiceHdl(device) => {
                    let mut device = device.clone();
                    if let Some((dpwr, dgnd)) = device.timing.power_pins.as_mut() {
                        *dpwr = self.remap_node(dpwr, prefix, node_map);
                        *dgnd = self.remap_node(dgnd, prefix, node_map);
                    }
                    super::ElementProvenance::GeneratedPspiceHdl(device)
                }
            },
        }
    }

    fn remap_local_element_reference(&self, name: &str, prefix: &str) -> String {
        self.qualify_hierarchy_name(prefix, name)
    }

    fn canonicalize_hierarchy_name(&self, name: &str) -> String {
        if self.config.hierarchy_separator == ':' || !name.contains(':') {
            name.to_string()
        } else {
            name.replace(':', &self.config.hierarchy_separator.to_string())
        }
    }

    fn qualify_hierarchy_name(&self, prefix: &str, local_name: &str) -> String {
        let local_name = self.canonicalize_hierarchy_name(local_name);
        if prefix.is_empty() {
            local_name
        } else {
            format!("{prefix}{}{local_name}", self.config.hierarchy_separator)
        }
    }

    /// Remap a single node name
    fn remap_node(&self, node: &str, prefix: &str, node_map: &HashMap<String, String>) -> String {
        // Ground is never renamed
        let canonical = self.ground_policy.canonical_node(node);
        if canonical == "0" {
            return canonical.to_string();
        }

        // Explicit .GLOBAL nodes and Xyce's implicit $G* global-node names
        // retain their original names across hierarchy levels. Xyce applies
        // the $G prefix rule during subcircuit expansion, so recognizing it
        // here is essential before connectivity and device construction.
        if (!self.global_nodes.is_empty() && self.global_nodes.contains(&node.to_ascii_uppercase()))
            || node
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("$G"))
        {
            return node.to_string();
        }

        // Check if this is a port that maps to an external node
        if let Some(mapped) = node_map.get(node) {
            return mapped.clone();
        }
        if let Some((_, mapped)) = node_map
            .iter()
            .find(|(port, _)| port.eq_ignore_ascii_case(node))
        {
            return mapped.clone();
        }

        // Internal node - prefix with instance path
        if prefix.is_empty() {
            self.canonicalize_hierarchy_name(node)
        } else {
            self.qualify_hierarchy_name(prefix, node)
        }
    }

    fn remap_xspice_port(
        &self,
        port: &super::XspicePort,
        prefix: &str,
        node_map: &HashMap<String, String>,
    ) -> super::XspicePort {
        use super::XspicePort;

        let remap = |name: &str| self.remap_node(name, prefix, node_map);
        match port {
            XspicePort::Analog(name) => XspicePort::Analog(remap(name)),
            XspicePort::ExplicitVoltage(name) => XspicePort::ExplicitVoltage(remap(name)),
            XspicePort::Digital(name) => XspicePort::Digital(remap(name)),
            XspicePort::ExplicitDigital(name) => XspicePort::ExplicitDigital(remap(name)),
            XspicePort::DigitalInverted(name) => XspicePort::DigitalInverted(remap(name)),
            XspicePort::AnalogVector(names) => {
                XspicePort::AnalogVector(names.iter().map(|name| remap(name)).collect())
            }
            XspicePort::DigitalVector(names) => {
                XspicePort::DigitalVector(names.iter().map(|name| remap(name)).collect())
            }
            XspicePort::DigitalVectorMixed(nodes) => XspicePort::DigitalVectorMixed(
                nodes
                    .iter()
                    .map(|node| super::XspiceDigitalNode::new(remap(&node.name), node.inverted))
                    .collect(),
            ),
            XspicePort::Conductance(name) => XspicePort::Conductance(remap(name)),
            XspicePort::Current(name) => XspicePort::Current(remap(name)),
            XspicePort::VoltageName(name) => XspicePort::VoltageName(remap(name)),
            XspicePort::DifferentialVoltage { pos, neg } => XspicePort::DifferentialVoltage {
                pos: remap(pos),
                neg: remap(neg),
            },
            XspicePort::DifferentialCurrent { pos, neg } => XspicePort::DifferentialCurrent {
                pos: remap(pos),
                neg: remap(neg),
            },
            XspicePort::DifferentialConductance { pos, neg } => {
                XspicePort::DifferentialConductance {
                    pos: remap(pos),
                    neg: remap(neg),
                }
            }
            XspicePort::Hybrid(name) => XspicePort::Hybrid(remap(name)),
            XspicePort::DifferentialHybrid { pos, neg } => XspicePort::DifferentialHybrid {
                pos: remap(pos),
                neg: remap(neg),
            },
            XspicePort::Null => XspicePort::Null,
        }
    }

    /// Remap V(...) and I(...) probe references inside behavioral expressions.
    ///
    /// This keeps behavioral source references consistent with flattened names:
    /// - `V(internal)` -> `V(X1.internal)`
    /// - `V(port)` -> `V(parent_mapped_node)`
    /// - `I(vsrc)` -> `I(X1.vsrc)` for local branch probes
    fn remap_behavioral_expression(
        &self,
        expression: &str,
        prefix: &str,
        node_map: &HashMap<String, String>,
        copies: Value,
    ) -> String {
        let chars: Vec<char> = expression.chars().collect();
        let mut out = String::with_capacity(expression.len() + prefix.len());
        let mut i = 0usize;

        while i < chars.len() {
            let c = chars[i];
            if is_ident_start(c) {
                let ident_start = i;
                i += 1;
                while i < chars.len() && is_ident_continue(chars[i]) {
                    i += 1;
                }
                let ident: String = chars[ident_start..i].iter().collect();

                let mut ws_idx = i;
                while ws_idx < chars.len() && chars[ws_idx].is_whitespace() {
                    ws_idx += 1;
                }

                let is_probe = ident.eq_ignore_ascii_case("V") || ident.eq_ignore_ascii_case("I");
                if is_probe
                    && ws_idx < chars.len()
                    && chars[ws_idx] == '('
                    && let Some((inner, end_idx)) = extract_parenthesized(&chars, ws_idx)
                {
                    let remapped = if ident.eq_ignore_ascii_case("V") {
                        remap_voltage_probe_args(self, &inner, prefix, node_map)
                    } else {
                        remap_current_probe_arg(self, prefix, &inner)
                    };
                    if copies != 1.0 && ident.eq_ignore_ascii_case("I") {
                        // The unknown is the sum over the parallel copies.
                        // Divide before evaluating even a nonlinear law.
                        out.push_str(&format!("(I({remapped})/{copies:e})"));
                    } else {
                        out.push_str(&ident);
                        out.push('(');
                        out.push_str(&remapped);
                        out.push(')');
                    }
                    i = end_idx + 1;
                    continue;
                }

                out.push_str(&ident);
                continue;
            }

            out.push(c);
            i += 1;
        }

        out
    }

    /// Resolve fields once in their instance scope, retaining selected numeric
    /// directions before substitution discards the authored parameter leaves.
    fn substitute_params(
        &mut self,
        element: &Element,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Element, ParseWithAbortError> {
        let capture_fields =
            self.parameter_direction.is_some() && !scope.has_retained_parameter_expressions();
        let mut scalar_direction = capture_fields.then(|| Derivative::from(0.0));
        let mut multiplicity_direction = scalar_direction;
        let mut scales = capture_fields.then(super::PassiveScaleDirections::constant);
        let source_directions =
            capture_fields.then(|| std::cell::RefCell::new([Derivative::from(0.0); 3]));
        let mut provenance = element.provenance.clone();
        let mut new_kind = match &element.kind {
            // Passive components
            ElementKind::Resistor {
                value,
                value_expr,
                model,
                instance_params,
                deferred_params,
            } => {
                let (value, value_expr) = self.resolve_passive_value_expr(
                    *value,
                    value_expr,
                    scope,
                    element_path,
                    Some(&mut scalar_direction),
                    abort,
                )?;
                ElementKind::Resistor {
                    value,
                    value_expr,
                    model: self.resolve_optional_scoped_model(
                        model,
                        scope,
                        element_path,
                        model_scope_path,
                        abort,
                    )?,
                    instance_params: self.merge_deferred_params_with_scales(
                        instance_params,
                        deferred_params,
                        scope,
                        scales.as_mut(),
                        abort,
                    )?,
                    deferred_params: Vec::new(),
                }
            }
            ElementKind::Capacitor {
                value,
                value_expr,
                initial_voltage,
                model,
                instance_params,
                deferred_params,
            } => {
                let (value, value_expr) = self.resolve_passive_value_expr(
                    *value,
                    value_expr,
                    scope,
                    element_path,
                    Some(&mut scalar_direction),
                    abort,
                )?;
                ElementKind::Capacitor {
                    value,
                    value_expr,
                    initial_voltage: *initial_voltage,
                    model: self.resolve_optional_scoped_model(
                        model,
                        scope,
                        element_path,
                        model_scope_path,
                        abort,
                    )?,
                    instance_params: self.merge_deferred_params_with_scales(
                        instance_params,
                        deferred_params,
                        scope,
                        scales.as_mut(),
                        abort,
                    )?,
                    deferred_params: Vec::new(),
                }
            }
            ElementKind::Inductor {
                value,
                value_expr,
                initial_current,
                model,
                instance_params,
                deferred_params,
            } => {
                let (value, value_expr) = self.resolve_inductance(
                    *value,
                    value_expr,
                    scope,
                    Some(&mut scalar_direction),
                    abort,
                )?;
                ElementKind::Inductor {
                    value,
                    value_expr,
                    initial_current: *initial_current,
                    model: self.resolve_optional_scoped_model(
                        model,
                        scope,
                        element_path,
                        model_scope_path,
                        abort,
                    )?,
                    instance_params: self.merge_deferred_params_with_scales(
                        instance_params,
                        deferred_params,
                        scope,
                        scales.as_mut(),
                        abort,
                    )?,
                    deferred_params: Vec::new(),
                }
            }
            ElementKind::JilesAthertonInductor {
                value,
                model,
                initial_current,
            } => ElementKind::JilesAthertonInductor {
                value: *value,
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                initial_current: *initial_current,
            },

            // Semiconductor devices: instance parameters captured as
            // expressions inside the subcircuit body resolve against this
            // instance's parameter scope, so overrides like `x1 ... wn=4u`
            // reach device geometry instead of being shadowed by the
            // definition-time defaults.
            ElementKind::Diode {
                model,
                instance_params,
                deferred_params,
            } => ElementKind::Diode {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::Bjt {
                model,
                bjt_type,
                instance_params,
                deferred_params,
            } => ElementKind::Bjt {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                bjt_type: *bjt_type,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::Mosfet {
                model,
                mos_type,
                compact_syntax,
                instance_params,
                deferred_params,
            } => ElementKind::Mosfet {
                model: self.resolve_scoped_model(
                    model,
                    Some(BinnedInstance {
                        instance_params,
                        deferred_params,
                    }),
                    scope,
                    element_path,
                    model_scope_path,
                    ScopedModelKind::Native,
                    abort,
                )?,
                mos_type: *mos_type,
                compact_syntax: *compact_syntax,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::Jfet {
                model,
                jfet_type,
                instance_params,
                deferred_params,
            } => ElementKind::Jfet {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                jfet_type: *jfet_type,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::Mesfet {
                model,
                mesfet_type,
                instance_params,
                deferred_params,
            } => ElementKind::Mesfet {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                mesfet_type: *mesfet_type,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::ElectronicLoad {
                mode,
                instance_params,
                deferred_params,
            } => ElementKind::ElectronicLoad {
                mode: *mode,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::NPort {
                model,
                terminals,
                instance_params,
                deferred_params,
                string_params,
            } => ElementKind::NPort {
                model: match model {
                    Some(model) => Some(self.resolve_native_scoped_model(
                        model,
                        scope,
                        element_path,
                        model_scope_path,
                        abort,
                    )?),
                    None => None,
                },
                terminals: *terminals,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
                string_params: string_params.clone(),
            },
            ElementKind::XyceMemristor {
                model,
                instance_params,
                deferred_params,
            } => ElementKind::XyceMemristor {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                instance_params: self.merge_deferred_params(
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?,
                deferred_params: Vec::new(),
            },
            ElementKind::SpecialFunction {
                function,
                instance_params,
                deferred_params,
            } => {
                let (instance_params, deferred_params) = self.resolve_special_function_params(
                    *function,
                    instance_params,
                    deferred_params,
                    scope,
                    abort,
                )?;
                ElementKind::SpecialFunction {
                    function: *function,
                    instance_params,
                    deferred_params,
                }
            }
            ElementKind::StateMachine(machine) => ElementKind::StateMachine(Box::new(
                self.prepare_state_machine(machine, scope, element_path, abort)?,
            )),

            // The child resolver binds arguments sequentially in this caller
            // scope. Eager projection here loses complex values and makes later
            // arguments miss earlier bindings on the same invocation.
            ElementKind::Subcircuit {
                subckt_name,
                params,
            } => ElementKind::Subcircuit {
                subckt_name: subckt_name.clone(),
                params: params.clone(),
            },

            ElementKind::Xspice {
                model,
                pspice_u_timing,
                ports,
                params,
                expr_params,
                string_params,
                string_expr_params,
                string_vector_params,
                string_vector_expr_params,
                real_vector_params,
                real_vector_expr_params,
            } => {
                let instance = super::XspiceInstanceParams {
                    params,
                    expr_params,
                    string_params,
                    string_expr_params,
                    string_vector_params,
                    string_vector_expr_params,
                    real_vector_params,
                    real_vector_expr_params,
                };
                let model = self.resolve_xspice_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?;
                let materialized = instance.materialize_deferred_values(
                    scope,
                    self.xspice_model_definition(&model),
                    abort,
                )?;
                let instance = materialized
                    .as_ref()
                    .map(|value| value.as_params())
                    .unwrap_or(instance);
                let non_scalar_fields = instance.non_scalar_fields();
                let super::XspiceInstanceParams {
                    params,
                    expr_params,
                    string_params,
                    string_expr_params,
                    string_vector_params,
                    string_vector_expr_params,
                    real_vector_params,
                    real_vector_expr_params,
                } = instance;
                let needs_numeric_scope = !expr_params.is_empty()
                    || !real_vector_expr_params.is_empty()
                    || string_expr_params.iter().any(|(_, expression)| {
                        super::parse_deferred_xspice_complex(expression).is_some()
                    })
                    || string_vector_expr_params.iter().any(|(_, expression)| {
                        super::parse_deferred_xspice_complex_vector(expression).is_some()
                    });
                let model_scope = needs_numeric_scope
                    .then(|| self.xspice_numeric_scope(&model, scope, abort))
                    .transpose()?;
                let evaluation_scope = model_scope.as_ref().unwrap_or(scope);
                let params = self.merge_xspice_scalar_params(
                    params,
                    expr_params,
                    super::XspiceNumericScope {
                        parameters: evaluation_scope,
                        non_scalar_fields: &non_scalar_fields,
                    },
                    abort,
                )?;
                // Numeric fields can use resolved instance overrides. String
                // aliases retain their enclosing lexical parameter scope.
                let numeric_scope = (!params.is_empty()
                    && (!real_vector_expr_params.is_empty()
                        || !string_expr_params.is_empty()
                        || !string_vector_expr_params.is_empty()))
                .then(|| {
                    let mut numeric_scope = evaluation_scope.clone();
                    for (name, value) in &params {
                        numeric_scope.set(name, *value);
                    }
                    numeric_scope
                });
                let numeric_scope = super::XspiceNumericScope {
                    parameters: numeric_scope.as_ref().unwrap_or(evaluation_scope),
                    non_scalar_fields: &non_scalar_fields,
                };
                ElementKind::Xspice {
                    model,
                    pspice_u_timing: pspice_u_timing.clone(),
                    ports: ports.clone(),
                    params,
                    expr_params: Vec::new(),
                    string_params: self.merge_deferred_string_params(
                        string_params,
                        string_expr_params,
                        scope,
                        numeric_scope,
                        element_path,
                        abort,
                    )?,
                    string_expr_params: Vec::new(),
                    string_vector_params: self.merge_deferred_string_vector_params(
                        string_vector_params,
                        string_vector_expr_params,
                        numeric_scope,
                        element_path,
                        abort,
                    )?,
                    string_vector_expr_params: Vec::new(),
                    real_vector_params: self.merge_deferred_real_vector_params(
                        real_vector_params,
                        real_vector_expr_params,
                        numeric_scope,
                        abort,
                    )?,
                    real_vector_expr_params: Vec::new(),
                }
            }

            ElementKind::VoltageSourceDeferred(raw_spec) => self.resolve_deferred_source_kind(
                raw_spec,
                scope,
                element_path,
                source_directions.as_ref(),
                None,
                abort,
            )?,
            ElementKind::CurrentSourceDeferred(raw_spec) => self.resolve_deferred_source_kind(
                raw_spec,
                scope,
                element_path,
                source_directions.as_ref(),
                Some(&mut provenance),
                abort,
            )?,

            ElementKind::BehavioralVoltage {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralVoltage {
                expression: self.prepare_scoped_behavioral_expression(
                    expression,
                    scope,
                    element_path,
                    abort,
                )?,
                tc1: *tc1,
                tc2: *tc2,
                multiplicity: self.resolve_source_multiplicity(
                    multiplicity,
                    scope,
                    element_path,
                    None,
                    abort,
                )?,
                jacobian: *jacobian,
            },
            ElementKind::BehavioralCurrent {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralCurrent {
                expression: self.prepare_scoped_behavioral_expression(
                    expression,
                    scope,
                    element_path,
                    abort,
                )?,
                tc1: *tc1,
                tc2: *tc2,
                multiplicity: self.resolve_source_multiplicity(
                    multiplicity,
                    scope,
                    element_path,
                    None,
                    abort,
                )?,
                jacobian: *jacobian,
            },

            // Controlled sources
            ElementKind::Vcvs {
                gain,
                gain_expr,
                control_nodes,
            } => ElementKind::Vcvs {
                gain: self.resolve_optional_value_expr(
                    *gain,
                    gain_expr,
                    scope,
                    Some(&mut scalar_direction),
                    abort,
                )?,
                gain_expr: None,
                control_nodes: control_nodes.clone(),
            },
            ElementKind::Vccs {
                transconductance,
                transconductance_expr,
                multiplicity,
                control_nodes,
            } => ElementKind::Vccs {
                transconductance: self.resolve_optional_value_expr(
                    *transconductance,
                    transconductance_expr,
                    scope,
                    Some(&mut scalar_direction),
                    abort,
                )?,
                transconductance_expr: None,
                multiplicity: self.resolve_source_multiplicity(
                    multiplicity,
                    scope,
                    element_path,
                    Some(&mut multiplicity_direction),
                    abort,
                )?,
                control_nodes: control_nodes.clone(),
            },
            ElementKind::Cccs {
                gain,
                gain_expr,
                control_element,
            } => ElementKind::Cccs {
                gain: self.resolve_optional_value_expr(
                    *gain,
                    gain_expr,
                    scope,
                    Some(&mut scalar_direction),
                    abort,
                )?,
                gain_expr: None,
                control_element: control_element.clone(),
            },
            ElementKind::Ccvs {
                transresistance,
                transresistance_expr,
                control_element,
            } => ElementKind::Ccvs {
                transresistance: self.resolve_optional_value_expr(
                    *transresistance,
                    transresistance_expr,
                    scope,
                    Some(&mut scalar_direction),
                    abort,
                )?,
                transresistance_expr: None,
                control_element: control_element.clone(),
            },
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                model,
                initial_state,
            } => ElementKind::VSwitch {
                control_pos: control_pos.clone(),
                control_neg: control_neg.clone(),
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                initial_state: *initial_state,
            },
            ElementKind::ISwitch {
                control_element,
                model,
                initial_state,
            } => ElementKind::ISwitch {
                control_element: control_element.clone(),
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                initial_state: *initial_state,
            },
            ElementKind::GenericSwitch {
                model,
                control_expression,
                initial_state,
            } => ElementKind::GenericSwitch {
                model: self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
                control_expression: prepare_behavioral_expression_preserving_spelling_with_abort(
                    control_expression,
                    scope,
                    abort,
                )
                .map_err(|err| {
                    map_preparation_error(err, |err| {
                        ParseError::InvalidValue(format!(
                            "behavioral expression for element '{}' could not be prepared: {}",
                            element_path, err
                        ))
                    })
                })?,
                initial_state: *initial_state,
            },
            ElementKind::Coupling {
                inductors,
                coefficient,
                coefficient_expr,
                model,
            } => ElementKind::Coupling {
                inductors: inductors.clone(),
                coefficient: {
                    let coefficient = self.resolve_optional_value_expr(
                        *coefficient,
                        coefficient_expr,
                        scope,
                        None,
                        abort,
                    )?;
                    if let Some(message) = super::mutual_inductor::coupling_coefficient_error(
                        coefficient,
                        model.is_some(),
                    ) {
                        return Err(ParseError::InvalidValue(format!(
                            "element '{element_path}': {message}"
                        ))
                        .into());
                    }
                    coefficient
                },
                coefficient_expr: None,
                model: self.resolve_optional_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )?,
            },
            ElementKind::TransmissionLine {
                z0,
                td,
                freq,
                nl,
                model,
                deferred_params,
            } => {
                let (mut z0, mut td, mut freq, mut nl) = (*z0, *td, *freq, *nl);
                for (field, expression) in deferred_params {
                    let value = self.resolve_optional_value_expr(
                        Value::NAN,
                        &Some(expression.clone()),
                        scope,
                        None,
                        abort,
                    )?;
                    match field.as_str() {
                        "Z0" => z0 = Some(value),
                        "TD" => td = Some(value),
                        "F" => freq = Some(value),
                        _ => nl = Some(value),
                    }
                }
                ElementKind::TransmissionLine {
                    z0,
                    td,
                    freq,
                    nl,
                    model: self.resolve_optional_scoped_model(
                        model,
                        scope,
                        element_path,
                        model_scope_path,
                        abort,
                    )?,
                    deferred_params: Vec::new(),
                }
            }

            // All other element types - clone as-is
            other => other.clone(),
        };
        self.restore_spectre_statistical_expressions(
            &element.kind,
            &mut new_kind,
            scope,
            element_path,
            abort,
        )?;

        if capture_fields && let Some(capture) = &mut self.parameter_direction {
            let direction = match &new_kind {
                ElementKind::Resistor {
                    value,
                    value_expr: None,
                    model: None,
                    instance_params,
                    ..
                }
                | ElementKind::Capacitor {
                    value,
                    value_expr: None,
                    model: None,
                    instance_params,
                    ..
                }
                | ElementKind::Inductor {
                    value,
                    value_expr: None,
                    model: None,
                    instance_params,
                    ..
                } => scalar_direction.and_then(|direction| {
                    scales?.apply(
                        instance_params,
                        matches!(new_kind, ElementKind::Capacitor { .. }),
                        *value,
                        direction,
                    )
                }),
                ElementKind::Vcvs { .. } | ElementKind::Cccs { .. } | ElementKind::Ccvs { .. } => {
                    scalar_direction.map(ElementParameterDirection::Gain)
                }
                ElementKind::Vccs {
                    transconductance,
                    multiplicity,
                    ..
                } => scalar_direction
                    .zip(multiplicity_direction)
                    .map(|(gain, mult)| {
                        ElementParameterDirection::Gain(
                            gain * multiplicity.value + mult * *transconductance,
                        )
                    }),
                ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec)
                    if spec.supports_parameter_direction(true) =>
                {
                    let [dc, magnitude, phase] = source_directions
                        .expect("selected field capture")
                        .into_inner();
                    Some(ElementParameterDirection::Source {
                        dc,
                        magnitude,
                        phase,
                    })
                }
                _ => None,
            };
            if let Some(direction) = direction {
                capture.elements.insert(element_path.to_string(), direction);
            }
        }
        Ok(Element {
            name: element.name.clone(),
            kind: new_kind,
            nodes: element.nodes.clone(),
            provenance,
        })
    }

    fn restore_spectre_statistical_expressions(
        &self,
        authored: &ElementKind,
        lowered: &mut ElementKind,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        let prepare = |expression: &str| {
            self.prepare_spectre_statistical_expression(expression, scope, element_path, abort)
        };
        match (authored, lowered) {
            (
                ElementKind::Resistor {
                    value_expr: authored_value,
                    deferred_params: authored_deferred,
                    ..
                },
                ElementKind::Resistor {
                    value_expr,
                    instance_params,
                    deferred_params,
                    ..
                },
            )
            | (
                ElementKind::Capacitor {
                    value_expr: authored_value,
                    deferred_params: authored_deferred,
                    ..
                },
                ElementKind::Capacitor {
                    value_expr,
                    instance_params,
                    deferred_params,
                    ..
                },
            )
            | (
                ElementKind::Inductor {
                    value_expr: authored_value,
                    deferred_params: authored_deferred,
                    ..
                },
                ElementKind::Inductor {
                    value_expr,
                    instance_params,
                    deferred_params,
                    ..
                },
            ) => {
                if let Some(expression) = authored_value
                    && scope.expression_references_spectre_statistics(expression)
                {
                    *value_expr = Some(prepare(expression)?);
                }
                restore_statistical_deferred_params(
                    authored_deferred,
                    instance_params,
                    deferred_params,
                    scope,
                    &prepare,
                )?;
            }
            (
                ElementKind::Diode {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::Bjt {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::Mosfet {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::Jfet {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::Mesfet {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::XyceMemristor {
                    deferred_params: authored_deferred,
                    ..
                }
                | ElementKind::NPort {
                    deferred_params: authored_deferred,
                    ..
                },
                ElementKind::Diode {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::Bjt {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::Mosfet {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::Jfet {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::Mesfet {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::XyceMemristor {
                    instance_params,
                    deferred_params,
                    ..
                }
                | ElementKind::NPort {
                    instance_params,
                    deferred_params,
                    ..
                },
            ) => restore_statistical_deferred_params(
                authored_deferred,
                instance_params,
                deferred_params,
                scope,
                &prepare,
            )?,
            (
                ElementKind::Vcvs {
                    gain_expr: Some(expression),
                    ..
                }
                | ElementKind::Cccs {
                    gain_expr: Some(expression),
                    ..
                },
                ElementKind::Vcvs { gain_expr, .. } | ElementKind::Cccs { gain_expr, .. },
            ) if scope.expression_references_spectre_statistics(expression) => {
                *gain_expr = Some(prepare(expression)?);
            }
            (
                ElementKind::Vccs {
                    transconductance_expr: Some(expression),
                    ..
                },
                ElementKind::Vccs {
                    transconductance_expr,
                    ..
                },
            ) if scope.expression_references_spectre_statistics(expression) => {
                *transconductance_expr = Some(prepare(expression)?);
            }
            (
                ElementKind::Ccvs {
                    transresistance_expr: Some(expression),
                    ..
                },
                ElementKind::Ccvs {
                    transresistance_expr,
                    ..
                },
            ) if scope.expression_references_spectre_statistics(expression) => {
                *transresistance_expr = Some(prepare(expression)?);
            }
            (
                ElementKind::BehavioralVoltage { expression, .. },
                ElementKind::BehavioralVoltage {
                    expression: lowered,
                    ..
                },
            )
            | (
                ElementKind::BehavioralCurrent { expression, .. },
                ElementKind::BehavioralCurrent {
                    expression: lowered,
                    ..
                },
            ) if scope.expression_references_spectre_statistics(expression) => {
                *lowered = prepare(expression)?;
            }
            (
                ElementKind::GenericSwitch {
                    control_expression, ..
                },
                ElementKind::GenericSwitch {
                    control_expression: lowered,
                    ..
                },
            ) if scope.expression_references_spectre_statistics(control_expression) => {
                *lowered = prepare(control_expression)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Resolve a state machine's parameters in its instance scope. Its state
    /// names and `state` stay as written: the machine binds them.
    fn prepare_state_machine(
        &self,
        machine: &StateMachine,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<StateMachine, ParseWithAbortError> {
        let preserved: HashSet<String> = machine
            .states
            .iter()
            .map(|(name, _)| name.to_ascii_uppercase())
            .chain(std::iter::once("STATE".to_string()))
            .collect();
        let prepare = |expression: &str| {
            prepare_behavioral_expression_preserving_parameters_with_abort(
                expression,
                scope,
                &preserved,
                abort,
            )
            .map_err(|error| {
                map_preparation_error(error, |error| {
                    ParseError::InvalidValue(format!(
                        "state machine '{element_path}': '{expression}' could not be prepared:                          {error}"
                    ))
                })
            })
        };
        let mut prepared = machine.clone();
        if let Some(tripdt) = &mut prepared.tripdt {
            *tripdt = prepare(tripdt)?;
        }
        for (_, value) in &mut prepared.states {
            *value = prepare(value)?;
        }
        for rule in &mut prepared.rules {
            rule.condition = prepare(&rule.condition)?;
        }
        for output in &mut prepared.outputs {
            *output = prepare(output)?;
        }
        Ok(prepared)
    }

    fn prepare_spectre_statistical_expression(
        &self,
        expression: &str,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        let preserved_parameters = scope
            .spectre_statistical_parameter_names()
            .into_iter()
            .filter(|name| scope.get_parameter_expression(name).is_none())
            .collect();
        prepare_behavioral_expression_preserving_parameters_with_abort(
            expression,
            scope,
            &preserved_parameters,
            abort,
        )
        .map_err(|error| map_preparation_error(error, |error| {
            ParseError::InvalidValue(format!(
                "statistical expression for element '{element_path}' could not be prepared: {error}"
            ))
        }))
    }

    fn prepare_scoped_model_expression(
        &self,
        expression: &str,
        scope: &ParamContext,
        element_path: &str,
        kind: ScopedModelKind,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        let mut preserved_parameters: HashSet<_> = scope
            .spectre_statistical_parameter_names()
            .into_iter()
            .filter(|name| scope.get_parameter_expression(name).is_none())
            .collect();
        preserved_parameters.extend(
            super::expr::MODEL_TEMPERATURE_PARAMETERS
                .into_iter()
                .filter(|name| match kind {
                    ScopedModelKind::External => scope.is_temperature_default(name),
                    _ => scope.is_model_temperature(name),
                })
                .map(str::to_string),
        );
        let refused = |error| {
            map_preparation_error(error, |error| {
                ParseError::InvalidValue(format!(
                    "model expression for element '{element_path}' could not be prepared: {error}"
                ))
            })
        };
        let prepared = prepare_behavioral_expression_preserving_parameters_with_abort(
            expression,
            scope,
            &preserved_parameters,
            abort,
        )
        .map_err(refused)?;
        // The value waits, but what it draws is drawn once.
        let drawn = super::expr::draw_random_calls(&prepared, scope, abort).map_err(refused)?;
        Ok(drawn.unwrap_or(prepared))
    }

    /// Ready parameter leaves retain complex values and function bindings.
    /// Symbolic definitions and behavioral-only syntax still need expansion.
    fn resolve_prepared_scalar_value(
        &self,
        expression: &str,
        prepared: String,
        scope: &ParamContext,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        let preserves_bindings = scalar_expression_preserves_bindings(expression, scope, abort)?;
        let expression = if preserves_bindings {
            expression.to_string()
        } else {
            prepared
        };
        let binding = resolve_numeric_parameter_binding(
            &ParametricValue::Expression(expression),
            scope,
            &self.random,
            abort,
        )?;
        if let Some(direction) = direction {
            *direction = if preserves_bindings && direction.is_some() {
                binding
                    .direction
                    .transpose()
                    .map_err(|error| ParseError::InvalidValue(error.to_string()))?
                    .map(|direction| direction.re)
            } else {
                None
            };
        }
        super::expr::require_real(binding.value)
            .map_err(|error| ParseError::InvalidValue(error.to_string()).into())
    }

    /// Resolve a deferred value expression, or keep the parse-time value.
    fn resolve_optional_value_expr(
        &self,
        value: Value,
        value_expr: &Option<String>,
        scope: &ParamContext,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        match value_expr {
            Some(expr) => {
                let prepared = prepare_value_expr(expr, scope, abort)?;
                self.resolve_prepared_value_expr(expr, prepared, scope, direction, abort)
            }
            None => Ok(value),
        }
    }

    fn resolve_prepared_value_expr(
        &self,
        expr: &str,
        prepared: String,
        scope: &ParamContext,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        if behavioral_expression_references_runtime_quantity(&prepared) {
            return Err(ParseError::InvalidValue(
                "runtime-dependent value expressions are not supported for this element"
                    .to_string(),
            )
            .into());
        }
        self.resolve_prepared_scalar_value(expr, prepared, scope, direction, abort)
    }

    /// An inductor's value. An expression that reads the circuit solution is
    /// kept, prepared and with no value, so that circuit construction refuses
    /// it by name as it refuses one at top level.
    fn resolve_inductance(
        &self,
        value: Value,
        value_expr: &Option<String>,
        scope: &ParamContext,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<(Value, Option<String>), ParseWithAbortError> {
        let Some(expr) = value_expr else {
            return Ok((value, None));
        };
        let prepared = prepare_value_expr(expr, scope, abort)?;
        if super::expr::parameter_expression_circuit_probe(&prepared).is_some() {
            if let Some(direction) = direction {
                *direction = None;
            }
            return Ok((Value::NAN, Some(prepared)));
        }
        Ok((
            self.resolve_prepared_value_expr(expr, prepared, scope, direction, abort)?,
            None,
        ))
    }

    fn resolve_source_multiplicity(
        &self,
        multiplicity: &SourceMultiplicity,
        scope: &ParamContext,
        element_path: &str,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<SourceMultiplicity, ParseWithAbortError> {
        let value = self.resolve_optional_value_expr(
            multiplicity.value,
            &multiplicity.value_expr,
            scope,
            direction,
            abort,
        )?;
        if !value.is_finite()
            || scope.expression_dialect() == ExpressionDialect::Xyce && value <= 0.0
        {
            return Err(ParseError::InvalidValue(format!(
                "source element '{}' has invalid multiplicity M={}",
                element_path, value
            ))
            .into());
        }
        Ok(SourceMultiplicity {
            value,
            value_expr: None,
            given: multiplicity.given,
        })
    }

    fn resolve_passive_value_expr(
        &self,
        value: Value,
        value_expr: &Option<String>,
        scope: &ParamContext,
        element_path: &str,
        direction: Option<&mut Option<Derivative>>,
        abort: &dyn AbortSignal,
    ) -> Result<(Value, Option<String>), ParseWithAbortError> {
        match value_expr {
            Some(expr) => {
                let prepared =
                    self.prepare_scoped_behavioral_expression(expr, scope, element_path, abort)?;
                if behavioral_expression_references_runtime_quantity(&prepared) {
                    if let Some(direction) = direction {
                        *direction = None;
                    }
                    Ok((Value::NAN, Some(prepared)))
                } else {
                    Ok((
                        self.resolve_prepared_scalar_value(
                            expr, prepared, scope, direction, abort,
                        )?,
                        None,
                    ))
                }
            }
            None => Ok((value, None)),
        }
    }

    fn xspice_model_definition(&self, name: &str) -> Option<&ModelDef> {
        self.scoped_model_names
            .get(&name.to_ascii_uppercase())
            .map(|&index| &self.scoped_models[index])
            .or_else(|| {
                self.models
                    .iter()
                    .find(|model| model.name.eq_ignore_ascii_case(name))
            })
            .or_else(|| {
                self.library
                    .models()
                    .iter()
                    .find(|model| model.name.eq_ignore_ascii_case(name))
            })
    }

    /// Instance fields see enclosing bindings first, then their model's scalar
    /// defaults. Reuse the construction resolver, including nominal-temperature
    /// dependencies, instead of inventing a second model precedence policy.
    fn xspice_numeric_scope(
        &self,
        model_name: &str,
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<ParamContext, ParseWithAbortError> {
        let mut context = scope.clone();
        context.adopt_random(&self.random);
        context.set("GMIN", self.options_gmin.unwrap_or(crate::constants::GMIN));
        let temp = self.options_temperature_celsius.unwrap_or(27.0);
        let tnom = self.options_nominal_temperature_celsius.unwrap_or(27.0);
        let model = self.xspice_model_definition(model_name);
        if let Some(model) = model {
            let mut resolved = super::expr::ModelEvaluationContext::resolve(
                scope,
                context,
                &model.params,
                &model.expr_params,
                temp,
                super::expr::ModelNominalTemperature::Default(tnom),
                abort,
            )
            .map_err(|error| match error {
                super::expr::ParameterResolutionError::Aborted => ParseWithAbortError::Aborted,
                error => {
                    ParseError::InvalidValue(format!("Code model '{model_name}': {error}")).into()
                }
            })?;
            resolved.retain_instance_expressions(scope);
            Ok((*resolved).clone())
        } else {
            context.set("TEMP", temp);
            context.set("TEMPER", temp);
            context.set_temperature_default("TNOM", tnom);
            Ok(context)
        }
    }

    fn merge_xspice_scalar_params(
        &self,
        instance_params: &[(String, Value)],
        deferred_params: &[(String, String)],
        scope: super::XspiceNumericScope<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, Value)>, ParseWithAbortError> {
        if deferred_params.is_empty() {
            return Ok(instance_params.to_vec());
        }
        let mut context = scope.parameters.clone();
        context.adopt_random(&self.random);
        for (name, value) in instance_params {
            context.set(name, *value);
        }
        // Keep scoped static fields from accepting runtime quantities hidden
        // inside parameters or functions. Preparation does not sample them.
        let mut expressions = Vec::with_capacity(deferred_params.len());
        let mut pending_names = deferred_params
            .iter()
            .map(|(name, _)| name.to_ascii_uppercase())
            .collect::<HashSet<_>>();
        pending_names.extend(scope.non_scalar_fields.iter().cloned());
        for (name, expression) in deferred_params {
            // Retained definitions must not substitute stale sibling defaults
            // before the dependency resolver can apply their explicit overrides.
            // A field's self-reference still sees its enclosing definition.
            let key = name.to_ascii_uppercase();
            pending_names.remove(&key);
            let prepared = prepare_behavioral_expression_preserving_parameters_with_abort(
                expression,
                &context,
                &pending_names,
                abort,
            )
            .map_err(|error| {
                map_preparation_error(error, |error| {
                    ParseError::InvalidValue(format!(
                        "instance parameter '{name}' could not be prepared: {error}"
                    ))
                })
            })?;
            pending_names.insert(key);
            if behavioral_expression_references_runtime_quantity(&prepared) {
                return Err(ParseError::InvalidValue(format!(
                    "runtime-dependent instance/model parameter '{name}' is not supported by this device target"
                )).into());
            }
            // Numeric instance resolution follows retained definitions itself,
            // preserving complex values that behavioral lowering would project.
            let preserves_bindings =
                match super::expr::parse_expression_with_abort(expression, abort) {
                    Ok(_) => true,
                    Err(super::expr::ParseExpressionWithAbortError::Parse(_)) => false,
                    Err(super::expr::ParseExpressionWithAbortError::Aborted) => {
                        return Err(ParseWithAbortError::Aborted);
                    }
                };
            expressions.push((
                name.clone(),
                if preserves_bindings {
                    expression.clone()
                } else {
                    prepared
                },
            ));
        }
        let resolved = super::expr::resolve_real_instance_expressions(
            &context,
            &expressions,
            scope.non_scalar_fields,
            abort,
        )
        .map_err(|error| match error {
            super::expr::ParameterResolutionError::Aborted => ParseWithAbortError::Aborted,
            error => ParseError::InvalidValue(error.to_string()).into(),
        })?;
        let mut merged = instance_params.to_vec();
        for (name, value) in resolved {
            match merged
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                Some(slot) => slot.1 = value,
                None => merged.push((name, value)),
            }
        }
        Ok(merged)
    }

    /// Bind the instance assignments a top-level element deferred because
    /// they name a `.PARAM` the deck defines further down.
    ///
    /// A root `.PARAM` is visible to every reader in the deck, wherever it is
    /// written: ngspice moves the definitions ahead of the elements before it
    /// evaluates either. This is the top-level counterpart of the binding
    /// `substitute_params` gives a subcircuit body, against the completed root
    /// scope, so model-bin selection and the device builder read one geometry,
    /// area, and multiplier; the builders never read a deferred assignment.
    /// Assignments that read a Spectre statistical parameter stay deferred
    /// for the per-trial materialization after flattening.
    fn bind_root_forward_instance_params(
        &self,
        element: &Element,
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Element>, ParseWithAbortError> {
        let statistical = |(_, expression): &(String, String)| {
            scope.expression_references_spectre_statistics(expression)
        };
        if let ElementKind::SpecialFunction {
            function,
            instance_params,
            deferred_params,
        } = &element.kind
        {
            if deferred_params.is_empty() {
                return Ok(None);
            }
            let (instance_params, deferred_params) = self.resolve_special_function_params(
                *function,
                instance_params,
                deferred_params,
                scope,
                abort,
            )?;
            let mut bound = element.clone();
            bound.kind = ElementKind::SpecialFunction {
                function: *function,
                instance_params,
                deferred_params,
            };
            return Ok(Some(bound));
        }
        let pending = match &element.kind {
            ElementKind::Resistor {
                deferred_params, ..
            }
            | ElementKind::Capacitor {
                deferred_params, ..
            }
            | ElementKind::Inductor {
                deferred_params, ..
            }
            | ElementKind::Diode {
                deferred_params, ..
            }
            | ElementKind::Bjt {
                deferred_params, ..
            }
            | ElementKind::Mosfet {
                deferred_params, ..
            }
            | ElementKind::Jfet {
                deferred_params, ..
            }
            | ElementKind::Mesfet {
                deferred_params, ..
            }
            | ElementKind::XyceMemristor {
                deferred_params, ..
            }
            | ElementKind::ElectronicLoad {
                deferred_params, ..
            }
            | ElementKind::NPort {
                deferred_params, ..
            } => deferred_params,
            _ => return Ok(None),
        };
        if pending.iter().all(statistical) {
            return Ok(None);
        }
        let mut bound = element.clone();
        if let ElementKind::Resistor {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Capacitor {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Inductor {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Diode {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Bjt {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Mosfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Jfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Mesfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::XyceMemristor {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::ElectronicLoad {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::NPort {
            instance_params,
            deferred_params,
            ..
        } = &mut bound.kind
        {
            let (kept, forward): (Vec<_>, Vec<_>) = std::mem::take(deferred_params)
                .into_iter()
                .partition(statistical);
            *instance_params =
                self.merge_deferred_params(instance_params, &forward, scope, abort)?;
            *deferred_params = kept;
        }
        Ok(Some(bound))
    }

    /// Resolve a special function's deferred assignments against `scope`. A
    /// noise density that reads `freq` or the operating point stays a
    /// prepared expression, returned second, for the noise analysis to
    /// evaluate at each frequency point; every other assignment resolves to a
    /// number, returned first with the parse-time ones.
    fn resolve_special_function_params(
        &self,
        function: crate::netlist::SpecialFunction,
        instance_params: &[(String, Value)],
        deferred_params: &[(String, String)],
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<SpecialFunctionParams, ParseWithAbortError> {
        let mut constant = Vec::new();
        let mut varying: Vec<(String, String)> = Vec::new();
        for (name, expression) in deferred_params {
            if function.reads_noise_density(name) {
                let prepared = prepare_behavioral_expression_with_abort(expression, scope, abort)
                    .map_err(|error| {
                    map_preparation_error(error, |error| {
                        ParseError::InvalidValue(format!(
                            "instance parameter '{name}' could not be prepared: {error}"
                        ))
                    })
                })?;
                if behavioral_expression_references_runtime_quantity(&prepared) {
                    varying.push((name.clone(), prepared));
                    continue;
                }
            }
            constant.push((name.clone(), expression.clone()));
        }
        let mut resolved = self.merge_deferred_params(instance_params, &constant, scope, abort)?;
        resolved.retain(|(name, _)| {
            !varying
                .iter()
                .any(|(kept, _)| kept.eq_ignore_ascii_case(name))
        });
        Ok((resolved, varying))
    }

    /// Merge deferred (expression-valued) instance parameters over the
    /// parse-time-resolved set, evaluating each against this instance's
    /// parameter scope. A deferred entry overrides a same-named resolved one.
    fn merge_deferred_params(
        &self,
        instance_params: &[(String, Value)],
        deferred_params: &[(String, String)],
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, Value)>, ParseWithAbortError> {
        self.merge_deferred_params_with_scales(instance_params, deferred_params, scope, None, abort)
    }

    fn merge_deferred_params_with_scales(
        &self,
        instance_params: &[(String, Value)],
        deferred_params: &[(String, String)],
        scope: &ParamContext,
        mut scales: Option<&mut super::PassiveScaleDirections>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, Value)>, ParseWithAbortError> {
        if deferred_params.is_empty() {
            return Ok(instance_params.to_vec());
        }
        let mut merged = instance_params.to_vec();
        for (name, expr) in deferred_params {
            let prepared =
                prepare_behavioral_expression_with_abort(expr, scope, abort).map_err(|error| {
                    map_preparation_error(error, |error| {
                        ParseError::InvalidValue(format!(
                            "instance parameter '{}' could not be prepared: {}",
                            name, error
                        ))
                    })
                })?;
            if behavioral_expression_references_runtime_quantity(&prepared) {
                return Err(ParseError::InvalidValue(format!(
                    "runtime-dependent instance/model parameter '{}' is not supported by this device target",
                    name
                )).into());
            }
            let direction = scales.as_deref_mut().and_then(|fields| fields.field(name));
            let value = self
                .resolve_prepared_scalar_value(expr, prepared, scope, direction, abort)
                .map_err(|error| {
                    map_resolution_error(error, |error| {
                        ParseError::InvalidValue(format!("instance parameter '{name}': {error}"))
                    })
                })?;
            match merged
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                Some(slot) => slot.1 = value,
                None => merged.push((name.clone(), value)),
            }
        }
        Ok(merged)
    }

    fn resolve_deferred_source_kind(
        &self,
        raw_spec: &str,
        scope: &ParamContext,
        element_path: &str,
        direction: Option<&std::cell::RefCell<[Derivative; 3]>>,
        current_provenance: Option<&mut super::ElementProvenance>,
        abort: &dyn AbortSignal,
    ) -> Result<ElementKind, ParseWithAbortError> {
        // Only a current source records a scale for subsequent DC updates.
        let voltage_source = current_provenance.is_none();
        if scope.expression_references_spectre_statistics(raw_spec) {
            let prepared =
                super::parser::map_source_spec_values(raw_spec, scope, abort, &|expression, nominal, abort| {
                    if scope.expression_references_spectre_statistics(expression) {
                        self.prepare_spectre_statistical_expression(expression, scope, element_path, abort)
                    } else {
                        Ok(nominal.to_string())
                    }
                })
                .map_err(|error| map_resolution_error(error, |error| {
                    ParseError::InvalidValue(format!(
                        "statistical source specification for element '{element_path}' could not be prepared: {error}"
                    ))
                }))?;
            return Ok(if voltage_source {
                ElementKind::VoltageSourceDeferred(prepared)
            } else {
                ElementKind::CurrentSourceDeferred(prepared)
            });
        }
        match super::parser::parse_source_spec_text_with_direction_and_abort(
            raw_spec, 0, scope, direction, abort,
        ) {
            Ok((spec, origin)) => {
                if let Some(provenance) = current_provenance {
                    *provenance = origin;
                    Ok(ElementKind::CurrentSource(spec))
                } else {
                    Ok(ElementKind::VoltageSource(spec))
                }
            }
            Err(ParseWithAbortError::Aborted) => Err(ParseWithAbortError::Aborted),
            Err(ParseWithAbortError::Parse(source_error)) => {
                let resolution_error = || {
                    ParseError::InvalidValue(format!(
                        "source specification for element '{}' could not be resolved: {}",
                        element_path, source_error
                    ))
                };
                let expression =
                    grouped_source_expression(raw_spec).ok_or_else(resolution_error)?;
                let expression = self.prepare_scoped_behavioral_expression(
                    expression,
                    scope,
                    element_path,
                    abort,
                )?;
                // Preserve constant-evaluation failures such as division by zero
                // instead of handing them to the runtime evaluator's domain rules.
                if !behavioral_expression_references_runtime_quantity(&expression) {
                    return Err(resolution_error().into());
                }
                if voltage_source {
                    Ok(ElementKind::BehavioralVoltage {
                        expression,
                        tc1: 0.0,
                        tc2: 0.0,
                        multiplicity: SourceMultiplicity::default(),
                        jacobian: true,
                    })
                } else {
                    Ok(ElementKind::BehavioralCurrent {
                        expression,
                        tc1: 0.0,
                        tc2: 0.0,
                        multiplicity: SourceMultiplicity::default(),
                        jacobian: true,
                    })
                }
            }
        }
    }

    fn prepare_scoped_behavioral_expression(
        &self,
        expression: &str,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        prepare_behavioral_expression_with_abort(expression, scope, abort).map_err(|err| {
            map_preparation_error(err, |err| {
                ParseError::InvalidValue(format!(
                    "behavioral expression for element '{}' could not be prepared: {}",
                    element_path, err
                ))
            })
        })
    }

    fn merge_deferred_string_params(
        &self,
        instance_params: &[(String, String)],
        deferred_params: &[(String, String)],
        scope: &ParamContext,
        numeric_scope: super::XspiceNumericScope<'_>,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, String)>, ParseWithAbortError> {
        let mut merged: Vec<(String, String)> = instance_params
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    super::normalize_model_string_path_value(
                        name,
                        value,
                        self.source_base_dir.as_deref(),
                    ),
                )
            })
            .collect();
        if deferred_params.is_empty() {
            return Ok(merged);
        }

        for (name, expr) in deferred_params {
            let value = if let Some((real_expr, imag_expr)) =
                super::parse_deferred_xspice_complex(expr)
            {
                self.resolve_deferred_xspice_complex_string(
                    name,
                    &real_expr,
                    &imag_expr,
                    numeric_scope,
                    element_path,
                    abort,
                )?
            } else {
                let raw_value = scope
                    .get_string(expr)
                    .map(ToString::to_string)
                    .ok_or_else(|| {
                        ParseError::InvalidValue(format!(
                            "Code-model instance string parameter '{}' for element '{}' could not resolve string parameter '{}'",
                            name, element_path, expr
                        ))
                    })?;
                super::normalize_model_string_path_value(
                    name,
                    &raw_value,
                    self.source_base_dir.as_deref(),
                )
            };
            match merged
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                Some(slot) => slot.1 = value,
                None => merged.push((name.clone(), value)),
            }
        }
        Ok(merged)
    }

    fn merge_deferred_real_vector_params(
        &self,
        instance_params: &[(String, Vec<Value>)],
        deferred_params: &[(String, Vec<String>)],
        scope: super::XspiceNumericScope<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, Vec<Value>)>, ParseWithAbortError> {
        if deferred_params.is_empty() {
            return Ok(instance_params.to_vec());
        }

        let mut merged = instance_params.to_vec();
        for (name, exprs) in deferred_params {
            let values = exprs
                .iter()
                .map(|expr| self.resolve_xspice_numeric_value(name, expr, scope, abort))
                .collect::<Result<Vec<_>, _>>()?;
            match merged
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                Some(slot) => slot.1 = values,
                None => merged.push((name.clone(), values)),
            }
        }
        Ok(merged)
    }

    fn merge_deferred_string_vector_params(
        &self,
        instance_params: &[(String, Vec<String>)],
        deferred_params: &[(String, String)],
        numeric_scope: super::XspiceNumericScope<'_>,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(String, Vec<String>)>, ParseWithAbortError> {
        if deferred_params.is_empty() {
            return Ok(instance_params.to_vec());
        }

        let mut merged = instance_params.to_vec();
        for (name, expr) in deferred_params {
            let values = if let Some(entries) = super::parse_deferred_xspice_complex_vector(expr) {
                self.resolve_deferred_xspice_complex_vector(
                    name,
                    entries,
                    numeric_scope,
                    element_path,
                    abort,
                )?
            } else {
                // Known aliases were classified before numeric binding.
                return Err(ParseError::InvalidValue(format!(
                    "Code-model instance string-vector parameter '{name}' for element '{element_path}' could not resolve string parameter '{expr}'"
                )).into());
            };
            match merged
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                Some(slot) => slot.1 = values,
                None => merged.push((name.clone(), values)),
            }
        }
        Ok(merged)
    }

    fn resolve_deferred_xspice_complex_vector(
        &self,
        param_name: &str,
        entries: Vec<super::DeferredXspiceStringVectorEntry>,
        scope: super::XspiceNumericScope<'_>,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<String>, ParseWithAbortError> {
        entries
            .into_iter()
            .map(|entry| match entry {
                super::DeferredXspiceStringVectorEntry::Resolved(value) => Ok(value),
                super::DeferredXspiceStringVectorEntry::Complex { real, imag } => self
                    .resolve_deferred_xspice_complex_string(
                        param_name,
                        &real,
                        &imag,
                        scope,
                        element_path,
                        abort,
                    ),
            })
            .collect()
    }

    fn resolve_deferred_xspice_complex_string(
        &self,
        param_name: &str,
        real_expr: &str,
        imag_expr: &str,
        scope: super::XspiceNumericScope<'_>,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        let real = self.resolve_deferred_xspice_complex_component(
            param_name,
            real_expr,
            scope,
            element_path,
            "real",
            abort,
        )?;
        let imag = self.resolve_deferred_xspice_complex_component(
            param_name,
            imag_expr,
            scope,
            element_path,
            "imaginary",
            abort,
        )?;

        Ok(format!(
            "<{} {}>",
            format_xspice_complex_component(real),
            format_xspice_complex_component(imag)
        ))
    }

    fn resolve_xspice_numeric_value(
        &self,
        field: &str,
        expression: &str,
        scope: super::XspiceNumericScope<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        let mut context = scope.parameters.clone();
        context.adopt_random(&self.random);
        super::XspiceNumericScope {
            parameters: &context,
            ..scope
        }
        .evaluate_real(field, expression, abort)
        .map_err(|error| match error {
            super::expr::ExpressionEvaluationError::Aborted => ParseWithAbortError::Aborted,
            super::expr::ExpressionEvaluationError::Expression(error) => {
                ParseError::InvalidValue(error.to_string()).into()
            }
        })
    }

    fn resolve_deferred_xspice_complex_component(
        &self,
        param_name: &str,
        expr: &str,
        scope: super::XspiceNumericScope<'_>,
        element_path: &str,
        component: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        self.resolve_xspice_numeric_value(param_name, expr, scope, abort)
        .map_err(|err| {
            map_resolution_error(err, |err| {
                ParseError::InvalidValue(format!(
                    "Code-model instance complex parameter '{}' for element '{}' could not resolve {} expression '{}': {}",
                    param_name, element_path, component, expr, err
                ))
            })
        })
    }

    fn resolve_deferred_xspice_model_complex_vector(
        &self,
        parameter: ScopedModelParameter<'_>,
        entries: Vec<super::DeferredXspiceStringVectorEntry>,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<String>, ParseWithAbortError> {
        entries
            .into_iter()
            .map(|entry| match entry {
                super::DeferredXspiceStringVectorEntry::Resolved(value) => Ok(value),
                super::DeferredXspiceStringVectorEntry::Complex { real, imag } => self
                    .resolve_deferred_xspice_model_complex_string(
                        parameter,
                        &real,
                        &imag,
                        scope,
                        element_path,
                        abort,
                    ),
            })
            .collect()
    }

    fn resolve_deferred_xspice_model_complex_string(
        &self,
        parameter: ScopedModelParameter<'_>,
        real_expr: &str,
        imag_expr: &str,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        let real = self.resolve_deferred_xspice_model_complex_component(
            parameter,
            real_expr,
            scope,
            element_path,
            "real",
            abort,
        )?;
        let imag = self.resolve_deferred_xspice_model_complex_component(
            parameter,
            imag_expr,
            scope,
            element_path,
            "imaginary",
            abort,
        )?;

        Ok(format!(
            "<{} {}>",
            format_xspice_complex_component(real),
            format_xspice_complex_component(imag)
        ))
    }

    fn resolve_deferred_xspice_model_complex_component(
        &self,
        parameter: ScopedModelParameter<'_>,
        expr: &str,
        scope: &ParamContext,
        element_path: &str,
        component: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Value, ParseWithAbortError> {
        resolve_parametric_value(
            &ParametricValue::Expression(expr.to_string()),
            scope,
            &self.random,
            abort,
        )
        .map_err(|err| {
            map_resolution_error(err, |err| {
                ParseError::InvalidValue(format!(
                    "Code model '{}' complex parameter '{}' for scoped instance '{}' could not resolve {} expression '{}': {}",
                    parameter.model, parameter.parameter, element_path, component, expr, err
                ))
            })
        })
    }

    fn resolve_external_subcircuit_params(
        &self,
        mut element: Element,
        scope: &ParamContext,
        element_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Element, ParseWithAbortError> {
        if let ElementKind::Subcircuit { params, .. } = &mut element.kind {
            // Keep a leaf's lexical bindings, including local functions, but
            // let the master bind temperature after TEMP/DTEMP/TRISE and its
            // own parameter declarations have been considered.
            let resolve = |value: &mut ParametricValue| -> Result<(), ParseWithAbortError> {
                if matches!(value, ParametricValue::Resolved(_)) {
                    return Ok(());
                }
                if let ParametricValue::Expression(expression) = value
                    && scope
                        .model_expression_references_temperature_with_abort(expression, abort)
                        .map_err(|error| map_preparation_error(error, ParseError::InvalidValue))?
                {
                    *expression = self.prepare_scoped_model_expression(
                        expression,
                        scope,
                        element_path,
                        ScopedModelKind::External,
                        abort,
                    )?;
                } else {
                    *value = ParametricValue::Resolved(resolve_parametric_value(
                        value,
                        scope,
                        &self.random,
                        abort,
                    )?);
                }
                Ok(())
            };
            for (name, value) in params.iter_mut() {
                let resolve = |value: &mut ParametricValue| {
                    resolve(value)
                        .map_err(|error| in_instance_value(element_path, name, value, error))
                };
                if let ParametricValue::Array(elements) = value {
                    for element in elements {
                        resolve(element)?;
                    }
                    continue;
                }
                // Two values only the route that binds the master can judge
                // are carried through unresolved, so that route refuses them
                // by kind and names the master: a string, where only the
                // master knows whether the parameter is one, and an
                // expression built from circuit state, which is not a value
                // an instance can be built with at all. Resolving either here
                // would flatten it into one untyped netlist error about a
                // parameter the deck never wrote.
                if parametric_value_is_string(value)
                    || matches!(value, ParametricValue::Expression(expression)
                        if super::expr::parameter_expression_circuit_probe(expression).is_some())
                {
                    continue;
                }
                resolve(value)?;
            }
        }
        Ok(element)
    }

    fn resolve_optional_scoped_model(
        &mut self,
        model_name: &Option<String>,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Option<String>, ParseWithAbortError> {
        model_name
            .as_deref()
            .map(|model| {
                self.resolve_native_scoped_model(
                    model,
                    scope,
                    element_path,
                    model_scope_path,
                    abort,
                )
            })
            .transpose()
    }

    fn resolve_native_scoped_model(
        &mut self,
        model_name: &str,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.resolve_scoped_model(
            model_name,
            None,
            scope,
            element_path,
            model_scope_path,
            ScopedModelKind::Native,
            abort,
        )
    }

    fn resolve_xspice_scoped_model(
        &mut self,
        model_name: &str,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        self.resolve_scoped_model(
            model_name,
            None,
            scope,
            element_path,
            model_scope_path,
            ScopedModelKind::Xspice,
            abort,
        )
    }

    /// Where the deck's first card named `name` is among its models.
    fn deck_model(&mut self, name: &str) -> Option<usize> {
        let models = self.models;
        let names = self.deck_model_names.get_or_insert_with(|| {
            let mut names = HashMap::with_capacity(models.len());
            for (index, model) in models.iter().enumerate() {
                names
                    .entry(model.name.to_ascii_uppercase())
                    .or_insert(index);
            }
            names
        });
        names.get(&name.to_ascii_uppercase()).copied()
    }

    /// The code model a flattened A-card runs that names `model`: the type of
    /// the card it names, or the name itself where no card has it.
    fn xspice_model_type(&mut self, model: &str) -> String {
        if let Some(index) = self.deck_model(model) {
            return self.models[index].model_type.clone();
        }
        self.xspice_model_definition(model)
            .map_or(model, |card| &card.model_type)
            .to_owned()
    }

    /// The card, or bin family, `model_name` is in an instance's scope.
    /// `transistor` is the MOS instance that names it, which a family's cards
    /// are chosen for.
    #[allow(clippy::too_many_arguments)]
    fn resolve_scoped_model(
        &mut self,
        model_name: &str,
        transistor: Option<BinnedInstance<'_>>,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        kind: ScopedModelKind,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        let models = self.models;
        let Some((source_model_index, model_def)) = self
            .deck_model(model_name)
            .map(|index| (Some(index), &models[index]))
            .or_else(|| {
                self.library
                    .models()
                    .iter()
                    .find(|model| model.name.eq_ignore_ascii_case(model_name))
                    .map(|model| (None, model))
            })
        else {
            return self.resolve_scoped_bin_family(
                model_name,
                transistor.filter(|_| kind != ScopedModelKind::Xspice),
                scope,
                element_path,
                model_scope_path,
                kind,
                abort,
            );
        };

        if model_def.expr_params.is_empty()
            && model_def.real_vector_expr_params.is_empty()
            && !model_def
                .tolerances
                .iter()
                .any(|tolerance| matches!(tolerance.value, ParametricValue::Expression(_)))
        {
            // A library card a subcircuit reaches joins the deck as written.
            if source_model_index.is_none() && !self.has_scoped_model(model_name) {
                let card = model_def.clone();
                self.push_scoped_model(card, None);
            }
            return Ok(model_name.to_string());
        }

        let scoped_name = self.scoped_name(model_name, model_scope_path);
        if self.has_scoped_model(&scoped_name) {
            return Ok(scoped_name);
        }

        let scoped_model = self.scoped_model_card(
            model_def,
            model_name,
            scoped_name.clone(),
            scope,
            element_path,
            kind,
            abort,
        )?;
        self.push_scoped_model(scoped_model, source_model_index);
        Ok(scoped_name)
    }

    /// The name `model_name` has in the subcircuit instance at `scope_path`,
    /// numbered where another instance's path already spells the same one.
    fn scoped_name(&mut self, model_name: &str, scope_path: &str) -> String {
        let spelled = scoped_model_name(model_name, scope_path);
        let owner = scope_path.to_ascii_uppercase();
        let mut name = spelled.clone();
        for number in 2.. {
            let holder = self
                .scoped_name_owners
                .entry(name.to_ascii_uppercase())
                .or_insert_with(|| owner.clone());
            if *holder == owner {
                break;
            }
            name = format!("{spelled}_{number}");
        }
        name
    }

    fn has_scoped_model(&self, name: &str) -> bool {
        self.scoped_model_names
            .contains_key(&name.to_ascii_uppercase())
    }

    /// Add `card` to the deck, scoped from the deck's model at `source`, and
    /// to the names it and the bin families it belongs to are found by.
    fn push_scoped_model(&mut self, card: ModelDef, source: Option<usize>) {
        let name = card.name.to_ascii_uppercase();
        for family in bin_family_names(&name) {
            if !self.scoped_bin_families.contains(family) {
                self.scoped_bin_families.insert(family.to_owned());
            }
        }
        self.scoped_model_names
            .entry(name)
            .or_insert(self.scoped_models.len());
        self.scoped_models.push(card);
        self.scoped_model_sources.push(source);
    }

    /// The model a transistor inside a subcircuit names when no card carries
    /// the name itself but the subcircuit holds a bin family of that name,
    /// `<name>.<bin>` cards chosen by the transistor's geometry, as SKY130's
    /// transistors do. When any card of the family reads the instance's
    /// scope, its parameters or its own statistical draws, the cards its
    /// geometry can choose are scoped to the instance under one family name,
    /// so the engine still chooses among them; otherwise the name stands as
    /// written.
    #[allow(clippy::too_many_arguments)]
    fn resolve_scoped_bin_family(
        &mut self,
        model_name: &str,
        transistor: Option<BinnedInstance<'_>>,
        scope: &ParamContext,
        element_path: &str,
        model_scope_path: &str,
        kind: ScopedModelKind,
        abort: &dyn AbortSignal,
    ) -> Result<String, ParseWithAbortError> {
        // Only a subcircuit's own family, which the parser names
        // `<subcircuit>::<name>`; a deck-level family is read in the deck's
        // scope, as it always has been.
        if !model_name.contains("::") {
            return Ok(model_name.to_string());
        }
        let models = self.models;
        let family = self.bin_family(model_name);
        if !family.scoped {
            return Ok(model_name.to_string());
        }
        let scoped_family = self.scoped_name(model_name, model_scope_path);
        if self
            .scoped_bin_families
            .contains(&scoped_family.to_ascii_uppercase())
        {
            return Ok(scoped_family);
        }
        let landing = match transistor {
            Some(transistor) => self.landing_bin_cards(&family, transistor, scope, abort)?,
            None => None,
        };
        let read_whole = family
            .choice
            .as_ref()
            .is_some_and(|choice| choice.read_whole.get());
        for (position, &source) in family.cards.iter().enumerate() {
            let card = &models[source];
            let Some(bin) = bin_suffix(&card.name, model_name) else {
                continue;
            };
            let kept = landing.as_ref().is_none_or(|landing| landing[position]);
            let read = match &family.choice {
                Some(choice) if !kept && read_whole => choice.draw_unread(position, scope),
                _ => Some(card),
            };
            let Some(read) = read else {
                continue;
            };
            let scoped_model = self.scoped_model_card(
                read,
                &card.name,
                format!("{scoped_family}.{bin}"),
                scope,
                element_path,
                kind,
                abort,
            )?;
            if kept {
                self.push_scoped_model(scoped_model, Some(source));
            }
        }
        if let Some(choice) = &family.choice {
            choice.read_whole.set(true);
        }
        Ok(scoped_family)
    }

    /// The bin family `name`, worked out the first time an instance names it.
    fn bin_family(&mut self, name: &str) -> Rc<BinFamily> {
        let key = name.to_ascii_uppercase();
        if let Some(family) = self.bin_families.get(&key) {
            return Rc::clone(family);
        }
        let elements = self
            .elements_by_family
            .get_or_insert_with(|| elements_by_family(self.subcircuits.values().copied()));
        let sole = elements.get(&key) == Some(&1);
        let family = Rc::new(BinFamily::of(self.models, name, sole));
        self.bin_families.insert(key, Rc::clone(&family));
        family
    }

    /// Which of `family`'s cards `transistor` can run as in `scope`, by their
    /// order in it; `None` when every card has to be kept for it.
    fn landing_bin_cards(
        &self,
        family: &BinFamily,
        transistor: BinnedInstance<'_>,
        scope: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<bool>>, ParseWithAbortError> {
        let Some(choice) = &family.choice else {
            return Ok(None);
        };
        if self.config.every_bin_card
            || self.diagnostic_best_effort
            || self.parameter_direction.is_some()
        {
            return Ok(None);
        }
        let sizes = transistor
            .deferred_params
            .iter()
            .filter(|(name, _)| BinSize::is_given_by(name))
            .cloned()
            .collect::<Vec<_>>();
        let mut reads = ExpressionReads::default();
        let settled = sizes
            .iter()
            .all(|(_, expression)| reads.add(expression).is_some_and(|draws| !draws.any))
            && [&reads, choice.reads()]
                .iter()
                .all(|reads| scope.reads_plain_numbers(&reads.parameters, &reads.functions));
        if !settled {
            return Ok(None);
        }
        match self.merge_deferred_params(transistor.instance_params, &sizes, scope, abort) {
            Ok(given) => Ok(choice.landing(BinSize::of(&given), self.options_scale)),
            // Refused where the instance's own parameters are resolved.
            Err(ParseWithAbortError::Parse(_)) => Ok(None),
            Err(aborted @ ParseWithAbortError::Aborted) => Err(aborted),
        }
    }

    /// `model_def` read in an instance's scope as card `scoped_name`: each
    /// parameter that is an expression evaluated there, or kept as one when
    /// it depends on temperature or a statistical draw the engine makes.
    #[allow(clippy::too_many_arguments)]
    fn scoped_model_card(
        &self,
        model_def: &ModelDef,
        model_name: &str,
        scoped_name: String,
        scope: &ParamContext,
        element_path: &str,
        kind: ScopedModelKind,
        abort: &dyn AbortSignal,
    ) -> Result<ModelDef, ParseWithAbortError> {
        let mut scoped_model = model_def.clone();
        scoped_model.name = scoped_name;
        scoped_model.expr_params.clear();
        scoped_model.real_vector_expr_params.clear();
        super::parser::resolve_tolerance_values(&mut scoped_model.tolerances, scope)?;

        // The card is one instance's own, and so is what it draws.
        let owner = statistical_draws::is_recording().then(|| {
            statistical_draws::DrawOwner::Instance(scoped_card_path(element_path, model_name))
        });
        for (name, expr) in &model_def.expr_params {
            let drawn = owner.as_ref().and_then(|owner| {
                statistical_draws::label(owner.clone(), name, statistical_draws::DrawKind::Mismatch)
            });
            if scope.expression_references_spectre_statistics(expr)
                || scope
                    .model_expression_references_temperature_with_abort(expr, abort)
                    .map_err(|error| map_preparation_error(error, ParseError::InvalidValue))?
            {
                replace_model_param(&mut scoped_model, name);
                scoped_model.expr_params.push((
                    name.clone(),
                    self.prepare_scoped_model_expression(expr, scope, element_path, kind, abort)?,
                ));
                if let Some(drawn) = drawn {
                    drawn.commit();
                }
                continue;
            }
            if let Some((real_expr, imag_expr)) = super::parse_deferred_xspice_complex(expr) {
                let value = self.resolve_deferred_xspice_model_complex_string(
                    ScopedModelParameter {
                        model: model_name,
                        parameter: name,
                    },
                    &real_expr,
                    &imag_expr,
                    scope,
                    element_path,
                    abort,
                )?;
                replace_model_param(&mut scoped_model, name);
                scoped_model.string_params.push((name.clone(), value));
                continue;
            }

            if let Some(entries) = super::parse_deferred_xspice_complex_vector(expr) {
                let values = self.resolve_deferred_xspice_model_complex_vector(
                    ScopedModelParameter {
                        model: model_name,
                        parameter: name,
                    },
                    entries,
                    scope,
                    element_path,
                    abort,
                )?;
                replace_model_param(&mut scoped_model, name);
                scoped_model
                    .string_vector_params
                    .push((name.clone(), values));
                continue;
            }

            if let Some(value) = scope.get_string(expr) {
                push_scoped_model_string_value(
                    &mut scoped_model,
                    name,
                    value,
                    element_path,
                    self.source_base_dir.as_deref(),
                )?;
                continue;
            }

            match super::expr::eval_expression_complex_with_abort(expr, scope, abort) {
                Ok(value) if value.re.is_finite() => {
                    let value = super::expr::require_real(value).map_err(|error| {
                        ModelValueError::of(
                            model_def,
                            format!(
                                "model parameter '{name}' for scoped model '{model_name}': {error}"
                            ),
                        )
                    })?;
                    if let Some(drawn) = drawn {
                        drawn.commit();
                    }
                    replace_model_param(&mut scoped_model, name);
                    scoped_model.params.push((name.clone(), value));
                }
                Ok(value) => {
                    return Err(ModelValueError::of(
                        model_def,
                        format!(
                            "model parameter '{name}' for scoped model '{model_name}' resolved to \
                             non-finite value {value}"
                        ),
                    )
                    .into());
                }
                Err(super::expr::ExpressionEvaluationError::Aborted) => {
                    return Err(ParseWithAbortError::Aborted);
                }
                Err(super::expr::ExpressionEvaluationError::Expression(err))
                    if kind == ScopedModelKind::Xspice =>
                {
                    scoped_model.expr_params.push((name.clone(), expr.clone()));
                    log::debug!(
                        "Preserved unresolved expression parameter '{}'='{}' for scoped model '{}': {}",
                        name,
                        expr,
                        model_name,
                        err
                    );
                }
                Err(super::expr::ExpressionEvaluationError::Expression(err)) => {
                    return Err(ModelValueError::of(
                        model_def,
                        format!(
                            "model parameter '{name}' for scoped model '{model_name}' could not \
                             be resolved against subcircuit instance '{element_path}': {err}"
                        ),
                    )
                    .into());
                }
            }
        }

        for (name, exprs) in &model_def.real_vector_expr_params {
            let mut temperature_dependent = false;
            for expression in exprs {
                if scope
                    .model_expression_references_temperature_with_abort(expression, abort)
                    .map_err(|error| map_preparation_error(error, ParseError::InvalidValue))?
                {
                    temperature_dependent = true;
                    break;
                }
            }
            if temperature_dependent {
                let prepared = exprs
                    .iter()
                    .map(|expression| {
                        self.prepare_scoped_model_expression(
                            expression,
                            scope,
                            element_path,
                            kind,
                            abort,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                replace_model_param(&mut scoped_model, name);
                scoped_model
                    .real_vector_expr_params
                    .push((name.clone(), prepared));
                continue;
            }
            let mut values = Vec::with_capacity(exprs.len());
            let mut first_error = None;

            for expr in exprs {
                match super::expr::eval_expression_complex_with_abort(expr, scope, abort) {
                    Ok(value) if value.re.is_finite() => {
                        let value = super::expr::require_real(value).map_err(|error| {
                            ModelValueError::of(
                                model_def,
                                format!(
                                    "model vector parameter '{name}' for scoped model \
                                     '{model_name}': {error}"
                                ),
                            )
                        })?;
                        values.push(value);
                    }
                    Ok(value) => {
                        return Err(ModelValueError::of(
                            model_def,
                            format!(
                                "model vector parameter '{name}' for scoped model '{model_name}' \
                                 expression '{expr}' resolved to non-finite value {value}"
                            ),
                        )
                        .into());
                    }
                    Err(super::expr::ExpressionEvaluationError::Aborted) => {
                        return Err(ParseWithAbortError::Aborted);
                    }
                    Err(super::expr::ExpressionEvaluationError::Expression(err)) => {
                        first_error.get_or_insert_with(|| (expr.clone(), err));
                        break;
                    }
                }
            }

            if let Some((expr, err)) = first_error {
                if kind == ScopedModelKind::Xspice {
                    scoped_model
                        .real_vector_expr_params
                        .push((name.clone(), exprs.clone()));
                    log::debug!(
                        "Preserved unresolved vector expression parameter '{}' entry '{}' for scoped model '{}': {}",
                        name,
                        expr,
                        model_name,
                        err
                    );
                } else {
                    return Err(ModelValueError::of(
                        model_def,
                        format!(
                            "model vector parameter '{name}' for scoped model '{model_name}' could \
                             not resolve expression '{expr}' against subcircuit instance \
                             '{element_path}': {err}"
                        ),
                    )
                    .into());
                }
            } else {
                replace_model_param(&mut scoped_model, name);
                scoped_model.real_vector_params.push((name.clone(), values));
            }
        }

        Ok(scoped_model)
    }
}

fn restore_statistical_deferred_params(
    authored: &[(String, String)],
    numeric: &mut Vec<(String, Value)>,
    deferred: &mut Vec<(String, String)>,
    scope: &ParamContext,
    prepare: &impl Fn(&str) -> Result<String, ParseWithAbortError>,
) -> Result<(), ParseWithAbortError> {
    for (name, expression) in authored {
        if !scope.expression_references_spectre_statistics(expression) {
            continue;
        }
        numeric.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        deferred.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        deferred.push((name.clone(), prepare(expression)?));
    }
    Ok(())
}

fn apply_device_initial_conditions(
    directive: Option<&DeviceInitialConditionDirective>,
    elements: &mut [Element],
) -> Result<(), ParseError> {
    let Some(directive) = directive else {
        return Ok(());
    };
    if let DeviceInitialConditionSource::File {
        requested_path,
        resolved_path: None,
        ..
    } = &directive.source
    {
        return Err(ParseError::DeviceInitialCondition(Box::new(
            DeviceInitialConditionError::UnresolvedSource {
                origin: directive.origin.clone(),
                requested_path: requested_path.clone(),
            },
        )));
    }

    let element_indices = elements
        .iter()
        .enumerate()
        .map(|(index, element)| {
            (
                canonical_device_initial_condition_name(&element.name),
                index,
            )
        })
        .collect::<HashMap<_, _>>();

    for entry in &directive.entries {
        let canonical = canonical_device_initial_condition_name(&entry.device);
        let Some(index) = element_indices.get(&canonical).copied() else {
            continue;
        };
        apply_device_initial_condition_entry(&mut elements[index], entry)?;
    }
    Ok(())
}

fn canonical_device_initial_condition_name(name: &str) -> String {
    name.trim().replace(':', ".").to_ascii_uppercase()
}

/// Move a resolved deferred IC into the physical passive's canonical field.
/// Statistical fields stay deferred until their instance draw is materialized.
#[doc(hidden)]
pub fn materialize_passive_initial_condition(element: &mut Element) -> Result<(), ParseError> {
    let (initial, numeric, deferred) = match &mut element.kind {
        ElementKind::Capacitor {
            initial_voltage,
            instance_params,
            deferred_params,
            ..
        } => (initial_voltage, instance_params, deferred_params),
        ElementKind::Inductor {
            initial_current,
            instance_params,
            deferred_params,
            ..
        } => (initial_current, instance_params, deferred_params),
        _ => return Ok(()),
    };
    if deferred
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("IC"))
    {
        *initial = None;
    } else {
        numeric.retain(|(name, value)| {
            if name.eq_ignore_ascii_case("IC") {
                *initial = Some(*value);
                false
            } else {
                true
            }
        });
    }
    if let Some(value) = initial
        && !value.is_finite()
    {
        return Err(ParseError::InvalidValue(format!(
            "Element '{}' IC requires a finite value, got {value}",
            element.name
        )));
    }
    Ok(())
}

fn apply_device_initial_condition_entry(
    element: &mut Element,
    entry: &super::DeviceInitialConditionEntry,
) -> Result<(), ParseError> {
    match &mut element.kind {
        ElementKind::Capacitor {
            initial_voltage,
            instance_params,
            deferred_params,
            ..
        } => {
            require_device_initial_condition_arity(entry, "exactly 1 value", 1, 1)?;
            instance_params.retain(|(name, _)| !name.eq_ignore_ascii_case("IC"));
            deferred_params.retain(|(name, _)| !name.eq_ignore_ascii_case("IC"));
            *initial_voltage = Some(entry.values[0]);
        }
        ElementKind::Mosfet {
            instance_params,
            deferred_params,
            ..
        } => {
            require_device_initial_condition_arity(entry, "between 1 and 5 values", 1, 5)?;
            const LABELS: [&str; 5] = ["IC_VDS", "IC_VGS", "IC_VBS", "IC_VES", "IC_VPS"];
            instance_params
                .retain(|(name, _)| !LABELS.iter().any(|label| name.eq_ignore_ascii_case(label)));
            deferred_params
                .retain(|(name, _)| !LABELS.iter().any(|label| name.eq_ignore_ascii_case(label)));
            instance_params.extend(
                LABELS
                    .iter()
                    .zip(&entry.values)
                    .map(|(label, value)| ((*label).to_string(), *value)),
            );
        }
        ElementKind::Inductor { .. }
        | ElementKind::JilesAthertonInductor { .. }
        | ElementKind::Coupling { .. }
        | ElementKind::Subcircuit { .. } => {}
        kind => {
            return Err(ParseError::DeviceInitialCondition(Box::new(
                DeviceInitialConditionError::UnsupportedTarget {
                    origin: entry.origin.clone(),
                    device: entry.device.clone(),
                    device_type: device_initial_condition_element_type(kind).to_string(),
                },
            )));
        }
    }
    Ok(())
}

fn device_initial_condition_element_type(kind: &ElementKind) -> &'static str {
    match kind {
        ElementKind::Resistor { .. } => "resistor",
        ElementKind::VoltageSource(_) | ElementKind::VoltageSourceDeferred(_) => "voltage source",
        ElementKind::CurrentSource(_) | ElementKind::CurrentSourceDeferred(_) => "current source",
        ElementKind::Diode { .. } => "diode",
        ElementKind::Bjt { .. } => "BJT",
        ElementKind::Jfet { .. } => "JFET",
        ElementKind::Mesfet { .. } => "MESFET",
        ElementKind::XyceMemristor { .. } => "Xyce memristor",
        ElementKind::NPort { .. } => "N-port",
        ElementKind::Vcvs { .. }
        | ElementKind::Cccs { .. }
        | ElementKind::Vccs { .. }
        | ElementKind::Ccvs { .. } => "controlled source",
        ElementKind::BehavioralVoltage { .. } | ElementKind::BehavioralCurrent { .. } => {
            "behavioral source"
        }
        ElementKind::TransmissionLine { .. } => "transmission line",
        ElementKind::Xspice { .. } => "code-model instance",
        _ => "device",
    }
}

fn require_device_initial_condition_arity(
    entry: &super::DeviceInitialConditionEntry,
    expected: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), ParseError> {
    if (minimum..=maximum).contains(&entry.values.len()) {
        return Ok(());
    }
    Err(ParseError::DeviceInitialCondition(Box::new(
        DeviceInitialConditionError::InvalidArity {
            origin: entry.origin.clone(),
            device: entry.device.clone(),
            expected: expected.to_string(),
            actual: entry.values.len(),
        },
    )))
}

fn parametric_value_is_string(value: &ParametricValue) -> bool {
    matches!(
        value,
        ParametricValue::String(_) | ParametricValue::StringExpression(_)
    )
}

/// A parameter remains complex until an electrical scalar field consumes it.
#[derive(Clone)]
struct NumericParameterBinding {
    value: crate::ComplexValue,
    direction: Option<Result<super::expr::ComplexDirection, super::expr::ExprError>>,
}

impl NumericParameterBinding {
    fn bind(&self, name: &str, scope: &mut ParamContext) {
        scope.set_complex(name, self.value);
        scope.retain_parameter_direction(name, false, self.direction.clone());
    }
}

fn resolve_parametric_value(
    value: &ParametricValue,
    scope: &ParamContext,
    random: &RandomState,
    abort: &dyn AbortSignal,
) -> Result<Value, ParseWithAbortError> {
    let binding = resolve_numeric_parameter_binding(value, scope, random, abort)?;
    super::expr::require_real(binding.value)
        .map_err(|error| ParseError::InvalidValue(error.to_string()).into())
}

fn resolve_numeric_expression_binding(
    expression: &str,
    scope: &ParamContext,
    random: &RandomState,
    abort: &dyn AbortSignal,
) -> Result<NumericParameterBinding, ParseWithAbortError> {
    // All derived scopes consume the same netlist-wide sequence. A scope that
    // already draws from it is read as it stands.
    let adopted;
    let context = if scope.random().shares_stream_with(random) {
        scope
    } else {
        let mut context = scope.clone();
        context.adopt_random(random);
        adopted = context;
        &adopted
    };
    context
        .evaluate_parameter_binding_with_abort(expression, abort)
        .map(|(value, direction)| NumericParameterBinding { value, direction })
        .map_err(|error| match error {
            super::expr::ExpressionEvaluationError::Aborted => ParseWithAbortError::Aborted,
            super::expr::ExpressionEvaluationError::Expression(
                super::expr::ExprError::UndefinedParam(name),
            ) => ParseError::UndefinedParameter(name).into(),
            super::expr::ExpressionEvaluationError::Expression(other) => {
                ParseError::InvalidValue(other.to_string()).into()
            }
        })
}

fn resolve_numeric_parameter_binding(
    value: &ParametricValue,
    scope: &ParamContext,
    random: &RandomState,
    abort: &dyn AbortSignal,
) -> Result<NumericParameterBinding, ParseWithAbortError> {
    match value {
        ParametricValue::Resolved(value) => Ok(NumericParameterBinding {
            value: (*value).into(),
            direction: None,
        }),
        ParametricValue::Expression(expr) => {
            resolve_numeric_expression_binding(expr, scope, random, abort)
        }
        ParametricValue::String(value) => Err(ParseError::InvalidValue(format!(
            "string parameter value '{}' cannot be used as a numeric value",
            value
        ))
        .into()),
        ParametricValue::StringExpression(expr) => Err(ParseError::InvalidValue(format!(
            "string parameter expression '{}' cannot be used as a numeric value",
            expr
        ))
        .into()),
        ParametricValue::Array(_) => Err(ParseError::InvalidValue(
            "an array value cannot be used as a numeric value".to_string(),
        )
        .into()),
    }
}

fn resolve_string_parametric_value(
    value: &ParametricValue,
    scope: &ParamContext,
) -> Result<String, ParseError> {
    match value {
        ParametricValue::String(value) => Ok(value.clone()),
        ParametricValue::StringExpression(expr) | ParametricValue::Expression(expr) => scope
            .get_string(expr)
            .map(ToString::to_string)
            .ok_or_else(|| {
                ParseError::InvalidValue(format!(
                    "string parameter expression '{}' could not be resolved",
                    expr
                ))
            }),
        ParametricValue::Resolved(_) | ParametricValue::Array(_) => Err(ParseError::InvalidValue(
            "numeric parameter value cannot be used as a string value".to_string(),
        )),
    }
}

/// Every name an X line may set on `subckt`: a formal on its `.subckt` line
/// or a `.param` in its body, which an instance may also override (ngspice
/// reads both as one list).
pub(super) fn subcircuit_declared_parameters(
    subckt: &SubcircuitDef,
) -> impl Iterator<Item = &str> + '_ {
    fn texts(list: &[(String, String)]) -> impl Iterator<Item = &str> {
        list.iter().map(|(name, _)| name.as_str())
    }
    subckt
        .params
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(texts(&subckt.expr_params))
        .chain(texts(&subckt.string_params))
        .chain(subckt.body.cards().flat_map(BodyCards::parameter_names))
}

/// Refuse an X-line parameter that names nothing the subcircuit declares, as
/// the ngspice dialect does.
///
/// ngspice refuses `X1 a b rr r=5` on a `.subckt rr a b` with no parameters
/// ("Mismatch: 0 formal but 1 actual params") and drops `q=5` on one that
/// declares only `r`, which the ngspice dialect's parser has already done
/// with a warning. `M` is always the instance's parallel multiplier.
fn refuse_undeclared_subcircuit_instance_params(
    subckt: &SubcircuitDef,
    instance_name: &str,
    instance_params: &[(String, ParametricValue)],
) -> Result<(), ParseError> {
    let declares = |name: &str| {
        subcircuit_declared_parameters(subckt).any(|declared| declared.eq_ignore_ascii_case(name))
    };
    let Some((name, _)) = instance_params
        .iter()
        .find(|(name, _)| !name.eq_ignore_ascii_case("M") && !declares(name))
    else {
        return Ok(());
    };
    let mut formals = subckt
        .params
        .iter()
        .map(|(formal, _)| formal.as_str())
        .chain(subckt.expr_params.iter().map(|(formal, _)| formal.as_str()))
        .chain(
            subckt
                .string_params
                .iter()
                .map(|(formal, _)| formal.as_str()),
        )
        .collect::<Vec<_>>();
    formals.sort_unstable_by_key(|formal| formal.to_ascii_uppercase());
    formals.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let declared = if formals.is_empty() {
        "declares no parameters".to_string()
    } else {
        format!("declares {}", formals.join(", "))
    };
    Err(ParseError::Syntax {
        line: 0,
        message: format!(
            "Subcircuit instance '{instance_name}' sets parameter '{name}', which subcircuit '{}' does not declare (it {declared})",
            subckt.name
        ),
    })
}

/// Runtime quantities use the behavioral compiler; static parameter functions
/// are validated by the parameter evaluator that actually implements them.
fn prepare_runtime_parameter_expression(
    name: &str,
    expression: &str,
    scope: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<Option<String>, ParseWithAbortError> {
    let prepared = super::expr::prepare_behavioral_expression_with_abort(expression, scope, abort)
        .map_err(|error| match error {
            super::expr::BehavioralPreparationError::Aborted => ParseWithAbortError::Aborted,
            super::expr::BehavioralPreparationError::Semantic(error) => ParseError::InvalidValue(
                format!("parameter expression '{name}' could not be prepared: {error}"),
            )
            .into(),
        })?;
    if !behavioral_expression_references_runtime_quantity(&prepared) {
        return Ok(None);
    }
    match validate_prepared_behavioral_runtime_expression(&prepared) {
        Ok(Some(identifier)) => Err(ParseError::UndefinedParameter(identifier).into()),
        Err(error) => Err(ParseError::InvalidValue(format!(
            "parameter expression '{name}' is invalid: {error}"
        ))
        .into()),
        Ok(None) => Ok(Some(prepared)),
    }
}

/// A special function's instance parameters after resolution: the numbers,
/// then the noise densities left as prepared expressions of frequency or
/// the operating point.
type SpecialFunctionParams = (Vec<(String, Value)>, Vec<(String, String)>);

/// Parameters after resolution, split by what each one resolved to: numeric
/// values, string literals, and the assignments that stayed symbolic.
type ResolvedParams = (
    Vec<(String, NumericParameterBinding)>,
    Vec<(String, String)>,
    Vec<(String, String)>,
);

fn resolve_subcircuit_instance_params(
    subckt: &SubcircuitDef,
    qualified_instance_name: &str,
    caller_scope: &ParamContext,
    instance_params: &[(String, ParametricValue)],
    random: &RandomState,
    abort: &dyn AbortSignal,
) -> Result<ResolvedParams, ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let mut instance_scope = caller_scope.clone();
    instance_scope.adopt_random(random);
    let mut pending = instance_params.to_vec();
    let mut numeric = Vec::<(String, NumericParameterBinding)>::new();
    let mut strings = Vec::<(String, String)>::new();
    let mut expressions = Vec::<(String, String)>::new();

    while !pending.is_empty() {
        ensure_parse_not_aborted(abort)?;
        let mut progress = false;
        let mut unresolved = Vec::new();
        let mut first_error = None;

        for (definition_index, (name, value)) in pending.into_iter().enumerate() {
            poll_parse_abort(abort, definition_index)?;
            if subcircuit_instance_param_is_string(subckt, &name, &value) {
                match resolve_string_parametric_value(&value, &instance_scope) {
                    Ok(resolved) => {
                        instance_scope.shadow_spectre_statistical_parameter(&name);
                        instance_scope.set_string(&name, resolved.clone());
                        numeric.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                        expressions.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                        upsert_string_param_value(&mut strings, name, resolved);
                        progress = true;
                    }
                    Err(err) => {
                        first_error.get_or_insert(err);
                        unresolved.push((name, value));
                    }
                }
            } else {
                if let ParametricValue::Expression(expression) = &value
                    && instance_scope.expression_references_spectre_statistics(expression)
                {
                    instance_scope.define_parameter_expression(&name, expression.clone(), None);
                    instance_scope.mark_spectre_statistical_parameter(&name);
                    numeric.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                    strings.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                    upsert_expression_param_value(&mut expressions, name, expression.clone());
                    progress = true;
                    continue;
                }
                if instance_scope.expression_dialect() == ExpressionDialect::Xyce
                    && let ParametricValue::Expression(expression) = &value
                {
                    match prepare_runtime_parameter_expression(
                        &name,
                        expression,
                        &instance_scope,
                        abort,
                    ) {
                        Ok(Some(prepared)) => {
                            instance_scope.shadow_spectre_statistical_parameter(&name);
                            instance_scope.define_parameter_expression(
                                &name,
                                prepared.clone(),
                                None,
                            );
                            numeric.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                            strings.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                            upsert_expression_param_value(&mut expressions, name, prepared);
                            progress = true;
                            continue;
                        }
                        Ok(None) => {}
                        Err(ParseWithAbortError::Aborted) => {
                            return Err(ParseWithAbortError::Aborted);
                        }
                        Err(ParseWithAbortError::Parse(error)) => {
                            first_error.get_or_insert(error);
                            unresolved.push((name, value));
                            continue;
                        }
                    }
                }
                let label = statistical_draws::label(
                    statistical_draws::DrawOwner::Instance(qualified_instance_name.to_owned()),
                    &name,
                    statistical_draws::DrawKind::Mismatch,
                );
                match resolve_numeric_parameter_binding(&value, &instance_scope, random, abort) {
                    Ok(resolved) => {
                        if let Some(label) = label {
                            label.commit();
                        }
                        instance_scope.shadow_spectre_statistical_parameter(&name);
                        resolved.bind(&name, &mut instance_scope);
                        strings.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                        expressions.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                        upsert_numeric_param_value(&mut numeric, name, resolved);
                        progress = true;
                    }
                    Err(ParseWithAbortError::Aborted) => return Err(ParseWithAbortError::Aborted),
                    Err(error) => {
                        if first_error.is_none() {
                            let error =
                                in_instance_value(qualified_instance_name, &name, &value, error);
                            first_error = Some(error.into_refusal()?);
                        }
                        unresolved.push((name, value));
                    }
                }
            }
        }

        if !progress {
            return Err(first_error
                .unwrap_or_else(|| {
                    ParseError::InvalidValue(
                        "subcircuit instance parameters could not be resolved".to_string(),
                    )
                })
                .into());
        }
        pending = unresolved;
    }

    Ok((numeric, strings, expressions))
}

fn subcircuit_instance_param_is_string(
    subckt: &SubcircuitDef,
    name: &str,
    value: &ParametricValue,
) -> bool {
    subckt
        .string_params
        .iter()
        .any(|(formal, _)| formal.eq_ignore_ascii_case(name))
        || parametric_value_is_string(value)
}

fn upsert_numeric_param_value(
    items: &mut Vec<(String, NumericParameterBinding)>,
    name: String,
    value: NumericParameterBinding,
) {
    if let Some((_, existing_value)) = items
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing_value = value;
    } else {
        items.push((name, value));
    }
}

fn upsert_expression_param_value(
    items: &mut Vec<(String, String)>,
    name: String,
    expression: String,
) {
    if let Some((_, existing)) = items
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing = expression;
    } else {
        items.push((name, expression));
    }
}

fn upsert_string_param_value(items: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some((_, existing_value)) = items
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing_value = value;
    } else {
        items.push((name, value));
    }
}

fn replace_model_param(model: &mut ModelDef, name: &str) {
    model
        .params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .expr_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .string_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .string_vector_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .real_vector_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .real_vector_expr_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    model
        .integer_vector_params
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
}

fn push_scoped_model_string_value(
    model: &mut ModelDef,
    name: &str,
    value: &str,
    element_path: &str,
    source_base_dir: Option<&Path>,
) -> Result<(), ParseError> {
    replace_model_param(model, name);
    let value = super::normalize_model_string_path_value(name, value, source_base_dir);
    if value.trim_start().starts_with('[') {
        match parse_scoped_model_vector_string(&value, element_path, name)? {
            ScopedModelVector::Real(values) => {
                model.real_vector_params.push((name.to_string(), values));
            }
            ScopedModelVector::String(values) => {
                model.string_vector_params.push((name.to_string(), values));
            }
        }
    } else {
        model.string_params.push((name.to_string(), value));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopedModelKind {
    Native,
    External,
    Xspice,
}

enum ScopedModelVector {
    Real(Vec<Value>),
    String(Vec<String>),
}

fn parse_scoped_model_vector_string(
    value: &str,
    element_path: &str,
    name: &str,
) -> Result<ScopedModelVector, ParseError> {
    let trimmed = value.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(ParseError::InvalidValue(format!(
            "Code-model parameter '{}' for element '{}' has malformed vector string '{}'",
            name, element_path, value
        )));
    }

    let inner = &trimmed[1..trimmed.len() - 1];
    let fields = split_vector_fields(inner);
    if fields.is_empty() {
        return Err(ParseError::InvalidValue(format!(
            "Code-model parameter '{}' for element '{}' has an empty vector",
            name, element_path
        )));
    }

    let mut numeric_values = Vec::with_capacity(fields.len());
    let mut all_numeric = true;
    for field in &fields {
        match super::lexer::parse_spice_value_complete(field) {
            Ok(value) if value.is_finite() => numeric_values.push(value),
            _ => {
                all_numeric = false;
                break;
            }
        }
    }

    if all_numeric {
        return Ok(ScopedModelVector::Real(numeric_values));
    }

    Ok(ScopedModelVector::String(
        fields
            .into_iter()
            .map(|field| strip_local_string_literal(&field).to_string())
            .collect(),
    ))
}

fn strip_local_string_literal(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0] as char;
        let last = trimmed.as_bytes()[trimmed.len() - 1] as char;
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

fn split_vector_fields(input: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut single_quote = false;
    let mut double_quote = false;

    for ch in input.chars() {
        match ch {
            '\'' if !double_quote => {
                single_quote = !single_quote;
                current.push(ch);
            }
            '"' if !single_quote => {
                double_quote = !double_quote;
                current.push(ch);
            }
            ',' | ' ' | '\t' if !single_quote && !double_quote => {
                if !current.is_empty() {
                    fields.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        fields.push(current);
    }

    fields
}

/// A MOS instance's parameters as its subcircuit writes them, for choosing
/// its bin.
#[derive(Clone, Copy)]
struct BinnedInstance<'e> {
    instance_params: &'e [(String, Value)],
    deferred_params: &'e [(String, String)],
}

/// The bin `card_name` holds of the family `family`, in any case: `3` for
/// `NFET.3` of `nfet`, and `None` for a card of another name.
fn bin_suffix<'n>(card_name: &'n str, family: &str) -> Option<&'n str> {
    let head = card_name.get(..family.len())?;
    let bin = card_name[family.len()..].strip_prefix('.')?;
    (head.eq_ignore_ascii_case(family) && !bin.is_empty()).then_some(bin)
}

/// Where the card `model_name` an element at `element_path` reads in its
/// instance's scope stands: `X1.nfet` for the instance `X1`.
fn scoped_card_path(element_path: &str, model_name: &str) -> String {
    let card = super::name_without_branches(model_name);
    let card = card.rsplit_once("::").map_or(&*card, |(_, own)| own);
    match element_path.rsplit_once('.') {
        Some((instance, _)) => format!("{instance}.{card}"),
        None => card.to_owned(),
    }
}

fn scoped_model_name(model_name: &str, element_path: &str) -> String {
    format!("{model_name}{}", scope_suffix(element_path))
}

/// What a card kept for the subcircuit instance at `element_path` alone
/// carries after its name.
fn scope_suffix(element_path: &str) -> String {
    let path: String = element_path
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("__{path}")
}

/// The card `card` that the element `element` of a flattened deck runs, as
/// its model file writes it. A card written inside a subcircuit carries the
/// subcircuit's name ahead of its own, `nfet::nfet__model.36`, and one read
/// in an instance's scope the instance's path after it, ahead of a size
/// bin's number: `nfet::nfet__model__XM1.36`.
#[must_use]
pub fn card_as_written(card: &str, element: &str) -> String {
    let own = card.rsplit_once("::").map_or(card, |(_, own)| own);
    let (name, bin) = own
        .rsplit_once('.')
        .map_or((own, None), |(name, bin)| (name, Some(bin)));
    // The instance the element is in, then each one around it.
    let mut scope = element.trim().rsplit_once('.').map(|(scope, _)| scope);
    while let Some(path) = scope {
        let suffix = scope_suffix(path);
        if let Some(at) = name.len().checked_sub(suffix.len())
            && name
                .get(at..)
                .is_some_and(|end| end.eq_ignore_ascii_case(&suffix))
        {
            let name = &name[..at];
            return bin.map_or_else(|| name.to_owned(), |bin| format!("{name}.{bin}"));
        }
        scope = path.rsplit_once('.').map(|(outer, _)| outer);
    }
    own.to_owned()
}

/// Differentiate the same parallel combination as `apply_element_multiplicity`,
/// using the unscaled card. F controls already measure the aggregate current,
/// while E and V impose one voltage across all copies.
fn scale_parameter_direction(
    field: &mut ElementParameterDirection,
    kind: &ElementKind,
    m: Value,
    dm: Derivative,
) {
    use ElementParameterDirection::{Gain, Passive, Source};
    let quotient = |d: Derivative, x: Value| (d * m - dm * x) / m / m;
    match (kind, field) {
        (
            ElementKind::Resistor { .. } | ElementKind::Inductor { .. },
            Passive { value, direction },
        ) => {
            *direction = quotient(*direction, *value);
            *value /= m;
        }
        (ElementKind::Capacitor { .. }, Passive { value, direction }) => {
            *direction = *direction * m + dm * *value;
            *value *= m;
        }
        (
            ElementKind::Ccvs {
                transresistance, ..
            },
            Gain(d),
        ) => *d = quotient(*d, *transresistance),
        (
            ElementKind::Vccs {
                transconductance,
                multiplicity,
                ..
            },
            Gain(d),
        ) => {
            *d = *d * m + dm * *transconductance * multiplicity.value;
        }
        (ElementKind::CurrentSource(spec), Source { dc, magnitude, .. }) => {
            use SourceSpec::{Ac, AcTransient, Dc, DcAc, DcAcTransient, DcTransient};
            let (bias, ac) = match spec {
                Dc(v) | DcTransient { dc_value: v, .. } => (*v, 0.0),
                Ac { magnitude: a, .. }
                | AcTransient {
                    ac_magnitude: a, ..
                } => (0.0, *a),
                DcAc {
                    dc_value,
                    ac_magnitude,
                    ..
                }
                | DcAcTransient {
                    dc_value,
                    ac_magnitude,
                    ..
                } => (*dc_value, *ac_magnitude),
                _ => return, // Only supported DC/AC fields have a capture.
            };
            *dc = *dc * m + dm * bias;
            *magnitude = *magnitude * m + dm * ac;
        }
        _ => {}
    }
}

/// Multiply an element's effective parallel multiplicity by `m`.
///
/// Composes an inherited X-line multiplicity into the element's own `M`
/// instance parameter (devices), an external module's `M` binding, or the
/// source amplitudes (current sources). Voltage-like elements are left
/// untouched: parallel copies of an ideal voltage source are electrically
/// identical to a single one.
fn apply_element_multiplicity(element: &mut Element, m: Value) {
    match &mut element.kind {
        ElementKind::RfPortDeferred { multiplicity, .. } => *multiplicity *= m,
        ElementKind::UrcLine(line) => line.multiplicity *= m,
        ElementKind::Resistor {
            instance_params, ..
        }
        | ElementKind::Capacitor {
            instance_params, ..
        }
        | ElementKind::Diode {
            instance_params, ..
        }
        | ElementKind::Bjt {
            instance_params, ..
        }
        | ElementKind::Mosfet {
            instance_params, ..
        }
        | ElementKind::Jfet {
            instance_params, ..
        }
        | ElementKind::Mesfet {
            instance_params, ..
        } => {
            scale_multiplicity_param(instance_params, m);
        }
        ElementKind::Inductor {
            initial_current,
            instance_params,
            ..
        } => {
            // The aggregate winding holds the sum of the initial currents.
            // An IC expression may still be a resolved instance parameter
            // until materialize_passive_initial_condition runs.
            if let Some(current) = initial_current {
                *current *= m;
            }
            for (name, value) in instance_params.iter_mut() {
                if name.eq_ignore_ascii_case("IC") {
                    *value *= m;
                }
            }
            scale_multiplicity_param(instance_params, m);
        }
        ElementKind::Subcircuit { params, .. } => {
            if let Some((_, value)) = params
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case("M"))
            {
                let composed = match &*value {
                    ParametricValue::Resolved(v) => ParametricValue::Resolved(*v * m),
                    ParametricValue::Expression(expr) => {
                        ParametricValue::Expression(format!("({})*({})", expr, m))
                    }
                    ParametricValue::String(_)
                    | ParametricValue::StringExpression(_)
                    | ParametricValue::Array(_) => value.clone(),
                };
                *value = composed;
            } else {
                params.push(("M".to_string(), ParametricValue::Resolved(m)));
            }
        }
        ElementKind::CurrentSource(spec) => {
            if let super::ElementProvenance::MultipliedCurrentSource(scale) =
                &mut element.provenance
            {
                scale.multiplier *= m;
            } else {
                let authored_dc = match spec {
                    SourceSpec::Dc(dc)
                    | SourceSpec::DcAc { dc_value: dc, .. }
                    | SourceSpec::DcTransient { dc_value: dc, .. }
                    | SourceSpec::DcAcTransient { dc_value: dc, .. } => Some(*dc),
                    _ => None,
                };
                element.provenance =
                    super::ElementProvenance::MultipliedCurrentSource(super::CurrentSourceScale {
                        authored_dc,
                        multiplier: m,
                    });
            }
            scale_source_amplitudes(spec, m);
        }
        // A local control branch already carries M times its current.
        // F sums M identical outputs, cancelling that factor. H drives
        // the same voltage in each copy. A device's own gain is separate.
        ElementKind::Cccs { .. } => {}
        ElementKind::Ccvs {
            transresistance,
            transresistance_expr,
            ..
        } => {
            if let Some(expression) = transresistance_expr {
                *expression = format!("({expression})/({m:e})");
            } else {
                *transresistance /= m;
            }
        }
        // The delayed waves have unchanged travel time and M times the
        // port currents. Model-backed lines get separate copies instead.
        ElementKind::TransmissionLine {
            z0: Some(z0),
            model: None,
            ..
        } => *z0 /= m,
        ElementKind::Vccs { multiplicity, .. }
        | ElementKind::BehavioralCurrent { multiplicity, .. } => {
            multiplicity.value *= m;
        }
        ElementKind::DeferredTransfer {
            voltage_output: false,
            multiplicity,
            ..
        } => {
            if let Some(expression) = &mut multiplicity.value_expr {
                *expression = format!("({expression})*({m})");
            } else {
                multiplicity.value *= m;
            }
        }
        _ => {}
    }
}

/// `error`, a refusal of a card, naming the instance at `path` whose values
/// the card was refused for. Its line is found as every expansion error's is.
fn in_instance(path: &str, error: ParseWithAbortError) -> ParseWithAbortError {
    match error {
        ParseWithAbortError::Parse(ParseError::Syntax { message, .. }) if !path.is_empty() => {
            ParseError::Syntax {
                line: 0,
                message: format!("in subcircuit instance '{path}', {message}"),
            }
            .into()
        }
        error => error,
    }
}

/// `error`, raised by the value the instance at `path` gives `parameter`,
/// naming both where the value reads a parameter nothing defines.
fn in_instance_value(
    path: &str,
    parameter: &str,
    value: &ParametricValue,
    error: ParseWithAbortError,
) -> ParseWithAbortError {
    match (error, value) {
        (
            ParseWithAbortError::Parse(ParseError::UndefinedParameter(missing)),
            ParametricValue::Expression(expression),
        ) => ParseError::UndefinedInstanceValue(Box::new(UndefinedInstanceValueError {
            qualified_instance_name: path.to_owned(),
            parameter_name: parameter.to_owned(),
            expression: expression.clone(),
            missing,
        }))
        .into(),
        (error, _) => error,
    }
}

/// Fold a multiplicity factor into an instance-parameter list, composing
/// with any `M`/`MULT` the instance already carries.
fn scale_multiplicity_param(instance_params: &mut Vec<(String, Value)>, m: Value) {
    if let Some((_, value)) = instance_params
        .iter_mut()
        .find(|(name, _)| name.eq_ignore_ascii_case("M") || name.eq_ignore_ascii_case("MULT"))
    {
        *value *= m;
    } else {
        instance_params.push(("M".to_string(), m));
    }
}

/// Scale every amplitude-like quantity of a source specification by `m`,
/// recursing through combined DC/AC/transient forms. Time-like quantities
/// (delays, frequencies, time constants) are never touched. The parser
/// applies it for a current source's own `m=`.
pub(super) fn scale_source_amplitudes(spec: &mut SourceSpec, m: Value) {
    match spec {
        SourceSpec::Distortion { inner, f1, f2 } => {
            if let Some(tone) = f1 {
                tone.magnitude *= m;
            }
            if let Some(tone) = f2 {
                tone.magnitude *= m;
            }
            scale_source_amplitudes(inner, m);
        }
        SourceSpec::RfPort { inner, .. } => scale_source_amplitudes(inner, m),
        SourceSpec::Dc(v) => *v *= m,
        SourceSpec::Ac { magnitude, .. } => *magnitude *= m,
        SourceSpec::DcAc {
            dc_value,
            ac_magnitude,
            ..
        } => {
            *dc_value *= m;
            *ac_magnitude *= m;
        }
        SourceSpec::DcTransient {
            dc_value,
            transient,
        } => {
            *dc_value *= m;
            scale_source_amplitudes(transient, m);
        }
        SourceSpec::AcTransient {
            ac_magnitude,
            transient,
            ..
        } => {
            *ac_magnitude *= m;
            scale_source_amplitudes(transient, m);
        }
        SourceSpec::DcAcTransient {
            dc_value,
            ac_magnitude,
            transient,
            ..
        } => {
            *dc_value *= m;
            *ac_magnitude *= m;
            scale_source_amplitudes(transient, m);
        }
        SourceSpec::Pulse { v1, v2, .. } => {
            *v1 *= m;
            *v2 *= m;
        }
        SourceSpec::Sin {
            offset, amplitude, ..
        } => {
            *offset *= m;
            *amplitude *= m;
        }
        SourceSpec::MultiTone(source) => source.scale_levels(m),
        SourceSpec::Pwl { points, .. } => {
            for (_, value) in points {
                *value *= m;
            }
        }
        SourceSpec::PwlFile {
            value_scale,
            value_offset,
            ..
        } => {
            *value_scale *= m;
            *value_offset *= m;
        }
        SourceSpec::Pat { vhi, vlo, .. } => {
            *vhi *= m;
            *vlo *= m;
        }
        SourceSpec::Exp { v1, v2, .. } => {
            *v1 *= m;
            *v2 *= m;
        }
        SourceSpec::ExpTrain(train) => train.scale_levels(m),
        SourceSpec::Prbs(prbs) => prbs.scale_levels(m),
        SourceSpec::Sffm {
            offset, amplitude, ..
        } => {
            *offset *= m;
            *amplitude *= m;
        }
        SourceSpec::Am {
            offset,
            modulation_offset,
            modulation_amplitude,
            ..
        } => {
            *offset *= m;
            *modulation_offset *= m;
            *modulation_amplitude *= m;
        }
        SourceSpec::TrNoise {
            na,
            namp,
            rts_amplitude,
            ..
        } => {
            // Deterministic multiplicity convention: parallel copies share
            // one sample train, so amplitudes scale linearly. Physically
            // uncorrelated devices would scale as sqrt(m); model that by
            // adjusting NA/NAMP explicitly in the deck.
            *na *= m;
            *namp *= m;
            *rts_amplitude *= m;
        }
        SourceSpec::TrRandom {
            parameter1,
            parameter2,
            ..
        } => {
            *parameter1 *= m;
            *parameter2 *= m;
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FLATTENINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many hierarchies this thread has flattened, so a test can hold a
/// caller to the number of flattenings it makes.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn flattenings_on_this_thread() -> usize {
    FLATTENINGS.with(std::cell::Cell::get)
}

/// Convenience function to flatten a netlist
pub fn flatten_netlist(netlist: &Netlist) -> Result<Vec<Element>, ParseError> {
    let config = FlattenerConfig::default();
    Flattener::with_models_config(&netlist.subcircuits, &netlist.models, config).flatten(netlist)
}

/// Convenience function to flatten a netlist and return instance-scoped model
/// definitions created during subcircuit expansion.
pub fn flatten_netlist_with_models(netlist: &Netlist) -> Result<FlattenedNetlist, ParseError> {
    finish_non_aborting_parse(flatten_netlist_with_models_with_abort(netlist, &NoAbort))
}

/// Flatten a netlist while cooperatively observing `abort` throughout
/// hierarchy expansion and deferred parameter resolution.
pub fn flatten_netlist_with_models_with_abort(
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<FlattenedNetlist, ParseWithAbortError> {
    flatten_netlist_with_models_config_with_abort(netlist, FlattenerConfig::default(), abort)
}

/// Flatten with explicit hierarchy/element limits and cooperative cancellation.
pub fn flatten_netlist_with_models_config_with_abort(
    netlist: &Netlist,
    config: FlattenerConfig,
    abort: &dyn AbortSignal,
) -> Result<FlattenedNetlist, ParseWithAbortError> {
    flatten_netlist_with_parameter_direction(netlist, config, abort).map(|(flattened, _)| flattened)
}

#[doc(hidden)]
pub fn flatten_netlist_with_parameter_direction(
    netlist: &Netlist,
    config: FlattenerConfig,
    abort: &dyn AbortSignal,
) -> Result<(FlattenedNetlist, Option<Box<ParameterDirectionCapture>>), ParseWithAbortError> {
    let mut flattener =
        Flattener::with_models_config(&netlist.subcircuits, &netlist.models, config);
    let elements = flattener.flatten_with_abort(netlist, abort)?;
    // An instance expanded later can set the node of an earlier one, as a
    // later card of the same instance can.
    keep_last_writers(&mut flattener.scoped_initial_conditions, |entry| {
        (&entry.node, entry.reference.as_deref())
    });
    keep_last_writers(&mut flattener.scoped_node_sets, |entry| {
        (&entry.node, entry.reference.as_deref())
    });
    Ok((
        FlattenedNetlist {
            elements,
            scoped_models: flattener.scoped_models,
            scoped_initial_conditions: flattener.scoped_initial_conditions,
            scoped_node_sets: flattener.scoped_node_sets,
            scoped_startup_directives: flattener.scoped_startup_directives,
            scoped_startup_cards: flattener.scoped_startup_cards,
            xspice_auto_bridge_node_hints: flattener.xspice_auto_bridge_node_hints,
            functional_drive_hints: flattener.functional_drive_hints,
            parallel_sources: flattener.parallel_sources,
            part_cards: flattener.placed_part_cards,
            external_instance_origins: flattener.external_instance_origins,
            instance_choices: flattener.instance_choices,
        },
        flattener.parameter_direction,
    ))
}

/// An element value expression with its `.FUNC` calls and parameters
/// expanded in `scope`.
fn prepare_value_expr(
    expr: &str,
    scope: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<String, ParseWithAbortError> {
    prepare_behavioral_expression_with_abort(expr, scope, abort).map_err(|error| {
        map_preparation_error(error, |error| {
            ParseError::InvalidValue(format!(
                "element value expression could not be prepared: {error}"
            ))
        })
    })
}

fn xspice_auto_bridge_family(
    string_params: &[(String, String)],
    scope: &ParamContext,
) -> Option<String> {
    string_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("family"))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            scope
                .get_string("family")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
        })
}

pub(super) fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

pub(super) fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '#' || c == ':'
}

pub(super) fn extract_parenthesized(chars: &[char], lparen_idx: usize) -> Option<(String, usize)> {
    if chars.get(lparen_idx).copied() != Some('(') {
        return None;
    }

    let mut depth = 0usize;
    let mut i = lparen_idx;
    while i < chars.len() {
        match chars[i] {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let inner: String = chars[lparen_idx + 1..i].iter().collect();
                    return Some((inner, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for c in input.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    parts.push(current.trim().to_string());
    parts
}

fn remap_voltage_probe_args(
    flattener: &Flattener<'_>,
    args: &str,
    prefix: &str,
    node_map: &HashMap<String, String>,
) -> String {
    let parts = split_top_level_commas(args);
    if parts.len() == 1 {
        return remap_probe_node(flattener, &parts[0], prefix, node_map);
    }
    if parts.len() == 2 {
        let a = remap_probe_node(flattener, &parts[0], prefix, node_map);
        let b = remap_probe_node(flattener, &parts[1], prefix, node_map);
        return format!("{}, {}", a, b);
    }
    args.trim().to_string()
}

fn remap_current_probe_arg(flattener: &Flattener<'_>, prefix: &str, arg: &str) -> String {
    let trimmed = arg.trim();
    if trimmed.is_empty() || !is_simple_probe_name(trimmed) {
        return trimmed.to_string();
    }
    flattener.qualify_hierarchy_name(prefix, trimmed)
}

fn remap_probe_node(
    flattener: &Flattener<'_>,
    arg: &str,
    prefix: &str,
    node_map: &HashMap<String, String>,
) -> String {
    let trimmed = arg.trim();
    if trimmed.is_empty() || !is_simple_probe_name(trimmed) {
        return trimmed.to_string();
    }
    flattener.remap_node(trimmed, prefix, node_map)
}

/// A probed name, which may carry signs: LTspice nets such as `IN+` and `-V`.
fn is_simple_probe_name(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '#' | ':' | '!' | '+' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::CountingAbort;

    fn coupling_coefficients(netlist: &Netlist) -> Vec<(String, Value)> {
        let flattened = flatten_netlist_with_models(netlist).expect("netlist flattens");
        flattened
            .elements
            .iter()
            .filter_map(|element| match &element.kind {
                ElementKind::Coupling { coefficient, .. } => {
                    Some((element.name.clone(), *coefficient))
                }
                _ => None,
            })
            .collect()
    }

    /// A subcircuit from an embedded library holds its own `.model` cards as a
    /// deck-local `.subckt` does: the card the library parse scopes under the
    /// subcircuit joins the deck, as written or bound in the instance's scope.
    #[test]
    fn a_library_subcircuit_brings_the_model_cards_it_holds() {
        // A flattener reads its library for the life of the process, as it
        // reads the embedded one.
        let library: &'static Netlist = Box::leak(Box::new(
            Netlist::parse(
                "library\n\
             .subckt LIBCELL a b\n\
             D1 a b DLOCAL\n\
             .model DLOCAL D(IS=1e-15 N=2)\n\
             .ends\n\
             .subckt LIBSCALED a b n=1\n\
             D1 a b DSCALED\n\
             .model DSCALED D(IS=1e-15 N={n})\n\
             .ends\n\
             .end\n",
            )
            .expect("library parses"),
        ));
        let deck = Netlist::parse("deck\nV1 1 0 1\nX1 1 0 LIBCELL\nX2 1 0 LIBSCALED n=3\n.end\n")
            .expect("deck parses");
        let mut flattener = Flattener::with_library(
            &deck.subcircuits,
            &deck.models,
            &library.subcircuits,
            &library.models,
            FlattenerConfig::default(),
        );
        let elements = flattener.flatten(&deck).expect("deck flattens");
        let emission = |name: &str| {
            let diode = elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} is flattened"));
            let ElementKind::Diode { model, .. } = &diode.kind else {
                panic!("{name} is a diode");
            };
            let card = flattener
                .scoped_models
                .iter()
                .find(|card| card.name.eq_ignore_ascii_case(model))
                .unwrap_or_else(|| panic!("{name}'s card `{model}` joins the deck"));
            card.params
                .iter()
                .find(|(param, _)| param.eq_ignore_ascii_case("N"))
                .map(|(_, value)| *value)
        };
        assert_eq!(emission("X1.D1"), Some(2.0));
        assert_eq!(emission("X2.D1"), Some(3.0));
        assert_eq!(flattener.scoped_models_with_sources().count(), 0);
    }

    /// ngspice evaluates a K card's coefficient in each instance's parameter
    /// scope. The coefficient used to be read once, with the subcircuit
    /// defaults, so `kc=0.5` on the instance was silently ignored.
    #[test]
    fn coupling_coefficients_resolve_in_each_instance_scope() {
        let netlist = Netlist::parse(
            "coupling scope\n\
             .subckt xfmr p s params: kc=0.9\n\
             L1 p 0 1m\n\
             L2 s 0 4m\n\
             K1 L1 L2 {kc}\n\
             .ends\n\
             X1 a b xfmr kc=0.5\n\
             X2 c d xfmr\n\
             .end\n",
        )
        .expect("deck parses");
        assert_eq!(
            coupling_coefficients(&netlist),
            [("X1.K1".to_string(), 0.5), ("X2.K1".to_string(), 0.9)]
        );

        let error = flatten_netlist_with_models(
            &Netlist::parse(
                "coupling domain\n.subckt xfmr p s params: kc=0.9\nL1 p 0 1m\nL2 s 0 4m\n\
                 K1 L1 L2 {kc}\n.ends\nX1 a b xfmr kc=1.5\n.end\n",
            )
            .expect("deck parses"),
        )
        .expect_err("an instance coefficient outside [-1, 1] is refused");
        assert!(
            error
                .to_string()
                .contains("Invalid coupling coefficient 1.5"),
            "{error}"
        );
    }

    /// Errors found while expanding the hierarchy used to say `line 0`; they
    /// name the card that raised them, the innermost one for a nested cause.
    #[test]
    fn expansion_errors_name_the_card_behind_them() {
        for (deck, line, detail) in [
            (
                "recursive subckt\n.subckt a n1 n2\nX1 n1 n2 b\n.ends\n.subckt b n1 n2\n\
                 X1 n1 n2 a\n.ends\nV1 1 0 1\nX1 1 0 a\n.op\n.end\n",
                6,
                "Recursive subcircuit instantiation",
            ),
            (
                "self recursive subckt\n.subckt a n1 n2\nX1 n1 n2 a\n.ends\nV1 1 0 1\n\
                 X1 1 0 a\n.op\n.end\n",
                3,
                "Recursive subcircuit instantiation",
            ),
            (
                "wrong pin count\n.subckt rr a b\nR1 a b 1k\n.ends\nV1 1 0 1\nX1 1 0 2 rr\n\
                 R2 2 0 1k\n.op\n.end\n",
                6,
                "connects 3 nodes but 'rr' declares 2 ports: A B",
            ),
        ] {
            let netlist = Netlist::parse(deck).expect("deck parses");
            let error = flatten_netlist(&netlist).expect_err("expansion fails");
            let ParseError::Syntax {
                line: reported,
                message,
            } = &error
            else {
                panic!("expansion error is a located syntax error: {error:?}");
            };
            assert_eq!(*reported, line, "{message}");
            assert!(
                message.starts_with(&format!("line {line}: ")) && message.contains(detail),
                "{message}"
            );
        }
    }

    /// QSPICE and LTspice pass an X-line parameter the subcircuit never
    /// declares into its body as a subcircuit parameter, and accept one no
    /// card reads: `X1 in 0 o1 amp Aol=1k` on `.subckt amp 1 2 3` with
    /// `E1 3 0 1 2 {Aol}` gives V(o1)=1000, and `Unused=7` beside a declared
    /// `G=3` gives V(o2)=3 in both.
    #[test]
    fn instance_parameters_the_subcircuit_does_not_declare_are_bound() {
        let netlist = Netlist::parse(
            "undeclared
V1 in 0 1
X1 in 0 o1 amp Aol=1k
R1 o1 0 1k
X2 in 0 o2 amp2 G=3 Unused=7
             R2 o2 0 1k
.subckt amp 1 2 3
E1 3 0 1 2 {Aol}
.ends amp
             .subckt amp2 1 2 3 G=1
E1 3 0 1 2 {G}
.ends amp2
.op
.end
",
        )
        .expect("deck parses");
        let flattened = flatten_netlist(&netlist).expect("expansion binds the parameters");
        let mut gains = flattened
            .iter()
            .filter_map(|element| match element.kind {
                ElementKind::Vcvs { gain, .. } => Some(gain),
                _ => None,
            })
            .collect::<Vec<_>>();
        gains.sort_by(f64::total_cmp);
        assert_eq!(gains, vec![3.0, 1000.0]);
    }

    /// A deck that defines one subcircuit name twice runs the first
    /// definition: the netlister writes model files in lookup order, so the
    /// first one is the one the lookup chose.
    #[test]
    fn a_subcircuit_defined_twice_runs_the_first_definition() {
        let netlist = Netlist::parse(
            "twice
V1 in 0 1
X1 in 0 out amp
R1 out 0 1k
.subckt amp 1 2 3
E1 3 0 1 2 2
.ends amp
.subckt AMP 1 2 3
E1 3 0 1 2 5
.ends AMP
.op
.end
",
        )
        .expect("deck parses");
        let flattened = flatten_netlist(&netlist).expect("the deck flattens");
        let gains = flattened
            .iter()
            .filter_map(|element| match element.kind {
                ElementKind::Vcvs { gain, .. } => Some(gain),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(gains, vec![2.0]);
    }

    /// Xyce binds an X-line parameter the subcircuit never declares: "Subcircuit
    /// instance parameters do not have to be prototyped on the .subckt line"
    /// (N_IO_CircuitContext.C), and its BUG_1692 certification deck sets
    /// `PARAMS: DSL=0.95U ...` on a `.SUBCKT inv` that declares none.
    #[test]
    fn xyce_binds_instance_parameters_the_subcircuit_does_not_declare() {
        for (deck, expected) in [
            (
                "no params\n.subckt rr a b\nR1 a b {r}\n.ends\nV1 1 0 1\nX1 1 0 rr r=5\n.op\n.end\n",
                5.0,
            ),
            (
                "unknown param\n.subckt rr a b r=1k\nR1 a b {r*q}\n.ends\nV1 1 0 1\nX1 1 0 rr PARAMS: q=3\n.op\n.end\n",
                3000.0,
            ),
        ] {
            let netlist = Netlist::parse_with_options(
                deck,
                super::super::parser::NetlistParseOptions {
                    expression_dialect: ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("deck parses");
            let flattened =
                flatten_netlist(&netlist).unwrap_or_else(|error| panic!("{deck}: {error}"));
            let resistances = flattened
                .iter()
                .filter_map(|element| match element.kind {
                    ElementKind::Resistor { value, .. } => Some(value),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(resistances, vec![expected], "{deck}");
        }
    }

    /// `params:amp=1` with no space after the colon declares `amp` on the
    /// `.SUBCKT` line and sets it on an X line. ngspice 46 runs this deck at
    /// 1/3 A for the override and 1 A for the default; the glued field used
    /// to read as a formal named `params:amp`, so the override was refused.
    #[test]
    fn a_params_keyword_glued_to_its_first_assignment_declares_that_parameter() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let netlist = Netlist::parse_with_options(
                "glued params keyword\n.subckt pair a params:amp=1\nR1 a 0 {amp}\n.ends pair\nX1 n pair amp=3\nX2 m pair\nX3 k pair PARAMS:amp=5\nV1 n 0 1\nV2 m 0 1\nV3 k 0 1\n.op\n.end\n",
                super::super::parser::NetlistParseOptions {
                    expression_dialect: dialect,
                    ..Default::default()
                },
            )
            .expect("deck parses");
            let flattened =
                flatten_netlist(&netlist).unwrap_or_else(|error| panic!("{dialect:?}: {error}"));
            let mut resistances = flattened
                .iter()
                .filter_map(|element| match element.kind {
                    ElementKind::Resistor { value, .. } => Some(value),
                    _ => None,
                })
                .collect::<Vec<_>>();
            resistances.sort_by(f64::total_cmp);
            assert_eq!(resistances, vec![1.0, 3.0, 5.0], "{dialect:?}");
        }
    }

    /// ngspice 46 runs `X1 1 0 rr q=5` on a `.subckt rr a b r=1k` (or on one
    /// whose only declaration is a body `.param`) with V1 at -1 mA, the
    /// value dropped unread, and stops on a subcircuit with no declarations
    /// at all ("Mismatch: 0 formal but 1 actual params"). Its dialect does
    /// both, and says what it dropped, whether `--spice-dialect` or the
    /// deck's own `.options rspice_dialect` (after the X card) selects it.
    #[test]
    fn ngspice_dialect_drops_an_undeclared_instance_parameter_with_a_warning() {
        let ngspice = |deck: &str| {
            Netlist::parse_with_options(
                deck,
                super::super::parser::NetlistParseOptions {
                    spice_dialect: Some(crate::config::SpiceDialect::Ngspice),
                    ..Default::default()
                },
            )
            .expect("deck parses")
        };
        for (netlist, kept) in [
            (
                ngspice(
                    "unknown\n.subckt rr a b r=1k\nR1 a b {r}\n.ends\nV1 1 0 1\nX1 1 0 rr q=5\n.op\n.end\n",
                ),
                &[][..],
            ),
            (
                ngspice(
                    "params keyword\n.subckt rr a b params: r=1k\nR1 a b {r}\n.ends\nV1 1 0 1\nX1 1 0 rr params: r=2k q=5 m=2\n.op\n.end\n",
                ),
                &["r", "m"][..],
            ),
            (
                ngspice(
                    "body\n.subckt rr a b\n.param p=1k\nR1 a b {p}\n.ends\nV1 1 0 1\nX1 1 0 rr q=5\n.op\n.end\n",
                ),
                &[][..],
            ),
            (
                Netlist::parse(
                    "deck option\n.subckt rr a b r=1k\nR1 a b {r}\n.ends\nV1 1 0 1\nX1 1 0 rr q=5\n.options rspice_dialect=ngspice\n.op\n.end\n",
                )
                .unwrap(),
                &[][..],
            ),
        ] {
            let warning = netlist
                .diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == "undeclared-instance-parameter")
                .unwrap_or_else(|| panic!("{}: no warning in {:?}", netlist.title, netlist.diagnostics));
            let x1_line = netlist.source_text.as_deref().unwrap().lines().position(|line| line.starts_with("X1")).unwrap() + 1;
            assert_eq!(warning.line, x1_line, "{}", warning.message);
            assert!(warning.message.contains("'X1' sets parameter 'q'"), "{}", warning.message);
            let ElementKind::Subcircuit { params, .. } = &netlist.elements[1].kind else {
                panic!("{}: X1 is element 1", netlist.title);
            };
            let names = params.iter().map(|(name, _)| name.to_ascii_lowercase()).collect::<Vec<_>>();
            assert_eq!(names, kept, "{}", netlist.title);
            flatten_netlist(&netlist).unwrap_or_else(|error| panic!("{}: {error}", netlist.title));
        }
        let paramless = ngspice(
            "no params\n.subckt rr a b\nR1 a b 1k\n.ends\nV1 1 0 1\nX1 1 0 rr r=5\n.op\n.end\n",
        );
        assert!(
            paramless.diagnostics.is_empty(),
            "{:?}",
            paramless.diagnostics
        );
        let error = flatten_netlist(&paramless).expect_err("ngspice stops on 0 formal params");
        assert!(
            error.to_string().contains("declares no parameters"),
            "{error}"
        );
    }

    /// ngspice 46 on `.global vdd`, `.subckt cell vdd p` and `X1 other out
    /// cell` keeps the port on the global vdd (V(out) = 1 with vdd at 2 V and
    /// a 1k-1k divider, nothing drawn from `other`). The ngspice dialect does
    /// the same and warns; every other dialect refuses the ambiguity and says
    /// what to rename.
    #[test]
    fn a_global_node_used_as_a_port_follows_the_dialect() {
        let deck = ".global vdd\n.subckt cell vdd p\nR1 vdd p 1\n.ends\nX1 other out cell\nR2 out 0 1\n.end\n";
        let refused = Netlist::parse(&format!("global port\n{deck}")).unwrap();
        let error = flatten_netlist(&refused).expect_err("ambiguous global port");
        let message = error.to_string().to_ascii_lowercase();
        assert!(
            matches!(error.cause(), ParseError::GlobalSubcircuitPortBinding(_))
                && message.contains("connects 'other' to port 1 of cell")
                && message.contains("rename the port in .subckt cell"),
            "{message}"
        );

        let netlist = Netlist::parse_with_options(
            &format!("global port\n{deck}"),
            super::super::parser::NetlistParseOptions {
                spice_dialect: Some(crate::config::SpiceDialect::Ngspice),
                ..Default::default()
            },
        )
        .unwrap();
        let warning = netlist
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "global-subcircuit-port")
            .unwrap_or_else(|| panic!("no warning in {:?}", netlist.diagnostics));
        assert_eq!(warning.line, 6, "{}", warning.message);
        assert!(
            warning
                .message
                .to_ascii_lowercase()
                .contains("connects 'other' to port 'vdd'"),
            "{}",
            warning.message
        );
        let flattened = flatten_netlist(&netlist).expect("ngspice keeps the global net");
        let r1 = flattened
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("X1.R1"))
            .expect("X1.R1");
        assert!(r1.nodes[0].eq_ignore_ascii_case("vdd"), "{:?}", r1.nodes);
        assert!(r1.nodes[1].eq_ignore_ascii_case("out"), "{:?}", r1.nodes);
        assert!(
            flattened.iter().all(|element| element
                .nodes
                .iter()
                .all(|node| !node.eq_ignore_ascii_case("other"))),
            "nothing connects to 'other'"
        );
    }

    fn transmission_line_fields(netlist: &Netlist) -> Vec<(String, Option<Value>, Option<Value>)> {
        let flattened = flatten_netlist_with_models(netlist).expect("netlist flattens");
        flattened
            .elements
            .iter()
            .filter_map(|element| match &element.kind {
                ElementKind::TransmissionLine { z0, td, .. } => {
                    Some((element.name.clone(), *z0, *td))
                }
                _ => None,
            })
            .collect()
    }

    /// ngspice evaluates a T line's Z0 and TD in each instance's scope; both
    /// used to be read once with the subcircuit defaults. A root T line may
    /// also cite a `.param` declared later.
    #[test]
    fn transmission_line_fields_resolve_in_their_scope() {
        let netlist = Netlist::parse(
            "tline scope\n\
             .subckt line a b params: z=50 d=1n\n\
             T1 a 0 b 0 Z0={z} TD={d}\n\
             .ends\n\
             X1 a b line z=100 d=2n\n\
             X2 c e line\n\
             T2 f 0 g 0 Z0={zr} TD=1n\n\
             .param zr=75\n\
             .end\n",
        )
        .expect("deck parses");
        assert_eq!(
            transmission_line_fields(&netlist),
            [
                ("X1.T1".to_string(), Some(100.0), Some(2.0e-9)),
                ("X2.T1".to_string(), Some(50.0), Some(1.0e-9)),
                ("T2".to_string(), Some(75.0), Some(1.0e-9)),
            ]
        );
    }

    /// O and Y lines read their Z0 and TD in each instance's scope too; both
    /// used to take the subcircuit's defaults for every instance.
    #[test]
    fn o_and_y_line_fields_resolve_in_their_scope() {
        let netlist = Netlist::parse(
            "o and y scope\n\
             .subckt line a b params: z=50 d=1n\n\
             O1 a 0 b 0 Z0={z} TD={d}\n\
             Y1 a 0 b 0 Z0={2*z} TD={d}\n\
             .ends\n\
             X1 a b line z=100 d=2n\n\
             X2 c e line\n\
             .end\n",
        )
        .expect("deck parses");
        assert_eq!(
            transmission_line_fields(&netlist),
            [
                ("X1.O1".to_string(), Some(100.0), Some(2.0e-9)),
                ("X1.Y1".to_string(), Some(200.0), Some(2.0e-9)),
                ("X2.O1".to_string(), Some(50.0), Some(1.0e-9)),
                ("X2.Y1".to_string(), Some(100.0), Some(1.0e-9)),
            ]
        );
    }

    /// A subcircuit's parameter may have the name of a field its line sets.
    /// `Z0={Z0}` was refused: the field's own name was read as the
    /// parameter's value, given by position.
    #[test]
    fn a_transmission_line_field_may_share_its_name_with_a_parameter() {
        for card in [
            "T1 a 0 b 0 Z0={Z0} TD={TD}",
            "T1 a 0 b 0 Z0=Z0 TD=TD",
            "T1 a 0 b 0 TD={TD}, Z0={Z0}",
            "T1 a 0 b 0 Z0 {Z0} TD {TD}",
            "T1 a 0 b 0 Z0 TD",
            "T1 a 0 b 0 {Z0} {TD}",
            "T1 a 0 b 0 {Z0} TD={TD}",
            "O1 a 0 b 0 Z0={Z0} TD={TD}",
            "Y1 a 0 b 0 Z0 TD",
        ] {
            let netlist = Netlist::parse(&format!(
                "field names\n\
                 .subckt line a b Z0=75 TD=1n F=1 NL=1\n\
                 {card}\n\
                 .ends\n\
                 X1 a b line Z0=50\n\
                 X2 c e line TD=2n\n\
                 .end\n"
            ))
            .unwrap_or_else(|error| panic!("{card}: {error}"));
            let values = transmission_line_fields(&netlist)
                .into_iter()
                .map(|(_, z0, td)| (z0, td))
                .collect::<Vec<_>>();
            assert_eq!(
                values,
                [(Some(50.0), Some(1.0e-9)), (Some(75.0), Some(2.0e-9)),],
                "{card}"
            );
        }
    }

    /// LTspice reads `Z0 100 TD 1n` as `Z0=100 TD=1n` whatever parameters
    /// the subcircuit has.
    #[test]
    fn a_transmission_line_that_names_its_fields_reads_no_parameter_for_them() {
        for card in ["T1 a 0 b 0 Z0 100 TD 1n", "T1 a 0 b 0 Z0 ZP TD 1n"] {
            let netlist = Netlist::parse(&format!(
                "field names\n\
                 .subckt line a b Z0=75 TD=5n ZP=100\n\
                 {card}\n\
                 .ends\n\
                 X1 a b line Z0=50\n\
                 .end\n"
            ))
            .unwrap_or_else(|error| panic!("{card}: {error}"));
            assert_eq!(
                transmission_line_fields(&netlist),
                [("X1.T1".to_string(), Some(100.0), Some(1.0e-9))],
                "{card}"
            );
        }
    }

    /// A quarter-wave line written by frequency takes F and NL from the
    /// instance too.
    #[test]
    fn a_transmission_line_frequency_and_length_follow_the_instance() {
        let netlist = Netlist::parse(
            "frequency form\n\
             .subckt line a b Z0=75 F=1meg NL=0.1\n\
             T1 a 0 b 0 Z0={Z0} F={F} NL={NL}\n\
             .ends\n\
             X1 a b line Z0=100 F=250meg NL=0.25\n\
             .end\n",
        )
        .expect("deck parses");
        let flattened = flatten_netlist_with_models(&netlist).expect("netlist flattens");
        assert!(matches!(
            flattened.elements[0].kind,
            ElementKind::TransmissionLine {
                z0: Some(100.0),
                freq: Some(250.0e6),
                nl: Some(0.25),
                ..
            }
        ));
    }

    /// A root K card may cite a `.param` declared later in the file, as in
    /// ngspice; it used to fail as an undefined parameter.
    #[test]
    fn root_coupling_coefficients_read_later_parameters() {
        let netlist = Netlist::parse(
            "forward coupling\nL1 a 0 1m\nL2 b 0 1m\nK1 L1 L2 {kc}\n.param kc=0.25\n.end\n",
        )
        .expect("a later .param resolves the coefficient");
        assert_eq!(coupling_coefficients(&netlist), [("K1".to_string(), 0.25)]);
        assert!(
            Netlist::parse("undefined coupling\nL1 a 0 1m\nL2 b 0 1m\nK1 L1 L2 {kx}\n.end\n")
                .is_err(),
            "a parameter nothing defines is still an error"
        );
    }

    #[test]
    fn statistical_parameter_expansion_preserves_arithmetic_and_branches() {
        let mut scope = ParamContext::new();
        scope.set("rv", 100.0);
        scope.mark_spectre_statistical_parameter("rv");
        scope.define_parameter_expression("derived", "2*rv", Some(200.0.into()));
        scope.mark_spectre_statistical_parameter("derived");
        scope.define_global_expression("offset", "7", Some(7.0.into()));
        scope.set("offset", 5.0);
        scope.define_function("choose", vec!["x".into()], "if(x<100,3,7)");
        let flattener = Flattener::new(&[]);
        let mut failures = Vec::new();
        for function_count in [1, 65] {
            for index in 1..function_count {
                scope.define_function(&format!("unused{index}"), vec!["x".into()], "x");
            }
            for (expression, below, above) in [
                ("rv*2", 180.0, 220.0),
                ("derived+rv", 270.0, 330.0),
                ("rv+offset", 95.0, 115.0),
                ("choose(rv)", 3.0, 7.0),
                ("choose(110)", 7.0, 7.0),
                ("if(rv<100,rv,2*rv)", 90.0, 220.0),
            ] {
                let prepared = flattener
                    .prepare_spectre_statistical_expression(expression, &scope, "X1.R1", &NoAbort)
                    .expect("statistical expression prepares");
                for (sample, expected) in [(90.0, below), (110.0, above)] {
                    let mut sampled = scope.clone();
                    sampled.set("rv", sample);
                    sampled.set("offset", 999.0);
                    let actual = super::super::expr::eval_expression(&prepared, &sampled)
                        .expect("prepared expression evaluates at the sampled coordinate");
                    if actual != expected {
                        failures.push(format!(
                            "{function_count} functions, {expression} at rv={sample}: {prepared} gives {actual}, expected {expected}"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn numeric_subcircuit_bindings_retain_complex_parameter_directions() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let netlist = Netlist::parse_with_options(
                "Parameter directions through local bindings\n.param p=0\n.subckt cell a b z=99 next=99\n.param squared={z*z} cusp={abs(p)} alias=cusp\nR1 a b 1\n.ends\n.end",
                super::super::parser::NetlistParseOptions {
                    expression_dialect: dialect,
                    ..Default::default()
                },
            ).unwrap();
            let mut caller = netlist.params.clone();
            caller.seed_parameter_direction("p", false);
            let scope = InstanceScope::new(
                &netlist.subcircuits[0],
                netlist.subcircuits[0].only_cards(),
                InstanceLine {
                    name: "X1",
                    path: "Xtop.X1",
                    params: &[
                        (
                            "z".into(),
                            ParametricValue::Expression("1+1e-8*p+2j".into()),
                        ),
                        ("next".into(), ParametricValue::Expression("z+3j".into())),
                        ("label".into(), ParametricValue::Resolved(1.0)),
                        ("label".into(), ParametricValue::String("new".into())),
                        ("number".into(), ParametricValue::String("old".into())),
                        ("number".into(), ParametricValue::Resolved(7.0)),
                    ],
                    card: None,
                },
                &caller,
                caller.random(),
                &NoAbort,
            )
            .and_then(InstanceScope::finish)
            .unwrap();
            assert_eq!(
                scope.get_complex("z"),
                Some(crate::ComplexValue::new(1.0, 2.0))
            );
            assert_eq!(
                scope.get_complex("next"),
                Some(crate::ComplexValue::new(1.0, 5.0))
            );
            assert_eq!(
                scope.get_complex("squared"),
                Some(crate::ComplexValue::new(-3.0, 4.0))
            );
            assert_eq!(
                scope.parameter_direction("next").unwrap().binary64(),
                crate::ComplexValue::new(1e-8, 0.0)
            );
            assert_eq!(
                scope.parameter_direction("squared").unwrap().binary64(),
                crate::ComplexValue::new(2e-8, 4e-8)
            );
            assert_eq!(scope.get_string("label"), Some("new"));
            assert_eq!(scope.get("number"), Some(7.0));
            assert_eq!(scope.get("alias"), Some(0.0));
            assert!(scope.parameter_direction("alias").is_err());
        }
    }

    /// What an expansion refuses, without the card it met it at.
    fn cause(error: ParseError) -> ParseError {
        match error {
            ParseError::AtCard(at) => at.error,
            error => error,
        }
    }

    fn duplicate_binding_error(source: &str) -> Box<DuplicateSubcircuitPortBindingError> {
        let netlist = Netlist::parse(source).expect("duplicate-formal deck parses");
        let error = flatten_netlist(&netlist).expect_err("conflicting invocation must fail");
        let ParseError::DuplicateSubcircuitPortBinding(error) = cause(error) else {
            panic!("expected typed duplicate subcircuit-port binding error");
        };
        error
    }

    #[test]
    fn undefined_subcircuit_is_a_typed_hierarchy_error() {
        let netlist = Netlist::parse(
            "undefined subcircuit\n\
             X1 in 0 missing\n\
             .end\n",
        )
        .expect("the X-line is syntactically valid");
        let error = flatten_netlist(&netlist).expect_err("MISSING is undefined");
        let ParseError::UndefinedSubcircuit(error) = cause(error) else {
            panic!("expected typed undefined-subcircuit error");
        };
        assert_eq!(error.subcircuit_name, "missing");
        assert_eq!(error.canonical_subcircuit_name, "MISSING");
        assert_eq!(error.instance_name, "X1");
        assert_eq!(error.canonical_instance_name, "X1");
        assert_eq!(error.qualified_instance_name, "X1");
    }

    #[test]
    fn unselected_veriloga_imports_defer_binding_only_for_the_current_deck() {
        let mut flattener = Flattener::new(&[]);
        for (include, deferred) in [
            (".va source.va", cfg!(feature = "veriloga")),
            (".va source.va module=Selected", false),
            (".va source.va alias", cfg!(feature = "veriloga")),
            ("", false),
        ] {
            let netlist = Netlist::parse(&format!(
                "external discovery\n{include}\nX1 a 0 Missing\nD1 a 0 MissingDiode\n.end\n"
            ))
            .unwrap();
            let result = flattener.flatten(&netlist);
            if deferred {
                assert_eq!(result.unwrap().len(), 2);
            } else {
                assert!(matches!(
                    result.map_err(cause),
                    Err(ParseError::UndefinedSubcircuit(_))
                ));
            }
        }
    }

    /// TI's power MOSFET files write a subcircuit's parameters with no '=':
    /// `.PARAM pwidthP 5.878`, then `.PARAM pwidth {pwidthP*1e6}`.
    #[test]
    fn subcircuit_body_parameters_with_no_equals_survive_flattening() {
        let netlist = Netlist::parse(
            "subcircuit parameters with no equals\n\
             .subckt CELL a b\n\
             .PARAM  widthP  5.878\n\
             .PARAM  width   {widthP*2}\n\
             L1 a n1 {widthP}\n\
             L2 n1 b {width}\n\
             .ends\n\
             X1 in 0 CELL\n\
             .end\n",
        )
        .expect("parameters with no equals parse");
        let flattened = flatten_netlist(&netlist).expect("the subcircuit flattens");
        for (name, expected) in [("X1.L1", 5.878f64), ("X1.L2", 11.756f64)] {
            assert!(
                flattened.iter().any(|element| {
                    element.name.eq_ignore_ascii_case(name)
                        && matches!(&element.kind, ElementKind::Inductor { value, .. }
                            if (value - expected).abs() <= 1e-12 * expected)
                }),
                "{name} = {expected}: {flattened:?}"
            );
        }
    }

    #[test]
    fn subcircuit_body_parameter_assignment_spacing_survives_flattening() {
        let netlist = Netlist::parse(
            "subcircuit parameter assignment spacing\n\
             .subckt CELL a b\n\
             .param A=1 B =2 C= 3 D = 4\n\
             L1 a n1 A\n\
             L2 n1 n2 B\n\
             L3 n2 n3 C\n\
             L4 n3 b D\n\
             .ends\n\
             X1 in 0 CELL\n\
             .end\n",
        )
        .expect("all assignment spacings parse");
        let cell = netlist
            .subcircuits
            .iter()
            .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case("CELL"))
            .expect("CELL definition retained");
        for (name, expected) in [("A", 1.0f64), ("B", 2.0f64), ("C", 3.0f64), ("D", 4.0f64)] {
            assert!(cell.body.cards().flat_map(|cards| &cards.params).any(
                |(actual_name, actual_value)| {
                    actual_name.eq_ignore_ascii_case(name)
                        && actual_value.to_bits() == expected.to_bits()
                }
            ));
        }

        let flattened = flatten_netlist(&netlist).expect("parameterized inductors flatten");
        for (name, expected) in [
            ("X1.L1", 1.0f64),
            ("X1.L2", 2.0f64),
            ("X1.L3", 3.0f64),
            ("X1.L4", 4.0f64),
        ] {
            assert!(flattened.iter().any(|element| {
                element.name.eq_ignore_ascii_case(name)
                    && matches!(&element.kind, ElementKind::Inductor {
                        value,
                        value_expr: None,
                        ..
                    } if value.to_bits() == expected.to_bits())
            }));
        }
    }

    #[test]
    fn repeated_formals_are_legal_when_effective_actual_nodes_match() {
        let netlist = Netlist::parse(
            "compatible duplicate formals\n\
             .SUBCKT DUP a b A g G\n\
             R1 a b 1\n\
             .ENDS\n\
             X1 Input Out input 0 GND DUP\n\
             .END\n",
        )
        .expect("parser must not reject duplicate formal ports");
        let duplicate = netlist
            .subcircuits
            .iter()
            .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case("DUP"))
            .expect("duplicate-port definition retained");
        assert_eq!(duplicate.ports, ["A", "B", "A", "G", "G"]);

        let flattened = flatten_netlist(&netlist)
            .expect("case-equivalent and ground-equivalent bindings are legal");
        let resistor = flattened
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("X1.R1"))
            .expect("subcircuit resistor expands");
        assert!(resistor.nodes[0].eq_ignore_ascii_case("Input"));
        assert!(resistor.nodes[1].eq_ignore_ascii_case("Out"));
    }

    #[test]
    fn repeated_formals_compare_nodes_after_parent_hierarchy_remapping() {
        let netlist = Netlist::parse(
            "parent-remapped duplicate formals\n\
             .SUBCKT OUTER p q\n\
             XINNER p q P DUP\n\
             .ENDS\n\
             .SUBCKT DUP a b A\n\
             R1 a b 1\n\
             .ENDS\n\
             XTOP N1 N2 OUTER\n\
             .END\n",
        )
        .expect("nested duplicate-formal deck parses");

        let flattened =
            flatten_netlist(&netlist).expect("parent-remapped identical nodes are legal");
        let resistor = flattened
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("XTOP.XINNER.R1"))
            .expect("nested resistor expands");
        assert!(resistor.nodes[0].eq_ignore_ascii_case("N1"));
        assert!(resistor.nodes[1].eq_ignore_ascii_case("N2"));
    }

    #[test]
    fn third_repeated_formal_reports_first_binding_and_deterministic_conflict() {
        let error = duplicate_binding_error(
            "third duplicate conflict\n\
             .SUBCKT DUP a A a\n\
             R1 a 0 1\n\
             .ENDS\n\
             X1 SAME same DIFFERENT DUP\n\
             .END\n",
        );

        assert_eq!(error.subcircuit_name, "DUP");
        assert_eq!(error.canonical_subcircuit_name, "DUP");
        assert_eq!(error.instance_name, "X1");
        assert_eq!(error.canonical_instance_name, "X1");
        assert_eq!(error.qualified_instance_name, "X1");
        assert_eq!(error.formal_port, "A");
        assert_eq!(error.first_position, 1);
        assert_eq!(error.conflicting_position, 3);
        assert_eq!(error.first_actual_node, "SAME");
        assert_eq!(error.conflicting_actual_node, "DIFFERENT");
    }

    #[test]
    fn duplicate_binding_validation_precedes_connection_count_validation() {
        let error = duplicate_binding_error(
            "duplicate binding before arity\n\
             .SUBCKT DUP a A\n\
             R1 a 0 1\n\
             .ENDS\n\
             X1 FIRST SECOND EXTRA DUP\n\
             .END\n",
        );
        assert_eq!(error.first_position, 1);
        assert_eq!(error.conflicting_position, 2);
        assert_eq!(error.first_actual_node, "FIRST");
        assert_eq!(error.conflicting_actual_node, "SECOND");
    }

    /// Each instance the deck reaches with too few or too many nodes is
    /// named at its line, in the words an expansion refuses it in.
    #[test]
    fn connection_counts_are_refused_at_each_instances_line() {
        let netlist = Netlist::parse(
            "connections\n\
             .subckt amp in out vdd\nR1 in out 1k\nR2 vdd out 1k\n.ends\n\
             .subckt pair a b\nXA a b amp\nXB a b 0 amp\n.ends\n\
             .subckt unused a b\nXC a amp\n.ends\n\
             X1 a b amp\nX2 a b pair\nX3 a b c d amp\nX4 a missing\n.end\n",
        )
        .expect("the deck reads");
        let refusals = netlist.connection_count_refusals();
        let lines = refusals.iter().map(|(at, _)| at.line).collect::<Vec<_>>();
        assert_eq!(lines, [7, 13, 15]);
        let refused = flatten_netlist(&netlist).expect_err("the expansion refuses it");
        assert!(
            refused.to_string().ends_with(&refusals[1].1),
            "{refused} says {:?}",
            refusals[1].1
        );
    }

    #[test]
    fn duplicate_binding_validation_precedes_recursion_validation() {
        let error = duplicate_binding_error(
            "duplicate binding before recursion\n\
             .SUBCKT REC a A\n\
             XSELF a internal REC\n\
             .ENDS\n\
             XTOP TOP top REC\n\
             .END\n",
        );
        assert_eq!(error.instance_name, "XSELF");
        assert_eq!(error.qualified_instance_name, "XTOP.XSELF");
        assert_eq!(error.first_actual_node, "TOP");
        assert_eq!(error.conflicting_actual_node, "XTOP.INTERNAL");
    }

    #[test]
    fn global_formal_ports_require_the_same_effective_node_name() {
        let explicit = Netlist::parse(
            "explicit global binding\n\
             .GLOBAL VDD\n\
             .SUBCKT cell VDD p\n\
             R1 VDD p 1\n\
             .ENDS\n\
             X1 OTHER out cell\n\
             .END\n",
        )
        .expect("explicit-global fixture parses");
        let error = flatten_netlist(&explicit).expect_err("global binding mismatch must fail");
        let ParseError::GlobalSubcircuitPortBinding(error) = cause(error) else {
            panic!("expected typed global subcircuit-port binding error");
        };
        assert_eq!(error.subcircuit_name, "cell");
        assert_eq!(error.canonical_subcircuit_name, "CELL");
        assert_eq!(error.instance_name, "X1");
        assert_eq!(error.canonical_instance_name, "X1");
        assert_eq!(error.formal_port, "VDD");
        assert_eq!(error.position, 1);
        assert_eq!(error.actual_node, "OTHER");

        let implicit = Netlist::parse(
            "implicit global binding\n\
             .SUBCKT CELL $G_SHARED p\n\
             R1 $G_SHARED p 1\n\
             .ENDS\n\
             X1 local out CELL\n\
             .END\n",
        )
        .expect("implicit-global fixture parses");
        assert!(matches!(
            flatten_netlist(&implicit).map_err(cause),
            Err(ParseError::GlobalSubcircuitPortBinding(_))
        ));

        let valid_explicit = Netlist::parse(
            "valid explicit global binding\n\
             .GLOBAL VDD\n\
             .SUBCKT CELL VDD p\n\
             R1 VDD p 1\n\
             .ENDS\n\
             X1 vdd out CELL\n\
             .END\n",
        )
        .expect("valid explicit-global fixture parses");
        flatten_netlist(&valid_explicit).expect("case-equivalent explicit global binding is legal");

        let valid_implicit = Netlist::parse(
            "valid implicit global binding\n\
             .SUBCKT CELL $G_SHARED p\n\
             R1 $G_SHARED p 1\n\
             .ENDS\n\
             X1 $g_shared out CELL\n\
             .END\n",
        )
        .expect("valid implicit-global fixture parses");
        flatten_netlist(&valid_implicit).expect("case-equivalent $G binding is legal");
    }

    #[test]
    fn later_duplicate_global_conflict_precedes_global_name_error() {
        let netlist = Netlist::parse(
            "duplicate global precedence\n\
             .GLOBAL VDD\n\
             .SUBCKT CELL VDD vdd\n\
             R1 VDD 0 1\n\
             .ENDS\n\
             X1 VDD OTHER CELL\n\
             .END\n",
        )
        .expect("duplicate-global fixture parses");
        assert!(matches!(
            flatten_netlist(&netlist).map_err(cause),
            Err(ParseError::DuplicateSubcircuitPortBinding(_))
        ));
    }

    #[test]
    fn xyce_duplicate_formal_oracle_decks_report_exact_conflicts() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/xyce/Netlists/Message/Subcircuit");
        for (
            file_name,
            subcircuit_name,
            instance_name,
            formal_port,
            first_position,
            conflicting_position,
            first_actual,
            conflicting_actual,
        ) in [
            (
                "subckt_a2_dup_error.cir",
                "INV1",
                "Xinv1",
                "GND",
                4,
                8,
                "0",
                "VDD",
            ),
            (
                "subckt_j1_dup_error.cir",
                "ONEBIT",
                "X1",
                "6",
                6,
                8,
                "99",
                "1",
            ),
        ] {
            let netlist =
                Netlist::parse_file(&root.join(file_name)).expect("oracle deck must parse");
            let error =
                flatten_netlist(&netlist).expect_err("oracle invocation conflict must fail");
            let ParseError::DuplicateSubcircuitPortBinding(error) = cause(error) else {
                panic!("{file_name}: expected typed duplicate binding error");
            };
            assert_eq!(error.subcircuit_name, subcircuit_name, "{file_name}");
            assert_eq!(
                error.canonical_subcircuit_name, subcircuit_name,
                "{file_name}"
            );
            assert_eq!(error.instance_name, instance_name, "{file_name}");
            assert_eq!(
                error.canonical_instance_name,
                instance_name.to_ascii_uppercase(),
                "{file_name}"
            );
            assert_eq!(error.qualified_instance_name, instance_name, "{file_name}");
            assert_eq!(error.formal_port, formal_port, "{file_name}");
            assert_eq!(error.first_position, first_position, "{file_name}");
            assert_eq!(
                error.conflicting_position, conflicting_position,
                "{file_name}"
            );
            assert_eq!(error.first_actual_node, first_actual, "{file_name}");
            assert_eq!(
                error.conflicting_actual_node, conflicting_actual,
                "{file_name}"
            );
            assert!(
                error.to_string().contains(&format!(
                    "Duplicate nodes in .subckt {subcircuit_name} point to different nodes in X line invocation"
                ))
            );
            assert!(error.to_string().contains(&format!(
                "Error invoking subcircuit {subcircuit_name} instance {}",
                instance_name.to_ascii_uppercase()
            )));
        }
    }

    #[test]
    fn xyce_bug784_duplicate_formal_deck_reports_invocation_conflict() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/xyce/Netlists/Certification_Tests/BUG_784/bug_784.cir");
        let netlist = Netlist::parse_file(&path)
            .expect("BUG784 duplicate formal definition remains parser-legal");
        let subcircuit = netlist
            .subcircuits
            .iter()
            .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case("SUBA"))
            .expect("SUBA definition retained");
        assert_eq!(subcircuit.ports, ["B", "B"]);

        let error = flatten_netlist(&netlist).expect_err("BUG784 invocation must fail");
        let ParseError::DuplicateSubcircuitPortBinding(error) = cause(error) else {
            panic!("BUG784 must expose the typed duplicate binding error");
        };
        assert_eq!(error.subcircuit_name, "suba");
        assert_eq!(error.canonical_subcircuit_name, "SUBA");
        assert_eq!(error.instance_name, "X1");
        assert_eq!(error.canonical_instance_name, "X1");
        assert_eq!(error.formal_port, "B");
        assert_eq!(error.first_position, 1);
        assert_eq!(error.conflicting_position, 2);
        assert_eq!(error.first_actual_node, "1");
        assert_eq!(error.conflicting_actual_node, "2");
        assert!(error.to_string().contains(".subckt SUBA"));
        assert!(
            error
                .to_string()
                .contains("Error invoking subcircuit SUBA instance X1")
        );
    }

    #[test]
    fn xyce_dollar_g_nodes_remain_global_across_subcircuits() {
        let netlist = Netlist::parse(
            "implicit global node\n\
             X1 a CELL\n\
             X2 b CELL\n\
             .subckt CELL p\n\
             C1 p $G_SHARED 1p\n\
             .ends\n\
             .end\n",
        )
        .expect("deck parses");

        let flattened = flatten_netlist_with_models(&netlist).expect("netlist flattens");
        let global_attachments = flattened
            .elements
            .iter()
            .filter(|element| {
                element
                    .nodes
                    .iter()
                    .any(|node| node.eq_ignore_ascii_case("$G_SHARED"))
            })
            .count();
        assert_eq!(global_attachments, 2);
        assert!(flattened.elements.iter().all(|element| {
            element
                .nodes
                .iter()
                .all(|node| !node.to_ascii_uppercase().contains(".$G_SHARED"))
        }));
    }

    #[test]
    fn sibling_subcircuit_instance_overrides_do_not_consume_shared_defaults() {
        let netlist = Netlist::parse(
            "independent subcircuit parameter scopes\n\
             XTOP in 0 OUTER\n\
             .subckt OUTER a b\n\
             X1 a mid CELL bogus=2 rvalue=1\n\
             X2 mid b CELL bogus=3\n\
             .ends\n\
             .subckt CELL a b\n\
             .param rvalue=10 bogus=1\n\
             R1 a b {rvalue}\n\
             .ends\n\
             V1 in 0 1\n\
             .end\n",
        )
        .expect("deck parses");

        let flattened = flatten_netlist_with_models(&netlist).expect("netlist flattens");
        let mut resistances = flattened
            .elements
            .iter()
            .filter_map(|element| match element.kind {
                ElementKind::Resistor { value, .. } => Some(value),
                _ => None,
            })
            .collect::<Vec<_>>();
        resistances.sort_by(f64::total_cmp);
        assert_eq!(resistances, vec![1.0, 10.0]);
    }

    #[test]
    fn unresolved_subcircuit_values_preserve_typed_parameter_identity() {
        let netlist = Netlist::parse(
            "typed undefined subcircuit parameter\n\
             X1 out 0 CELL\n\
             V1 out 0 1\n\
             .subckt CELL p n\n\
             R1 p n {missing_value}\n\
             .ends\n\
             .end\n",
        )
        .expect("deck parses before hierarchical parameter resolution");

        assert!(matches!(
            flatten_netlist_with_models(&netlist).map_err(cause),
            Err(ParseError::UndefinedParameter(name))
                if name.eq_ignore_ascii_case("missing_value")
        ));
    }

    #[test]
    fn unresolved_subcircuit_param_preserves_definition_and_dependency_identity() {
        let netlist = Netlist::parse_with_options(
            "typed unresolved local parameter\n\
             X1 d g 0 0 MYMOS w=0.4u l=3.57u\n\
             V1 d 0 1.8\n\
             V2 g 0 0\n\
             .subckt MYMOS 1 2 3 4 w=0 l=0\n\
             .param foo = '(meh != 1)'\n\
             R1 1 3 1k\n\
             .ends MYMOS\n\
             .end\n",
            super::super::parser::NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("top-level parsing retains the unresolved local expression");
        assert_eq!(
            netlist.subcircuits[0]
                .body
                .cards()
                .flat_map(|cards| &cards.expr_params)
                .collect::<Vec<_>>(),
            [&("FOO".to_string(), "(meh != 1)".to_string())]
        );

        let error = flatten_netlist_with_models(&netlist)
            .expect_err("every retained local parameter must resolve before expansion");
        let ParseError::UnresolvedSubcircuitParameter(error) = error.cause() else {
            panic!("expected typed unresolved subcircuit-parameter error, got {error:?}");
        };
        assert_eq!(error.subcircuit_name, "MYMOS");
        assert_eq!(error.canonical_subcircuit_name, "MYMOS");
        assert_eq!(error.instance_name, "X1");
        assert_eq!(error.canonical_instance_name, "X1");
        assert_eq!(error.qualified_instance_name, "X1");
        assert_eq!(error.parameter_name, "FOO");
        assert_eq!(error.canonical_parameter_name, "FOO");
        assert_eq!(error.expression, "(meh != 1)");
        assert_eq!(error.missing_dependency.as_deref(), Some("MEH"));
        assert!(error.reason.contains("Undefined parameter: MEH"));
        assert!(
            error
                .to_string()
                .contains("Unable to resolve parameter FOO found in .PARAM statement")
        );
    }

    #[test]
    fn runtime_subcircuit_param_does_not_mask_an_undefined_dependency() {
        let parse = |definition: &str| {
            Netlist::parse_with_options(
                &format!(
                    "runtime local parameter\n\
                     X1 in out CELL\n\
                     V1 in 0 1\n\
                     .subckt CELL in out\n\
                     .param foo = '{definition}'\n\
                     R1 in out 1k\n\
                     .ends CELL\n\
                     .end\n"
                ),
                super::super::parser::NetlistParseOptions {
                    expression_dialect: ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("runtime local parameter parses")
        };

        let error = flatten_netlist_with_models(&parse("TIME + MEH"))
            .expect_err("runtime quantity must not mask an undefined parameter");
        let ParseError::UnresolvedSubcircuitParameter(error) = error.cause() else {
            panic!("expected typed unresolved subcircuit-parameter error, got {error:?}");
        };
        assert_eq!(error.canonical_parameter_name, "FOO");
        assert_eq!(error.missing_dependency.as_deref(), Some("MEH"));

        flatten_netlist_with_models(&parse("TIME + 1"))
            .expect("a fully bound runtime parameter remains deferred");

        let error = flatten_netlist_with_models(&parse("BOGUS(TIME)"))
            .expect_err("an unknown function must not be retained as a runtime expression");
        let ParseError::UnresolvedSubcircuitParameter(error) = error.cause() else {
            panic!("expected typed unresolved subcircuit-parameter error, got {error:?}");
        };
        assert_eq!(error.canonical_parameter_name, "FOO");
        assert!(error.missing_dependency.is_none());
        assert!(error.reason.contains("Unknown function"));
    }

    #[test]
    fn runtime_instance_param_does_not_mask_invalid_dependencies_or_functions() {
        let parse = |expression: &str| {
            Netlist::parse_with_options(
                &format!(
                    "runtime instance parameter\n\
                     X1 in out CELL p='{expression}'\n\
                     V1 in 0 1\n\
                     .subckt CELL in out p=0\n\
                     R1 in out 1k\n\
                     .ends CELL\n\
                     .end\n"
                ),
                super::super::parser::NetlistParseOptions {
                    expression_dialect: ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("runtime instance parameter parses")
        };

        let missing = flatten_netlist_with_models(&parse("TIME + MEH"))
            .expect_err("runtime quantity must not mask an undefined instance dependency");
        assert!(
            matches!(cause(missing), ParseError::UndefinedParameter(ref name) if name == "MEH")
        );

        flatten_netlist_with_models(&parse("TIME + 1"))
            .expect("a fully bound runtime instance parameter remains deferred");

        let unknown = flatten_netlist_with_models(&parse("BOGUS(TIME)"))
            .expect_err("an unknown instance function must not be retained at runtime");
        assert!(
            matches!(cause(unknown), ParseError::InvalidValue(ref reason) if reason.contains("Unknown function"))
        );
    }

    #[test]
    fn deferred_subcircuit_parameter_resolution_is_cooperatively_abortable() {
        let netlist = Netlist::parse_with_options(
            "abort deferred local parameter\n\
             X1 in out CELL\n\
             V1 in 0 1\n\
             .subckt CELL in out\n\
             .param foo='TIME + 1'\n\
             R1 in out 1k\n\
             .ends CELL\n\
             .end\n",
            super::super::parser::NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("abortable runtime parameter deck parses");
        let abort = CountingAbort::new(4);
        let error = InstanceScope::new(
            &netlist.subcircuits[0],
            netlist.subcircuits[0].only_cards(),
            InstanceLine {
                name: "X1",
                path: "X1",
                params: &[],
                card: None,
            },
            &netlist.params,
            &RandomState::default(),
            &abort,
        )
        .and_then(InstanceScope::finish)
        .expect_err("deferred local-parameter resolution must poll cancellation");
        assert!(matches!(error, ParseWithAbortError::Aborted));
        assert!(abort.count() >= 5);
    }

    #[test]
    fn public_abort_api_polls_inside_body_and_instance_parameter_worklists() {
        fn completed_abort_checks(netlist: &Netlist) -> usize {
            let counter = CountingAbort::new(usize::MAX);
            flatten_netlist_with_models_with_abort(netlist, &counter)
                .expect("non-cancelling count run flattens");
            counter.count()
        }

        fn parse(source: &str) -> Netlist {
            Netlist::parse_with_options(
                source,
                super::super::parser::NetlistParseOptions {
                    expression_dialect: ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("abort worklist fixture parses")
        }

        let baseline = parse(
            "abort worklist baseline\n\
             X1 in out CELL\n\
             V1 in 0 1\n\
             .subckt CELL in out\n\
             R1 in out 1k\n\
             .ends CELL\n\
             .end\n",
        );
        let baseline_checks = completed_abort_checks(&baseline);

        let mut body_source =
            String::from("abort body worklist\nX1 in out CELL\nV1 in 0 1\n.subckt CELL in out\n");
        for index in 0..256 {
            body_source.push_str(&format!(".param p{index}='TIME+{index}'\n"));
        }
        body_source.push_str("R1 in out 1k\n.ends CELL\n.end\n");
        let body = parse(&body_source);
        let error =
            flatten_netlist_with_models_with_abort(&body, &CountingAbort::new(baseline_checks))
                .expect_err("body-expression worklist must add observable abort polls");
        assert!(matches!(error, ParseWithAbortError::Aborted));

        let formals = (0..256)
            .map(|index| format!(" p{index}=0"))
            .collect::<String>();
        let overrides = (0..256)
            .map(|index| format!(" p{index}='TIME+{index}'"))
            .collect::<String>();
        let instance_baseline = parse(&format!(
            "abort instance baseline\nX1 in out CELL\nV1 in 0 1\n.subckt CELL in out{formals}\nR1 in out 1k\n.ends CELL\n.end\n"
        ));
        let instance_baseline_checks = completed_abort_checks(&instance_baseline);
        let instance = parse(&format!(
            "abort instance worklist\nX1 in out CELL{overrides}\nV1 in 0 1\n.subckt CELL in out{formals}\nR1 in out 1k\n.ends CELL\n.end\n"
        ));
        let error = flatten_netlist_with_models_with_abort(
            &instance,
            &CountingAbort::new(instance_baseline_checks),
        )
        .expect_err("instance-expression worklist must add observable abort polls");
        assert!(matches!(error, ParseWithAbortError::Aborted));
    }

    #[test]
    fn behavioral_voltage_probe_remaps_subcircuit_port_case_insensitively() {
        let netlist = Netlist::parse(
            "\
behavioral port remap
X1 5 ABM_SUB
.SUBCKT ABM_SUB IN_1
E1 out 0 VALUE={V(in_1)}
R1 out 0 1k
.ENDS
.END
",
        )
        .expect("deck parses");

        let flattened = flatten_netlist_with_models(&netlist).expect("netlist flattens");
        let expression = flattened
            .elements
            .iter()
            .find_map(|element| match &element.kind {
                ElementKind::BehavioralVoltage { expression, .. }
                    if element.name.eq_ignore_ascii_case("X1.E1") =>
                {
                    Some(expression.as_str())
                }
                _ => None,
            })
            .expect("flattened behavioral source exists");

        assert!(
            expression.contains("V(5)"),
            "subcircuit port probe should map to instance connection, got {expression}"
        );
        assert!(
            !expression.to_ascii_lowercase().contains("x1.in_1"),
            "subcircuit port probe must not be prefixed as an internal node: {expression}"
        );
    }

    #[test]
    fn top_level_dynamic_capacitor_value_expression_is_preserved() {
        let netlist = Netlist::parse(
            "top-level solution-dependent capacitor\n\
             VCTRL ctrl 0 2.0\n\
             C1 out 0 C={1p+V(ctrl)}\n\
             .end\n",
        )
        .expect("top-level dynamic capacitor deck parses");

        let flattened = flatten_netlist_with_models(&netlist)
            .expect("top-level dynamic capacitor deck flattens");
        let (value, value_expr) = flattened
            .elements
            .iter()
            .find_map(|element| match &element.kind {
                ElementKind::Capacitor {
                    value, value_expr, ..
                } if element.name.eq_ignore_ascii_case("C1") => Some((*value, value_expr)),
                _ => None,
            })
            .expect("flattened top-level capacitor exists");

        assert!(
            value.is_nan(),
            "runtime-dependent capacitor values stay unresolved until runtime"
        );
        let expression = value_expr
            .as_deref()
            .expect("runtime-dependent capacitor expression is preserved");
        assert!(
            expression.to_ascii_lowercase().contains("v(ctrl)"),
            "top-level capacitor probe should remain addressable, got {expression}"
        );
    }

    #[test]
    fn subckt_dynamic_capacitor_value_expression_remaps_voltage_probe() {
        let netlist = Netlist::parse(
            "subckt solution dependent capacitor\n\
             X1 out 0 soldepcap\n\
             .subckt soldepcap p n\n\
             Vcontrol cntl n 2.0\n\
             C1 p n C={1p+V(cntl)}\n\
             .ends\n\
             .end\n",
        )
        .expect("solution-dependent capacitor subcircuit parses");

        let flattened = flatten_netlist_with_models(&netlist)
            .expect("solution-dependent capacitor subcircuit flattens");
        let (value, value_expr) = flattened
            .elements
            .iter()
            .find_map(|element| match &element.kind {
                ElementKind::Capacitor {
                    value, value_expr, ..
                } if element.name.eq_ignore_ascii_case("X1.C1") => Some((*value, value_expr)),
                _ => None,
            })
            .expect("flattened subcircuit capacitor exists");

        assert!(
            value.is_nan(),
            "runtime-dependent capacitor values stay unresolved until runtime"
        );
        let expression = value_expr
            .as_deref()
            .expect("runtime-dependent capacitor expression is preserved");
        assert!(
            expression.to_ascii_lowercase().contains("v(x1.cntl)"),
            "subcircuit-local capacitor probe should follow flattened hierarchy, got {expression}"
        );
    }

    #[test]
    fn subcircuit_nodeset_uses_instance_parameter_scope_and_remaps_internal_node() {
        let scoped = Netlist::parse(
            "\
scoped nodeset
X_X1 in out NODESET_Subckt params: vmid=0.5
.SUBCKT NODESET_Subckt in out params: vmid=5.0
R1 in mid 10
C1 mid out 1u
.NODESET V(mid)={vmid}
.ENDS
.END
",
        )
        .expect("scoped NODESET deck parses");
        let subcircuit = scoped
            .subcircuits
            .iter()
            .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case("NODESET_Subckt"))
            .expect("subcircuit exists");
        assert_eq!(subcircuit.only_cards().node_sets.len(), 1);
        assert!(
            subcircuit.only_cards().node_sets[0]
                .node
                .eq_ignore_ascii_case("mid")
        );
        assert!(
            subcircuit.only_cards().node_sets[0].voltage_expr.is_some(),
            "subcircuit-scoped NODESET must remain deferred for instance overrides"
        );

        let flattened = flatten_netlist_with_models(&scoped).expect("scoped NODESET flattens");
        assert_eq!(flattened.scoped_node_sets.len(), 1);
        assert!(
            flattened.scoped_node_sets[0]
                .node
                .eq_ignore_ascii_case("X_X1.mid")
        );
        assert_eq!(
            flattened.scoped_node_sets[0].voltage.to_bits(),
            0.5f64.to_bits()
        );
        assert!(flattened.scoped_node_sets[0].voltage_expr.is_none());

        let explicit = Netlist::parse(
            "\
explicit hierarchical nodeset
X_X1 in out NODESET_Subckt
.SUBCKT NODESET_Subckt in out
R1 in mid 10
C1 mid out 1u
.ENDS
.NODESET V(X_X1:mid)=0.5
.END
",
        )
        .expect("explicit hierarchical NODESET deck parses");
        assert_eq!(explicit.node_sets.len(), 1);
        assert!(explicit.node_sets[0].node.eq_ignore_ascii_case("X_X1:mid"));
        assert_eq!(explicit.node_sets[0].voltage.to_bits(), 0.5f64.to_bits());
        assert!(explicit.node_sets[0].voltage_expr.is_none());
        assert!(
            flatten_netlist_with_models(&explicit)
                .expect("explicit NODESET deck flattens")
                .scoped_node_sets
                .is_empty()
        );
    }

    #[test]
    fn nested_abort_is_distinct_and_the_same_flattener_retries_cleanly() {
        let mut source = String::from("abortable hierarchy\nXTOP 1 0 S0\n");
        for depth in 0..8 {
            source.push_str(&format!(
                ".SUBCKT S{depth} a b\nX{depth} a b S{}\n.ENDS\n",
                depth + 1
            ));
        }
        source.push_str(".SUBCKT S8 a b\nR1 a b 1\n.ENDS\n.END\n");
        let netlist = Netlist::parse(&source).expect("nested abort deck parses");
        let mut flattener = Flattener::with_config(&netlist.subcircuits, FlattenerConfig::debug());
        flattener
            .flatten(&netlist)
            .expect("initial expansion succeeds");
        assert_eq!(flattener.instance_metadata().len(), 9);

        let error = flattener
            .flatten_with_abort(&netlist, &CountingAbort::new(4))
            .expect_err("nested expansion must observe cancellation");
        assert!(matches!(error, ParseWithAbortError::Aborted));
        assert!(flattener.instance_metadata().is_empty());

        let elements = flattener
            .flatten(&netlist)
            .expect("retry clears partial recursion state");
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].name, "XTOP.X0.X1.X2.X3.X4.X5.X6.X7.R1");
        assert_eq!(flattener.instance_metadata().len(), 9);
    }
}
