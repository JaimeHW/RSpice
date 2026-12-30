//! What a clean Verilog-A compile does to its cell's interface.
//!
//! A cell's `schematic` view, when it has one, defines the cell's ports. A
//! module whose ports differ from it is a finding of that compile, and
//! `veriloga.ports` is left as it was. Otherwise the module's last clean
//! compile defines them: its formal ports become `veriloga.ports`, and the
//! generated `symbol` view follows. An unplaced symbol is fitted to the full
//! interface, even when it started as an empty block. Once placed, a
//! recompile keeps the body and surviving pins in place, gives a new port a pin
//! in the next free place on its side, and takes away a pin the module no
//! longer declares. Not when a wire holds that pin on a placed instance:
//! then neither the ports nor the symbol change, the compile says why, and
//! only Update symbol and instances takes the pin off, leaving the wire
//! attached to nothing. Every placed instance draws what the cell then says,
//! in the same undo step as the cell. A hand-edited symbol is never rewritten
//! here. How far it has drifted from the module is measured instead, for the
//! editor and the inspector to offer "Update symbol".
//!
//! What a port carries is the engine's reading of the compiled module,
//! [`rspice_core::boundary_port_layout`]: a port its discrete plan names is
//! logic or real, whatever discipline its declaration spells, and any other
//! is electrical. A vector port is one bus pin, `d[3:0]`, whose conductors
//! expand most significant first as declared. A continuous vector binds one
//! terminal per conductor, and [`compiled_interface`] checks that lane by lane
//! rather than assuming it. A logic vector binds one terminal carrying the
//! whole signal, and the engine's boundary lays that signal out as one net per
//! bit in the same order, so its pin is a bus pin as well: the conductors a
//! placement draws are the nets the run binds.
//!
//! The same write states the module's parameters as the view's
//! `veriloga.parameter_contract`: types, defaults, ranges, units and
//! descriptions, the one contract an instance's property sheet and the
//! netlister's allowlist are both read from. A module refused for its ports
//! writes neither, and a recompile that changes nothing writes nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;
use rspice_core::PortCarrier;
use rspice_design::library::metadata::{
    CellParameter, ParameterDeclaration, ParameterRange, ParameterScope, ParameterValueType,
    RangeBound, RangeValue, SourceViewPort, VERILOGA_LOGIC_ONLY_KEY,
    VERILOGA_PARAMETER_CONTRACT_KEY, VERILOGA_PORTS_KEY, decode_source_view_ports,
    encode_source_view_ports, encode_veriloga_parameter_contract, parameter_number_text,
};
use rspice_design::schematic::owned::Schematic;
use rspice_design::symbol::SymbolDocument;
use rspice_design::symbol::generated::{
    GENERATED_PORTS_KEY, GENERATED_SYMBOL_VIEW, encode_ports, is_generated_symbol,
    spaced_interface_document, store_generated_interface_symbol,
};
use rspice_design::symbol_generation::InterfacePin;
use rspice_design_model::bus::{BusDeclaration, BusNotation};
use rspice_veriloga::ast::PortDirection as ModulePortDirection;
use rspice_veriloga::canonical_ir::CanonicalValueType;
use rspice_veriloga::{
    RuntimeAbiParameterValue, RuntimeAbiRangeBound, RuntimeAbiRangeValue, RuntimeAbiSummary,
    RuntimeCompileReport,
};
use rspice_vocabulary::diagnostics::{
    DiagnosticSeverity as SourceEditorSeverity, SourceDiagnostic as SourceEditorDiagnostic,
};

use super::Model;
use super::veriloga_compile::compile_project_bundle_receipt;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::state::workspace::{starter_veriloga_source, verilog_module_name};
use crate::state::{
    CellViewRef, LibraryManager, PortDirection, PortSpec, ProjectSourceBundle, ProjectSourceOwner,
    ProjectSourceRegistry, SymbolElectricalType, View, ViewType,
};
use crate::state::{VerilogACompileReceipt, VerilogAInterfaceChange, VerilogAInterfaceOutcome};

/// The view whose ports define a cell when it has one.
const SCHEMATIC_VIEW: &str = "schematic";

/// Where a module is declared: the file, and the line and column of its
/// `module` keyword when one of the source's files declares it by that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModulePlace {
    pub file: String,
    pub line: Option<(usize, usize)>,
}

impl ModulePlace {
    /// Where `bundle` declares `module`: the first of its files, the root
    /// first, with a line that opens `module <name>`; else its root file.
    pub fn of(bundle: &ProjectSourceBundle, module: &str) -> Self {
        let root = bundle.root();
        let files = std::iter::once((root.logical_path(), root.content())).chain(
            bundle
                .files()
                .iter()
                .map(|file| (file.logical_path(), file.content())),
        );
        for (file, content) in files {
            let declared = content
                .lines()
                .enumerate()
                .find(|(_, line)| declares_module(line, module));
            if let Some((index, line)) = declared {
                let indent = line.chars().count() - line.trim_start().chars().count();
                return Self {
                    file: file.to_owned(),
                    line: Some((index + 1, indent + 1)),
                };
            }
        }
        Self {
            file: root.logical_path().to_owned(),
            line: None,
        }
    }
}

/// Whether `line` opens the declaration of `module`.
fn declares_module(line: &str, module: &str) -> bool {
    let line = line.trim_start();
    ["module", "macromodule"].into_iter().any(|keyword| {
        line.strip_prefix(keyword)
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .and_then(|rest| rest.trim_start().strip_prefix(module))
            .is_some_and(|rest| {
                !rest.starts_with(|next: char| next.is_alphanumeric() || next == '_' || next == '$')
            })
    })
}

/// A clean compile's interface outcome, and whether it changed the library.
#[derive(Debug)]
pub struct AppliedInterface {
    pub outcome: VerilogAInterfaceOutcome,
    pub wrote: bool,
    /// Whether the cell's ports or its symbol changed, so placed instances
    /// draw something new.
    pub redraws: bool,
}

/// The pins a wire holds on the placed instances of a cell, by lowercased
/// pin name, with the instances (drawing key, component) holding each.
pub type WiredPins = BTreeMap<String, BTreeSet<(String, u64)>>;

/// What a compile may do to the placed instances of its cell.
#[derive(Clone, Copy)]
pub struct InstanceRule<'a> {
    /// A placement fixes the terminal geometry even when its only connection
    /// is a label, bus or another pin with no wire segment between them.
    pub placed: bool,
    /// The pins attached to a net on placed instances before publication.
    pub wired: &'a dyn Fn() -> WiredPins,
    /// Take a wired pin off the symbol and the instances anyway: Update
    /// symbol and instances. Without it a compile that would leaves the
    /// cell's ports and symbol as they were.
    pub release_wired: bool,
}

impl InstanceRule<'_> {
    /// A cell nothing places yet.
    pub const UNPLACED: InstanceRule<'static> = InstanceRule {
        placed: false,
        wired: &WiredPins::new,
        release_wired: false,
    };
}

/// The interface a compiled module's formal ports declare, in the order the
/// module binds its terminals.
///
/// Every port is checked against the terminals it binds. A scalar is named
/// as its terminal is; a continuous vector's members, expanded as the design
/// model expands a bus pin, are its terminals in order; a discrete vector
/// binds exactly one, and its pin carries one conductor per declared bit. The
/// ports between them bind every terminal once, so the generated symbol's
/// conductors are the nets the engine's boundary binds, one for one.
fn compiled_interface(report: &RuntimeCompileReport) -> Result<Vec<SourceViewPort>, String> {
    let abi = &report.abi;
    let layout = rspice_core::boundary_port_layout(&report.canonical_ir);
    let mut formal = abi.formal_ports.iter().collect::<Vec<_>>();
    formal.sort_by_key(|port| port.lanes.first().copied().unwrap_or(usize::MAX));
    let lane_name = |lane: usize| {
        abi.analog_ports
            .get(lane)
            .map(|port| port.name.as_str())
            .ok_or_else(|| {
                format!(
                    "module \u{201c}{}\u{201d} names terminal {lane}, which it does not bind",
                    abi.module_name
                )
            })
    };
    let mut next_lane = 0;
    let mut ports = Vec::with_capacity(formal.len());
    for port in formal {
        if !port
            .lanes
            .iter()
            .copied()
            .eq(next_lane..next_lane + port.lanes.len())
        {
            return Err(format!(
                "port \u{201c}{}\u{201d} of module \u{201c}{}\u{201d} does not bind its terminals in declaration order",
                port.name, abi.module_name
            ));
        }
        next_lane += port.lanes.len();
        let terminals = port
            .lanes
            .iter()
            .map(|lane| lane_name(*lane))
            .collect::<Result<Vec<_>, _>>()?;
        // A pin's declared range, when the port is a vector a bus pin can
        // name.
        let bus_pin = |range: rspice_veriloga::canonical_ir::VectorBounds| {
            u32::try_from(range.msb)
                .ok()
                .zip(u32::try_from(range.lsb).ok())
                .and_then(|(msb, lsb)| {
                    BusDeclaration::new(port.name.as_str(), msb, lsb, BusNotation::Square).ok()
                })
                .ok_or_else(|| {
                    format!(
                        "port \u{201c}{}[{}:{}]\u{201d} cannot be a bus pin: a pin's range runs from 0 to {}",
                        port.name,
                        range.msb,
                        range.lsb,
                        rspice_design_model::bus::MAX_BUS_MEMBER_INDEX
                    )
                })
        };
        // The boundary's reading of the port's first terminal: a vector's
        // lanes all carry what its first does.
        let boundary = port.lanes.first().and_then(|lane| layout.get(*lane));
        let carrier = boundary.map_or(PortCarrier::Electrical, |boundary| boundary.carrier);
        let name = match (carrier, port.range, terminals.as_slice()) {
            (PortCarrier::Electrical, Some(range), _) if terminals.len() > 1 => {
                let declaration = bus_pin(range)?;
                let members = declaration
                    .members()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                if members.len() != terminals.len()
                    || members
                        .iter()
                        .zip(&terminals)
                        .any(|(member, terminal)| !member.eq_ignore_ascii_case(terminal))
                {
                    return Err(format!(
                        "bus pin \u{201c}{}[{}:{}]\u{201d} would expand to {} where module \u{201c}{}\u{201d} binds {}",
                        port.name,
                        range.msb,
                        range.lsb,
                        members.join(" "),
                        abi.module_name,
                        terminals.join(" ")
                    ));
                }
                format!("{}[{}:{}]", port.name, range.msb, range.lsb)
            }
            // A one-lane vector binds the one terminal it names, `d[0]`.
            (PortCarrier::Electrical, _, [terminal]) => (*terminal).to_owned(),
            // A logic vector's one terminal is a net per bit at the engine's
            // boundary, most significant first as declared.
            (PortCarrier::Logic, Some(range), [_])
                if boundary.is_some_and(|boundary| boundary.conductors > 1) =>
            {
                let declaration = bus_pin(range)?;
                let conductors = boundary.map_or(1, |boundary| boundary.conductors);
                if declaration.members().len() != conductors {
                    return Err(format!(
                        "bus pin \u{201c}{}[{}:{}]\u{201d} would draw {} conductors where module \u{201c}{}\u{201d} \
                         binds {conductors} nets",
                        port.name,
                        range.msb,
                        range.lsb,
                        declaration.members().len(),
                        abi.module_name,
                    ));
                }
                format!("{}[{}:{}]", port.name, range.msb, range.lsb)
            }
            (PortCarrier::Logic | PortCarrier::Real, _, [_]) => port.name.to_string(),
            _ => {
                return Err(format!(
                    "port \u{201c}{}\u{201d} of module \u{201c}{}\u{201d} binds {} terminals, which no pin can carry",
                    port.name,
                    abi.module_name,
                    terminals.len()
                ));
            }
        };
        ports.push(SourceViewPort {
            name,
            direction: match port.direction {
                ModulePortDirection::Input => PortDirection::In,
                ModulePortDirection::Output => PortDirection::Out,
                ModulePortDirection::Inout => PortDirection::InOut,
            },
            discipline: port.discipline.to_string(),
            carrier,
        });
    }
    if next_lane != abi.analog_ports.len() {
        return Err(format!(
            "module \u{201c}{}\u{201d} binds {} terminals, but its ports name {next_lane}",
            abi.module_name,
            abi.analog_ports.len()
        ));
    }
    Ok(ports)
}

/// The electrical type a source-view port gives its pin: a discrete port's
/// pin is `Logic`, and any other takes its direction's default.
pub fn port_electrical_type(
    ports: &[SourceViewPort],
) -> impl Fn(&PortSpec) -> Option<SymbolElectricalType> + '_ {
    |spec| {
        ports
            .iter()
            .find(|port| port.name.eq_ignore_ascii_case(&spec.name))
            .filter(|port| port.carrier != PortCarrier::Electrical)
            .map(|_| SymbolElectricalType::Logic)
    }
}

/// What the generated symbol knows about each compiled port: its role from
/// its name and declared direction, and a thermal node from its discipline.
pub fn interface_pins(ports: &[SourceViewPort]) -> Vec<InterfacePin> {
    ports
        .iter()
        .map(|port| {
            rspice_design::pin_roles::interface_pin(
                &port.name,
                port.direction,
                port.discipline.eq_ignore_ascii_case("thermal"),
            )
        })
        .collect()
}

/// Give the cell of the Verilog-A view at `reference` the interface its
/// clean compile declares, under the rule in this module's header, taking a
/// wired pin away only as `instances` allows.
pub fn apply_compiled_interface(
    libraries: &mut LibraryManager,
    schematic_buffers: &HashMap<String, Schematic>,
    reference: &CellViewRef,
    report: &RuntimeCompileReport,
    instances: InstanceRule<'_>,
) -> AppliedInterface {
    let refused = |reason: String| AppliedInterface {
        outcome: VerilogAInterfaceOutcome::Refused(reason),
        wrote: false,
        redraws: false,
    };
    let ports = match compiled_interface(report) {
        Ok(ports) => ports,
        Err(reason) => return refused(reason),
    };
    let logic_only = compiled_logic_only(report, &ports);
    let contract = match encode_veriloga_parameter_contract(&compiled_parameters(&report.abi)) {
        Ok(contract) => contract,
        Err(reason) => return refused(reason),
    };
    let Some(library) = libraries.get_library(&reference.library) else {
        return refused(format!("library '{}' no longer exists", reference.library));
    };
    let Some(cell) = library.get_cell(&reference.cell) else {
        return refused(format!(
            "cell '{}' no longer exists",
            reference.display_path()
        ));
    };
    let module = ports.iter().map(SourceViewPort::spec).collect::<Vec<_>>();
    if cell.get_view(SCHEMATIC_VIEW).is_some() {
        let schematic = schematic_buffers
            .get(&CellViewRef::new(&reference.library, &reference.cell, SCHEMATIC_VIEW).key())
            .map(|schematic| schematic.document().interface_ports())
            .unwrap_or_default();
        if !same_interface(&schematic, &module) {
            return AppliedInterface {
                outcome: VerilogAInterfaceOutcome::SchematicMismatch { schematic, module },
                wrote: false,
                redraws: false,
            };
        }
        // The schematic owns the ports; the module still owns its
        // parameters, which an instance bound to this view takes.
        let parameters = cell
            .get_view(&reference.view)
            .filter(|_| !library.read_only)
            .and_then(|view| updated_view_metadata(view, None, &contract, logic_only));
        let wrote = parameters.is_some();
        if let Some(metadata) = parameters
            && let Some(mut edit) = libraries.edit_library(&reference.library)
        {
            edit.replace_view_metadata(&reference.cell, &reference.view, metadata);
            edit.mark_view_modified(&reference.cell, &reference.view);
        }
        return AppliedInterface {
            outcome: VerilogAInterfaceOutcome::MatchesSchematic,
            wrote,
            redraws: false,
        };
    }
    if library.read_only {
        return refused(format!(
            "library '{}' is read-only, so neither {} nor its symbol was written",
            reference.library,
            reference.display_path()
        ));
    }
    let Some(view) = cell.get_view(&reference.view) else {
        return refused(format!(
            "view '{}' no longer exists",
            reference.display_path()
        ));
    };
    let encoded = match encode_source_view_ports(&ports) {
        Ok(encoded) => encoded,
        Err(reason) => return refused(reason),
    };
    let existing_symbol = cell.get_view(GENERATED_SYMBOL_VIEW);
    let previous = view
        .metadata
        .get(VERILOGA_PORTS_KEY)
        .and_then(|encoded| decode_source_view_ports(encoded));
    let mut change = VerilogAInterfaceChange {
        parameters: previous.is_some()
            && view.metadata.get(VERILOGA_PARAMETER_CONTRACT_KEY) != Some(&contract),
        ..VerilogAInterfaceChange::default()
    };
    if let Some(previous) = &previous {
        let declares = |ports: &[SourceViewPort], name: &str| {
            ports
                .iter()
                .any(|port| port.name.eq_ignore_ascii_case(name))
        };
        change.added = (ports.iter())
            .filter(|port| !declares(previous, &port.name))
            .map(|port| port.name.clone())
            .collect();
        change.removed = (previous.iter())
            .filter(|port| !declares(&ports, &port.name))
            .map(|port| port.name.clone())
            .collect();
    }
    let symbol = match existing_symbol {
        // A hand-edited symbol is its author's; its drift is reported.
        Some(symbol) if !is_generated_symbol(symbol) => None,
        // The symbol placed instances draw keeps its shape and the place of
        // every pin the module still declares. A pin it no longer declares
        // goes, unless a wire holds it on an instance: then nothing about
        // the ports changes until the reader asks for it.
        Some(existing) => match kept_generated_symbol(existing, &ports, &module, instances) {
            Ok(Kept::Symbol(symbol)) => {
                (existing.metadata != symbol.metadata).then_some((true, symbol))
            }
            Ok(Kept::Held { removed, instances }) => {
                let parameters = updated_view_metadata(view, None, &contract, false);
                let wrote = parameters.is_some();
                if let Some(metadata) = parameters
                    && let Some(mut edit) = libraries.edit_library(&reference.library)
                {
                    edit.replace_view_metadata(&reference.cell, &reference.view, metadata);
                    edit.mark_view_modified(&reference.cell, &reference.view);
                }
                return AppliedInterface {
                    outcome: VerilogAInterfaceOutcome::Held { removed, instances },
                    wrote,
                    redraws: false,
                };
            }
            Err(reason) => {
                return refused(format!(
                    "the generated symbol could not be written: {reason}"
                ));
            }
        },
        None => {
            let mut symbol = View::new(GENERATED_SYMBOL_VIEW, ViewType::Symbol);
            if let Err(reason) = store_generated_interface_symbol(
                &mut symbol,
                &module,
                &interface_pins(&ports),
                port_electrical_type(&ports),
            ) {
                return refused(format!(
                    "the generated symbol could not be written: {reason}"
                ));
            }
            Some((false, symbol))
        }
    };
    let redraws = symbol.is_some() || view.metadata.get(VERILOGA_PORTS_KEY) != Some(&encoded);
    let interface = updated_view_metadata(view, Some(encoded), &contract, logic_only);
    let wrote = interface.is_some() || symbol.is_some();
    if wrote && let Some(mut edit) = libraries.edit_library(&reference.library) {
        if let Some(metadata) = interface {
            edit.replace_view_metadata(&reference.cell, &reference.view, metadata);
            edit.mark_view_modified(&reference.cell, &reference.view);
        }
        match symbol {
            Some((true, symbol)) => {
                edit.replace_view_metadata(&reference.cell, GENERATED_SYMBOL_VIEW, symbol.metadata);
                edit.mark_view_modified(&reference.cell, GENERATED_SYMBOL_VIEW);
            }
            Some((false, mut symbol)) => {
                symbol.modified = true;
                edit.add_view(&reference.cell, symbol);
            }
            None => {}
        }
    }
    AppliedInterface {
        outcome: VerilogAInterfaceOutcome::Defined(change),
        wrote,
        redraws,
    }
}

/// A module with logic pins can still include analog equations. Only the
/// compiler has enough information to waive the schematic ground check.
fn compiled_logic_only(report: &RuntimeCompileReport, ports: &[SourceViewPort]) -> bool {
    let digital = &report.canonical_ir.digital;
    digital.has_executable_content()
        && digital.analog_probes.is_empty()
        && digital.analog_event_expressions.is_empty()
        && digital.absdelta.is_empty()
        && report.abi.internal_node_count == 0
        && report.abi.branch_unknown_count == 0
        && report.abi.equation_count == 0
        && ports.iter().all(|port| port.carrier == PortCarrier::Logic)
}

/// The interface a clean compile of `report` declares, as the view's
/// metadata states it: the ports with their directions, then the parameter
/// contract, each under its key. These are the values a later compile of the
/// same module writes, so a view made from a compiled starter reads the same
/// before its first compile as after it.
pub fn compiled_interface_metadata(
    report: &RuntimeCompileReport,
) -> Result<Vec<(&'static str, String)>, String> {
    let ports = compiled_interface(report)?;
    let mut metadata = vec![
        (VERILOGA_PORTS_KEY, encode_source_view_ports(&ports)?),
        (
            VERILOGA_PARAMETER_CONTRACT_KEY,
            encode_veriloga_parameter_contract(&compiled_parameters(&report.abi))?,
        ),
    ];
    if compiled_logic_only(report, &ports) {
        metadata.push((VERILOGA_LOGIC_ONLY_KEY, "true".to_owned()));
    }
    Ok(metadata)
}

/// What a recompile leaves of a generated symbol.
enum Kept {
    /// The fitted symbol, retaining the terminal locations of any placements.
    Symbol(View),
    /// Pins `removed` are wired on `instances` placed instances, so nothing
    /// is written.
    Held {
        removed: Vec<String>,
        instances: usize,
    },
}

/// Fit the whole compiled interface until a placement anchors the symbol.
/// After that, only add or remove ports, retaining each surviving terminal.
fn kept_generated_symbol(
    existing: &View,
    ports: &[SourceViewPort],
    module: &[PortSpec],
    instances: InstanceRule<'_>,
) -> Result<Kept, String> {
    let drawn = SymbolDocument::load_from_view(existing)?;
    let declared = |name: &str| {
        module
            .iter()
            .any(|port| port.name.eq_ignore_ascii_case(name))
    };
    let removed = (drawn.pins.iter())
        .filter(|pin| !declared(&pin.name))
        .map(|pin| pin.name.clone())
        .collect::<Vec<_>>();
    if instances.placed && !removed.is_empty() && !instances.release_wired {
        let wired = (instances.wired)();
        let held = (removed.iter())
            .filter(|name| wired.contains_key(&name.to_ascii_lowercase()))
            .cloned()
            .collect::<Vec<_>>();
        if !held.is_empty() {
            let holding = (held.iter())
                .filter_map(|name| wired.get(&name.to_ascii_lowercase()))
                .flatten()
                .collect::<BTreeSet<_>>();
            return Ok(Kept::Held {
                removed: held,
                instances: holding.len(),
            });
        }
    }
    let document = if instances.placed {
        let mut document = drawn;
        document.pins.retain(|pin| declared(&pin.name));
        document.reconcile_typed_ports(module, port_electrical_type(ports));
        document
    } else {
        let mut document = spaced_interface_document(
            module,
            &interface_pins(ports),
            port_electrical_type(ports),
            rspice_design::symbol_generation::BlockSpacing::from_view(existing),
        );
        document.keep_instance_lettering(&drawn);
        document
    };
    let mut symbol = existing.clone();
    document.store_in_view(&mut symbol)?;
    symbol
        .metadata
        .insert(GENERATED_PORTS_KEY.to_owned(), encode_ports(module));
    Ok(Kept::Symbol(symbol))
}

impl Model {
    /// Make the interface the clean compile `report` of the Verilog-A view
    /// at `reference` declares its cell's, under the rule in this module's
    /// header, and bring every placed instance of the cell to it: kept pins
    /// keep their wires, a new pin is unconnected. The cell and the
    /// instances change as one undo step. With `release_wired`, pins a wire
    /// holds go as well, leaving their wires attached to nothing.
    pub fn publish_compiled_interface(
        &mut self,
        reference: &CellViewRef,
        report: &RuntimeCompileReport,
        release_wired: bool,
    ) -> VerilogAInterfaceOutcome {
        let symbol = CellViewRef::new(&reference.library, &reference.cell, GENERATED_SYMBOL_VIEW);
        let placements = self.cell_instance_count(&reference.library, &reference.cell);
        let mut candidate = self.library_manager.clone();
        let AppliedInterface {
            mut outcome,
            wrote,
            redraws,
        } = {
            let wired = || self.wired_pins(&symbol);
            apply_compiled_interface(
                &mut candidate,
                &self.workspace.content.schematic_buffers,
                reference,
                report,
                InstanceRule {
                    placed: placements != 0,
                    wired: &wired,
                    release_wired,
                },
            )
        };
        if !wrote {
            return outcome;
        }
        // The cell takes no edit where its drawings take none; the compile
        // stands, and the cell keeps the interface it has.
        if let Some(cause) = self.view_read_only_cause(reference) {
            return VerilogAInterfaceOutcome::Refused(match cause {
                ReadOnlyCause::Project | ReadOnlyCause::LiveSession => {
                    "the project is read-only".to_owned()
                }
                ReadOnlyCause::HierarchyReference => {
                    "the cell is open as a read-only reference".to_owned()
                }
                ReadOnlyCause::LockedElsewhere => {
                    self.view_locked_elsewhere(reference).map_or_else(
                        || "the cell is being edited elsewhere".to_owned(),
                        |lock| format!("the cell is being edited by {}", lock.holder()),
                    )
                }
                ReadOnlyCause::ChangedOnDisk => {
                    "the cell changed on disk since it was opened here".to_owned()
                }
                ReadOnlyCause::FileMarkedReadOnly => {
                    "the cell's file is marked read-only".to_owned()
                }
                ReadOnlyCause::FileNotWritable => {
                    "you have no right to write the cell's file".to_owned()
                }
                // Nothing was written then, and the answer says why.
                ReadOnlyCause::ReadOnlyLibrary => return outcome,
            });
        }
        if redraws
            && placements != 0
            && self.project_open.is_open()
            && !self.safe_mode.project_read_only()
        {
            // The project's step for the cell and each sheet's for its
            // instances draw one place in the undo order. A compile that
            // redraws nothing placed is not an edit to take back.
            let published = crate::state::one_undo_step(|| {
                crate::workbench::app_state::design_history::publish_symbol_definition_candidate(
                    self,
                    candidate,
                    &reference.library,
                    &reference.cell,
                    format!("compile {}", report.abi.module_name),
                )
            });
            if let Err(reason) = published {
                return VerilogAInterfaceOutcome::Refused(reason);
            }
        } else {
            let drawn = self.load_symbol_document(&symbol).ok();
            self.library_manager = candidate;
            self.workspace.content.project_metadata_dirty = true;
            let redrawn = self.load_symbol_document(&symbol).ok();
            self.carry_placed_instances(
                &symbol,
                drawn.as_ref(),
                redrawn.as_ref(),
                &BTreeMap::new(),
                super::schematic_sync::SheetSteps::Own,
            );
        }
        if let VerilogAInterfaceOutcome::Defined(change) = &mut outcome {
            change.instances = placements;
        }
        outcome
    }

    /// Give the cell of the Verilog-A view at `reference` the parameters the
    /// module `report` compiled declares, where its ports are the ones the
    /// cell states already. Whether the cell now states what the module
    /// declares.
    pub(super) fn take_in_compiled_parameters(
        &mut self,
        reference: &CellViewRef,
        report: &RuntimeCompileReport,
    ) -> bool {
        let Ok(declared) = compiled_interface_metadata(report) else {
            return false;
        };
        let ports_stand = self
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .is_some_and(|view| {
                declared
                    .iter()
                    .filter(|(key, _)| *key == VERILOGA_PORTS_KEY)
                    .all(|(key, ports)| view.metadata.get(*key) == Some(ports))
            });
        ports_stand
            && matches!(
                self.publish_compiled_interface(reference, report, false),
                VerilogAInterfaceOutcome::Defined(_)
            )
    }

    /// Only a port removal needs connectivity. Extract once per affected sheet
    /// against the existing library, before the candidate replaces it. A label,
    /// a bus, or a neighbouring terminal can hold a pin without a wire vertex.
    fn wired_pins(&self, symbol: &CellViewRef) -> WiredPins {
        use crate::state::SheetDocuments;

        let mut wired = WiredPins::new();
        let placements = self.cell_instances(&symbol.library, &symbol.cell, None);
        for group in placements.chunk_by(|a, b| a.schematic == b.schematic) {
            let Some(drawing) = self.drawing(&group[0].schematic) else {
                continue;
            };
            let key = drawing.cell_view.key();
            let sheets = self.sheet_membership(&key);
            let parts = group
                .iter()
                .map(|placement| placement.component_id)
                .collect::<BTreeSet<_>>();
            let affected = parts
                .iter()
                .map(|&id| (sheets.sheet(id), id))
                .collect::<BTreeMap<_, _>>();
            let documents = SheetDocuments::of(drawing.document, sheets);
            for part in affected.into_values() {
                let document = documents.with_part(part);
                let symbols = self.symbol_context_of(document);
                let nets = rspice_design::connectivity::extract(
                    document,
                    |binding| symbols.resolved_binding_symbol(binding).cloned(),
                    |_| None,
                );
                for terminal in nets.terminals {
                    if terminal.attached && parts.contains(&terminal.component_id) {
                        wired
                            .entry(terminal.pin.to_ascii_lowercase())
                            .or_default()
                            .insert((key.clone(), terminal.component_id));
                    }
                }
            }
        }
        wired
    }
}

/// `view`'s metadata with the compile's interface, when the module defines
/// it, and its parameter contract; `None` when that is what it already says,
/// so an unchanged recompile writes nothing and dirties nothing.
fn updated_view_metadata(
    view: &View,
    ports: Option<String>,
    contract: &str,
    logic_only: bool,
) -> Option<HashMap<String, String>> {
    let mut metadata = view.metadata.clone();
    if logic_only {
        metadata.insert(VERILOGA_LOGIC_ONLY_KEY.to_owned(), "true".to_owned());
    } else {
        metadata.remove(VERILOGA_LOGIC_ONLY_KEY);
    }
    if let Some(ports) = ports {
        metadata.insert(VERILOGA_PORTS_KEY.to_owned(), ports);
    }
    metadata.insert(
        VERILOGA_PARAMETER_CONTRACT_KEY.to_owned(),
        contract.to_owned(),
    );
    (metadata != view.metadata).then_some(metadata)
}

/// The parameters a compiled module declares, as its view's contract states
/// them: every public parameter, whatever its scope, because an instance of
/// a module takes all of them on its own line.
pub fn compiled_parameters(abi: &RuntimeAbiSummary) -> Vec<CellParameter> {
    use rspice_design::library::metadata::ParameterInterval;
    use rspice_veriloga::types::RangeEndpoint;
    fn endpoint(bound: &RangeEndpoint<impl ToString>, exclusive: bool) -> RangeBound {
        let value = match bound {
            RangeEndpoint::Unbounded => return RangeBound::Unbounded,
            RangeEndpoint::Constant(n) => RangeValue::Constant(*n),
            RangeEndpoint::Expression(text) => RangeValue::Dependent(text.to_string()),
        };
        if exclusive {
            RangeBound::Exclusive(value)
        } else {
            RangeBound::Inclusive(value)
        }
    }
    let value = |value: &RuntimeAbiRangeValue| match value {
        RuntimeAbiRangeValue::Constant(value) => RangeValue::Constant(*value),
        RuntimeAbiRangeValue::Dependent(text) => RangeValue::Dependent(text.to_string()),
    };
    let bound = |bound: &RuntimeAbiRangeBound| match bound {
        RuntimeAbiRangeBound::Unbounded => RangeBound::Unbounded,
        RuntimeAbiRangeBound::Inclusive(bound) => RangeBound::Inclusive(value(bound)),
        RuntimeAbiRangeBound::Exclusive(bound) => RangeBound::Exclusive(value(bound)),
    };
    abi.parameters
        .iter()
        .map(|parameter| CellParameter {
            name: parameter.name.to_string(),
            aliases: parameter.aliases.iter().map(ToString::to_string).collect(),
            required: false,
            default_value: parameter.default.as_ref().map(|default| match default {
                RuntimeAbiParameterValue::Real(value) => parameter_number_text(*value),
                RuntimeAbiParameterValue::Integer(value) => value.to_string(),
                RuntimeAbiParameterValue::String(text) => text.to_string(),
            }),
            units: parameter.units.as_ref().map(ToString::to_string),
            description: parameter.description.as_ref().map(ToString::to_string),
            declaration: Some(ParameterDeclaration {
                value_type: match parameter.value_type {
                    CanonicalValueType::Integer => ParameterValueType::Integer,
                    CanonicalValueType::String => ParameterValueType::String,
                    _ => ParameterValueType::Real,
                },
                scope: match parameter.scope {
                    rspice_veriloga::ParameterScope::Instance => ParameterScope::Instance,
                    rspice_veriloga::ParameterScope::Model => ParameterScope::Model,
                },
                range: parameter.range.as_ref().map(|range| ParameterRange {
                    intervals: range
                        .intervals
                        .iter()
                        .map(|i| ParameterInterval {
                            lower: endpoint(&i.lower, i.lower_exclusive),
                            upper: endpoint(&i.upper, i.upper_exclusive),
                            excluded: i.excluded,
                        })
                        .collect(),
                    lower: bound(&range.lower),
                    upper: bound(&range.upper),
                    exclude: range.exclude.iter().map(value).collect(),
                }),
                authored_default: parameter.default_text.as_ref().map(ToString::to_string),
                is_array: parameter.is_array,
                array_length: parameter.array_length,
            }),
        })
        .collect()
}

/// The interface a compile that was never published defines, made the
/// cell's by the rule a published compile follows, and carried on its
/// receipt. A view created with a starter module is compiled before it
/// exists anywhere a reader could compile it, and goes through here so its
/// `veriloga.ports` and generated symbol are the ones its first published
/// compile would write. Refused when the ports could not become the cell's.
fn apply_receipt_interface(
    libraries: &mut LibraryManager,
    schematic_buffers: &HashMap<String, Schematic>,
    reference: &CellViewRef,
    receipt: VerilogACompileReceipt,
    place: ModulePlace,
) -> Result<VerilogACompileReceipt, String> {
    let applied = apply_compiled_interface(
        libraries,
        schematic_buffers,
        reference,
        receipt.compilation.report(),
        InstanceRule::UNPLACED,
    );
    if let VerilogAInterfaceOutcome::Refused(reason) = applied.outcome {
        return Err(reason);
    }
    Ok(with_interface_outcome(
        receipt,
        reference,
        applied.outcome,
        place,
    ))
}

/// Give the cell at `reference` a `veriloga` view holding a starter module
/// for `ports`, with the interface and the generated symbol that module's
/// compile defines, in `libraries` and `sources`. Both are copies: the caller
/// publishes them only once everything here has been made.
///
/// New Verilog-A device… takes this one path, so the cell it makes is the
/// cell its first compile would make.
pub fn seed_veriloga_view(
    model: &Model,
    libraries: &mut LibraryManager,
    sources: &mut ProjectSourceRegistry,
    reference: &CellViewRef,
    ports: &[PortSpec],
) -> Result<VerilogACompileReceipt, String> {
    let module_name = verilog_module_name(&reference.cell);
    let mut bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(reference.clone()),
        format!("{module_name}.va"),
        starter_veriloga_source(&module_name, ports),
        [],
        [],
    )
    .map_err(|error| format!("The Verilog-A source could not be created: {error}"))?;
    // A library in a folder of its own keeps its sources in its own files.
    #[cfg(not(target_arch = "wasm32"))]
    if !model.library_manager.is_referenced(&reference.library) {
        crate::state::workspace::keep_bundle_in_file(
            &mut bundle,
            None,
            model.workspace.content.project.data_root(),
        )?;
    }
    let receipt = compile_project_bundle_receipt(
        model.workspace.content.project.id(),
        &bundle,
        Some(&module_name),
    )
    .map_err(|diagnostics| {
        let detail = diagnostics
            .first()
            .map(|diagnostic| format!("{}: {}", diagnostic.message, diagnostic.detail))
            .unwrap_or_else(|| "the compiler returned no diagnostic".to_owned());
        format!("The starter module did not compile: {detail}")
    })?;
    bundle.mark_validated().map_err(|error| {
        format!("The compiled starter module could not keep its validation identity: {error}")
    })?;
    super::veriloga_compile::record_starter_compile(&mut bundle, &receipt)
        .map_err(|error| format!("The starter module's compile could not be kept: {error}"))?;

    // The view, then the source it owns, then the interface its compile
    // defines, which writes `veriloga.ports` and the generated symbol.
    let mut view = View::new(&reference.view, ViewType::VerilogA);
    view.metadata
        .insert("veriloga.module".to_owned(), module_name);
    libraries
        .edit_library(&reference.library)
        .ok_or_else(|| format!("Library '{}' not found", reference.library))?
        .add_view(&reference.cell, view)
        .ok_or_else(|| {
            format!(
                "Cell '{}' not found in library '{}'",
                reference.cell, reference.library
            )
        })?;
    let place = ModulePlace::of(&bundle, &receipt.compilation.report().abi.module_name);
    sources.insert_bundle(bundle).map_err(|error| {
        format!("The Verilog-A source could not be kept in the project: {error}")
    })?;
    apply_receipt_interface(
        libraries,
        &model.workspace.content.schematic_buffers,
        reference,
        receipt,
        place,
    )
    .map_err(|reason| format!("The module's ports could not become the cell's: {reason}"))
}

/// Whether a schematic's interface and a module's agree: the same names in
/// the same order, each pointing the same way. A supply pin is an `inout`
/// port, because a module has no other way to declare one.
fn same_interface(schematic: &[PortSpec], module: &[PortSpec]) -> bool {
    let direction = |direction| match direction {
        PortDirection::Supply => PortDirection::InOut,
        direction => direction,
    };
    schematic.len() == module.len()
        && schematic.iter().zip(module).all(|(left, right)| {
            left.name.eq_ignore_ascii_case(&right.name)
                && direction(left.direction) == direction(right.direction)
        })
}

/// Code of the compile finding a schematic-defined cell's module raises.
const INTERFACE_MISMATCH_CODE: &str = "VA-INTERFACE-SCHEMATIC-MISMATCH";

/// The code of the finding a compile that held its ports back adds.
const INTERFACE_HELD_CODE: &str = "VA-INTERFACE-PORTS-HELD";

/// `receipt` with the interface outcome its compile produced. A module that
/// disagrees with its cell's schematic carries the disagreement as an error
/// the editor and the inspector show beside the compiler's own findings, and
/// one whose dropped ports are still wired carries that as a warning.
pub fn with_interface_outcome(
    mut receipt: VerilogACompileReceipt,
    reference: &CellViewRef,
    outcome: VerilogAInterfaceOutcome,
    place: ModulePlace,
) -> VerilogACompileReceipt {
    let finding = match &outcome {
        VerilogAInterfaceOutcome::SchematicMismatch { schematic, module } => Some((
            INTERFACE_MISMATCH_CODE,
            SourceEditorSeverity::Error,
            "Module ports differ from the cell's schematic".to_owned(),
            interface_mismatch_detail(reference, schematic, module),
        )),
        VerilogAInterfaceOutcome::Held { removed, instances } => Some((
            INTERFACE_HELD_CODE,
            SourceEditorSeverity::Warning,
            "Ports the module no longer declares are still wired".to_owned(),
            interface_held_detail(reference, removed, *instances),
        )),
        _ => None,
    };
    if let Some((code, severity, message, detail)) = finding {
        let token = receipt.compilation.token();
        // Problems names the module's file and line, not a source at large.
        let finding = SourceEditorDiagnostic::current(
            "rspice.veriloga.interface",
            code,
            severity,
            message,
            detail,
            Some(place.file),
            None,
            None,
            place.line.map(|(line, _)| line),
            place.line.map(|(_, column)| column),
        )
        .bind_validation(
            token.bundle_id.to_string(),
            token.revision,
            token.closure_digest.to_string(),
        );
        let records = receipt
            .diagnostics
            .iter()
            .cloned()
            .chain([finding])
            .collect::<Vec<_>>();
        if let Ok(collection) = SourceDiagnosticCollection::try_new(records) {
            receipt.diagnostics = Arc::new(collection);
        }
    }
    receipt.interface = Some(outcome);
    receipt
}

/// Which dropped ports are still wired, and what keeping them did, for a
/// reader deciding whether to take them off.
fn interface_held_detail(reference: &CellViewRef, removed: &[String], instances: usize) -> String {
    let ports = match removed {
        [port] => format!("Port {port} is"),
        [rest @ .., last] => format!("Ports {} and {last} are", rest.join(", ")),
        [] => "Ports are".to_owned(),
    };
    let placed = if instances == 1 {
        "1 placed instance".to_owned()
    } else {
        format!("{instances} placed instances")
    };
    format!(
        "{ports} no longer in the module, but wires hold them on {placed} of {}, so the cell's \
         ports, its symbol and the instances were left as they were. Update symbol and \
         instances, above the source, takes the pins off and leaves those wires unconnected.",
        reference.cell
    )
}

/// The schematic's ports and the module's, for a reader deciding which to
/// change.
pub fn interface_mismatch_detail(
    reference: &CellViewRef,
    schematic: &[PortSpec],
    module: &[PortSpec],
) -> String {
    // Spelled the way a module declares them, so the two lists compare.
    let list = |ports: &[PortSpec]| {
        if ports.is_empty() {
            return "no ports".to_owned();
        }
        ports
            .iter()
            .map(|port| {
                let direction = match port.direction {
                    PortDirection::In => "input",
                    PortDirection::Out => "output",
                    PortDirection::InOut => "inout",
                    PortDirection::Supply => "supply",
                };
                format!("{direction} {}", port.name)
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "The schematic of {}/{} declares {}; the module declares {}.",
        reference.library,
        reference.cell,
        list(schematic),
        list(module)
    )
}
