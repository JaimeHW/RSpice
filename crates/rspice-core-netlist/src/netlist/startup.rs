//! Semantic validation and typed diagnostics for `.IC`/`.NODESET` cards.
use crate::config::ExpressionDialect;

use super::{
    BodyCards, InitialCondition, InstanceBodies, Netlist, NodeSet, ParseDiagnostic, ParseError,
    ParseWithAbortError, StartupConstraintConflictError, StartupDiagnostic, StartupDiagnosticCode,
    StartupDirectiveConflictError, StartupDirectiveDisposition, StartupDirectiveEntry,
    StartupDirectiveKind, StartupDirectiveRecord, StartupDirectiveScope, SubcircuitDef,
    collect_output_node_namespace_from_elements_with_abort, ensure_parse_not_aborted,
    finish_non_aborting_parse, flatten_netlist_with_models_with_abort, poll_parse_abort,
    poll_parse_text,
};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Validate startup cards without cooperative cancellation.
pub fn validate_startup_directives(netlist: &mut Netlist) -> Result<(), ParseError> {
    finish_non_aborting_parse(validate_startup_directives_with_abort(netlist, &NoAbort))
}

/// Validate startup cards transactionally after hierarchy is available.
///
/// The public netlist is replaced only after the complete parse-stage and
/// startup-topology pass succeeds. Cancellation or a typed Xyce mode conflict
/// therefore leaves every record and effective numeric vector unchanged.
pub fn validate_startup_directives_with_abort(
    netlist: &mut Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    if netlist.startup_directives.is_empty() && !has_effective_startup_state(netlist, abort)? {
        // Parsed decks without .IC/.NODESET records have no startup semantics
        // to elaborate. Avoid cloning and recursively flattening the entire
        // hierarchy merely to remove diagnostics projected by an earlier
        // validation pass. Build the replacement transactionally so an abort
        // still leaves the caller's Netlist unchanged.
        let mut diagnostics = Vec::with_capacity(netlist.diagnostics.len());
        for (index, diagnostic) in netlist.diagnostics.iter().enumerate() {
            poll_parse_abort(abort, index)?;
            if !is_projected_startup_diagnostic(diagnostic) {
                diagnostics.push(diagnostic.clone());
            }
        }
        ensure_parse_not_aborted(abort)?;
        netlist.diagnostics = diagnostics;
        return Ok(());
    }
    let mut candidate = netlist.clone();
    validate_candidate(&mut candidate, abort)?;
    ensure_parse_not_aborted(abort)?;
    *netlist = candidate;
    Ok(())
}

fn has_effective_startup_state(
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<bool, ParseWithAbortError> {
    if !netlist.initial_conditions.is_empty() || !netlist.node_sets.is_empty() {
        return Ok(true);
    }
    let mut pending = netlist.subcircuits.iter().collect::<Vec<_>>();
    let mut visited = 0usize;
    while let Some(subcircuit) = pending.pop() {
        poll_parse_abort(abort, visited)?;
        visited = visited.saturating_add(1);
        if subcircuit
            .body
            .cards()
            .any(|cards| !cards.initial_conditions.is_empty() || !cards.node_sets.is_empty())
        {
            return Ok(true);
        }
        pending.extend(subcircuit.nested_subcircuits.iter());
    }
    Ok(false)
}

fn validate_candidate(
    netlist: &mut Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let unowned = extract_unowned_startup_state(netlist);
    remove_projected_diagnostics(netlist);
    reset_records(netlist, abort)?;
    discard_scoped_global_cards(netlist, abort)?;
    rebuild_effective_vectors(netlist, &unowned, abort)?;

    ensure_parse_not_aborted(abort)?;
    match flatten_netlist_with_models_with_abort(netlist, abort) {
        Ok(mut flattened) => {
            ensure_parse_not_aborted(abort)?;
            merge_qualified_expansions(
                netlist,
                &flattened.scoped_startup_directives,
                &flattened.scoped_startup_cards,
                abort,
            )?;
            validate_xyce_mode_conflict(netlist)?;
            let choices = flattened.instance_choices.take();
            let namespace = collect_output_node_namespace_from_elements_with_abort(
                &InstanceBodies::expanded(netlist, choices),
                &flattened.elements,
                abort,
            )?;
            let module_instances = BuildOwners::of(&flattened.elements);
            filter_unknown_entries(netlist, &namespace, &module_instances, abort)?;
            supersede_redefined_targets(
                netlist,
                &mut flattened.scoped_startup_directives,
                &flattened.scoped_startup_cards,
                abort,
            )?;
            validate_constraint_consistency(
                netlist,
                &flattened.scoped_startup_directives,
                &namespace,
                abort,
            )?;
            rebuild_effective_vectors(netlist, &unowned, abort)?;
        }
        Err(ParseWithAbortError::Aborted) => return Err(ParseWithAbortError::Aborted),
        Err(ParseWithAbortError::Parse(_)) => {
            // Preserve ordinary hierarchy/elaboration error precedence while
            // still enforcing conflicts between effective top-level cards.
            validate_xyce_mode_conflict(netlist)?;
        }
    }
    project_typed_diagnostics(netlist);
    ensure_parse_not_aborted(abort)
}

impl Netlist {
    /// Retain only the requested startup directive families in both their
    /// executable vectors and immutable sidecar records.
    pub fn retain_startup_kinds(&mut self, keep_ic: bool, keep_nodesets: bool) {
        if !keep_ic {
            self.initial_conditions.clear();
        }
        if !keep_nodesets {
            self.node_sets.clear();
        }
        self.startup_directives.retain(|record| match record.kind {
            StartupDirectiveKind::Ic => keep_ic,
            StartupDirectiveKind::NodeSet => keep_nodesets,
        });
        fn recurse(
            subcircuits: &mut [crate::netlist::SubcircuitDef],
            keep_ic: bool,
            keep_nodesets: bool,
        ) {
            for subcircuit in subcircuits {
                for cards in subcircuit.body.cards_mut() {
                    if !keep_ic {
                        cards.initial_conditions.clear();
                    }
                    if !keep_nodesets {
                        cards.node_sets.clear();
                    }
                }
                recurse(&mut subcircuit.nested_subcircuits, keep_ic, keep_nodesets);
            }
        }
        recurse(&mut self.subcircuits, keep_ic, keep_nodesets);
    }

    /// Physical startup cards retained as immutable semantic provenance.
    pub fn startup_directives(&self) -> &[StartupDirectiveRecord] {
        &self.startup_directives
    }

    /// Deterministic typed warning report for finalized startup cards.
    pub fn startup_diagnostics(&self) -> Vec<StartupDiagnostic> {
        let mut diagnostics = Vec::new();
        let mut undefined = [
            UndefinedAccumulator::default(),
            UndefinedAccumulator::default(),
        ];
        for record in &self.startup_directives {
            if record.entries.is_empty()
                && matches!(
                    record.disposition,
                    StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::EmptyDirective)
                )
            {
                diagnostics.push(StartupDiagnostic {
                    code: StartupDiagnosticCode::EmptyDirective,
                    stage: super::StartupDiagnosticStage::Parse,
                    kind: record.kind,
                    origins: vec![record.origin.clone()],
                    scopes: vec![record.scope.clone()],
                    canonical_nodes: Vec::new(),
                });
            }
            for entry in &record.entries {
                if let StartupDirectiveDisposition::Ignored(code) = entry.disposition {
                    match code {
                        StartupDiagnosticCode::ScopedGlobalNode => {
                            diagnostics.push(StartupDiagnostic {
                                code,
                                stage: code.stage(),
                                kind: record.kind,
                                origins: vec![record.origin.clone()],
                                scopes: vec![record.scope.clone()],
                                canonical_nodes: vec![entry.canonical_node.clone()],
                            });
                        }
                        StartupDiagnosticCode::UndefinedNode => {
                            let index = usize::from(record.kind == StartupDirectiveKind::NodeSet);
                            undefined[index].push(record, &entry.canonical_node);
                        }
                        StartupDiagnosticCode::EmptyDirective => {}
                    }
                }
            }
        }
        for (index, accumulator) in undefined.into_iter().enumerate() {
            if !accumulator.nodes.is_empty() {
                diagnostics.push(StartupDiagnostic {
                    code: StartupDiagnosticCode::UndefinedNode,
                    stage: super::StartupDiagnosticStage::StartupTopology,
                    kind: if index == 0 {
                        StartupDirectiveKind::Ic
                    } else {
                        StartupDirectiveKind::NodeSet
                    },
                    origins: accumulator.origins,
                    scopes: accumulator.scopes,
                    canonical_nodes: accumulator.nodes.into_iter().collect(),
                });
            }
        }
        diagnostics
    }
}

#[derive(Default)]
struct UndefinedAccumulator {
    origins: Vec<super::NetlistSourceLocation>,
    scopes: Vec<StartupDirectiveScope>,
    nodes: BTreeSet<String>,
}

impl UndefinedAccumulator {
    fn push(&mut self, record: &StartupDirectiveRecord, node: &str) {
        if !self.origins.contains(&record.origin) {
            self.origins.push(record.origin.clone());
        }
        if !self.scopes.contains(&record.scope) {
            self.scopes.push(record.scope.clone());
        }
        self.nodes.insert(node.to_string());
    }
}

fn reset_records(
    netlist: &mut Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let ground_policy = netlist.ground_policy();
    for (record_index, record) in netlist.startup_directives.iter_mut().enumerate() {
        poll_parse_abort(abort, record_index)?;
        if let StartupDirectiveScope::Subcircuit {
            qualified_instances,
            ..
        } = &mut record.scope
        {
            qualified_instances.clear();
        }
        for entry in &mut record.entries {
            poll_parse_text(abort, &entry.authored_node)?;
            entry.canonical_node = ground_policy
                .canonical_node(&entry.execution_node)
                .replace(':', ".")
                .to_ascii_uppercase();
            entry.canonical_reference = entry.execution_reference.as_ref().map(|reference| {
                ground_policy
                    .canonical_node(reference)
                    .replace(':', ".")
                    .to_ascii_uppercase()
            });
            entry.qualified_nodes.clear();
            entry.qualified_references.clear();
            entry.disposition = StartupDirectiveDisposition::Applied;
            if matches!(record.scope, StartupDirectiveScope::TopLevel) {
                entry.qualified_nodes.push(entry.canonical_node.clone());
                entry
                    .qualified_references
                    .push(entry.canonical_reference.clone());
            }
        }
        record.disposition = if record.entries.is_empty() {
            StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::EmptyDirective)
        } else {
            StartupDirectiveDisposition::Applied
        };
    }
    Ok(())
}

fn discard_scoped_global_cards(
    netlist: &mut Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    if netlist.params.expression_dialect() != ExpressionDialect::Xyce {
        return Ok(());
    }
    let explicit_globals = netlist
        .global_nodes
        .iter()
        .map(|node| node.to_ascii_uppercase())
        .collect::<BTreeSet<_>>();
    for (record_index, record) in netlist.startup_directives.iter_mut().enumerate() {
        poll_parse_abort(abort, record_index)?;
        if !matches!(record.scope, StartupDirectiveScope::Subcircuit { .. })
            || record.entries.is_empty()
        {
            continue;
        }
        let offending = record.entries.iter().any(|entry| {
            explicit_globals.contains(&entry.canonical_node)
                || entry.canonical_node.starts_with("$G")
        });
        if offending {
            record.disposition =
                StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::ScopedGlobalNode);
            // Only the actual global target(s) carry the warning code. Valid
            // siblings are discarded by the card disposition without being
            // falsely reported as global nodes.
            for entry in &mut record.entries {
                if explicit_globals.contains(&entry.canonical_node)
                    || entry.canonical_node.starts_with("$G")
                {
                    entry.disposition = StartupDirectiveDisposition::Ignored(
                        StartupDiagnosticCode::ScopedGlobalNode,
                    );
                }
            }
        }
    }
    Ok(())
}

fn validate_xyce_mode_conflict(netlist: &Netlist) -> Result<(), ParseWithAbortError> {
    if netlist.params.expression_dialect() != ExpressionDialect::Xyce {
        return Ok(());
    }
    let mut first_effective: Option<&StartupDirectiveRecord> = None;
    for record in &netlist.startup_directives {
        if !matches!(
            record.disposition,
            StartupDirectiveDisposition::Applied | StartupDirectiveDisposition::PartiallyApplied
        ) || record.entries.is_empty()
            || matches!(
                &record.scope,
                StartupDirectiveScope::Subcircuit {
                    qualified_instances,
                    ..
                } if qualified_instances.is_empty()
            )
        {
            continue;
        }
        let Some(first) = first_effective else {
            first_effective = Some(record);
            continue;
        };
        if first.kind != record.kind {
            return Err(ParseError::StartupDirectiveConflict(Box::new(
                StartupDirectiveConflictError {
                    first_kind: first.kind,
                    first: first.origin.clone(),
                    conflicting_kind: record.kind,
                    conflicting: record.origin.clone(),
                },
            ))
            .into());
        }
    }
    Ok(())
}

/// Add to each subcircuit's startup card the instances that have it and the
/// nodes it names there. `elaborated` holds the card of each such instance,
/// and `cards` which of the deck's cards each of those is.
fn merge_qualified_expansions(
    netlist: &mut Netlist,
    elaborated: &[StartupDirectiveRecord],
    cards: &[usize],
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, (expansion, &card)) in elaborated.iter().zip(cards).enumerate() {
        poll_parse_abort(abort, index)?;
        let source = &mut netlist.startup_directives[card];
        if let (
            StartupDirectiveScope::Subcircuit {
                qualified_instances,
                ..
            },
            StartupDirectiveScope::Subcircuit {
                qualified_instances: instances,
                ..
            },
        ) = (&mut source.scope, &expansion.scope)
        {
            qualified_instances.extend(instances.iter().cloned());
        }
        for (entry, expanded_entry) in source.entries.iter_mut().zip(&expansion.entries) {
            entry
                .qualified_nodes
                .extend(expanded_entry.qualified_nodes.iter().cloned());
            entry
                .qualified_references
                .extend(expanded_entry.qualified_references.iter().cloned());
        }
    }
    for (record_index, source) in netlist.startup_directives.iter_mut().enumerate() {
        poll_parse_abort(abort, record_index)?;
        let StartupDirectiveScope::Subcircuit {
            qualified_instances,
            ..
        } = &mut source.scope
        else {
            continue;
        };
        sort_dedup_case_insensitive(qualified_instances);
        for entry in &mut source.entries {
            sort_dedup_qualified_targets(
                &mut entry.qualified_nodes,
                &mut entry.qualified_references,
            );
        }
    }
    Ok(())
}

/// Instances hierarchy expansion leaves for the builder: an X card whose
/// master is a compiled (Verilog-A) module rather than a deck subcircuit.
/// The instances whose nodes only the built circuit knows: a compiled
/// module's internal nodes (`x1.x`), and a device's internal nodes, which
/// RSpice names `<device>.__<role>` (`Q1.__bint`) and a `.SAVEBIAS internal`
/// file writes.
struct BuildOwners {
    modules: HashSet<String>,
    devices: HashSet<String>,
}

impl BuildOwners {
    fn of(elements: &[super::Element]) -> Self {
        let mut owners = Self {
            modules: HashSet::new(),
            devices: HashSet::new(),
        };
        for element in elements {
            let name = canonical_symbol(&element.name);
            if matches!(element.kind, super::ElementKind::Subcircuit { .. }) {
                owners.modules.insert(name);
            } else {
                owners.devices.insert(name);
            }
        }
        owners
    }

    /// Whether `node` (canonical) is one of these instances' nodes.
    fn own(&self, node: &str) -> bool {
        node.rsplit_once('.').is_some_and(|(owner, role)| {
            self.modules.contains(owner) || role.starts_with("__") && self.devices.contains(owner)
        })
    }
}

/// The "ignored undefined node(s)" warnings parse time could not give: a
/// startup node kept as an internal node of a compiled-module instance or a
/// device (see [`startup_node_may_exist`]) that the built circuit, which has
/// compiled the module and built the device, does not have (`resolves` is
/// false), one warning per directive.
#[doc(hidden)]
pub fn unresolved_module_startup_warnings(
    netlist: &Netlist,
    elements: &[super::Element],
    resolves: impl Fn(&str) -> bool,
) -> Vec<String> {
    let module_instances = BuildOwners::of(elements);
    if module_instances.modules.is_empty() && module_instances.devices.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    for record in &netlist.startup_directives {
        if matches!(record.disposition, StartupDirectiveDisposition::Ignored(_)) {
            continue;
        }
        let mut undefined = record
            .entries
            .iter()
            .filter(|entry| !matches!(entry.disposition, StartupDirectiveDisposition::Ignored(_)))
            .flat_map(|entry| {
                entry
                    .qualified_nodes
                    .iter()
                    .chain(entry.qualified_references.iter().flatten())
            })
            .filter(|node| module_instances.own(&canonical_symbol(node)) && !resolves(node))
            .map(|node| canonical_symbol(node))
            .collect::<Vec<_>>();
        if undefined.is_empty() {
            continue;
        }
        sort_dedup_case_insensitive(&mut undefined);
        warnings.push(format!(
            "{} ignored undefined node(s): {}",
            record.kind.as_spice_directive(),
            undefined.join(", ")
        ));
    }
    warnings
}

/// Whether `node` is in the parsed namespace, or may be an internal node of a
/// compiled module instance. A Verilog-A module's internal nodes exist only
/// once it is compiled, and the output publishes them as `x1.x` (and accepts
/// `x1:x`), so a startup card naming one is resolved by the builder rather
/// than dropped here as undefined.
fn startup_node_may_exist(
    node: &str,
    namespace: &HashSet<String>,
    module_instances: &BuildOwners,
) -> bool {
    let canonical = canonical_symbol(node);
    namespace.contains(&canonical) || module_instances.own(&canonical)
}

fn filter_unknown_entries(
    netlist: &mut Netlist,
    namespace: &HashSet<String>,
    module_instances: &BuildOwners,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (record_index, record) in netlist.startup_directives.iter_mut().enumerate() {
        poll_parse_abort(abort, record_index)?;
        if matches!(record.disposition, StartupDirectiveDisposition::Ignored(_)) {
            continue;
        }
        let mut applied = 0usize;
        let mut ignored = 0usize;
        for entry in &mut record.entries {
            let exists = !entry.qualified_nodes.is_empty()
                && entry
                    .qualified_nodes
                    .iter()
                    .zip(entry.qualified_references.iter())
                    .any(|(node, reference)| {
                        startup_node_may_exist(node, namespace, module_instances)
                            && reference.as_ref().is_none_or(|reference| {
                                canonical_symbol(reference) == "0"
                                    || startup_node_may_exist(
                                        reference,
                                        namespace,
                                        module_instances,
                                    )
                            })
                    });
            if exists
                || entry.qualified_nodes.is_empty()
                    && matches!(record.scope, StartupDirectiveScope::Subcircuit { .. })
            {
                // A valid definition with no concrete instances has no
                // startup-topology target to reject.
                applied += 1;
            } else {
                entry.disposition =
                    StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::UndefinedNode);
                ignored += 1;
            }
        }
        record.disposition = match (applied, ignored) {
            (0, _) => StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::UndefinedNode),
            (_, 0) => StartupDirectiveDisposition::Applied,
            _ => StartupDirectiveDisposition::PartiallyApplied,
        };
    }
    Ok(())
}

/// Starting voltages that no card of the deck wrote: a caller added them to
/// what was parsed.
#[derive(Default)]
pub(super) struct UnownedEntries {
    initial_conditions: Vec<InitialCondition>,
    node_sets: Vec<NodeSet>,
}

/// One node a starting voltage is given, as its card names it.
pub(super) struct StartupTarget<'a> {
    pub(super) node: &'a str,
    pub(super) reference: Option<&'a str>,
    pub(super) voltage: Value,
    pub(super) expression: Option<&'a str>,
}

impl UnownedEntries {
    /// Those of `kind`, in the order added.
    pub(super) fn of(&self, kind: StartupDirectiveKind) -> impl Iterator<Item = StartupTarget<'_>> {
        let (initial_conditions, node_sets) = match kind {
            StartupDirectiveKind::Ic => (self.initial_conditions.as_slice(), &[] as &[NodeSet]),
            StartupDirectiveKind::NodeSet => (&[] as &[_], self.node_sets.as_slice()),
        };
        let initial_conditions = initial_conditions.iter().map(|entry| StartupTarget {
            node: &entry.node,
            reference: entry.reference.as_deref(),
            voltage: entry.voltage,
            expression: entry.voltage_expr.as_deref(),
        });
        initial_conditions.chain(node_sets.iter().map(|entry| StartupTarget {
            node: &entry.node,
            reference: entry.reference.as_deref(),
            voltage: entry.voltage,
            expression: entry.voltage_expr.as_deref(),
        }))
    }
}

struct UnownedStartupState {
    top_level: UnownedEntries,
    /// By the name the entries are filed under, a subcircuit's or that of one
    /// of its `.if` branches, in upper case.
    scoped: HashMap<String, UnownedEntries>,
}

/// Where each subcircuit is among those of the deck, by its name in upper
/// case.
struct DefinitionPlaces(HashMap<String, Vec<usize>>);

impl DefinitionPlaces {
    fn of(subcircuits: &[SubcircuitDef]) -> Self {
        let mut places = HashMap::<_, Vec<_>>::new();
        for (place, definition) in subcircuits.iter().enumerate() {
            let named = places.entry(definition.name.to_ascii_uppercase());
            named.or_default().push(place);
        }
        Self(places)
    }

    /// The cards of `subcircuits` filed under `scope`, a subcircuit's name or
    /// that of one of its `.if` branches: `<the name around it>@<line>`.
    fn cards_mut<'n>(
        &self,
        subcircuits: &'n mut [SubcircuitDef],
        scope: &str,
    ) -> Option<&'n mut BodyCards> {
        let name = scope.to_ascii_uppercase();
        let around = std::iter::successors(Some(name.as_str()), |name| {
            name.rsplit_once('@').map(|(around, _)| around)
        });
        let place = around
            .filter_map(|name| self.0.get(name))
            .flatten()
            .copied()
            .find(|&place| subcircuits[place].cards_filed_under_mut(scope).is_some())?;
        subcircuits[place].cards_filed_under_mut(scope)
    }
}

fn extract_unowned_startup_state(netlist: &Netlist) -> UnownedStartupState {
    let mut owned = OwnedEntries::default();
    for record in &netlist.startup_directives {
        if matches!(record.scope, StartupDirectiveScope::TopLevel) {
            owned.add(record);
        }
    }
    UnownedStartupState {
        top_level: owned.others(&netlist.initial_conditions, &netlist.node_sets),
        scoped: unowned_scoped_entries(&netlist.subcircuits, &netlist.startup_directives),
    }
}

/// The starting voltages in the bodies of `subcircuits` that none of `cards`
/// wrote, by the name they are filed under in upper case.
pub(super) fn unowned_scoped_entries(
    subcircuits: &[SubcircuitDef],
    cards: &[StartupDirectiveRecord],
) -> HashMap<String, UnownedEntries> {
    let filed = subcircuits
        .iter()
        .flat_map(SubcircuitDef::scoped_cards)
        .filter(|(_, cards)| !cards.initial_conditions.is_empty() || !cards.node_sets.is_empty())
        .collect::<Vec<_>>();
    if filed.is_empty() {
        return HashMap::new();
    }
    let mut owned = HashMap::<String, OwnedEntries>::new();
    for record in cards {
        if let StartupDirectiveScope::Subcircuit {
            qualified_definition,
            ..
        } = &record.scope
        {
            let owned = owned.entry(qualified_definition.to_ascii_uppercase());
            owned.or_default().add(record);
        }
    }
    let mut unowned = HashMap::<String, UnownedEntries>::new();
    for (scope, cards) in filed {
        let scope = scope.to_ascii_uppercase();
        let mut others = owned
            .entry(scope.clone())
            .or_default()
            .others(&cards.initial_conditions, &cards.node_sets);
        if !others.initial_conditions.is_empty() || !others.node_sets.is_empty() {
            let unowned = unowned.entry(scope).or_default();
            unowned
                .initial_conditions
                .append(&mut others.initial_conditions);
            unowned.node_sets.append(&mut others.node_sets);
        }
    }
    unowned
}

/// How many of the entries that set each pair of terminals the deck's cards
/// wrote.
#[derive(Default)]
struct OwnedEntries(HashMap<(StartupDirectiveKind, String, Option<String>), usize>);

impl OwnedEntries {
    fn add(&mut self, record: &StartupDirectiveRecord) {
        for entry in applied_entries(record) {
            let node = &entry.execution_node;
            let key = Self::key(record.kind, node, entry.execution_reference.as_deref());
            *self.0.entry(key).or_default() += 1;
        }
    }

    fn key(
        kind: StartupDirectiveKind,
        node: &str,
        reference: Option<&str>,
    ) -> (StartupDirectiveKind, String, Option<String>) {
        (
            kind,
            node.to_ascii_uppercase(),
            reference.map(str::to_ascii_uppercase),
        )
    }

    /// The entries left once each card has taken its own.
    fn others(
        &mut self,
        initial_conditions: &[InitialCondition],
        node_sets: &[NodeSet],
    ) -> UnownedEntries {
        let mut is_other = |kind, node: &str, reference: Option<&str>| {
            let owned = self.0.get_mut(&Self::key(kind, node, reference));
            match owned {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    false
                }
                _ => true,
            }
        };
        UnownedEntries {
            initial_conditions: initial_conditions
                .iter()
                .filter(|ic| is_other(StartupDirectiveKind::Ic, &ic.node, ic.reference.as_deref()))
                .cloned()
                .collect(),
            node_sets: node_sets
                .iter()
                .filter(|set| {
                    let reference = set.reference.as_deref();
                    is_other(StartupDirectiveKind::NodeSet, &set.node, reference)
                })
                .cloned()
                .collect(),
        }
    }
}

/// The entries of `record` the run reads.
pub(super) fn applied_entries(
    record: &StartupDirectiveRecord,
) -> impl Iterator<Item = &StartupDirectiveEntry> {
    let counts = !matches!(record.disposition, StartupDirectiveDisposition::Ignored(_));
    let entries = record.entries.iter().filter(move |_| counts);
    entries.filter(|entry| matches!(entry.disposition, StartupDirectiveDisposition::Applied))
}

fn rebuild_effective_vectors(
    netlist: &mut Netlist,
    unowned: &UnownedStartupState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    netlist.initial_conditions.clear();
    netlist.node_sets.clear();
    for cards in netlist
        .subcircuits
        .iter_mut()
        .flat_map(|subcircuit| subcircuit.body.cards_mut())
    {
        cards.initial_conditions.clear();
        cards.node_sets.clear();
    }

    let places = DefinitionPlaces::of(&netlist.subcircuits);
    for (record_index, record) in netlist.startup_directives.iter().enumerate() {
        poll_parse_abort(abort, record_index)?;
        if matches!(record.disposition, StartupDirectiveDisposition::Ignored(_)) {
            continue;
        }
        match &record.scope {
            StartupDirectiveScope::TopLevel => {
                append_applied_entries(
                    record,
                    &mut netlist.initial_conditions,
                    &mut netlist.node_sets,
                );
            }
            StartupDirectiveScope::Subcircuit {
                qualified_definition,
                ..
            } => {
                let cards = places.cards_mut(&mut netlist.subcircuits, qualified_definition);
                if let Some(cards) = cards {
                    append_applied_entries(
                        record,
                        &mut cards.initial_conditions,
                        &mut cards.node_sets,
                    );
                }
            }
        }
    }
    netlist
        .initial_conditions
        .extend(unowned.top_level.initial_conditions.iter().cloned());
    netlist
        .node_sets
        .extend(unowned.top_level.node_sets.iter().cloned());
    for (name, entries) in &unowned.scoped {
        if let Some(cards) = places.cards_mut(&mut netlist.subcircuits, name) {
            cards
                .initial_conditions
                .extend(entries.initial_conditions.iter().cloned());
            cards.node_sets.extend(entries.node_sets.iter().cloned());
        }
    }
    Ok(())
}

pub(super) fn append_applied_entries(
    record: &StartupDirectiveRecord,
    initial_conditions: &mut Vec<InitialCondition>,
    node_sets: &mut Vec<NodeSet>,
) {
    for entry in applied_entries(record) {
        match record.kind {
            StartupDirectiveKind::Ic => initial_conditions.push(InitialCondition {
                node: entry.execution_node.clone(),
                reference: entry.execution_reference.clone(),
                voltage: entry.voltage,
                voltage_expr: entry.voltage_expr.clone(),
            }),
            StartupDirectiveKind::NodeSet => node_sets.push(NodeSet {
                node: entry.execution_node.clone(),
                reference: entry.execution_reference.clone(),
                voltage: entry.voltage,
                voltage_expr: entry.voltage_expr.clone(),
            }),
        }
    }
}

fn canonical_symbol(symbol: &str) -> String {
    symbol.trim().replace(':', ".").to_ascii_uppercase()
}

fn sort_dedup_case_insensitive(values: &mut Vec<String>) {
    values.sort_unstable_by_key(|value| value.to_ascii_uppercase());
    values.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
}

/// The node an entry on these terminals pins against ground, or `None` when it
/// is a genuine difference constraint and therefore not a per-node assignment.
///
/// Ground may be authored as either terminal, so `V(a)`, `V(a,0)` and
/// `V(0,a)` all assign the single node `a`. `V(0,0)` assigns nothing.
fn single_ended_target(node: &str, reference: Option<&str>) -> Option<String> {
    let positive = canonical_symbol(node);
    let negative = reference.map_or_else(|| "0".to_string(), canonical_symbol);
    match (positive == "0", negative == "0") {
        (false, true) => Some(positive),
        (true, false) => Some(negative),
        _ => None,
    }
}

/// Keep the last of `entries` that sets each node, and every difference
/// constraint. `terminals` tells what an entry is on.
pub(super) fn keep_last_writers<T>(
    entries: &mut Vec<T>,
    terminals: impl Fn(&T) -> (&str, Option<&str>),
) {
    let mut set = HashSet::new();
    let from_last = entries.iter().rev().map(|entry| {
        let (node, reference) = terminals(entry);
        single_ended_target(node, reference).is_none_or(|target| set.insert(target))
    });
    let mut kept = from_last.collect::<Vec<_>>();
    entries.retain(|_| kept.pop().expect("one for each entry"));
}

/// Give a startup target that several cards assign to its last writer.
///
/// Both reference simulators store a single-ended `.IC`/`.NODESET`
/// assignment in a per-node map: Xyce 7.10 writes `op_data[lid] = value` in
/// `N_IO_InitialConditions.C` and ngspice 46 writes `node->ic = value` in
/// `CKTsetNodPm`. The last card naming a node owns it and neither simulator
/// reports a diagnostic. Both reference dialects therefore define the
/// resolution, and RSpice applies it in every dialect rather than turning a
/// redefinition into a typed conflict.
///
/// A subcircuit's card is one card in each instance that has it, as if the
/// deck wrote the instances out: `scoped` holds those, and `cards` which of
/// the deck's cards each of them is. A later card takes the node in the
/// instances that have both, and only there, because an `.if` block can give
/// one instance a card that another does not have. The deck's own card
/// becomes [`StartupDirectiveDisposition::Superseded`] once it is in every
/// instance: it keeps its provenance but never reaches the executable
/// vectors. The flattener drops the others where it writes the instances out.
/// Removing them is what makes the value correct as well as the diagnostic,
/// since the engine's constraint reduction keeps the first edge it walks.
///
/// A differential `V(positive,negative)` constraint is not a per-node
/// assignment in either reference simulator, and Xyce rejects the syntax
/// outright, so those keep the typed conflict error below.
fn supersede_redefined_targets(
    netlist: &mut Netlist,
    scoped: &mut [StartupDirectiveRecord],
    cards: &[usize],
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    /// The nodes `record` assigns, each with the entry that does.
    fn assigned(record: &StartupDirectiveRecord) -> Vec<(usize, String)> {
        if matches!(record.disposition, StartupDirectiveDisposition::Ignored(_)) {
            return Vec::new();
        }
        let entries = record.entries.iter().enumerate();
        entries
            .filter(|(_, entry)| matches!(entry.disposition, StartupDirectiveDisposition::Applied))
            .filter_map(|(index, entry)| {
                let node = entry.qualified_nodes.first()?;
                let reference = entry.qualified_references.first()?.as_deref();
                Some((index, single_ended_target(node, reference)?))
            })
            .collect()
    }

    // Top-level cards are read before subcircuit cards, matching both the
    // order `validate_constraint_consistency` walks and the reference
    // simulators, which resolve a subcircuit's assignments after the
    // top-level netlist has been read.
    let is_top_level =
        |record: &StartupDirectiveRecord| matches!(record.scope, StartupDirectiveScope::TopLevel);
    let mut last = HashMap::<(StartupDirectiveKind, String), (usize, usize)>::new();
    let mut assignments = Vec::with_capacity(scoped.len());
    let top_level = netlist
        .startup_directives
        .iter()
        .filter(|record| is_top_level(record));
    for (at, record) in top_level.chain(scoped.iter()).enumerate() {
        poll_parse_abort(abort, at)?;
        let assigned = assigned(record);
        for (entry, target) in &assigned {
            last.insert((record.kind, target.clone()), (at, *entry));
        }
        assignments.push(assigned);
    }

    let top_level = netlist
        .startup_directives
        .iter_mut()
        .filter(|record| is_top_level(record));
    let mut any = false;
    for (at, (record, assigned)) in top_level
        .chain(scoped.iter_mut())
        .zip(assignments)
        .enumerate()
    {
        poll_parse_abort(abort, at)?;
        let mut changed = false;
        for (entry, target) in assigned {
            if last.get(&(record.kind, target)) != Some(&(at, entry)) {
                record.entries[entry].disposition = StartupDirectiveDisposition::Superseded;
                changed = true;
            }
        }
        if changed {
            record.disposition = resolved_record_disposition(record);
            any = true;
        }
    }
    if !any {
        return Ok(());
    }

    let mut stands = HashMap::<(usize, usize), bool>::new();
    for (record, &card) in scoped.iter().zip(cards) {
        for (entry, copy) in record.entries.iter().enumerate() {
            let stands = stands.entry((card, entry)).or_default();
            *stands |= copy.disposition != StartupDirectiveDisposition::Superseded;
        }
    }
    let mut changed = BTreeSet::new();
    for ((card, entry), stands) in stands {
        let entry = &mut netlist.startup_directives[card].entries[entry];
        if !stands && entry.disposition == StartupDirectiveDisposition::Applied {
            entry.disposition = StartupDirectiveDisposition::Superseded;
            changed.insert(card);
        }
    }
    for card in changed {
        let record = &mut netlist.startup_directives[card];
        record.disposition = resolved_record_disposition(record);
    }
    Ok(())
}

/// Recompute a card's disposition once supersession has settled its entries.
fn resolved_record_disposition(record: &StartupDirectiveRecord) -> StartupDirectiveDisposition {
    let mut applied = 0usize;
    let mut superseded = 0usize;
    let mut ignored = None;
    for entry in &record.entries {
        match entry.disposition {
            StartupDirectiveDisposition::Ignored(code) => {
                ignored.get_or_insert(code);
            }
            StartupDirectiveDisposition::Superseded => superseded += 1,
            StartupDirectiveDisposition::Applied
            | StartupDirectiveDisposition::PartiallyApplied => applied += 1,
        }
    }
    match (applied, superseded, ignored) {
        (0, _, Some(code)) => StartupDirectiveDisposition::Ignored(code),
        (0, _, None) => StartupDirectiveDisposition::Superseded,
        (_, 0, None) => StartupDirectiveDisposition::Applied,
        _ => StartupDirectiveDisposition::PartiallyApplied,
    }
}

#[derive(Clone)]
struct ConstraintGraphEdge {
    target: String,
    delta: Value,
    origin: super::NetlistSourceLocation,
}

/// Validate the rank-consistency of each startup family before it reaches a
/// solver. Consistent dependent rows are accepted (the engine later reduces
/// them to a spanning forest); an inconsistent cycle fails at the exact card
/// that closes it.
fn validate_constraint_consistency(
    netlist: &Netlist,
    scoped: &[StartupDirectiveRecord],
    namespace: &HashSet<String>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for kind in [StartupDirectiveKind::Ic, StartupDirectiveKind::NodeSet] {
        let mut graph = std::collections::HashMap::<String, Vec<ConstraintGraphEdge>>::new();
        let records = netlist
            .startup_directives
            .iter()
            .filter(|record| matches!(record.scope, StartupDirectiveScope::TopLevel))
            .chain(scoped.iter());
        for (record_index, record) in records.enumerate() {
            poll_parse_abort(abort, record_index)?;
            if record.kind != kind
                || matches!(record.disposition, StartupDirectiveDisposition::Ignored(_))
            {
                continue;
            }
            for entry in &record.entries {
                if !entry.voltage.is_finite()
                    || !matches!(entry.disposition, StartupDirectiveDisposition::Applied)
                {
                    continue;
                }
                for (positive, reference) in entry
                    .qualified_nodes
                    .iter()
                    .zip(entry.qualified_references.iter())
                {
                    let positive = canonical_symbol(positive);
                    let negative = reference
                        .as_ref()
                        .map_or_else(|| "0".to_string(), |node| canonical_symbol(node));
                    if !constraint_terminal_exists(&positive, namespace)
                        || !constraint_terminal_exists(&negative, namespace)
                    {
                        continue;
                    }
                    if let Some((expected, established)) =
                        constraint_path(&graph, &negative, &positive)
                    {
                        if !startup_values_equivalent(expected, entry.voltage) {
                            return Err(ParseError::StartupConstraintConflict(Box::new(
                                StartupConstraintConflictError {
                                    kind,
                                    established: established
                                        .unwrap_or_else(|| record.origin.clone()),
                                    conflicting: record.origin.clone(),
                                    positive,
                                    negative,
                                    expected,
                                    actual: entry.voltage,
                                },
                            ))
                            .into());
                        }
                        continue;
                    }
                    graph
                        .entry(negative.clone())
                        .or_default()
                        .push(ConstraintGraphEdge {
                            target: positive.clone(),
                            delta: entry.voltage,
                            origin: record.origin.clone(),
                        });
                    graph
                        .entry(positive)
                        .or_default()
                        .push(ConstraintGraphEdge {
                            target: negative,
                            delta: -entry.voltage,
                            origin: record.origin.clone(),
                        });
                }
            }
        }
    }
    Ok(())
}

fn constraint_terminal_exists(terminal: &str, namespace: &HashSet<String>) -> bool {
    terminal == "0" || namespace.contains(terminal)
}

fn constraint_path(
    graph: &std::collections::HashMap<String, Vec<ConstraintGraphEdge>>,
    start: &str,
    target: &str,
) -> Option<(Value, Option<super::NetlistSourceLocation>)> {
    if start == target {
        return Some((0.0, None));
    }
    // A fresh terminal cannot close a constraint cycle. In particular, a
    // long single-ended startup card adds one new target per entry; walking
    // every previously connected node here would allocate quadratically.
    if !graph.contains_key(start) || !graph.contains_key(target) {
        return None;
    }
    let mut pending = std::collections::VecDeque::from([(start.to_string(), 0.0, None)]);
    let mut visited = HashSet::from([start.to_string()]);
    while let Some((node, potential, established)) = pending.pop_front() {
        for edge in graph.get(&node).into_iter().flatten() {
            if !visited.insert(edge.target.clone()) {
                continue;
            }
            let next_potential = potential + edge.delta;
            let next_established = established.clone().or_else(|| Some(edge.origin.clone()));
            if edge.target == target {
                return Some((next_potential, next_established));
            }
            pending.push_back((edge.target.clone(), next_potential, next_established));
        }
    }
    None
}

fn startup_values_equivalent(left: Value, right: Value) -> bool {
    let scale = left.abs().max(right.abs()).max(1.0);
    (left - right).abs() <= 64.0 * Value::EPSILON * scale
}

fn sort_dedup_qualified_targets(nodes: &mut Vec<String>, references: &mut Vec<Option<String>>) {
    let mut targets = nodes
        .drain(..)
        .zip(references.drain(..))
        .collect::<Vec<_>>();
    targets.sort_unstable_by_key(|(node, reference)| {
        (
            node.to_ascii_uppercase(),
            reference.as_ref().map(|value| value.to_ascii_uppercase()),
        )
    });
    targets.dedup_by(|left, right| {
        left.0.eq_ignore_ascii_case(&right.0)
            && match (&left.1, &right.1) {
                (None, None) => true,
                (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
                _ => false,
            }
    });
    for (node, reference) in targets {
        nodes.push(node);
        references.push(reference);
    }
}

fn remove_projected_diagnostics(netlist: &mut Netlist) {
    netlist
        .diagnostics
        .retain(|diagnostic| !is_projected_startup_diagnostic(diagnostic));
}

fn is_projected_startup_diagnostic(diagnostic: &ParseDiagnostic) -> bool {
    matches!(
        diagnostic.code.as_str(),
        "startup-empty-directive" | "startup-undefined-node" | "startup-scoped-global-node"
    )
}

fn project_typed_diagnostics(netlist: &mut Netlist) {
    for diagnostic in netlist.startup_diagnostics() {
        let directive = diagnostic.kind.as_spice_directive();
        let message = match diagnostic.code {
            StartupDiagnosticCode::EmptyDirective => {
                format!("{directive} statement has no assignments and was ignored")
            }
            StartupDiagnosticCode::UndefinedNode => format!(
                "{directive} ignored undefined node(s): {}",
                diagnostic.canonical_nodes.join(", ")
            ),
            StartupDiagnosticCode::ScopedGlobalNode => format!(
                "{directive} card in a subcircuit targets a global node and was ignored in full: {}",
                diagnostic.canonical_nodes.join(", ")
            ),
        };
        let warning = match diagnostic.origins.first() {
            Some(origin) => {
                ParseDiagnostic::warning_at(origin.clone(), diagnostic.code.as_str(), message)
            }
            None => ParseDiagnostic::warning(0, diagnostic.code.as_str(), message),
        };
        netlist.diagnostics.push(warning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::CountingAbort;
    use crate::netlist::{
        NetlistParseOptions, ParameterRedefinitionPolicy, StatisticalParamMode,
        flatten_netlist_with_models,
    };

    fn xyce_options() -> NetlistParseOptions {
        NetlistParseOptions {
            statistical_mode: StatisticalParamMode::Sample,
            expression_dialect: ExpressionDialect::Xyce,
            parameter_redefinition_policy: ParameterRedefinitionPolicy::UseLast,
            ..NetlistParseOptions::default()
        }
    }

    fn parse_xyce(source: &str) -> Result<Netlist, ParseError> {
        crate::netlist::parse_netlist_with_options(source, xyce_options())
    }

    #[test]
    fn empty_cards_are_retained_as_typed_parse_warnings() {
        for (card, kind) in [
            (".IC", StartupDirectiveKind::Ic),
            (".NODESET", StartupDirectiveKind::NodeSet),
        ] {
            let source = format!("empty startup\nV1 1 0 1\n{card}\n.OP\n.END\n");
            let netlist = parse_xyce(&source).expect("empty startup card is warning-only");
            assert!(netlist.initial_conditions.is_empty());
            assert!(netlist.node_sets.is_empty());
            assert_eq!(netlist.startup_directives.len(), 1);
            let record = &netlist.startup_directives[0];
            assert_eq!(record.kind, kind);
            assert_eq!(record.origin.line, 3);
            assert!(record.entries.is_empty());
            assert_eq!(
                record.disposition,
                StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::EmptyDirective)
            );
            assert_eq!(
                netlist.startup_diagnostics()[0].stage,
                super::super::StartupDiagnosticStage::Parse
            );
        }
    }

    #[test]
    fn unknown_top_level_entries_are_filtered_individually_and_reported_stably() {
        let netlist = parse_xyce(
            "mixed top-level IC\n\
             V1 Known 0 1\n\
             .IC V(zeta)=1 V(Known)=2 V(alpha)=3 V(ZETA)=4\n\
             .OP\n\
             .END\n",
        )
        .expect("unknown startup nodes are warnings");
        assert_eq!(netlist.initial_conditions.len(), 1);
        assert_eq!(netlist.initial_conditions[0].node, "KNOWN");
        assert_eq!(
            netlist.startup_directives[0].entries[1].authored_node,
            "Known"
        );
        assert_eq!(netlist.initial_conditions[0].voltage, 2.0);
        let record = &netlist.startup_directives[0];
        assert_eq!(record.entries.len(), 4);
        assert_eq!(
            record.disposition,
            StartupDirectiveDisposition::PartiallyApplied
        );
        let diagnostic = &netlist.startup_diagnostics()[0];
        assert_eq!(diagnostic.code, StartupDiagnosticCode::UndefinedNode);
        assert_eq!(diagnostic.canonical_nodes, ["ALPHA", "ZETA"]);
    }

    #[test]
    fn scoped_global_discards_the_whole_card_but_reports_only_global_targets() {
        let netlist = parse_xyce(
            "scoped global\n\
             .GLOBAL VCC\n\
             X1 in out CELL\n\
             V1 in 0 1\n\
             R1 out 0 1\n\
             .SUBCKT CELL a b\n\
             R2 a mid 1\n\
             R3 mid b 1\n\
             .IC V(mid)=0.5 V(VCC)=1\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("scoped global startup is warning-only");
        let subcircuit = netlist
            .subcircuits
            .iter()
            .find(|definition| definition.name.eq_ignore_ascii_case("CELL"))
            .expect("CELL definition");
        assert!(subcircuit.only_cards().initial_conditions.is_empty());
        let record = &netlist.startup_directives[0];
        assert_eq!(
            record.disposition,
            StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::ScopedGlobalNode)
        );
        assert_eq!(
            record.entries[0].disposition,
            StartupDirectiveDisposition::Applied,
            "valid sibling is discarded by the card, not mislabeled global"
        );
        assert_eq!(netlist.startup_diagnostics()[0].canonical_nodes, ["VCC"]);
    }

    #[test]
    fn every_xyce_dollar_g_prefix_is_global() {
        let netlist = parse_xyce(
            "implicit global\n\
             X1 1 0 CELL\n\
             V1 1 0 1\n\
             .SUBCKT CELL a b\n\
             R1 a b 1\n\
             .NODESET V($Gfoo)=1\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("implicit global warning");
        assert!(matches!(
            netlist.startup_directives[0].disposition,
            StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::ScopedGlobalNode)
        ));
    }

    #[test]
    fn scoped_records_aggregate_all_instance_paths_and_validate_missing_locals() {
        let netlist = parse_xyce(
            "qualified startup\n\
             V1 in 0 1\n\
             Xb in out2 CELL\n\
             Xa in out1 CELL\n\
             R1 out1 0 1\n\
             R2 out2 0 1\n\
             .SUBCKT CELL a b\n\
             R3 a mid 1\n\
             R4 mid b 1\n\
             .NODESET V(mid)=0.5 V(missing)=2\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("scoped missing local is warning-only");
        let record = &netlist.startup_directives[0];
        let StartupDirectiveScope::Subcircuit {
            qualified_instances,
            ..
        } = &record.scope
        else {
            panic!("expected subcircuit scope");
        };
        assert_eq!(qualified_instances, &["Xa", "Xb"]);
        assert_eq!(record.entries[0].qualified_nodes, ["Xa.MID", "Xb.MID"]);
        assert_eq!(
            record.entries[1].qualified_nodes,
            ["Xa.MISSING", "Xb.MISSING"]
        );
        assert!(matches!(
            record.entries[1].disposition,
            StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::UndefinedNode)
        ));
        let flattened =
            crate::netlist::flatten_netlist_with_models(&netlist).expect("validated deck flattens");
        assert_eq!(flattened.scoped_node_sets.len(), 2);
        assert!(
            flattened
                .scoped_node_sets
                .iter()
                .all(|entry| entry.node.ends_with(".MID"))
        );
    }

    #[test]
    fn control_nodes_share_the_authoritative_output_namespace() {
        let netlist = parse_xyce(
            "control node startup\n\
             V1 in 0 1\n\
             E1 out 0 ctrl 0 2\n\
             R1 out 0 1\n\
             .IC V(ctrl)=0.25\n\
             .OP\n\
             .END\n",
        )
        .expect("VCVS control node is a real startup target");
        assert_eq!(netlist.initial_conditions.len(), 1);
        assert_eq!(
            netlist.startup_directives[0].entries[0].disposition,
            StartupDirectiveDisposition::Applied
        );
    }

    #[test]
    fn xyce_conflict_uses_first_effective_opposite_modes_and_ngspice_remains_permissive() {
        for (first, second, first_kind, second_kind) in [
            (
                ".IC V(1)=1",
                ".NODESET V(1)=2",
                StartupDirectiveKind::Ic,
                StartupDirectiveKind::NodeSet,
            ),
            (
                ".NODESET V(1)=2",
                ".IC V(1)=1",
                StartupDirectiveKind::NodeSet,
                StartupDirectiveKind::Ic,
            ),
        ] {
            let source = format!("conflict\nV1 1 0 1\n{first}\n{second}\n.OP\n.END\n");
            let error = parse_xyce(&source).expect_err("Xyce startup modes conflict");
            let ParseError::StartupDirectiveConflict(error) = error else {
                panic!("unexpected error: {error}");
            };
            assert_eq!(error.first_kind, first_kind);
            assert_eq!(error.conflicting_kind, second_kind);
            assert_eq!(error.first.line, 3);
            assert_eq!(error.conflicting.line, 4);
        }

        Netlist::parse("ngspice coexistence\nV1 1 0 1\n.IC V(1)=1\n.NODESET V(1)=2\n.OP\n.END\n")
            .expect("default/ngspice compatibility remains permissive");
    }

    #[test]
    fn empty_and_scoped_global_cards_do_not_establish_xyce_mode() {
        parse_xyce("empty does not conflict\nV1 1 0 1\n.IC\n.NODESET V(1)=2\n.OP\n.END\n")
            .expect("empty IC does not establish mode");
        parse_xyce(
            "discarded does not conflict\n\
             V1 1 0 1\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL a b\n\
             R1 a b 1\n\
             .IC V($Gfoo)=1\n\
             .ENDS\n\
             .NODESET V(1)=2\n\
             .OP\n\
             .END\n",
        )
        .expect("scoped-global IC is discarded before mode conflict");
    }

    #[test]
    fn uninstantiated_scoped_cards_do_not_establish_xyce_mode() {
        parse_xyce(
            "unused scoped mode\n\
             V1 1 0 1\n\
             .IC V(1)=0.25\n\
             .SUBCKT UNUSED a b\n\
             R1 a b 1\n\
             .NODESET V(a)=0.5\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("an unused definition contributes no effective startup mode");

        let error = parse_xyce(
            "instantiated nested mode\n\
             V1 1 0 1\n\
             X1 1 0 PARENT\n\
             .IC V(1)=0.25\n\
             .SUBCKT PARENT a b\n\
             XCHILD a b CHILD\n\
             .SUBCKT CHILD c d\n\
             R1 c d 1\n\
             .NODESET V(c)=0.5\n\
             .ENDS CHILD\n\
             .ENDS PARENT\n\
             .OP\n\
             .END\n",
        )
        .expect_err("an instantiated nested definition contributes its startup mode");
        assert!(matches!(error, ParseError::StartupDirectiveConflict(_)));
    }

    #[test]
    fn scoped_global_cards_remain_effective_outside_xyce_mode() {
        let netlist = Netlist::parse(
            "ngspice scoped global\n\
             .GLOBAL VCC\n\
             V1 VCC 0 1\n\
             X1 VCC 0 CELL\n\
             .SUBCKT CELL a b\n\
             R1 a b 1\n\
             .IC V(VCC)=0.75\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("default/ngspice mode preserves scoped global startup cards");
        let record = &netlist.startup_directives[0];
        assert_eq!(record.disposition, StartupDirectiveDisposition::Applied);
        assert!(
            netlist
                .startup_diagnostics()
                .iter()
                .all(|diagnostic| diagnostic.code != StartupDiagnosticCode::ScopedGlobalNode)
        );
        assert_eq!(
            netlist.subcircuits[0].only_cards().initial_conditions[0].voltage,
            0.75
        );
    }

    #[test]
    fn a_later_card_owns_a_node_an_earlier_card_already_assigned() {
        // Both reference simulators write a single-ended startup assignment
        // into a per-node map — Xyce 7.10 `op_data[lid] = value`, ngspice 46
        // `node->ic = value` — and neither reports a diagnostic, so every
        // dialect resolves a redefinition the same way.
        for parse in [
            parse_xyce as fn(&str) -> Result<Netlist, ParseError>,
            Netlist::parse as fn(&str) -> Result<Netlist, ParseError>,
        ] {
            let netlist = parse(
                "redefined startup node\n\
                 V1 1 0 1\n\
                 R1 1 2 1k\n\
                 R2 2 0 1k\n\
                 .IC V(2)=0.25\n\
                 .IC V(0,2)=-0.75\n\
                 .OP\n\
                 .END\n",
            )
            .expect("a redefined startup node is not a conflict");
            assert_eq!(netlist.initial_conditions.len(), 1);
            // `V(0,2)=-0.75` is the same assignment as `V(2)=0.75`, kept in
            // the spelling the surviving card authored.
            assert_eq!(
                netlist.initial_conditions[0].voltage.to_bits(),
                (-0.75f64).to_bits()
            );
            assert_eq!(netlist.initial_conditions[0].node, "0");
            assert_eq!(
                netlist.initial_conditions[0].reference.as_deref(),
                Some("2")
            );
            assert_eq!(
                netlist.startup_directives[0].entries[0].disposition,
                StartupDirectiveDisposition::Superseded
            );
            assert_eq!(
                netlist.startup_directives[0].disposition,
                StartupDirectiveDisposition::Superseded
            );
            assert_eq!(
                netlist.startup_directives[1].disposition,
                StartupDirectiveDisposition::Applied
            );
            assert!(
                netlist.startup_diagnostics().is_empty(),
                "a redefinition is a resolution, not a diagnostic"
            );
        }
    }

    #[test]
    fn a_subcircuit_card_supersedes_an_earlier_card_on_the_same_local_node() {
        let netlist = parse_xyce(
            "scoped redefined startup node\n\
             V1 in 0 1\n\
             X1 in out CELL params: vmid=0.5\n\
             X2 in mid2 CELL params: vmid=0.25\n\
             R3 out 0 10\n\
             R4 mid2 0 10\n\
             .SUBCKT CELL a b params: vmid=5.0\n\
             R1 a mid 10\n\
             C1 mid b 1u\n\
             .IC V(mid)=0.0\n\
             .IC V(mid)={vmid}\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("a redefined subcircuit startup node is not a conflict");
        assert_eq!(
            netlist.subcircuits[0].only_cards().initial_conditions.len(),
            1
        );
        assert_eq!(
            netlist.subcircuits[0].only_cards().initial_conditions[0]
                .voltage_expr
                .as_deref(),
            Some("vmid"),
            "the surviving card is the last one, expression intact"
        );
        assert_eq!(
            netlist.startup_directives[0].disposition,
            StartupDirectiveDisposition::Superseded
        );
        assert_eq!(
            netlist.startup_directives[1].disposition,
            StartupDirectiveDisposition::Applied
        );
        assert!(netlist.startup_diagnostics().is_empty());
    }

    #[test]
    fn a_difference_constraint_is_never_superseded_by_repetition() {
        let error = parse_xyce(
            "contradictory difference constraints\n\
             R1 a 0 1k\n\
             R2 b 0 1k\n\
             .IC V(a,b)=1\n\
             .IC V(a,b)=2\n\
             .OP\n\
             .END\n",
        )
        .expect_err("no reference dialect defines a difference-constraint resolution");
        let ParseError::StartupConstraintConflict(conflict) = error else {
            panic!("expected the typed startup conflict, got {error}");
        };
        assert_eq!(conflict.established.line, 4);
        assert_eq!(conflict.conflicting.line, 5);
    }

    #[test]
    fn repeated_validation_is_idempotent_and_abort_rolls_back() {
        let mut netlist = parse_xyce(
            "revalidation\n\
             V1 1 0 1\n\
             .IC V(missing)=1 V(1)=2\n\
             .OP\n\
             .END\n",
        )
        .expect("initial validation");
        let records = netlist.startup_directives.clone();
        let effective = netlist
            .initial_conditions
            .iter()
            .map(|entry| (entry.node.clone(), entry.voltage.to_bits()))
            .collect::<Vec<_>>();
        validate_startup_directives(&mut netlist).expect("second validation succeeds");
        assert_eq!(netlist.startup_directives, records);
        assert_eq!(
            netlist
                .initial_conditions
                .iter()
                .map(|entry| (entry.node.clone(), entry.voltage.to_bits()))
                .collect::<Vec<_>>(),
            effective
        );

        let before_records = netlist.startup_directives.clone();
        let before_diagnostics = netlist.diagnostics.clone();
        let abort = CountingAbort::new(3);
        assert!(validate_startup_directives_with_abort(&mut netlist, &abort).is_err());
        assert_eq!(netlist.startup_directives, before_records);
        assert_eq!(netlist.diagnostics, before_diagnostics);
        assert_eq!(
            netlist
                .initial_conditions
                .iter()
                .map(|entry| (entry.node.clone(), entry.voltage.to_bits()))
                .collect::<Vec<_>>(),
            effective
        );
    }

    #[test]
    fn programmatic_numeric_startup_without_sidecar_survives_validation() {
        let mut netlist =
            Netlist::parse("programmatic\nV1 1 0 1\n.OP\n.END\n").expect("base deck parses");
        netlist.initial_conditions.push(InitialCondition {
            node: "1".to_string(),
            reference: None,
            voltage: 0.75,
            voltage_expr: None,
        });
        netlist.node_sets.push(NodeSet {
            node: "1".to_string(),
            reference: None,
            voltage: 0.25,
            voltage_expr: None,
        });
        validate_startup_directives(&mut netlist).expect("programmatic state validates");
        assert_eq!(netlist.initial_conditions.len(), 1);
        assert_eq!(netlist.initial_conditions[0].voltage, 0.75);
        assert_eq!(netlist.node_sets.len(), 1);
        assert_eq!(netlist.node_sets[0].voltage, 0.25);
    }

    #[test]
    fn nested_programmatic_startup_prevents_the_empty_payload_fast_path() {
        let mut netlist = Netlist::parse(
            "nested programmatic startup\n\
             .SUBCKT OUTER A\n\
             R1 A 0 1\n\
             .ENDS\n\
             .SUBCKT INNER P\n\
             R2 P 0 1\n\
             .ENDS\n\
             .END\n",
        )
        .expect("nested startup fixture parses");
        let inner = netlist.subcircuits.remove(1);
        netlist.subcircuits[0].nested_subcircuits.push(inner);
        assert!(
            !has_effective_startup_state(&netlist, &NoAbort).expect("empty startup scan succeeds")
        );

        netlist.subcircuits[0].nested_subcircuits[0]
            .body
            .open()
            .node_sets
            .push(NodeSet {
                node: "P".to_string(),
                reference: None,
                voltage: 0.25,
                voltage_expr: Some("0.5/2".to_string()),
            });
        assert!(
            has_effective_startup_state(&netlist, &NoAbort).expect("nested startup scan succeeds")
        );
    }

    #[test]
    fn parsed_sidecar_ownership_is_stable_across_numeric_ast_edits() {
        let mut netlist =
            Netlist::parse("mixed startup ownership\nV1 1 0 1\n.IC V(1)=0.25\n.OP\n.END\n")
                .expect("parsed startup deck");
        netlist.initial_conditions[0].voltage = 9.0;
        validate_startup_directives(&mut netlist).expect("revalidation restores authored payload");
        assert_eq!(netlist.initial_conditions.len(), 1);
        assert_eq!(netlist.initial_conditions[0].voltage, 0.25);

        netlist.initial_conditions.push(InitialCondition {
            node: "1".to_string(),
            reference: None,
            voltage: 0.75,
            voltage_expr: None,
        });
        validate_startup_directives(&mut netlist)
            .expect("an appended programmatic override remains unowned");
        assert_eq!(netlist.initial_conditions.len(), 2);
        assert_eq!(netlist.initial_conditions[0].voltage, 0.25);
        assert_eq!(netlist.initial_conditions[1].voltage, 0.75);
    }

    #[test]
    fn consistent_dependent_differential_constraints_survive_rank_reduction() {
        let netlist = Netlist::parse(
            "consistent startup graph\n\
             V1 a 0 0\n\
             V2 b 0 0\n\
             .IC V(a,b)=1 V(b,0)=2 V(a,0)=3\n\
             .END\n",
        )
        .expect("consistent dependent constraints parse");
        assert_eq!(netlist.initial_conditions.len(), 3);
        assert_eq!(
            netlist.initial_conditions[0].reference.as_deref(),
            Some("B")
        );
        assert_eq!(
            netlist.initial_conditions[1].reference.as_deref(),
            Some("0")
        );
    }

    #[test]
    fn inconsistent_differential_constraint_cycle_is_source_located() {
        let error = Netlist::parse(
            "inconsistent startup graph\n\
             V1 a 0 0\n\
             V2 b 0 0\n\
             .NODESET V(a,b)=1\n\
             .NODESET V(b,0)=2\n\
             .NODESET V(a,0)=4\n\
             .END\n",
        )
        .expect_err("inconsistent constraint cycle must fail closed");
        let ParseError::StartupConstraintConflict(conflict) = error else {
            panic!("expected typed startup conflict, got {error}");
        };
        assert_eq!(conflict.kind, StartupDirectiveKind::NodeSet);
        assert_eq!(conflict.established.line, 5);
        assert_eq!(conflict.conflicting.line, 6);
        assert_eq!(conflict.positive, "A");
        assert_eq!(conflict.negative, "0");
        assert_eq!(conflict.expected, 3.0);
        assert_eq!(conflict.actual, 4.0);
    }

    #[test]
    fn scoped_differential_constraints_resolve_instance_parameters_and_nodes() {
        let netlist = Netlist::parse(
            "scoped differential startup\n\
             X1 a b CELL PARAMS: DV=0.75\n\
             C1 a 0 1u\n\
             C2 b 0 1u\n\
             .SUBCKT CELL p n PARAMS: DV=1\n\
             .IC V(p,n)={DV}\n\
             R1 p n 1k\n\
             .ENDS\n\
             .END\n",
        )
        .expect("scoped differential constraint parses");
        let flattened = flatten_netlist_with_models(&netlist).expect("hierarchy flattens");
        assert_eq!(flattened.scoped_initial_conditions.len(), 1);
        let constraint = &flattened.scoped_initial_conditions[0];
        assert_eq!(constraint.node, "A");
        assert_eq!(constraint.reference.as_deref(), Some("B"));
        assert_eq!(constraint.voltage, 0.75);
        let provenance = &netlist.startup_directives()[0].entries()[0];
        assert_eq!(provenance.qualified_nodes(), ["A"]);
        assert_eq!(provenance.qualified_references(), &[Some("B".to_string())]);
    }

    #[test]
    fn undefined_nodes_aggregate_across_cards_while_global_occurrences_do_not_dedup() {
        let netlist = parse_xyce(
            "aggregate unknowns\n\
             V1 1 0 1\n\
             .IC V(zeta)=1\n\
             .IC V(alpha)=2 V(ZETA)=3\n\
             .OP\n\
             .END\n",
        )
        .expect("unknowns are warning-only");
        let undefined = netlist
            .startup_diagnostics()
            .into_iter()
            .filter(|diagnostic| diagnostic.code == StartupDiagnosticCode::UndefinedNode)
            .collect::<Vec<_>>();
        assert_eq!(undefined.len(), 1);
        assert_eq!(undefined[0].canonical_nodes, ["ALPHA", "ZETA"]);
        assert_eq!(undefined[0].origins.len(), 2);

        let scoped = parse_xyce(
            "global occurrences\n\
             X1 1 0 CELL\n\
             V1 1 0 1\n\
             .SUBCKT CELL a b\n\
             R1 a b 1\n\
             .NODESET V($Gfoo)=1 V($GFOO)=2\n\
             .ENDS\n\
             .OP\n\
             .END\n",
        )
        .expect("global occurrences warn");
        let globals = scoped
            .startup_diagnostics()
            .into_iter()
            .filter(|diagnostic| diagnostic.code == StartupDiagnosticCode::ScopedGlobalNode)
            .collect::<Vec<_>>();
        assert_eq!(globals.len(), 2, "authored occurrences remain distinct");
        assert_eq!(globals[0].canonical_nodes, ["$GFOO"]);
        assert_eq!(globals[1].canonical_nodes, ["$GFOO"]);
    }
}
