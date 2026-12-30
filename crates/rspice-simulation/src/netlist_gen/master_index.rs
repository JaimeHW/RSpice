//! The one index of emitted subcircuit masters.
//!
//! A master is a Library/Cell/View paired with the digest of everything its
//! subtree resolves to, and it is emitted exactly once under exactly one name.
//! Two occurrences of one cellview that resolve identically therefore share a
//! body, and two that differ anywhere below them do not — which is the whole
//! reason master identity is a digest rather than a path.
//!
//! Every defect the walk finds is typed. The generator still receives each
//! one's rendering as a string so existing consumers keep working, but the
//! typed value is what a repair action can be attached to.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use super::*;
use rspice_design::hierarchy::{
    ConfigurationExecutionBinding, ConfigurationExecutionPlan, MasterKey, assign_master_names,
    master_closure_digest,
};
use rspice_design::schematic::component::LibraryCellInstance;
use rspice_design::schematic::interface_repair::{same_terminal_contract, stale_instance_refusal};
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::product::ContentDigest;

mod emission;
pub use emission::EmissionMap;
use emission::{EmissionEdge, EmissionNode, EmittedMaster};

/// One thing that stopped the deck from describing the design.
///
/// The kind is the point: a stale interface is repaired by re-placing an
/// instance, a missing default by declaring one on the cell, and a recursive
/// hierarchy by breaking the loop. A string cannot be dispatched on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetlistDefect {
    /// A cell view instantiates itself, directly or through its descendants.
    RecursiveHierarchy { chain: Vec<CellViewRef> },
    /// An occurrence binds a cell view the projection carries no master for.
    MissingMaster {
        occurrence: InstancePath,
        master: CellViewRef,
    },
    /// The master's interface no longer matches the placed instance's.
    StaleInterface {
        occurrence: InstancePath,
        master: CellViewRef,
        expected: Vec<String>,
        actual: Vec<String>,
    },
    /// A cell declares a parameter the `.subckt` header cannot carry, because
    /// the contract gives it no value to declare.
    ParameterWithoutDefault {
        master: CellViewRef,
        parameter: String,
    },
    /// An interface port is shorted to the reference node inside its own cell.
    PortTiedToGround { master: CellViewRef, port: String },
    /// Two interface ports of different names stand on one net of their cell,
    /// which has one name, so only one of them could be connected.
    PortsTiedTogether {
        master: CellViewRef,
        port: String,
        other: String,
    },
    /// A vector join whose two ends declare different conductors. The deck
    /// would have to invent or drop conductors the drawing never named, so it
    /// is refused rather than emitted narrower.
    WidthMismatch {
        /// What owns the attachment, in the words the drawing uses.
        owner: String,
        /// Conductors each end declares. A repair reads the two numbers; the
        /// detail explains them.
        declared_width: usize,
        found_width: usize,
        /// The one rendering of this mismatch, written where it was found.
        detail: String,
    },
    /// The design named an instance the hierarchy grammar cannot address, or
    /// the plan carries no binding where one is required.
    UnresolvedOccurrence {
        occurrence: InstancePath,
        detail: String,
    },
    /// A line of a SPICE directive note that cannot join the deck where the
    /// note is drawn.
    DirectiveLine {
        place: super::DirectiveNoteLine,
        message: String,
    },
}

impl NetlistDefect {
    /// Stable tag for what kind of repair this defect needs.
    ///
    /// The rendering below explains the defect to a reader; this names it to a
    /// surface, so an offered repair is selected by the kind rather than
    /// matched out of the sentence.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::RecursiveHierarchy { .. } => "recursive-hierarchy",
            Self::MissingMaster { .. } => "missing-master",
            Self::StaleInterface { .. } => "stale-interface",
            Self::ParameterWithoutDefault { .. } => "parameter-without-default",
            Self::PortTiedToGround { .. } => "port-tied-to-ground",
            Self::PortsTiedTogether { .. } => "ports-tied-together",
            Self::WidthMismatch { .. } => "vector-width-mismatch",
            Self::UnresolvedOccurrence { .. } => "unresolved-occurrence",
            Self::DirectiveLine { .. } => "directive-line",
        }
    }
}

impl fmt::Display for NetlistDefect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecursiveHierarchy { chain } => write!(
                formatter,
                "Recursive cell hierarchy: {}",
                chain
                    .iter()
                    .map(|reference| format!("{}/{}", reference.library, reference.cell))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
            Self::MissingMaster { occurrence, master } => write!(
                formatter,
                "Cell instance '{}' master not found in project: {} \
                 (open the cell once, or bind a source file)",
                instance_label(occurrence),
                master.display_path()
            ),
            Self::StaleInterface {
                occurrence,
                master,
                expected,
                actual,
            } => formatter.write_str(&stale_instance_refusal(
                &instance_label(occurrence),
                &master.cell,
                actual,
                expected,
            )),
            Self::ParameterWithoutDefault { master, parameter } => write!(
                formatter,
                "Cell {}/{} requires parameter '{parameter}' but declares no default, so the \
                 .subckt header cannot declare it",
                master.library, master.cell
            ),
            Self::PortTiedToGround { master, port } => write!(
                formatter,
                "Interface port '{port}' of cell '{}/{}' is tied to ground inside the cell — \
                 its pin would float at every instantiation",
                master.library, master.cell
            ),
            Self::PortsTiedTogether {
                master,
                port,
                other,
            } => write!(
                formatter,
                "Pins '{other}' and '{port}' are wired together inside cell '{}/{}', and one net \
                 of a cell can be only one of its pins — separate the two, or keep one pin",
                master.library, master.cell
            ),
            Self::WidthMismatch { detail, .. } => formatter.write_str(detail),
            // A detail that opens with the instance it is about names it
            // already, and says the cause as every other occurrence of it
            // does, so the cause reads once however often it occurs.
            Self::UnresolvedOccurrence { occurrence, detail }
                if detail
                    .strip_prefix(instance_label(occurrence).as_str())
                    .is_some_and(|rest| rest.starts_with(' ')) =>
            {
                formatter.write_str(detail)
            }
            Self::UnresolvedOccurrence { occurrence, detail } => {
                write!(formatter, "at {occurrence}: {detail}")
            }
            Self::DirectiveLine { place, message } => match &place.cell_view {
                Some(cell_view) => write!(
                    formatter,
                    "SPICE directive on {}, line {}: {message}",
                    cell_view.display_path(),
                    place.line
                ),
                None => write!(formatter, "SPICE directive, line {}: {message}", place.line),
            },
        }
    }
}

/// The instance name an occurrence path ends in, which is what an author reads
/// on the canvas. The design root is named by the path itself.
fn instance_label(occurrence: &InstancePath) -> String {
    occurrence
        .segments()
        .last()
        .cloned()
        .unwrap_or_else(|| occurrence.to_string())
}

/// One occurrence as the emitted deck names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmissionRow {
    /// Exact design path of the instantiation.
    pub occurrence: InstancePath,
    /// `.subckt` name the deck emitted for it.
    pub master: String,
    /// Uppercased engine spelling of the occurrence scope, e.g. `X1.X2`.
    pub engine_prefix: String,
    /// Cell view the master was generated from.
    pub master_reference: CellViewRef,
}

/// The single stale-interface check.
///
/// A placement that never recorded a terminal order predates the interface
/// contract and resolves its order from the master instead, so it cannot be
/// stale.
///
/// The defect is boxed because it carries both interfaces in full, and a stale
/// interface is the rare hard stop while this check runs on every occurrence.
pub(super) fn validate_occurrence_interface(
    master_ports: &[String],
    occurrence: &InstancePath,
    master: &CellViewRef,
    terminal_order: &[String],
) -> Result<(), Box<NetlistDefect>> {
    if terminal_order.is_empty() || same_terminal_contract(terminal_order, master_ports) {
        return Ok(());
    }
    Err(Box::new(NetlistDefect::StaleInterface {
        occurrence: occurrence.clone(),
        master: master.clone(),
        expected: master_ports.to_vec(),
        actual: terminal_order.to_vec(),
    }))
}

/// One master the deck declares.
struct MasterDraft<'a> {
    reference: CellViewRef,
    schematic: &'a SchematicDocument,
    /// The occurrence the body is generated at. Every occurrence of one master
    /// resolves identically, so the first one is exact and any other would be.
    representative: InstancePath,
    /// The header's formals: one per conductor, vector ports already expanded
    /// into the deck bit names an engine can lex. The unexpanded port list
    /// stays the cell's contract and is what a stale-interface check compares.
    formals: Vec<String>,
}

/// Master identity for one root, resolved before a single line is emitted.
pub(super) struct MasterIndex<'a> {
    drafts: BTreeMap<MasterKey, MasterDraft<'a>>,
    names: BTreeMap<MasterKey, String>,
    /// Emission order, children before parents, each master once.
    order: Vec<MasterKey>,
    emission_map: EmissionMap,
    /// What the walk found wrong, each with the placement it is about.
    defects: Vec<(Option<DrawnPart>, NetlistDefect)>,
}

impl<'a> MasterIndex<'a> {
    /// The `.subckt` name one occurrence instantiates.
    pub(super) fn occurrence_name(&self, occurrence: &InstancePath) -> Option<&str> {
        self.emission_map.master_at(occurrence)
    }

    pub(super) const fn emission_map(&self) -> &EmissionMap {
        &self.emission_map
    }

    pub(super) fn defects(&self) -> &[(Option<DrawnPart>, NetlistDefect)] {
        &self.defects
    }

    /// Walk the design from `root`, which `root_view` draws, deciding what
    /// every occurrence binds to and what each master is called, without
    /// emitting anything. A placement is
    /// walked once for each distinct way it is reached, however many times it
    /// is: the occurrences under a repeated one resolve as its first did.
    pub(super) fn build(
        hierarchy: &'a HierarchySource<'a>,
        root: &'a SchematicDocument,
        root_view: Option<&CellViewRef>,
        root_path: &InstancePath,
        source_data: NetlistSourceData<'_>,
    ) -> Self {
        let mut walk = MasterWalk {
            hierarchy,
            root_view: root_view.cloned(),
            plan: hierarchy.execution_plan(),
            discovered: Vec::new(),
            drafts: BTreeMap::new(),
            order: Vec::new(),
            nodes: vec![EmissionNode::default()],
            keys: vec![None],
            visits: HashMap::new(),
            reserved: HashSet::new(),
            included: BTreeSet::new(),
            ancestors: Vec::new(),
            defects: Vec::new(),
        };
        walk.visit(root, root_path, 0);

        let MasterWalk {
            plan,
            discovered,
            drafts,
            order,
            mut nodes,
            keys,
            mut reserved,
            included,
            defects,
            ..
        } = walk;

        // The model files' text and the included SPICE files stand in the
        // deck with the cells, and the engine reads one definition of a name.
        // A cell drawn here under a name of theirs would run inside a
        // vendor's part, or theirs in place of the cell, so the cell takes
        // another name.
        let mut in_files = HashSet::new();
        if !discovered.is_empty() {
            in_files.extend(
                source_data
                    .model_definitions
                    .map(ModelDefinitions::subcircuit_names)
                    .unwrap_or_default(),
            );
            for path in &included {
                in_files.extend(source_data.files.subcircuits_in(path));
            }
        }
        reserved.extend(in_files.iter().cloned());

        // A plan that governs this root has already named its masters, and a
        // master keeps that name unless a file has it. Every name the plan
        // assigned is reserved, including one for a master this walk never
        // reached, so a name can never mean two things across two decks of
        // one design.
        if let Some(plan) = plan {
            reserved.extend(
                plan.masters()
                    .map(|(_, record)| record.name().to_ascii_lowercase()),
            );
        }
        let mut names = BTreeMap::new();
        let mut unnamed = Vec::new();
        for (key, reference) in &discovered {
            match plan.and_then(|plan| plan.master(key)) {
                Some(record) if !in_files.contains(&record.name().to_ascii_lowercase()) => {
                    names.insert(key.clone(), record.name().to_owned());
                }
                _ => unnamed.push((key, reference)),
            }
        }
        names.extend(assign_master_names(unnamed, &reserved));

        let mut masters = Vec::new();
        let mut emitted = HashMap::new();
        for (node, key) in nodes.iter_mut().zip(keys) {
            let Some(key) = key else {
                continue;
            };
            let master = *emitted.entry(key.clone()).or_insert_with(|| {
                masters.push(EmittedMaster {
                    name: names[&key].clone(),
                    reference: drafts[&key].reference.clone(),
                });
                masters.len() - 1
            });
            node.master = Some(master);
        }
        let emission_map = EmissionMap::new(root_path.clone(), nodes, masters);

        Self {
            drafts,
            names,
            order,
            emission_map,
            defects,
        }
    }

    /// Whether a cell of the design stands in the deck under `name`.
    pub(super) fn names_one(&self, name: &str) -> bool {
        self.names
            .values()
            .any(|given| given.eq_ignore_ascii_case(name))
    }

    /// Emit every master body once, children first.
    ///
    /// The nested generator is the one that produces the top level, run at the
    /// master's own occurrence path, so a cell netlists identically whether it
    /// is the deck's root or four levels down. The index is passed by handle
    /// because those nested generators resolve their own X-lines through it.
    pub(super) fn emit(
        index: &Rc<Self>,
        hierarchy: &'a HierarchySource<'a>,
        source_data: NetlistSourceData<'a>,
        part_sweeps: Option<&'a super::PartSweepRoutes>,
    ) -> MasterEmission {
        let mut emission = MasterEmission::default();
        for key in &index.order {
            let draft = &index.drafts[key];
            let name = &index.names[key];
            let (mut parameters, parameter_names) =
                index.declared_parameters(hierarchy, draft, &mut emission);
            // A part swept in one copy of this cell is set through a formal
            // every copy declares, at the part's own value.
            if let Some(formals) = part_sweeps
                .map(|routes| routes.formals(&draft.reference))
                .filter(|formals| !formals.is_empty())
            {
                if parameters.is_empty() {
                    parameters.push_str(" params:");
                }
                parameters.push_str(&formals);
            }

            let mut nested = NetlistGenerator::with_master_index(
                draft.schematic,
                hierarchy,
                draft.representative.clone(),
                draft.reference.clone(),
                Rc::clone(index),
                source_data,
                part_sweeps,
            );
            nested.extract_connectivity();
            // Bodies that differ only in parameters share one drawing, so the
            // drawing's nets are kept once per cell view.
            if !emission.geometry.iter().any(|kept| {
                kept.reference
                    .key()
                    .eq_ignore_ascii_case(&draft.reference.key())
            }) {
                emission
                    .geometry
                    .push(nested.net_geometry(draft.reference.clone()));
            }
            // The header's formals have to be nodes of the body. A net the
            // body writes under another name leaves the formal, and every
            // copy's pin, connected to nothing.
            for component in &draft.schematic.components {
                let Some(spec) = component.port_spec() else {
                    continue;
                };
                let Some(node) = super::vector_nets::formals_of(&spec.name)
                    .into_iter()
                    .find_map(|formal| {
                        let net = nested.connectivity.net_named(&formal)?;
                        let node = net.spice_name();
                        (!node.eq_ignore_ascii_case(&formal)).then_some(node)
                    })
                else {
                    continue;
                };
                let master = draft.reference.clone();
                let port = spec.name.clone();
                emission.defects.push((
                    Some(DrawnPart::new(Some(draft.reference.clone()), component)),
                    if node == "0" {
                        NetlistDefect::PortTiedToGround { master, port }
                    } else {
                        NetlistDefect::PortsTiedTogether {
                            master,
                            port,
                            other: nested
                                .connectivity
                                .display_names
                                .get(&node)
                                .cloned()
                                .unwrap_or(node),
                        }
                    },
                ));
            }
            nested.generate_directive_notes(super::DirectiveScope::Block {
                parameters: &parameter_names,
            });
            nested.generate_library_view_includes();
            nested.tolerances = std::mem::take(&mut emission.tolerances);
            nested.generate_instances();
            nested.tolerances.finish_master(name, &mut parameters);
            emission.view_nodes.push(nested.take_view_nodes(Some((
                name,
                &draft.reference,
                &draft.formals,
            ))));
            emission.tolerances = std::mem::take(&mut nested.tolerances);
            nested.generate_models();
            emission
                .kept_parts
                .extend(std::mem::take(&mut nested.kept_parts));
            let context = draft.reference.display_path();
            emission.errors.extend(
                std::mem::take(&mut nested.errors)
                    .into_iter()
                    .map(|error| error.in_master(name, &draft.reference)),
            );
            emission.warnings.extend(
                nested
                    .warnings()
                    .iter()
                    .map(|warning| format!("in master {name} ({context}): {warning}")),
            );

            let header = nested.cell_origin();
            emission.blocks.push_for(String::new(), header.clone());
            emission.blocks.push_for(
                format!(".subckt {name} {}{parameters}", draft.formals.join(" ")),
                WrittenLine {
                    nets: draft.formals.clone(),
                    ..header.clone()
                },
            );
            let mut body = nested.take_lines();
            body.retain(|line| line != "* Circuit netlist" && !line.is_empty());
            emission.blocks.append(body);
            emission.blocks.push_for(format!(".ends {name}"), header);
        }
        emission
    }

    /// The formal parameters the header declares, in contract order, and
    /// the name of every parameter the cell declares.
    ///
    /// Only a declared default can become a formal: a `.subckt` header has no
    /// syntax for a parameter with no value, so a required one without a
    /// default is a defect rather than a silently dropped declaration.
    fn declared_parameters(
        &self,
        hierarchy: &HierarchySource<'_>,
        draft: &MasterDraft<'_>,
        emission: &mut MasterEmission,
    ) -> (String, Vec<String>) {
        let Some((cell, view)) = hierarchy.cell_declaration(&draft.reference) else {
            return (String::new(), Vec::new());
        };
        let contract = match rspice_design::library::metadata::cell_parameter_contract(cell, view) {
            Ok(contract) => contract,
            Err(error) => {
                emission.errors.push(
                    format!(
                        "cell {} has an invalid parameter contract: {error}",
                        draft.reference.display_path()
                    )
                    .into(),
                );
                return (String::new(), Vec::new());
            }
        };
        let names = contract
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect();
        let mut formals = Vec::new();
        for parameter in &contract {
            match parameter.default_value.as_deref() {
                Some(default) => formals.push(format!("{}={default}", parameter.name)),
                None if parameter.required => {
                    emission.defects.push((
                        None,
                        NetlistDefect::ParameterWithoutDefault {
                            master: draft.reference.clone(),
                            parameter: parameter.name.clone(),
                        },
                    ));
                }
                None => {}
            }
        }
        let formals = if formals.is_empty() {
            String::new()
        } else {
            format!(" params: {}", formals.join(" "))
        };
        (formals, names)
    }
}

/// Everything one emission pass produces.
#[derive(Debug, Default)]
pub(super) struct MasterEmission {
    pub(super) blocks: WrittenLines,
    pub(super) tolerances: super::passives::ToleranceRoutes,
    /// What the bodies cannot be written for, each with the part it is about.
    pub(super) defects: Vec<(Option<DrawnPart>, NetlistDefect)>,
    pub(super) errors: Vec<GenerationError>,
    pub(super) warnings: Vec<String>,
    /// The functional parts kept as older text the bodies place, by deck
    /// name; the deck defines them once, outside every body.
    pub(super) kept_parts: BTreeMap<String, String>,
    /// Each master cell view's nets, once however many bodies it emitted.
    pub(super) geometry: Vec<MasterNetGeometry>,
    /// The nodes each master shares with the rest of the deck.
    pub(super) view_nodes: Vec<super::shared_nodes::WrittenView>,
}

/// The walk that decides master identity.
struct MasterWalk<'a> {
    hierarchy: &'a HierarchySource<'a>,
    /// The cell view that draws the root.
    root_view: Option<CellViewRef>,
    plan: Option<&'a ConfigurationExecutionPlan>,
    /// Masters in first-occurrence order, which is the order they are named in.
    discovered: Vec<(MasterKey, CellViewRef)>,
    drafts: BTreeMap<MasterKey, MasterDraft<'a>>,
    order: Vec<MasterKey>,
    /// One node per placement context walked; the top level is the first.
    nodes: Vec<EmissionNode>,
    /// The master each node was emitted against, when it was.
    keys: Vec<Option<MasterKey>>,
    /// The node and digest each placement context resolved to.
    visits: HashMap<VisitContext, (Option<ContentDigest>, usize)>,
    /// Folded names already spoken for by model-bound engine modules.
    reserved: HashSet<String>,
    /// The SPICE files placements bring with them.
    included: BTreeSet<String>,
    /// The cell views on the path from the root to here, folded key first.
    ancestors: Vec<(String, CellViewRef)>,
    defects: Vec<(Option<DrawnPart>, NetlistDefect)>,
}

/// Everything a placement's walk depends on besides its path: the drawn
/// placement, the cells above it, and what the plan binds there. Two
/// occurrences alike in these resolve alike, down to every one under them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct VisitContext {
    component: usize,
    ancestors: String,
    binding: usize,
}

impl<'a> MasterWalk<'a> {
    /// Record `defect` on `component`, as the cell view being walked draws it.
    fn refuse(&mut self, component: &Component, defect: NetlistDefect) {
        let drawn_by = self
            .ancestors
            .last()
            .map(|(_, reference)| reference)
            .or(self.root_view.as_ref());
        let part = DrawnPart::new(drawn_by.cloned(), component);
        self.defects.push((Some(part), defect));
    }

    /// Resolve every cell instance placed in `schematic`, as the children of
    /// `node`, returning the name and the closure digest of each that binds
    /// to a master.
    fn visit(
        &mut self,
        schematic: &'a SchematicDocument,
        path: &InstancePath,
        node: usize,
    ) -> Vec<(&'a str, ContentDigest)> {
        let mut digests = Vec::new();
        for component in &schematic.components {
            if component.kind != ComponentType::CellInstance {
                continue;
            }
            let child_path = match path.child(&component.name) {
                Ok(child_path) => child_path,
                Err(error) => {
                    self.refuse(
                        component,
                        NetlistDefect::UnresolvedOccurrence {
                            occurrence: path.clone(),
                            detail: format!("instance '{}' has no path: {error}", component.name),
                        },
                    );
                    continue;
                }
            };
            let context = VisitContext {
                component: std::ptr::from_ref(component).addr(),
                ancestors: self
                    .ancestors
                    .iter()
                    .map(|(identity, _)| identity.as_str())
                    .collect::<Vec<_>>()
                    .join("|"),
                binding: self
                    .plan
                    .and_then(|plan| plan.binding(&child_path))
                    .map_or(0, |binding| std::ptr::from_ref(binding).addr()),
            };
            let (digest, child) = match self.visits.get(&context) {
                Some(&visited) => visited,
                None => {
                    let child = self.nodes.len();
                    self.nodes.push(EmissionNode::default());
                    self.keys.push(None);
                    let digest = self.visit_occurrence(component, &child_path, child);
                    self.visits.insert(context, (digest, child));
                    (digest, child)
                }
            };
            self.nodes[node]
                .children
                .push(EmissionEdge::new(&component.name, child));
            if let Some(digest) = digest {
                digests.push((component.name.as_str(), digest));
            }
        }
        digests
    }

    /// Resolve the occurrence at `path` as `node`.
    fn visit_occurrence(
        &mut self,
        component: &Component,
        path: &InstancePath,
        node: usize,
    ) -> Option<ContentDigest> {
        let binding = self.binding(component, path)?;
        // A source-backed, built-in, or template-bound master is an engine
        // module the deck references by its own name: it declares no `.subckt`
        // of ours, and it owns no descendants we emit.
        if binding.source_path.is_some()
            || binding.netlist_template.is_some()
            || binding.is_executable_builtin()
        {
            if let Some(module) = binding
                .module_name
                .as_deref()
                .map(str::trim)
                .filter(|module| !module.is_empty())
            {
                self.reserved.insert(module.to_ascii_lowercase());
            }
            if let Some(source) = binding.source_path.as_deref()
                && !rspice_design::schematic::component::names_verilog_family_source(source)
                && !self.hierarchy.placed_from_a_model_file(&binding)
            {
                self.included.insert(source.to_string_lossy().into_owned());
            }
            return None;
        }

        let reference = self.reference(&binding, path);
        let identity = reference.key().to_ascii_lowercase();
        if let Some(start) = self
            .ancestors
            .iter()
            .position(|(ancestor, _)| *ancestor == identity)
        {
            let chain = self.ancestors[start..]
                .iter()
                .map(|(_, ancestor)| ancestor.clone())
                .chain(std::iter::once(reference))
                .collect::<Vec<_>>();
            self.refuse(component, NetlistDefect::RecursiveHierarchy { chain });
            return None;
        }

        let Some(master) =
            self.hierarchy
                .master_view(&reference.library, &reference.cell, &reference.view)
        else {
            self.refuse(
                component,
                NetlistDefect::MissingMaster {
                    occurrence: path.clone(),
                    master: reference,
                },
            );
            return None;
        };
        let ports = master
            .interface_ports()
            .into_iter()
            .map(|port| port.name)
            .collect::<Vec<_>>();
        if let Err(defect) =
            validate_occurrence_interface(&ports, path, &reference, &binding.terminal_order)
        {
            self.refuse(component, *defect);
            return None;
        }

        self.ancestors.push((identity, reference.clone()));
        let children = self.visit(master, path, node);
        self.ancestors.pop();

        let closure = self.plan.and_then(|plan| plan.binding(path)).map_or_else(
            || {
                master_closure_digest(
                    &reference,
                    self.hierarchy.resolved_view_type(&reference),
                    false,
                    None,
                    &children,
                )
            },
            ConfigurationExecutionBinding::binding_closure_digest,
        );
        // The plan already decided which master this occurrence binds to;
        // recomputing the key here would be a second answer to that question.
        // Only an occurrence no plan governs is keyed from the walk's own
        // digest.
        let key = self
            .plan
            .and_then(|plan| plan.occurrence_master(path))
            .cloned()
            .unwrap_or_else(|| MasterKey::new(&reference, closure));
        if !self.drafts.contains_key(&key) {
            self.discovered.push((key.clone(), reference.clone()));
            self.drafts.insert(
                key.clone(),
                MasterDraft {
                    reference,
                    schematic: master,
                    representative: path.clone(),
                    formals: super::vector_nets::interface_formals(master),
                },
            );
            // Post-order: the walk above has already registered every master
            // this one instantiates, so a definition precedes its first use.
            self.order.push(key.clone());
        }
        self.keys[node] = Some(key);
        Some(closure)
    }

    /// The executable binding of one occurrence. Rejected plan entries never
    /// fall back to placed metadata; standalone inspection carries no plan.
    fn binding(
        &mut self,
        component: &Component,
        path: &InstancePath,
    ) -> Option<LibraryCellInstance> {
        match self.hierarchy.materialized_binding(path) {
            Ok(Some(binding)) => return Some(binding.clone()),
            Ok(None) => {}
            Err(detail) => {
                self.refuse(
                    component,
                    NetlistDefect::UnresolvedOccurrence {
                        occurrence: path.clone(),
                        detail,
                    },
                );
                return None;
            }
        }
        match component.library_cell.as_ref() {
            Some(binding) => Some(binding.clone()),
            None => {
                self.refuse(
                    component,
                    NetlistDefect::UnresolvedOccurrence {
                        occurrence: path.clone(),
                        detail: format!(
                            "cell instance '{}' is missing library binding metadata",
                            component.name
                        ),
                    },
                );
                None
            }
        }
    }

    /// The cell view an occurrence resolves to. The plan names it exactly; a
    /// placed binding names it as drawn.
    fn reference(&self, binding: &LibraryCellInstance, path: &InstancePath) -> CellViewRef {
        self.plan.and_then(|plan| plan.binding(path)).map_or_else(
            || CellViewRef::new(&binding.library, &binding.cell, &binding.view),
            |execution| execution.resolved_reference().clone(),
        )
    }
}
