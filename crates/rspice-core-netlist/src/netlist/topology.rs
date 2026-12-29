//! Topology-level netlist reductions.
//!
//! These transformations operate on already-flattened elements before circuit
//! construction. They preserve simulator-level device invariants by removing
//! ideal topological shorts before individual device builders validate values.

use super::flattener::{extract_parenthesized, is_ident_continue, is_ident_start};
use super::{Element, ElementKind, XspiceDigitalNode, XspicePort};
use crate::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

mod isolated_parts;
pub use isolated_parts::{CardsAlone, CurrentLinks, CurrentReadings, IsolatedPart, isolated_parts};

/// Xyce 7.10 `DeviceOptions::zeroResistanceTol` default.
pub const XYCE_DEFAULT_ZERO_RESISTANCE_TOL: Value = 1.0e-100;

/// Result of topology preprocessing.
#[derive(Debug, Clone)]
pub struct TopologyReduction {
    pub elements: Vec<Element>,
}

/// Xyce-compatible connectivity warnings computed from a flattened circuit.
///
/// Node identity is case-insensitive, while each diagnostic retains the first
/// source spelling so user-facing messages point back to the deck naturally.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectivityDiagnostics {
    /// Non-ground nodes adjacent to no more than one distinct device.
    pub one_device_terminal_nodes: Vec<String>,
    /// Non-ground nodes whose device lead groups do not reach ground at DC.
    pub no_dc_path_nodes: Vec<String>,
}

/// A flattened element whose Xyce DC lead grouping is not modeled yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectivityAnalysisError {
    pub element: String,
    pub reason: String,
}

impl std::fmt::Display for ConnectivityAnalysisError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "cannot analyze connectivity for element '{}': {}",
            self.element, self.reason
        )
    }
}

impl std::error::Error for ConnectivityAnalysisError {}

/// Compute Xyce-style one-device and no-DC-path topology diagnostics.
///
/// Xyce assigns every external device terminal a lead-group number. Terminals
/// in the same nonzero group are considered DC-connected; capacitors put each
/// lead in a separate group. This routine mirrors those maps for native SPICE
/// elements and fails closed for code models whose connectivity is model
/// specific.
pub fn analyze_xyce_connectivity(
    elements: &[Element],
) -> Result<ConnectivityDiagnostics, ConnectivityAnalysisError> {
    let mut union = TerminalNodes::default();
    let mut attachments = DeviceAttachments::default();
    let mut terminals = Vec::new();

    for element in elements {
        refuse_model_specific_leads(element)?;
        terminals.clear();
        extend_element_terminal_nodes(element, &mut terminals);
        attachments.begin_device();
        for &node in &terminals {
            attachments.attach(union.ensure_node(node), &element.name);
        }
        union.join_groups(element, xyce_dc_lead_groups(element)?);
    }

    let one_device_terminal_nodes = attachments.one_device_nodes(&union);

    let ground_root = union.index_of("0").map(|index| union.root_of(index));
    let mut no_dc_path_nodes = (0..union.names.len())
        .filter(|index| !is_ground_name(union.name_at(*index)))
        .filter(|index| ground_root.is_none_or(|ground| union.root_of(*index) != ground))
        .map(|index| union.normalized_name(index))
        .collect::<Vec<_>>();
    no_dc_path_nodes.sort_unstable();

    Ok(ConnectivityDiagnostics {
        one_device_terminal_nodes,
        no_dc_path_nodes,
    })
}

/// How many distinct devices reach each node of a walk, by union index: the
/// first device attached to a node, and whether a device of another name is
/// attached too. [`analyze_xyce_connectivity`]'s one-device count, kept apart
/// from any lead grouping so the DC walk can take the same count.
#[derive(Default)]
struct DeviceAttachments<'a> {
    by_node: Vec<Option<(&'a str, bool)>>,
    /// The nodes the current device has reached, so a device on one node
    /// twice counts once.
    on_device: Vec<usize>,
}

impl<'a> DeviceAttachments<'a> {
    fn begin_device(&mut self) {
        self.on_device.clear();
    }

    fn attach(&mut self, index: usize, device: &'a str) {
        if self.on_device.contains(&index) {
            return;
        }
        self.on_device.push(index);
        if self.by_node.len() <= index {
            self.by_node.resize(index + 1, None);
        }
        match &mut self.by_node[index] {
            slot @ None => *slot = Some((device, false)),
            Some((first, shared)) => *shared |= !first.eq_ignore_ascii_case(device),
        }
    }

    /// The non-ground nodes no second device reaches, by normalized name.
    fn one_device_nodes(&self, union: &TerminalNodes<'_>) -> Vec<String> {
        // A node's normalized name is its key, so sorting the names orders
        // the nodes by key.
        let mut nodes = self
            .by_node
            .iter()
            .enumerate()
            .filter(|(_, attachment)| attachment.is_some_and(|(_, shared)| !shared))
            .filter(|(index, _)| !is_ground_name(union.name_at(*index)))
            .map(|(index, _)| union.normalized_name(index))
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes
    }
}

/// Refuse a device whose lead groups only its code model knows.
fn refuse_model_specific_leads(element: &Element) -> Result<(), ConnectivityAnalysisError> {
    if matches!(element.kind, ElementKind::Xspice { .. }) {
        return Err(ConnectivityAnalysisError {
            element: element.name.clone(),
            reason: "code-model lead groups are model-specific".to_string(),
        });
    }
    Ok(())
}

fn all_element_terminal_nodes(element: &Element) -> Vec<&str> {
    let mut nodes = Vec::new();
    extend_element_terminal_nodes(element, &mut nodes);
    nodes
}

/// Append every node `element` terminates on, in terminal order.
fn extend_element_terminal_nodes<'a>(element: &'a Element, nodes: &mut Vec<&'a str>) {
    nodes.extend(element.nodes.iter().map(String::as_str));
    match &element.kind {
        ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
            nodes.push(&control_nodes.0);
            nodes.push(&control_nodes.1);
        }
        ElementKind::VSwitch {
            control_pos,
            control_neg,
            ..
        } => {
            nodes.push(control_pos);
            nodes.push(control_neg);
        }
        ElementKind::Xspice { ports, .. } => {
            for port in ports {
                match port {
                    XspicePort::Analog(name)
                    | XspicePort::ExplicitVoltage(name)
                    | XspicePort::Digital(name)
                    | XspicePort::ExplicitDigital(name)
                    | XspicePort::DigitalInverted(name)
                    | XspicePort::Conductance(name)
                    | XspicePort::Current(name)
                    | XspicePort::Hybrid(name) => nodes.push(name),
                    XspicePort::AnalogVector(port_nodes)
                    | XspicePort::DigitalVector(port_nodes) => {
                        nodes.extend(port_nodes.iter().map(String::as_str));
                    }
                    XspicePort::DigitalVectorMixed(port_nodes) => {
                        nodes.extend(port_nodes.iter().map(|node| node.name.as_str()));
                    }
                    XspicePort::DifferentialVoltage { pos, neg }
                    | XspicePort::DifferentialCurrent { pos, neg }
                    | XspicePort::DifferentialConductance { pos, neg }
                    | XspicePort::DifferentialHybrid { pos, neg } => {
                        nodes.push(pos);
                        nodes.push(neg);
                    }
                    XspicePort::VoltageName(_) | XspicePort::Null => {}
                }
            }
        }
        _ => {}
    }
}

/// Severity assigned to a node with no DC-conducting path to ground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DcGroundPathSeverity {
    /// The conduction walk cannot prove an inconsistent common-mode KCL.
    /// Controlled-source feedback may determine the voltage; passive floating
    /// islands preserve the historical numerical common-mode choice.
    WarningOnly,
    /// A current source drives the node's otherwise ungrounded conductive
    /// component. Its operating point would depend on the conditioning shunt,
    /// or grow without bound when the imposed KCL is inconsistent.
    FatalCurrentDriven,
}

/// One typed no-DC-path diagnostic in deck order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DcGroundPathNodeDiagnostic {
    pub node: String,
    pub severity: DcGroundPathSeverity,
}

/// Nodes without a passive DC conduction path; feedback can still fix their bias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DcGroundPathDiagnostics {
    /// True when every flattened element had a modeled DC conduction contract.
    /// An empty node list is authoritative only in this state.
    pub analysis_complete: bool,
    /// Non-ground nodes that no chain of DC-conducting elements connects to
    /// ground, in deck order of first appearance.
    pub no_dc_path_nodes: Vec<String>,
    /// Typed severity for every entry in [`Self::no_dc_path_nodes`], in the
    /// same order. All nodes in one conductive component receive the same
    /// severity.
    pub node_diagnostics: Vec<DcGroundPathNodeDiagnostic>,
    /// Ungrounded DC-conductive components in deck order. Node spelling and
    /// order match [`Self::no_dc_path_nodes`]. The assembled circuit retains
    /// this partition so source currents can be evaluated using the exact
    /// installed operating-point values rather than syntax-level guesses.
    pub floating_components: Vec<Vec<String>>,
    /// Whether each [`Self::floating_components`] entry is untouched by an
    /// element whose DC terminal grouping is model-specific. Uncertain
    /// components remain available for warnings but must not support fatal
    /// prechecks or nodal-only rank proofs.
    pub floating_component_is_certain: Vec<bool>,
    /// Whether each [`Self::floating_components`] entry holds a terminal of a
    /// compiled (Verilog-A) module instance. The module's own equations
    /// decide such a node's DC voltage, `V(o) <+ x` from ground for one, and
    /// a walk over deck elements cannot see them, so the component is not
    /// reported as lacking a DC path; the post-solve audit still judges it.
    pub floating_component_has_module_terminal: Vec<bool>,
    /// When the walk was asked to count devices: the nodes
    /// [`analyze_xyce_connectivity`] reports as reached by no more than one
    /// device, from this walk instead of one of its own. `None` when not
    /// asked, or when that analysis would refuse the deck because an
    /// element's Xyce lead grouping is model-specific or unresolved.
    pub one_device_terminal_nodes: Option<Vec<String>>,
}

/// Installed DC meaning of a capacitor's authored `IC=` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapacitorIcDcMode {
    /// Xyce allocates and stamps an ideal-voltage constraint during DCOP.
    EnforcedConstraint,
    /// Ngspice and the native/default dialect retain IC only for transient
    /// startup; the capacitor remains open during an ordinary DCOP.
    TransientSeedOnly,
}

impl DcGroundPathDiagnostics {
    /// Fatal no-path nodes, retaining their first source spelling and deck
    /// order for deterministic user-facing diagnostics.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fatal_nodes(&self) -> impl Iterator<Item = &str> {
        self.node_diagnostics.iter().filter_map(|diagnostic| {
            (diagnostic.severity == DcGroundPathSeverity::FatalCurrentDriven)
                .then_some(diagnostic.node.as_str())
        })
    }

    /// The no-path nodes worth a warning, in deck order: every one except
    /// those in a component a compiled module's terminal decides
    /// ([`Self::floating_component_has_module_terminal`]).
    #[doc(hidden)]
    pub fn reported_no_dc_path_nodes(&self) -> impl Iterator<Item = &str> {
        let module_decided = self
            .floating_components
            .iter()
            .zip(&self.floating_component_has_module_terminal)
            .filter(|(_, has_module_terminal)| **has_module_terminal)
            .flat_map(|(nodes, _)| nodes.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        self.no_dc_path_nodes
            .iter()
            .map(String::as_str)
            .filter(move |node| !module_decided.contains(node))
    }
}

/// What a user reads of a `node` that has no DC path to ground. The deck does
/// not have the node that holds an element's integral, so the element is named.
#[doc(hidden)]
pub fn no_dc_path_warning(node: &str) -> String {
    match node.split_once(".__") {
        Some((element, _)) => {
            format!("Nothing in the circuit sets the DC value of the integral in '{element}'")
        }
        None => format!("Voltage Node ({node}) does not have a DC path to ground"),
    }
}

/// Find nodes that no DC-conducting element ties to ground.
///
/// This answers a narrower question than [`analyze_xyce_connectivity`], which
/// reproduces Xyce's lead-group *warnings*. Xyce puts both leads of a current
/// source in one group, so that routine reports nothing for a node fed only
/// by a current source through a capacitor -- the very topology whose DC
/// voltage is undetermined. It also splits a MOSFET's drain from its source,
/// which flags ordinary CMOS output nodes. Neither convention can decide
/// whether refusing a deck is correct.
///
/// The rule here is conduction, not lead grouping: an element ties all of its
/// terminals together unless it is open at DC. Capacitors are open, and so is
/// every current source -- independent, controlled, or behavioral. Controlled
/// currents can nevertheless constrain voltage through feedback, so components
/// they drive require an installed-equation audit rather than a fatal precheck.
/// A MOSFET's insulated gate
/// remains separate from its drain/source/body conduction group. Every other
/// supported native element conservatively ties the terminals its DC model can
/// conduct through. The post-solve audit independently requires a singular
/// physical Jacobian, so optional MOS gate leakage cannot be rejected from the
/// static grouping alone.
///
/// Elements whose DC conduction is not modeled -- XSPICE code models, for
/// example -- mark the result incomplete but do not discard components proven
/// from the remaining elements. A post-solve audit must then require numeric
/// rank evidence for each candidate component rather than trusting the partial
/// static partition by itself.
///
/// Ground is `0` and its aliases, and `reference` when given: the net a deck
/// that names no node 0 took as its reference when it was built, which the
/// build aliases to node 0.
pub fn analyze_dc_ground_paths(
    elements: &[Element],
    reference: Option<&str>,
) -> Result<DcGroundPathDiagnostics, ConnectivityAnalysisError> {
    analyze_dc_ground_paths_with_ic_modes(
        elements,
        CapacitorIcDcMode::EnforcedConstraint,
        false,
        reference,
        &|_| None,
        false,
    )
}

/// The DC conduction a compiled module's own equations give the nodes of
/// one instance card, read from the compiled module.
///
/// The walk otherwise cannot see inside a module, so every component one of
/// its terminals reaches stays uncertain. A module whose DC stamps are known
/// ties only the terminals listed here; every other terminal is open through
/// it, as a capacitor's or a controlled current's is.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleDcConduction {
    /// Sets of node positions, into the instance card's nodes, that the
    /// module's DC equations tie together.
    pub tied: Vec<Vec<usize>>,
    /// Node positions the module's DC equations tie to ground.
    pub grounded: Vec<usize>,
}

/// [`analyze_dc_ground_paths`] under the build's own initial-condition
/// contract, against the build's reference: `0` and its aliases, and
/// `reference`, the net a deck that names no node 0 has aliased to it.
#[doc(hidden)]
///
/// `module_conduction` answers, for an instance of a compiled module, which
/// of its nodes the module's DC equations tie ([`ModuleDcConduction`]), or
/// `None` when it cannot tell, and the components the instance reaches stay
/// uncertain.
///
/// `count_devices` has the same walk also count the devices on each node,
/// filling [`DcGroundPathDiagnostics::one_device_terminal_nodes`], so a
/// build that reports both diagnostics walks its elements once.
pub fn analyze_dc_ground_paths_with_ic_modes<'a>(
    elements: &'a [Element],
    capacitor_ic_mode: CapacitorIcDcMode,
    inductor_ic_enforced: bool,
    reference: Option<&'a str>,
    module_conduction: &dyn Fn(&Element) -> Option<ModuleDcConduction>,
    count_devices: bool,
) -> Result<DcGroundPathDiagnostics, ConnectivityAnalysisError> {
    // A deck has about as many nets as elements; keying them all without
    // rehashing is cheaper than growing into them.
    let mut union = TerminalNodes::with_capacity(elements.len());
    // By union index, which is the order the elements first reach each node:
    // whether some authored element touches it. A rational-transfer
    // realization's state nodes reach only its own generated elements, and
    // their operating point is set by that realization's equations -- the
    // state currents read each other's voltages -- rather than by conduction
    // to ground. Whether those equations have full rank is not a question a
    // connectivity walk can answer, so the synthesizer's guarantee stands in
    // for one.
    let mut authored: Vec<bool> = Vec::new();
    let mut uncertain_nodes: Vec<usize> = Vec::new();
    let mut module_terminal_nodes: Vec<usize> = Vec::new();
    let mut module_current_nodes: Vec<&str> = Vec::new();
    let mut analysis_complete = true;
    let mut terminals = Vec::new();
    // Each terminal's net, keyed once; an element's own nodes lead its
    // terminals, so they are the first of these.
    let mut indices = Vec::new();
    // Dropped at the first element whose Xyce lead grouping is unknown:
    // `analyze_xyce_connectivity` refuses such a deck, so it has no count.
    let mut attachments = count_devices.then(DeviceAttachments::default);

    for element in elements {
        terminals.clear();
        extend_element_terminal_nodes(element, &mut terminals);
        indices.clear();
        indices.extend(terminals.iter().map(|node| union.ensure_node(node)));
        let node_indices = &indices[..element.nodes.len()];
        if attachments.is_some() && xyce_dc_lead_groups(element).is_err() {
            attachments = None;
        }
        if let Some(attachments) = &mut attachments {
            attachments.begin_device();
            for &index in &indices {
                attachments.attach(index, &element.name);
            }
        }
        if matches!(element.kind, ElementKind::Subcircuit { .. }) {
            // An X card still standing after flattening is a compiled module.
            module_terminal_nodes.extend_from_slice(node_indices);
        }
        let authorship = Authorship::of(element);
        let model_specific_leads = refuse_model_specific_leads(element).is_err();
        if model_specific_leads {
            analysis_complete = false;
        }
        for (&index, terminal) in indices.iter().zip(&terminals) {
            if authored.len() <= index {
                authored.resize(index + 1, false);
            }
            authored[index] |= authorship.covers(terminal);
            if model_specific_leads {
                uncertain_nodes.push(index);
            }
        }
        if matches!(element.kind, ElementKind::Subcircuit { .. })
            && let Some(conduction) = module_conduction(element)
        {
            // A module's terminal can carry a current the walk cannot see,
            // so the components it reaches are never refused before solving.
            module_current_nodes.extend(element.nodes.iter().map(String::as_str));
            union.join_groups(element, module_lead_groups(element, &conduction));
            continue;
        }
        match dc_conduction_groups(element, capacitor_ic_mode, inductor_ic_enforced) {
            Ok(LeadGroups::AllTerminals) => union.join_indices(node_indices),
            Ok(groups) => union.join_groups(element, groups),
            Err(_) => {
                analysis_complete = false;
                uncertain_nodes.extend_from_slice(&indices);
            }
        }
    }
    // The aliased net is node 0, so a terminal a card ties to node 0 by its
    // syntax alone is on it too.
    if let Some(reference) = reference
        && union.index_of("0").is_some()
        && union.index_of(reference).is_some()
    {
        union.union_nodes("0", reference);
    }

    // Classify whole DC-conductive components, not merely source terminals.
    // A nonzero current source whose output terminals belong to different
    // components injects current into each component without constraining its
    // common-mode voltage. Conversely, a source wholly inside one conductive
    // component contributes equal and opposite KCL terms to that component;
    // it can determine voltage differences but cannot make the arbitrary
    // common mode depend on the conditioning shunt.
    let mut current_driven_roots = BTreeSet::new();
    let mut controlled_current_roots = BTreeSet::new();
    for element in elements {
        let roots: BTreeSet<usize> = dc_current_constraint_nodes(element)
            .iter()
            .filter_map(|node| union.index_of(node))
            .map(|index| union.root_of(index))
            .collect();
        if roots.len() > 1 {
            if matches!(element.kind, ElementKind::CurrentSource(_)) {
                current_driven_roots.extend(roots);
            } else {
                controlled_current_roots.extend(roots);
            }
        }
    }
    controlled_current_roots.extend(
        module_current_nodes
            .iter()
            .filter_map(|node| union.index_of(node))
            .map(|index| union.root_of(index)),
    );

    let uncertain_roots: BTreeSet<usize> = uncertain_nodes
        .iter()
        .map(|index| union.root_of(*index))
        .collect();
    let one_device_terminal_nodes =
        attachments.map(|attachments| attachments.one_device_nodes(&union));

    let Some(ground) = union
        .index_of("0")
        .or_else(|| reference.and_then(|reference| union.index_of(reference)))
        .map(|index| union.root_of(index))
    else {
        // No ground reference at all. Circuit validation owns that report;
        // every node would otherwise be listed here.
        return Ok(DcGroundPathDiagnostics {
            one_device_terminal_nodes,
            ..Default::default()
        });
    };

    let floating: Vec<usize> = (0..union.names.len())
        // A module's ground lead names node 0 without an authored terminal.
        .filter(|index| {
            authored.get(*index).copied().unwrap_or(false) && union.root_of(*index) != ground
        })
        .filter(|index| !is_reference(union.name_at(*index), reference))
        .collect();
    let no_dc_path_nodes: Vec<String> = floating
        .iter()
        .map(|index| union.normalized_name(*index))
        .collect();

    let node_diagnostics = floating
        .iter()
        .zip(&no_dc_path_nodes)
        .map(|(index, node)| {
            let root = union.root_of(*index);
            let fatal = current_driven_roots.contains(&root)
                && !controlled_current_roots.contains(&root)
                && !uncertain_roots.contains(&root);
            DcGroundPathNodeDiagnostic {
                node: node.clone(),
                severity: if fatal {
                    DcGroundPathSeverity::FatalCurrentDriven
                } else {
                    DcGroundPathSeverity::WarningOnly
                },
            }
        })
        .collect();

    let mut component_index_by_root = BTreeMap::new();
    let mut floating_components: Vec<Vec<String>> = Vec::new();
    let module_roots: BTreeSet<usize> = module_terminal_nodes
        .iter()
        .map(|index| union.root_of(*index))
        .collect();
    let mut floating_component_is_certain = Vec::new();
    let mut floating_component_has_module_terminal = Vec::new();
    for (index, node) in floating.iter().zip(&no_dc_path_nodes) {
        let root = union.root_of(*index);
        let component_index = *component_index_by_root.entry(root).or_insert_with(|| {
            floating_components.push(Vec::new());
            floating_component_is_certain.push(!uncertain_roots.contains(&root));
            floating_component_has_module_terminal.push(module_roots.contains(&root));
            floating_components.len() - 1
        });
        floating_components[component_index].push(node.clone());
    }

    Ok(DcGroundPathDiagnostics {
        analysis_complete,
        no_dc_path_nodes,
        node_diagnostics,
        floating_components,
        floating_component_is_certain,
        floating_component_has_module_terminal,
        one_device_terminal_nodes,
    })
}

/// Which nodes on an element's card the deck's author wrote.
enum Authorship {
    All,
    /// A realization's own element: none of them.
    None,
    /// All but the nodes that start with this. A translated code model's own
    /// nodes are as private as a realization's: their operating point is set
    /// by the translation's equations, a held integrator state among them.
    AllBut(String),
}

impl Authorship {
    fn of(element: &Element) -> Self {
        use crate::netlist::ElementProvenance;

        match &element.provenance {
            ElementProvenance::GeneratedDynamicInternalNode { .. }
            | ElementProvenance::SynthesizedTransferState { .. }
            | ElementProvenance::GeneratedFrequencyResponseInput { .. }
            | ElementProvenance::GeneratedFrequencyResponseOutput { .. }
            | ElementProvenance::GeneratedVariableDelay { .. } => Self::None,
            ElementProvenance::TranslatedCodeModel { owner, .. } => {
                Self::AllBut(format!("{owner}.__"))
            }
            _ => Self::All,
        }
    }

    fn covers(&self, node: &str) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::AllBut(prefix) => {
                !(node.len() > prefix.len()
                    && node.is_char_boundary(prefix.len())
                    && node[..prefix.len()].eq_ignore_ascii_case(prefix))
            }
        }
    }
}

/// The terminals of a special-function card that only sense, and those that
/// drive against the last one, the common. A varistor drives terminal 7
/// alone, and its card grounds the others whatever its common is on.
fn special_function_terminals(
    function: crate::netlist::SpecialFunction,
    nodes: &[String],
) -> (&[String], &[String]) {
    let sensing = match function {
        crate::netlist::SpecialFunction::Varistor => 6,
        _ => 5,
    };
    nodes.split_at(nodes.len().min(sensing))
}

/// Output terminals whose DC equations prescribe current without constraining
/// voltage. Control terminals are intentionally excluded: sensing a voltage or
/// branch current does not drive the control node.
fn dc_current_constraint_nodes(element: &Element) -> &[String] {
    match &element.kind {
        ElementKind::CurrentSource(spec) if !independent_current_is_zero_at_dc(spec) => {
            &element.nodes
        }
        ElementKind::Cccs { .. }
        | ElementKind::Vccs { .. }
        | ElementKind::BehavioralCurrent { .. } => &element.nodes,
        _ => &[],
    }
}

/// The lead groups of a compiled module's instance whose DC conduction is
/// known: each tied set, and the grounded nodes with ground.
fn module_lead_groups<'a>(element: &'a Element, conduction: &ModuleDcConduction) -> LeadGroups<'a> {
    let node = |position: &usize| element.nodes.get(*position).map(String::as_str);
    let mut groups: Vec<Vec<&'a str>> = conduction
        .tied
        .iter()
        .map(|set| set.iter().filter_map(node).collect())
        .collect();
    let grounded: Vec<&'a str> = std::iter::once("0")
        .chain(conduction.grounded.iter().filter_map(node))
        .collect();
    if grounded.len() > 1 {
        groups.push(grounded);
    }
    LeadGroups::Listed(groups)
}

/// Whether an independent source is provably inactive during the DC solve.
///
/// File-backed PWL sources require the normal resource-bounded loader, so an
/// uncertain external waveform remains conservatively active. Every other
/// case below follows the source specification's canonical operating-point
/// semantics without performing I/O.
fn independent_current_is_zero_at_dc(spec: &super::SourceSpec) -> bool {
    match spec {
        super::SourceSpec::Distortion { inner, .. }
        | super::SourceSpec::RfPort { inner, .. }
        | super::SourceSpec::AcTransient {
            transient: inner, ..
        } => independent_current_is_zero_at_dc(inner),
        super::SourceSpec::Ac { .. } => true,
        super::SourceSpec::Dc(value)
        | super::SourceSpec::DcAc {
            dc_value: value, ..
        }
        | super::SourceSpec::DcTransient {
            dc_value: value, ..
        }
        | super::SourceSpec::DcAcTransient {
            dc_value: value, ..
        } => *value == 0.0,
        // The initial level cannot prove inactivity after a time advance.
        // The circuit build checks the actual DC current across components.
        _ if spec.uses_advanced_dc_bias() => false,
        super::SourceSpec::Pulse { v1, .. } | super::SourceSpec::Exp { v1, .. } => *v1 == 0.0,
        super::SourceSpec::ExpTrain(train) => train.v1 == 0.0,
        super::SourceSpec::Prbs(prbs) => prbs.value_and_slope(0.0, false).0 == 0.0,
        super::SourceSpec::Sin {
            offset,
            amplitude,
            phase,
            ..
        } => *offset + *amplitude * phase.sin() == 0.0,
        super::SourceSpec::MultiTone(source) => source.initial_value() == 0.0,
        super::SourceSpec::Pwl { points, .. } => {
            points.first().map_or(0.0, |(_, value)| *value) == 0.0
        }
        super::SourceSpec::Sffm { offset, .. } => *offset == 0.0,
        super::SourceSpec::Am { .. } | super::SourceSpec::TrNoise { .. } => true,
        super::SourceSpec::TrRandom { parameter2, .. } => *parameter2 == 0.0,
        super::SourceSpec::PwlFile { delay, .. } => *delay > 0.0,
        super::SourceSpec::Pat { .. } => false,
    }
}

/// A constant supply rail: one node a `V` card holds at a DC level above
/// ground, and the card that holds it.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct SupplyRail {
    /// The source card, upper-cased, so a diagnostic names what the author
    /// wrote rather than an index.
    pub source: String,
    /// The node the card holds, in the same normalized spelling the rest of
    /// this module's diagnostics use.
    pub node: String,
    /// The rail's DC level relative to ground, in volts. Always positive:
    /// ground and the rails below it are not supplies for a logic level.
    pub level: Value,
}

/// Which supply rails reach each node through the passive network.
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct SupplyReachability {
    rails_by_component: BTreeMap<usize, Vec<SupplyRail>>,
    component_by_node: HashMap<String, usize>,
}

impl SupplyReachability {
    /// The rails a resistive path joins to `node`, in deck order, one entry
    /// per source card.
    ///
    /// A node this circuit never mentions reaches nothing, which is the same
    /// answer as a node no rail reaches: the caller that has to pick a supply
    /// treats both as "the deck did not say".
    #[doc(hidden)]
    pub fn rails_reaching(&self, node: &str) -> &[SupplyRail] {
        self.component_by_node
            .get(&node_key(node))
            .and_then(|component| self.rails_by_component.get(component))
            .map_or(&[], Vec::as_slice)
    }
}

/// Find which supply rails reach each node through resistors and shorts.
///
/// This is a deliberately narrower walk than [`analyze_dc_ground_paths`]'s.
/// That one asks whether *anything* determines a node's DC voltage, so it must
/// tie a MOSFET's channel together and treat every element it cannot model as
/// conducting. Here the question is which rail a boundary net belongs to, and
/// a walk that conducted through channels and junctions would join a 1.8 V
/// core to a 5 V I/O ring through the first level shifter and then report both
/// rails on every net in the design. So the edges are the ones whose
/// conduction no bias decides -- resistors, inductors, and voltage sources
/// stating zero volts, which are shorts -- and none of them may pass through
/// ground, which every rail touches by definition.
///
/// A rail is an independent voltage source with a constant DC value and
/// exactly one terminal on ground. A source carrying a waveform is stimulus
/// rather than a supply: its level is a property of the excitation and not of
/// the design's power, so it is neither a rail nor an edge. A source between
/// two non-ground nodes states a difference and not a level, so it is neither
/// either.
///
/// Ground is the build's reference: `0` and its aliases, and `reference`, the
/// net a deck that names no node 0 has aliased to it. A rail stated against
/// that net is a rail exactly as one stated against `0` is.
#[doc(hidden)]
pub fn analyze_supply_reachability(
    elements: &[Element],
    reference: Option<&str>,
) -> SupplyReachability {
    let mut union = NodeUnion::default();
    for element in elements {
        union.collect_element_nodes(element);
    }
    for element in elements {
        for (left, right) in passive_short_pairs(element) {
            if is_reference(left, reference) || is_reference(right, reference) {
                continue;
            }
            union.union_nodes(left, right);
        }
    }

    let mut rails_by_component: BTreeMap<usize, Vec<SupplyRail>> = BTreeMap::new();
    for element in elements {
        let Some(rail) = supply_rail_of(element, reference) else {
            continue;
        };
        let Some(index) = union.index_by_key.get(&node_key(&rail.node)) else {
            continue;
        };
        rails_by_component
            .entry(union.root_of(*index))
            .or_default()
            .push(rail);
    }

    let component_by_node = union
        .index_by_key
        .iter()
        .map(|(key, index)| (key.clone(), union.root_of(*index)))
        .collect();

    SupplyReachability {
        rails_by_component,
        component_by_node,
    }
}

/// The node pairs an element shorts together regardless of bias.
fn passive_short_pairs(element: &Element) -> Vec<(&str, &str)> {
    let pair = || match element.nodes.as_slice() {
        [left, right, ..] => vec![(left.as_str(), right.as_str())],
        _ => Vec::new(),
    };
    match &element.kind {
        ElementKind::Resistor { .. }
        | ElementKind::Inductor { .. }
        | ElementKind::JilesAthertonInductor { .. } => pair(),
        // A source stating zero volts is a short -- an ammeter, usually. A
        // source stating anything else is a rail, and a rail is where the walk
        // stops rather than a wire it crosses.
        ElementKind::VoltageSource(spec) => match constant_dc_level(spec) {
            Some(0.0) => pair(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// The rail this element establishes, if it establishes one.
fn supply_rail_of(element: &Element, reference: Option<&str>) -> Option<SupplyRail> {
    let ElementKind::VoltageSource(spec) = &element.kind else {
        return None;
    };
    let level = constant_dc_level(spec)?;
    let [positive, negative] = element.nodes.as_slice() else {
        return None;
    };
    let (node, level) = match (
        is_reference(positive, reference),
        is_reference(negative, reference),
    ) {
        (false, true) => (positive, level),
        (true, false) => (negative, -level),
        _ => return None,
    };
    (level.is_finite() && level > 0.0).then(|| SupplyRail {
        source: element.name.to_ascii_uppercase(),
        node: normalize_node_name(node),
        level,
    })
}

/// The DC level of a source that carries no waveform and no AC excitation.
fn constant_dc_level(spec: &super::SourceSpec) -> Option<Value> {
    match spec {
        super::SourceSpec::Dc(value) => Some(*value),
        super::SourceSpec::DcAc {
            dc_value,
            ac_magnitude,
            ..
        } if *ac_magnitude == 0.0 => Some(*dc_value),
        _ => None,
    }
}

/// Terminal sets an element ties together through DC conduction.
///
/// An empty result means the element conducts between none of its terminals.
fn dc_conduction_groups(
    element: &Element,
    capacitor_ic_mode: CapacitorIcDcMode,
    inductor_ic_enforced: bool,
) -> Result<LeadGroups<'_>, ConnectivityAnalysisError> {
    if matches!(
        element.provenance,
        super::ElementProvenance::GeneratedDynamicStateDerivative {
            dc_determined: true,
            ..
        }
    ) {
        // This is not a claim that a behavioral source is a passive DC path.
        // The parser-certified controller-canonical derivative equations form a
        // nonsingular algebraic system at DC, so their state voltages are
        // determined without a physical shunt. Preserve that semantic fact
        // across the deliberately conservative conduction-only heuristic.
        return Ok(LeadGroups::AllTerminals);
    }
    let groups = match &element.kind {
        // A capacitor carrying an initial condition states a voltage across
        // itself. Xyce turns that into a branch constraint that holds during
        // the operating point, which does determine the far terminal; ngspice
        // saves it for a UIC transient instead and leaves the DC node free.
        // Treating it as conducting either way costs only detection on the
        // ngspice reading, where refusing would instead be wrong under Xyce's.
        // A held state's holds in every dialect.
        ElementKind::Capacitor {
            initial_voltage: Some(_),
            ..
        } if capacitor_ic_mode == CapacitorIcDcMode::EnforcedConstraint
            || element.holds_initial_condition() =>
        {
            return Ok(LeadGroups::AllTerminals);
        }
        // Open at DC: a capacitor blocks it, and a source that prescribes a
        // current leaves the voltage across itself free.
        ElementKind::Inductor {
            initial_current: Some(_),
            ..
        } if inductor_ic_enforced || element.holds_initial_condition() => Vec::new(),
        ElementKind::Capacitor { .. }
        | ElementKind::CurrentSource(_)
        | ElementKind::Cccs { .. }
        | ElementKind::Vccs { .. }
        | ElementKind::BehavioralCurrent { .. }
        | ElementKind::StateMachine(_) => Vec::new(),
        // A load conducts between its terminals whatever it sinks, as a
        // resistor does; its setpoint node is held by its own source.
        ElementKind::ElectronicLoad { .. } => vec![
            vec![element.nodes[0].as_str(), element.nodes[1].as_str()],
            element.nodes[2..].iter().map(String::as_str).collect(),
        ],
        ElementKind::Coupling { .. } => Vec::new(),
        // A controlled source's sense terminals draw no current, so only its
        // output pair can tie nodes together.
        ElementKind::Vcvs { .. } | ElementKind::VSwitch { .. } => {
            return Ok(LeadGroups::AllTerminals);
        }
        ElementKind::Subcircuit { .. }
        | ElementKind::DeferredTransfer { .. }
        | ElementKind::UrcLine(_)
        | ElementKind::VoltageSourceDeferred(_)
        | ElementKind::RfPortDeferred { .. }
        | ElementKind::CurrentSourceDeferred(_) => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: "element must be resolved during flattening".to_string(),
            });
        }
        ElementKind::Xspice { .. } => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: "code-model lead groups are model-specific".to_string(),
            });
        }
        // A special function's inputs only sense; its outputs drive against
        // the common terminal.
        ElementKind::SpecialFunction { function, .. } => {
            let (inputs, outputs) = special_function_terminals(*function, &element.nodes);
            let mut groups: Vec<Vec<&str>> =
                inputs.iter().map(|node| vec![node.as_str()]).collect();
            groups.push(outputs.iter().map(String::as_str).collect());
            groups
        }
        ElementKind::Mosfet { .. } if element.nodes.len() >= 4 => vec![
            vec![
                element.nodes[0].as_str(),
                element.nodes[2].as_str(),
                element.nodes[3].as_str(),
            ],
            vec![element.nodes[1].as_str()],
        ],
        ElementKind::Resistor { .. }
        | ElementKind::Inductor { .. }
        | ElementKind::JilesAthertonInductor { .. }
        | ElementKind::VoltageSource(_)
        | ElementKind::Diode { .. }
        | ElementKind::XyceMemristor { .. }
        // An N-port's DC behaviour is in its file, read when the circuit is
        // built; its leads are taken as joined, so no lead is called floating.
        | ElementKind::NPort { .. }
        | ElementKind::Ccvs { .. }
        | ElementKind::BehavioralVoltage { .. }
        | ElementKind::ISwitch { .. }
        | ElementKind::GenericSwitch { .. }
        | ElementKind::Bjt { .. }
        | ElementKind::Jfet { .. }
        | ElementKind::Mesfet { .. }
        | ElementKind::TransmissionLine { .. } => return Ok(LeadGroups::AllTerminals),
        ElementKind::Mosfet { .. } => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: format!(
                    "unexpected terminal count {} for native device",
                    element.nodes.len()
                ),
            });
        }
    };
    Ok(LeadGroups::Listed(groups))
}

fn xyce_dc_lead_groups(element: &Element) -> Result<LeadGroups<'_>, ConnectivityAnalysisError> {
    let all = || vec![element.nodes.iter().map(String::as_str).collect::<Vec<_>>()];
    let groups = match &element.kind {
        // Each lead is a group of its own, which joins nothing.
        ElementKind::Capacitor { .. } => Vec::new(),
        ElementKind::Bjt { .. } if element.nodes.len() >= 3 => {
            let mut groups = vec![vec![
                element.nodes[0].as_str(),
                element.nodes[1].as_str(),
                element.nodes[2].as_str(),
            ]];
            groups.extend(element.nodes[3..].iter().map(|node| vec![node.as_str()]));
            groups
        }
        ElementKind::Mosfet { .. } if element.nodes.len() >= 4 => vec![
            vec![element.nodes[0].as_str(), element.nodes[2].as_str()],
            vec![element.nodes[1].as_str()],
            vec![element.nodes[3].as_str()],
        ],
        ElementKind::Jfet { .. } | ElementKind::Mesfet { .. } if element.nodes.len() >= 3 => {
            vec![
                vec![element.nodes[0].as_str(), element.nodes[2].as_str()],
                vec![element.nodes[1].as_str()],
            ]
        }
        ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
            let mut groups = all();
            groups.push(vec![control_nodes.0.as_str(), control_nodes.1.as_str()]);
            groups
        }
        ElementKind::VSwitch {
            control_pos,
            control_neg,
            ..
        } => {
            let mut groups = all();
            groups.push(vec![control_pos.as_str(), control_neg.as_str()]);
            groups
        }
        ElementKind::TransmissionLine { .. } if element.nodes.len() >= 4 => vec![
            vec![element.nodes[0].as_str(), element.nodes[1].as_str()],
            vec![element.nodes[2].as_str(), element.nodes[3].as_str()],
        ],
        ElementKind::Coupling { .. } => Vec::new(),
        ElementKind::Subcircuit { .. }
        | ElementKind::DeferredTransfer { .. }
        | ElementKind::UrcLine(_)
        | ElementKind::VoltageSourceDeferred(_)
        | ElementKind::RfPortDeferred { .. }
        | ElementKind::CurrentSourceDeferred(_) => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: "element must be resolved during flattening".to_string(),
            });
        }
        ElementKind::Xspice { .. } => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: "code-model lead groups are model-specific".to_string(),
            });
        }
        // A load's terminals are a pair, and its setpoint node only senses.
        ElementKind::ElectronicLoad { .. } => vec![
            vec![element.nodes[0].as_str(), element.nodes[1].as_str()],
            element.nodes[2..].iter().map(String::as_str).collect(),
        ],
        // Each state-machine output is a current source between its two
        // nodes.
        ElementKind::StateMachine(_) => element
            .nodes
            .chunks(2)
            .map(|pair| pair.iter().map(String::as_str).collect())
            .collect(),
        // A special function's inputs only sense; its outputs drive against
        // the common terminal.
        ElementKind::SpecialFunction { function, .. } => {
            let (inputs, outputs) = special_function_terminals(*function, &element.nodes);
            let mut groups: Vec<Vec<&str>> =
                inputs.iter().map(|node| vec![node.as_str()]).collect();
            groups.push(outputs.iter().map(String::as_str).collect());
            groups
        }
        ElementKind::Resistor { .. }
        | ElementKind::Inductor { .. }
        | ElementKind::JilesAthertonInductor { .. }
        | ElementKind::VoltageSource(_)
        | ElementKind::CurrentSource(_)
        | ElementKind::Diode { .. }
        | ElementKind::XyceMemristor { .. }
        | ElementKind::NPort { .. }
        | ElementKind::Cccs { .. }
        | ElementKind::Ccvs { .. }
        | ElementKind::BehavioralVoltage { .. }
        | ElementKind::BehavioralCurrent { .. }
        | ElementKind::ISwitch { .. }
        | ElementKind::GenericSwitch { .. } => return Ok(LeadGroups::AllTerminals),
        ElementKind::Bjt { .. }
        | ElementKind::Mosfet { .. }
        | ElementKind::Jfet { .. }
        | ElementKind::Mesfet { .. }
        | ElementKind::TransmissionLine { .. } => {
            return Err(ConnectivityAnalysisError {
                element: element.name.clone(),
                reason: format!(
                    "unexpected terminal count {} for native device",
                    element.nodes.len()
                ),
            });
        }
    };
    Ok(LeadGroups::Listed(groups))
}

/// The terminals an element ties together.
enum LeadGroups<'a> {
    /// Every node on the element's card, as one group.
    AllTerminals,
    /// Only these sets.
    Listed(Vec<Vec<&'a str>>),
}

/// A node name that hashes and compares as its [`node_key`] does, without
/// owning one.
#[derive(Clone, Copy)]
struct NodeName<'a>(&'a str);

impl<'a> NodeName<'a> {
    fn new(name: &'a str) -> Self {
        Self(if is_ground_name(name) { "0" } else { name })
    }
}

impl PartialEq for NodeName<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}

impl Eq for NodeName<'_> {}

impl std::hash::Hash for NodeName<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // `new` has spelled every ground name `0`, so the key is the name
        // case-folded. Equal names have equal lengths, so a short name and a
        // long one need not hash alike.
        let mut buffer = [0_u8; 64];
        match buffer.get_mut(..self.0.len()) {
            Some(key) => {
                key.copy_from_slice(self.0.as_bytes());
                key.make_ascii_uppercase();
                state.write(key);
                state.write_u8(0xff);
            }
            None => self.0.to_ascii_uppercase().hash(state),
        }
    }
}

/// The nets of a walk over a deck's elements: the deck's own spellings, keyed
/// and joined by index.
#[derive(Default)]
struct TerminalNodes<'a> {
    /// Fx-hashed: a walk keys every terminal of every element here.
    index_by_name: rustc_hash::FxHashMap<NodeName<'a>, usize>,
    names: Vec<NodeName<'a>>,
    parents: Vec<usize>,
    ranks: Vec<u8>,
}

impl<'a> TerminalNodes<'a> {
    fn with_capacity(nets: usize) -> Self {
        Self {
            index_by_name: rustc_hash::FxHashMap::with_capacity_and_hasher(
                nets,
                Default::default(),
            ),
            names: Vec::with_capacity(nets),
            parents: Vec::with_capacity(nets),
            ranks: Vec::with_capacity(nets),
        }
    }

    fn index_of(&self, name: &'a str) -> Option<usize> {
        self.index_by_name.get(&NodeName::new(name)).copied()
    }

    fn ensure_node(&mut self, name: &'a str) -> usize {
        let name = NodeName::new(name);
        let next = self.names.len();
        match self.index_by_name.entry(name) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(next);
                self.names.push(name);
                self.parents.push(next);
                self.ranks.push(0);
                next
            }
        }
    }

    /// The first spelling of a net, `0` for ground.
    fn name_at(&self, index: usize) -> &'a str {
        self.names[index].0
    }

    fn normalized_name(&self, index: usize) -> String {
        self.name_at(index).to_ascii_uppercase()
    }

    fn find(&mut self, index: usize) -> usize {
        let parent = self.parents[index];
        if parent == index {
            return index;
        }
        let root = self.find(parent);
        self.parents[index] = root;
        root
    }

    fn root_of(&self, mut index: usize) -> usize {
        while self.parents[index] != index {
            index = self.parents[index];
        }
        index
    }

    fn union_nodes(&mut self, left: &'a str, right: &'a str) {
        let left = self.ensure_node(left);
        let right = self.ensure_node(right);
        self.union_indices(left, right);
    }

    fn union_indices(&mut self, left: usize, right: usize) {
        let mut left_root = self.find(left);
        let mut right_root = self.find(right);
        if left_root == right_root {
            return;
        }
        if self.ranks[left_root] < self.ranks[right_root] {
            std::mem::swap(&mut left_root, &mut right_root);
        }
        self.parents[right_root] = left_root;
        if self.ranks[left_root] == self.ranks[right_root] {
            self.ranks[left_root] += 1;
        }
    }

    /// Join already keyed nets as [`Self::join_groups`] joins one group of
    /// names: each to the first.
    fn join_indices(&mut self, indices: &[usize]) {
        if let Some((&first, rest)) = indices.split_first() {
            for &index in rest {
                self.union_indices(first, index);
            }
        }
    }

    fn join_groups(&mut self, element: &'a Element, groups: LeadGroups<'a>) {
        match groups {
            LeadGroups::AllTerminals => {
                if let Some((first, rest)) = element.nodes.split_first() {
                    for node in rest {
                        self.union_nodes(first, node);
                    }
                }
            }
            LeadGroups::Listed(groups) => {
                for group in groups {
                    if let Some((first, rest)) = group.split_first() {
                        for node in rest {
                            self.union_nodes(first, node);
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct NodeEntry {
    parent: usize,
    rank: u8,
    original: String,
    representative: String,
}

/// Collapse nodes connected by explicit zero/near-zero resistors, matching
/// Xyce's opt-in supernode topology reduction.
pub fn reduce_supernode_topology(
    elements: Vec<Element>,
    zero_resistance_tol: Value,
) -> TopologyReduction {
    let tolerance = zero_resistance_tol.max(0.0);
    let mut union = NodeUnion::default();
    let mut has_short_resistors = false;

    for element in &elements {
        union.collect_element_nodes(element);
    }

    for element in &elements {
        if is_supernode_short_resistor(element, tolerance) {
            has_short_resistors = true;
            if element.nodes.len() >= 2
                && !is_ground_name(&element.nodes[0])
                && !is_ground_name(&element.nodes[1])
            {
                union.union_nodes(&element.nodes[0], &element.nodes[1]);
            }
        }
    }

    if !union.has_collapses() && !has_short_resistors {
        return TopologyReduction { elements };
    }

    union.finalize_representatives();

    let elements = elements
        .into_iter()
        .map(|element| union.remap_element(element))
        .filter(|element| {
            !is_supernode_short_resistor(element, tolerance) && !collapsed_noop_element(element)
        })
        .collect();

    TopologyReduction { elements }
}

#[derive(Debug, Default)]
struct NodeUnion {
    entries: Vec<NodeEntry>,
    index_by_key: HashMap<String, usize>,
    collapsed: bool,
}

impl NodeUnion {
    fn collect_element_nodes(&mut self, element: &Element) {
        for node in all_element_terminal_nodes(element) {
            self.ensure_node(node);
        }
    }

    /// The index of the node `name` keys, if it has one.
    fn index_of(&self, name: &str) -> Option<usize> {
        with_node_key(name, |key| self.index_by_key.get(key).copied())
    }

    fn ensure_node(&mut self, name: &str) -> usize {
        if let Some(index) = self.index_of(name) {
            return index;
        }

        let key = node_key(name);
        let index = self.entries.len();
        self.entries.push(NodeEntry {
            parent: index,
            rank: 0,
            original: normalize_node_name(name),
            representative: normalize_node_name(name),
        });
        self.index_by_key.insert(key, index);
        index
    }

    fn find(&mut self, index: usize) -> usize {
        let parent = self.entries[index].parent;
        if parent == index {
            return index;
        }
        let root = self.find(parent);
        self.entries[index].parent = root;
        root
    }

    fn root_of(&self, mut index: usize) -> usize {
        while self.entries[index].parent != index {
            index = self.entries[index].parent;
        }
        index
    }

    fn union_nodes(&mut self, left: &str, right: &str) {
        let left = self.ensure_node(left);
        let right = self.ensure_node(right);
        let mut left_root = self.find(left);
        let mut right_root = self.find(right);
        if left_root == right_root {
            return;
        }

        self.collapsed = true;
        if self.entries[left_root].rank < self.entries[right_root].rank {
            std::mem::swap(&mut left_root, &mut right_root);
        }
        self.entries[right_root].parent = left_root;
        if self.entries[left_root].rank == self.entries[right_root].rank {
            self.entries[left_root].rank += 1;
        }
    }

    fn has_collapses(&self) -> bool {
        self.collapsed
    }

    fn finalize_representatives(&mut self) {
        for index in 0..self.entries.len() {
            self.find(index);
        }

        let mut representatives: HashMap<usize, String> = HashMap::new();
        for index in 0..self.entries.len() {
            let root = self.entries[index].parent;
            let original = self.entries[index].original.clone();
            representatives
                .entry(root)
                .and_modify(|current| {
                    if should_replace_representative(current, &original) {
                        *current = original.clone();
                    }
                })
                .or_insert(original);
        }

        for index in 0..self.entries.len() {
            let root = self.entries[index].parent;
            if let Some(representative) = representatives.get(&root) {
                self.entries[index].representative = representative.clone();
            }
        }
    }

    fn remap_node(&self, name: &str) -> String {
        let key = node_key(name);
        let Some(index) = self.index_by_key.get(&key).copied() else {
            return normalize_node_name(name);
        };
        let root = self.root_of(index);
        self.entries[root].representative.clone()
    }

    fn remap_element(&self, mut element: Element) -> Element {
        for node in &mut element.nodes {
            *node = self.remap_node(node);
        }

        element.kind = match element.kind {
            ElementKind::BehavioralVoltage {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralVoltage {
                expression: remap_behavioral_voltage_probes(&expression, |node| {
                    self.remap_node(node)
                }),
                tc1,
                tc2,
                multiplicity,
                jacobian,
            },
            ElementKind::BehavioralCurrent {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            } => ElementKind::BehavioralCurrent {
                expression: remap_behavioral_voltage_probes(&expression, |node| {
                    self.remap_node(node)
                }),
                tc1,
                tc2,
                multiplicity,
                jacobian,
            },
            ElementKind::Vcvs {
                gain,
                gain_expr,
                control_nodes,
            } => ElementKind::Vcvs {
                gain,
                gain_expr,
                control_nodes: (
                    self.remap_node(&control_nodes.0),
                    self.remap_node(&control_nodes.1),
                ),
            },
            ElementKind::Vccs {
                transconductance,
                transconductance_expr,
                multiplicity,
                control_nodes,
            } => ElementKind::Vccs {
                transconductance,
                transconductance_expr,
                multiplicity,
                control_nodes: (
                    self.remap_node(&control_nodes.0),
                    self.remap_node(&control_nodes.1),
                ),
            },
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                model,
                initial_state,
            } => ElementKind::VSwitch {
                control_pos: self.remap_node(&control_pos),
                control_neg: self.remap_node(&control_neg),
                model,
                initial_state,
            },
            ElementKind::GenericSwitch {
                model,
                control_expression,
                initial_state,
            } => ElementKind::GenericSwitch {
                model,
                control_expression: remap_behavioral_voltage_probes(&control_expression, |node| {
                    self.remap_node(node)
                }),
                initial_state,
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
            } => ElementKind::Xspice {
                model,
                pspice_u_timing,
                ports: ports
                    .into_iter()
                    .map(|port| self.remap_xspice_port(port))
                    .collect(),
                params,
                expr_params,
                string_params,
                string_expr_params,
                string_vector_params,
                string_vector_expr_params,
                real_vector_params,
                real_vector_expr_params,
            },
            other => other,
        };

        element
    }

    fn remap_xspice_port(&self, port: XspicePort) -> XspicePort {
        match port {
            XspicePort::Analog(name) => XspicePort::Analog(self.remap_node(&name)),
            XspicePort::ExplicitVoltage(name) => {
                XspicePort::ExplicitVoltage(self.remap_node(&name))
            }
            XspicePort::Digital(name) => XspicePort::Digital(self.remap_node(&name)),
            XspicePort::ExplicitDigital(name) => {
                XspicePort::ExplicitDigital(self.remap_node(&name))
            }
            XspicePort::DigitalInverted(name) => {
                XspicePort::DigitalInverted(self.remap_node(&name))
            }
            XspicePort::AnalogVector(nodes) => XspicePort::AnalogVector(
                nodes
                    .into_iter()
                    .map(|node| self.remap_node(&node))
                    .collect(),
            ),
            XspicePort::DigitalVector(nodes) => XspicePort::DigitalVector(
                nodes
                    .into_iter()
                    .map(|node| self.remap_node(&node))
                    .collect(),
            ),
            XspicePort::DigitalVectorMixed(nodes) => XspicePort::DigitalVectorMixed(
                nodes
                    .into_iter()
                    .map(|node| XspiceDigitalNode::new(self.remap_node(&node.name), node.inverted))
                    .collect(),
            ),
            XspicePort::Conductance(name) => XspicePort::Conductance(self.remap_node(&name)),
            XspicePort::Current(name) => XspicePort::Current(self.remap_node(&name)),
            XspicePort::VoltageName(name) => XspicePort::VoltageName(name),
            XspicePort::DifferentialVoltage { pos, neg } => XspicePort::DifferentialVoltage {
                pos: self.remap_node(&pos),
                neg: self.remap_node(&neg),
            },
            XspicePort::DifferentialCurrent { pos, neg } => XspicePort::DifferentialCurrent {
                pos: self.remap_node(&pos),
                neg: self.remap_node(&neg),
            },
            XspicePort::DifferentialConductance { pos, neg } => {
                XspicePort::DifferentialConductance {
                    pos: self.remap_node(&pos),
                    neg: self.remap_node(&neg),
                }
            }
            XspicePort::Hybrid(name) => XspicePort::Hybrid(self.remap_node(&name)),
            XspicePort::DifferentialHybrid { pos, neg } => XspicePort::DifferentialHybrid {
                pos: self.remap_node(&pos),
                neg: self.remap_node(&neg),
            },
            XspicePort::Null => XspicePort::Null,
        }
    }
}

fn is_supernode_short_resistor(element: &Element, tolerance: Value) -> bool {
    let ElementKind::Resistor {
        value,
        value_expr,
        model,
        ..
    } = &element.kind
    else {
        return false;
    };

    model.is_none() && value_expr.is_none() && value.is_finite() && value.abs() <= tolerance
}

fn collapsed_noop_element(element: &Element) -> bool {
    if !first_two_nodes_collapsed(element) {
        return false;
    }

    match &element.kind {
        ElementKind::Resistor { .. } => true,
        ElementKind::Capacitor {
            initial_voltage, ..
        } => initial_voltage.is_none_or(|value| value == 0.0),
        _ => false,
    }
}

fn first_two_nodes_collapsed(element: &Element) -> bool {
    element.nodes.len() >= 2 && node_key(&element.nodes[0]) == node_key(&element.nodes[1])
}

fn normalize_node_name(name: &str) -> String {
    if is_ground_name(name) {
        "0".to_string()
    } else {
        name.to_ascii_uppercase()
    }
}

fn node_key(name: &str) -> String {
    if is_ground_name(name) {
        "0".to_string()
    } else {
        name.to_ascii_uppercase()
    }
}

/// Read `name`'s [`node_key`] without allocating it, for a name short
/// enough to case-fold in place.
fn with_node_key<R>(name: &str, read: impl FnOnce(&str) -> R) -> R {
    if is_ground_name(name) {
        return read("0");
    }
    let mut buffer = [0_u8; 64];
    let Some(key) = buffer.get_mut(..name.len()) else {
        return read(&name.to_ascii_uppercase());
    };
    key.copy_from_slice(name.as_bytes());
    key.make_ascii_uppercase();
    // ASCII case folding leaves every other byte as it was.
    match std::str::from_utf8(key) {
        Ok(key) => read(key),
        Err(_) => read(&name.to_ascii_uppercase()),
    }
}

fn is_ground_name(name: &str) -> bool {
    crate::naming::is_spice_ground_name(name)
}

/// Whether `name` is the build's node 0: ground by name, or `reference`, the
/// net a deck that names no node 0 has aliased to it. Nets compare as
/// [`node_key`] compares them, without regard to case.
fn is_reference(name: &str, reference: Option<&str>) -> bool {
    is_ground_name(name) || reference.is_some_and(|reference| reference.eq_ignore_ascii_case(name))
}

fn should_replace_representative(current: &str, candidate: &str) -> bool {
    if is_ground_name(current) {
        return false;
    }
    is_ground_name(candidate)
}

fn remap_behavioral_voltage_probes(
    expression: &str,
    remap_node: impl Fn(&str) -> String,
) -> String {
    let chars: Vec<char> = expression.chars().collect();
    let mut out = String::with_capacity(expression.len());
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

            if ident.eq_ignore_ascii_case("V")
                && ws_idx < chars.len()
                && chars[ws_idx] == '('
                && let Some((inner, end_idx)) = extract_parenthesized(&chars, ws_idx)
            {
                out.push_str(&ident);
                out.push('(');
                out.push_str(&remap_voltage_probe_args(&inner, &remap_node));
                out.push(')');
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

fn remap_voltage_probe_args(inner: &str, remap_node: &impl Fn(&str) -> String) -> String {
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() == 1 {
        return remap_probe_node(parts[0], remap_node);
    }
    if parts.len() == 2 {
        let pos = remap_probe_node(parts[0], remap_node);
        let neg = remap_probe_node(parts[1], remap_node);
        return format!("{pos},{neg}");
    }
    inner.to_string()
}

fn remap_probe_node(raw: &str, remap_node: &impl Fn(&str) -> String) -> String {
    if raw.is_empty() || !is_simple_probe_name(raw) {
        return raw.to_string();
    }
    remap_node(raw)
}

/// A probed name, which may carry signs: LTspice nets such as `IN+` and `-V`.
fn is_simple_probe_name(raw: &str) -> bool {
    raw.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '#' | ':' | '$' | '+' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlist::{Netlist, flatten_netlist_with_models};

    #[test]
    fn xyce_connectivity_reports_one_device_and_capacitor_only_global_nodes() {
        let deck = "connectivity diagnostics\n\
                    V1 root 0 1\n\
                    Rbad root BAD_ONE 10\n\
                    X1 root CELL\n\
                    X2 root CELL\n\
                    X3 root CELL\n\
                    X4 root CELL\n\
                    .subckt CELL p\n\
                    Cbad p $G_BAD_PATH 1p\n\
                    .ends\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;

        let diagnostics = analyze_xyce_connectivity(&flat).expect("topology is supported");
        assert_eq!(
            diagnostics.one_device_terminal_nodes,
            vec!["BAD_ONE".to_string()]
        );
        assert_eq!(
            diagnostics.no_dc_path_nodes,
            vec!["$G_BAD_PATH".to_string()]
        );
    }

    /// The DC walk's device count is the Xyce connectivity analysis's: the
    /// same nodes, sorted, and none where that analysis refuses the deck.
    #[test]
    fn dc_walk_counts_one_device_nodes_as_the_xyce_analysis_does() {
        let counted = |deck: &str, reference: Option<&str>| {
            let netlist = Netlist::parse(deck).expect("deck parses");
            let flat = flatten_netlist_with_models(&netlist)
                .expect("deck flattens")
                .elements;
            let walk = |count_devices| {
                analyze_dc_ground_paths_with_ic_modes(
                    &flat,
                    CapacitorIcDcMode::EnforcedConstraint,
                    false,
                    reference,
                    &|_| None,
                    count_devices,
                )
                .expect("topology is supported")
            };
            let uncounted = walk(false);
            assert_eq!(uncounted.one_device_terminal_nodes, None);
            let counted = walk(true);
            assert_eq!(
                DcGroundPathDiagnostics {
                    one_device_terminal_nodes: None,
                    ..counted.clone()
                },
                uncounted,
                "counting devices leaves the DC diagnostics as they were"
            );
            let xyce = analyze_xyce_connectivity(&flat)
                .ok()
                .map(|diagnostics| diagnostics.one_device_terminal_nodes);
            assert_eq!(counted.one_device_terminal_nodes, xyce);
            counted.one_device_terminal_nodes
        };

        // Lowercase spellings, a device on one node twice, a controlled
        // source's sense pair, and a node only a capacitor reaches.
        let mixed = "one-device nodes\n\
                     V1 in 0 1\n\
                     R1 in zz 1k\n\
                     Rloop loop loop 1k\n\
                     E1 out 0 sense1 sense2 2\n\
                     Rsense sense1 0 1k\n\
                     Cfloat lonely in 1p\n\
                     Rbad IN bad_one 10\n\
                     .end\n";
        assert_eq!(
            counted(mixed, None),
            Some(
                ["BAD_ONE", "LONELY", "LOOP", "OUT", "SENSE2", "ZZ"]
                    .map(String::from)
                    .to_vec()
            )
        );
        // A deck that names no node 0 counts its reference net as any other.
        assert_eq!(
            counted(
                "no ground\nV1 a b 1\nR1 a b 1k\nR2 b c 1k\n.end\n",
                Some("b")
            ),
            Some(vec!["C".to_string()])
        );
        // An XSPICE code model's lead groups are its own: no count.
        let xspice = "code model\n\
                      V1 in 0 1\n\
                      A1 in out amp\n\
                      .model amp gain(gain=2)\n\
                      R1 out 0 1k\n\
                      .end\n";
        assert_eq!(counted(xspice, None), None);
    }

    fn dc_ground_paths_of(deck: &str) -> Vec<String> {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        analyze_dc_ground_paths(&flat, None)
            .expect("topology is supported")
            .no_dc_path_nodes
    }

    fn dc_ground_path_diagnostics_of(deck: &str) -> DcGroundPathDiagnostics {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        analyze_dc_ground_paths(&flat, None).expect("topology is supported")
    }

    fn xspice_test_element(name: &str, ports: Vec<XspicePort>) -> Element {
        Element {
            name: name.to_string(),
            kind: ElementKind::Xspice {
                model: "test_model".to_string(),
                pspice_u_timing: None,
                ports,
                params: Vec::new(),
                expr_params: Vec::new(),
                string_params: Vec::new(),
                string_expr_params: Vec::new(),
                string_vector_params: Vec::new(),
                string_vector_expr_params: Vec::new(),
                real_vector_params: Vec::new(),
                real_vector_expr_params: Vec::new(),
            },
            nodes: Vec::new(),
            provenance: crate::netlist::ElementProvenance::Authored,
        }
    }

    #[test]
    fn unsupported_element_taints_only_the_components_it_touches() {
        let netlist = Netlist::parse(
            "partial topology with independent resistor island\n\
             i1 0 a dc 1m\n\
             r1 a b 1k\n\
             c1 b 0 1u\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let mut elements = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        elements.push(xspice_test_element(
            "Amodel",
            vec![XspicePort::DifferentialConductance {
                pos: "X".to_string(),
                neg: "0".to_string(),
            }],
        ));

        let diagnostics =
            analyze_dc_ground_paths(&elements, None).expect("partial analysis succeeds");
        assert!(!diagnostics.analysis_complete);
        let component = diagnostics
            .floating_components
            .iter()
            .position(|nodes| *nodes == ["A", "B"])
            .expect("resistor island is retained");
        assert!(diagnostics.floating_component_is_certain[component]);
        assert_eq!(diagnostics.fatal_nodes().collect::<Vec<_>>(), ["A", "B"]);

        let xspice_component = diagnostics
            .floating_components
            .iter()
            .position(|nodes| *nodes == ["X"])
            .expect("XSPICE terminal remains visible for warnings");
        assert!(!diagnostics.floating_component_is_certain[xspice_component]);
    }

    /// A compiled module's terminal is decided by the module's equations, not
    /// by anything this walk can see: `V(o) <+ x` in `x1 in o vo4` holds `o`
    /// from ground. Any deck with a grounded element used to report `O` as
    /// lacking a DC path (twice: the result fingerprint rebuilt the circuit).
    /// The component stays in the data for the post-solve audit and is no
    /// longer reported; a genuinely floating capacitor midpoint still is.
    #[test]
    fn a_compiled_module_terminal_is_not_reported_without_a_dc_path() {
        let netlist = Netlist::parse(
            "module output beside a floating capacitor midpoint\n\
             v1 in 0 sin(0 1 1k)\n\
             c1 in mid 1u\n\
             c2 mid 0 1u\n\
             .end\n",
        )
        .expect("deck parses");
        let mut elements = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        elements.push(Element {
            name: "X1".to_string(),
            kind: ElementKind::Subcircuit {
                subckt_name: "vo4".to_string(),
                params: Vec::new(),
            },
            nodes: vec!["IN".to_string(), "O".to_string()],
            provenance: crate::netlist::ElementProvenance::Authored,
        });

        let diagnostics =
            analyze_dc_ground_paths(&elements, None).expect("partial analysis succeeds");
        assert_eq!(diagnostics.no_dc_path_nodes, ["MID", "O"]);
        assert_eq!(
            diagnostics.floating_component_has_module_terminal,
            [false, true]
        );
        assert_eq!(
            diagnostics.reported_no_dc_path_nodes().collect::<Vec<_>>(),
            ["MID"]
        );
    }

    #[test]
    fn unsupported_element_suppresses_fatal_precheck_on_its_component() {
        let netlist = Netlist::parse(
            "current source may be grounded by model-specific conductance\n\
             i1 0 out dc 1m\n\
             c1 out 0 1u\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let mut elements = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        elements.push(xspice_test_element(
            "Aconductance",
            vec![XspicePort::DifferentialConductance {
                pos: "OUT".to_string(),
                neg: "0".to_string(),
            }],
        ));

        let diagnostics =
            analyze_dc_ground_paths(&elements, None).expect("partial analysis succeeds");
        assert_eq!(diagnostics.no_dc_path_nodes, ["OUT"]);
        assert!(diagnostics.fatal_nodes().next().is_none());
        assert_eq!(diagnostics.floating_component_is_certain, [false]);
    }

    #[test]
    fn passive_capacitor_midpoint_is_warning_only() {
        let diagnostics = dc_ground_path_diagnostics_of(
            "passive floating capacitor midpoint\n\
             v1 in 0 dc 1\n\
             c1 in mid 1u\n\
             c2 mid 0 1u\n\
             .op\n\
             .end\n",
        );

        assert_eq!(
            diagnostics.node_diagnostics,
            vec![DcGroundPathNodeDiagnostic {
                node: "MID".to_string(),
                severity: DcGroundPathSeverity::WarningOnly,
            }]
        );
        assert!(diagnostics.fatal_nodes().next().is_none());
    }

    #[test]
    fn current_drive_makes_the_whole_floating_conductive_component_fatal() {
        let diagnostics = dc_ground_path_diagnostics_of(
            "current-driven floating resistor island\n\
             i1 0 a dc 1m\n\
             r1 a b 1k\n\
             c1 b 0 1u\n\
             .op\n\
             .end\n",
        );

        assert_eq!(diagnostics.no_dc_path_nodes, ["A", "B"]);
        assert_eq!(diagnostics.fatal_nodes().collect::<Vec<_>>(), ["A", "B"]);
        assert!(
            diagnostics.node_diagnostics.iter().all(|diagnostic| {
                diagnostic.severity == DcGroundPathSeverity::FatalCurrentDriven
            })
        );
    }

    #[test]
    fn current_source_inside_one_floating_component_is_warning_only() {
        let diagnostics = dc_ground_path_diagnostics_of(
            "internal current source on floating resistor island\n\
             vref ref 0 0\n\
             i1 a b dc 1m\n\
             r1 a b 1k\n\
             c1 a 0 1u\n\
             c2 b 0 1u\n\
             .op\n\
             .end\n",
        );

        assert_eq!(diagnostics.no_dc_path_nodes, ["A", "B"]);
        assert!(diagnostics.fatal_nodes().next().is_none());
        assert!(
            diagnostics
                .node_diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity == DcGroundPathSeverity::WarningOnly)
        );
    }

    #[test]
    fn zero_dc_independent_current_sources_are_warning_only() {
        for source in ["i1 0 out dc 0", "i1 0 out ac 1"] {
            let diagnostics = dc_ground_path_diagnostics_of(&format!(
                "zero operating-point current\n\
                 vref ref 0 0\n\
                 {source}\n\
                 c1 out 0 1u\n\
                 .op\n\
                 .end\n"
            ));

            assert_eq!(diagnostics.no_dc_path_nodes, ["OUT"]);
            assert_eq!(
                diagnostics.node_diagnostics,
                [DcGroundPathNodeDiagnostic {
                    node: "OUT".to_string(),
                    severity: DcGroundPathSeverity::WarningOnly,
                }]
            );
        }
    }

    #[test]
    fn dc_ground_paths_flag_a_node_fed_only_by_a_current_source() {
        // The Xyce lead-group analysis puts both leads of a current source in
        // one group and so reports nothing here, which is why this analysis
        // exists: a prescribed current fixes no voltage.
        let deck = "current source into a floating capacitor\n\
                    i1 0 out dc 1m\n\
                    c1 out 0 1u\n\
                    .op\n\
                    .end\n";
        assert_eq!(dc_ground_paths_of(deck), vec!["OUT".to_string()]);
    }

    #[test]
    fn dc_ground_paths_keep_mos_gates_isolated() {
        let mos = "current-driven MOS gate\n\
                   vdd d 0 1\n\
                   i1 0 g 1m\n\
                   m1 d g 0 0 nch\n\
                   .model nch nmos level=1\n\
                   .op\n\
                   .end\n";
        assert_eq!(dc_ground_paths_of(mos), ["G"]);
    }

    #[test]
    fn dc_ground_paths_accept_a_resistive_bleed_to_ground() {
        let deck = "bleed resistor pins the node\n\
                    i1 0 out dc 1m\n\
                    c1 out 0 1u\n\
                    r1 out 0 1g\n\
                    .op\n\
                    .end\n";
        assert!(dc_ground_paths_of(deck).is_empty());
    }

    #[test]
    fn dc_ground_paths_flag_the_midpoint_of_series_capacitors() {
        let deck = "series capacitors leave the midpoint free\n\
                    v1 in 0 dc 1\n\
                    c1 in mid 1u\n\
                    c2 mid 0 1u\n\
                    .op\n\
                    .end\n";
        assert_eq!(dc_ground_paths_of(deck), vec!["MID".to_string()]);
    }

    #[test]
    fn dc_ground_paths_reach_ground_through_a_resistor_chain() {
        // OUT reaches ground the long way, through R1 and the source branch.
        let deck = "capacitor hangs off a resistively driven node\n\
                    v1 in 0 dc 1\n\
                    r1 in out 1k\n\
                    c1 out 0 1u\n\
                    .op\n\
                    .end\n";
        assert!(dc_ground_paths_of(deck).is_empty());
    }

    #[test]
    fn dc_ground_paths_treat_a_mosfet_channel_as_conducting() {
        // A CMOS output node is driven only through drain terminals. Xyce's
        // lead groups split drain from source and would flag it; conduction
        // must not, or ordinary logic gates would be refused.
        let deck = "cmos inverter output\n\
                    vdd vdd 0 dc 5\n\
                    vin in 0 dc 0\n\
                    m1 out in 0 0 nch w=1u l=1u\n\
                    m2 out in vdd vdd pch w=2u l=1u\n\
                    c1 out 0 1p\n\
                    .model nch nmos level=1\n\
                    .model pch pmos level=1\n\
                    .op\n\
                    .end\n";
        assert!(dc_ground_paths_of(deck).is_empty());
    }

    #[test]
    fn dc_ground_paths_flag_a_node_driven_only_by_a_controlled_current_source() {
        // G1 prescribes a current into OUT and pins nothing, so OUT floats
        // even though its controlling branch is well grounded.
        let deck = "transconductance drive with no load to ground\n\
                    v1 sense 0 dc 1\n\
                    r1 sense 0 1k\n\
                    g1 out 0 sense 0 1m\n\
                    c1 out 0 1u\n\
                    .op\n\
                    .end\n";
        assert_eq!(dc_ground_paths_of(deck), vec!["OUT".to_string()]);
    }

    #[test]
    fn dc_ground_paths_accept_a_capacitor_carrying_an_initial_condition() {
        // Xyce holds `IC=` as a branch constraint through the operating point,
        // so the far terminal is determined and must not be refused.
        let deck = "capacitor initial condition pins the far terminal\n\
                    v1 fixed 0 1\n\
                    c1 fixed floating 1u ic=0\n\
                    .op\n\
                    .end\n";
        assert!(dc_ground_paths_of(deck).is_empty());
    }

    #[test]
    fn capacitor_initial_condition_topology_follows_the_selected_dc_contract() {
        let deck = "capacitor initial condition dialect contract\n\
                    i1 0 out 1m\n\
                    c1 out 0 1u ic=0\n\
                    .op\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;

        let enforced = analyze_dc_ground_paths_with_ic_modes(
            &flat,
            CapacitorIcDcMode::EnforcedConstraint,
            false,
            None,
            &|_| None,
            false,
        )
        .expect("Xyce capacitor-IC topology is supported");
        assert!(enforced.no_dc_path_nodes.is_empty());

        let seed_only = analyze_dc_ground_paths_with_ic_modes(
            &flat,
            CapacitorIcDcMode::TransientSeedOnly,
            false,
            None,
            &|_| None,
            false,
        )
        .expect("transient-only capacitor-IC topology is supported");
        assert_eq!(seed_only.no_dc_path_nodes, ["OUT"]);
        assert_eq!(seed_only.fatal_nodes().collect::<Vec<_>>(), ["OUT"]);
    }

    #[test]
    fn dc_ground_paths_stay_silent_without_a_ground_reference() {
        // Circuit validation owns the missing-ground report; listing every
        // node here would bury it.
        let deck = "no ground node at all\n\
                    v1 a b dc 1\n\
                    r1 a b 1k\n\
                    .op\n\
                    .end\n";
        assert!(dc_ground_paths_of(deck).is_empty());
    }

    /// A deck that names no node 0 is judged against the net the build aliases
    /// to it, as a deck naming `0` is against `0`: `b` floats from `ref`, and a
    /// rail stated against `ref` reaches `a`.
    #[test]
    fn an_aliased_reference_is_ground_to_both_walks() {
        let deck = "aliased reference\n\
                    v1 vdd ref dc 1.8\n\
                    r1 vdd a 1k\n\
                    r2 a ref 1k\n\
                    i1 ref b 1m\n\
                    c1 b ref 1p\n\
                    .op\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        let paths = |reference| {
            analyze_dc_ground_paths_with_ic_modes(
                &flat,
                CapacitorIcDcMode::EnforcedConstraint,
                false,
                reference,
                &|_| None,
                false,
            )
            .expect("topology is supported")
        };
        assert!(paths(None).no_dc_path_nodes.is_empty());
        let aliased = paths(Some("ref"));
        assert_eq!(aliased.no_dc_path_nodes, ["B"]);
        assert_eq!(aliased.fatal_nodes().collect::<Vec<_>>(), ["B"]);

        assert!(
            analyze_supply_reachability(&flat, None)
                .rails_reaching("a")
                .is_empty()
        );
        let rails = analyze_supply_reachability(&flat, Some("REF"));
        let levels: Vec<_> = rails
            .rails_reaching("a")
            .iter()
            .map(|rail| (rail.source.as_str(), rail.level))
            .collect();
        assert_eq!(levels, [("V1", 1.8)]);
    }

    #[test]
    fn xyce_connectivity_uses_controlled_source_lead_groups() {
        let deck = "controlled-source lead groups\n\
                    V1 out 0 1\n\
                    G1 out 0 sense ref 1m\n\
                    R1 sense 0 1k\n\
                    C1 ref isolated 1p\n\
                    C2 ref isolated 1p\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;

        let diagnostics = analyze_xyce_connectivity(&flat).expect("topology is supported");
        assert!(
            !diagnostics
                .no_dc_path_nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case("ref"))
        );
        assert!(
            diagnostics
                .no_dc_path_nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case("isolated")),
            "diagnostics={diagnostics:?}"
        );
    }

    #[test]
    fn xyce_transmission_line_dc_groups_follow_port_pairs() {
        // Xyce 7.10 TRA devConMap is [1, 1, 2, 2]: the positive and
        // negative terminal of each port share a DC lead group.
        let deck = "transmission-line lead groups\n\
                    V1 a 0 1\n\
                    T1 a b c d Z0=50 TD=1n\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;

        let diagnostics = analyze_xyce_connectivity(&flat).expect("topology is supported");
        assert!(
            !diagnostics
                .no_dc_path_nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case("b")),
            "port 1 negative terminal shares the grounded port-1 group"
        );
        assert!(
            diagnostics
                .no_dc_path_nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case("c"))
        );
        assert!(
            diagnostics
                .no_dc_path_nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case("d"))
        );
    }

    #[test]
    fn supernode_reduction_collapses_zero_resistor_nodes_and_removes_noop_passives() {
        let deck = "supernode reduction\n\
                    .options topology supernode=true\n\
                    V1 a 0 5\n\
                    Rshort a b 0\n\
                    Rremoved a b 500\n\
                    Cremoved b a 1p\n\
                    Rload b 0 1k\n\
                    B1 out 0 V=V(b,a)+V(b)\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        assert_eq!(netlist.options.topology_supernode, Some(true));

        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        let reduced = reduce_supernode_topology(flat, XYCE_DEFAULT_ZERO_RESISTANCE_TOL);

        assert!(reduced.elements.iter().all(|element| {
            !element.name.eq_ignore_ascii_case("Rshort")
                && !element.name.eq_ignore_ascii_case("Rremoved")
        }));
        assert!(
            reduced
                .elements
                .iter()
                .all(|element| !element.name.eq_ignore_ascii_case("Cremoved"))
        );
        let load = reduced
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("Rload"))
            .expect("load remains");
        assert_eq!(
            load.nodes
                .iter()
                .map(|node| node_key(node))
                .collect::<Vec<_>>(),
            vec!["A".to_string(), "0".to_string()]
        );
        let bsource = reduced
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("B1"))
            .expect("behavioral source remains");
        match &bsource.kind {
            ElementKind::BehavioralVoltage { expression, .. } => {
                assert_eq!(
                    expression.replace(' ', "").to_ascii_uppercase(),
                    "V(A,A)+V(A)"
                );
            }
            other => panic!("unexpected kind {other:?}"),
        }
    }

    #[test]
    fn supernode_reduction_uses_configured_zero_resistance_tolerance() {
        let deck = "supernode tolerance\n\
                    .options topology supernode=true\n\
                    .options device zeroresistancetol=1e-10\n\
                    Rshort a 0 1e-12\n\
                    Rkept b 0 1e-9\n\
                    .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        assert_eq!(netlist.options.topology_supernode, Some(true));
        assert_eq!(netlist.options.device_zero_resistance_tol, Some(1.0e-10));

        let flat = flatten_netlist_with_models(&netlist)
            .expect("deck flattens")
            .elements;
        let reduced = reduce_supernode_topology(flat, 1.0e-10);

        assert!(
            reduced
                .elements
                .iter()
                .all(|element| !element.name.eq_ignore_ascii_case("Rshort"))
        );
        assert!(
            reduced
                .elements
                .iter()
                .any(|element| element.name.eq_ignore_ascii_case("Rkept"))
        );
    }
}
