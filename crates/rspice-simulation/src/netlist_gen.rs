//! Netlist Generator - Schematic to SPICE Netlist Conversion
//!
//! Writes the SPICE deck a schematic and its project hierarchy describe:
//! - Nets and ground from `rspice_design`'s connectivity extraction, which
//!   the generator adopts rather than tracing wires itself
//! - One instance card per placed component, plus coupled-inductor and
//!   XSPICE cards
//! - Include directives for library-bound instances, `.SUBCKT` definitions
//!   for placed project cells, and the model cards the instances reference
//! - The design-variable parameter lines and analysis lines the caller passes
//!
//! # Architecture
//!
//! The netlist generator works in phases:
//! 1. **Connectivity**: Adopt the design's extraction (nets, ports, labels,
//!    bus members and ground)
//! 2. **Header**: Title line and directives, then the design variables and
//!    the design's SPICE directive notes
//! 3. **Definitions**: Library includes, then project-cell `.SUBCKT`
//!    definitions, so each precedes its first use
//! 4. **Instances and models**: Instance cards, then model cards; Verilog-A
//!    source directives are hoisted so each source is registered once
//! 5. **Analysis**: The caller's analysis lines, then `.end`

use std::collections::{BTreeMap, HashMap};

#[cfg(test)]
use rspice_design::connectivity::summary::design_nets_with_hierarchy;
use rspice_design::schematic::document::SchematicDocument;

use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
#[cfg(test)]
use rspice_design::schematic::owned::Schematic;
#[cfg(test)]
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_design_model::cell_view::CellViewRef;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_vocabulary::hierarchy_path::InstancePath;

mod connectivity;
#[cfg(test)]
mod converter_tests;
mod converters;
mod directive_notes;
mod electronic_load;
mod formatting;
#[cfg(test)]
mod functional_tests;
mod generation_error;
mod header;
mod instances;
mod line_map;
mod magnetics;
mod master_index;
mod models;
#[cfg(test)]
mod net_name_tests;
#[cfg(test)]
mod nport_tests;
mod nports;
mod part_sweeps;
mod passives;
#[cfg(test)]
mod placed_source_runs;
mod shared_nodes;
mod sheet_geometry;
mod source_tables;
mod subcircuits;
#[cfg(test)]
mod value_tests;
mod vector_nets;

use directive_notes::DirectiveScope;
pub use directive_notes::{
    DirectiveNoteLine, PlanStatements, defined_parameters, directive_cards,
    directive_note_at_deck_line, plan_clashes, refusal_of,
};
pub use generation_error::{DrawnPart, ErrorPlace, GenerationError};
pub use instances::{
    independent_source_card, source_card_dc_level, source_card_states_dc, supply_card_scales,
};
pub use line_map::WrittenLine;
use line_map::WrittenLines;
pub use master_index::{EmissionMap, EmissionRow, NetlistDefect};
use master_index::{MasterIndex, validate_occurrence_interface};
pub use part_sweeps::{PartSweepRefusal, PartSweepRoutes};
pub use rspice_design::connectivity::Net;
use rspice_design::connectivity::deck_bit_name;
use rspice_design::hierarchy::HierarchySource;
pub use sheet_geometry::{SheetNetGeometries, SheetNetGeometry, net_geometry_by_sheet};
pub use source_tables::{
    ModelDefinitions, NetlistSourceData, NetlistSourceHost, TableRoute, included_subcircuits,
};

//=============================================================================
// NetlistResult
//=============================================================================

/// Generated deck, connectivity, diagnostics and emitted hierarchy mapping.
#[derive(Debug, Clone)]
pub struct NetlistResult {
    /// The generated SPICE netlist text
    pub netlist: String,

    /// Net name assignments for cross-probing: net_name -> [node points]
    pub nets: HashMap<String, Vec<Point>>,

    /// Node point to net name mapping for probe lookup. Holds the nets'
    /// node points (vertices, terminals, junctions, labels); probes
    /// between nodes resolve through `net_segments`.
    pub point_to_net: HashMap<Point, String>,

    /// Wire segments per net, for resolving probe points that fall on a
    /// segment between nodes.
    pub net_segments: HashMap<String, Vec<(Point, Point)>>,

    /// Any warnings during generation
    pub warnings: Vec<String>,

    /// Any errors that prevent simulation, each with the drawn object it was
    /// raised about. Every typed defect below is also rendered here, so a
    /// consumer that only reads strings still sees it.
    pub errors: Vec<GenerationError>,

    /// Typed defects, for surfaces that attach a repair to the kind rather
    /// than matching on the text of an error.
    pub defects: Vec<NetlistDefect>,

    /// Which master each occurrence was emitted against, for every occurrence
    /// in the deck. This is what lets a receipt name the executed hierarchy
    /// without re-deriving it from the netlist text.
    pub emission_map: EmissionMap,

    /// What each line of `netlist` was written for, one entry per line.
    pub line_map: Vec<WrittenLine>,

    /// Each emitted master's net geometry, in its own drawing's coordinates,
    /// once per master cell view: what a probe on a descended block reads.
    pub master_geometry: Vec<MasterNetGeometry>,
}

/// One master's nets as its `.SUBCKT` body was generated: the same three maps
/// the top level keeps, read off the master's own drawing.
#[derive(Debug, Clone)]
pub struct MasterNetGeometry {
    pub reference: CellViewRef,
    pub point_to_net: HashMap<Point, String>,
    pub net_to_points: HashMap<String, Vec<Point>>,
    pub net_segments: HashMap<String, Vec<(Point, Point)>>,
}

/// What one generation pass learned about the design it netlisted. The one
/// site that builds this names its fields: four of them are maps over the same
/// handful of types, and a positional list of those swaps silently.
#[derive(Debug, Clone)]
pub struct CrossProbeSnapshot {
    pub source_reference: CellViewRef,
    /// The run's net geometry, sheet by sheet, each in the coordinates its
    /// sheet draws it in.
    pub sheets: SheetNetGeometries,
    pub topology_version: u64,
    /// The master each occurrence was emitted against. Cross probing never
    /// reads it; it is captured here because the same pass produces it.
    pub emission_map: EmissionMap,
    /// Each emitted master's net geometry, sheet by sheet, with the topology
    /// revision of the drawing it was read off.
    pub masters: Vec<MasterCrossProbe>,
}

/// One master's share of a run's cross-probe geometry.
#[derive(Debug, Clone)]
pub struct MasterCrossProbe {
    pub reference: CellViewRef,
    pub sheets: SheetNetGeometries,
    pub topology_version: u64,
}

/// Generate a flat SPICE netlist from a schematic.
///
/// Execution always goes through [`generate_netlist_hierarchical`], which
/// resolves placed project cells into `.SUBCKT` definitions. This flat form
/// exists for the tests that exercise the generator without a workspace.
#[cfg(test)]
pub fn generate_netlist(schematic: &impl AsRef<SchematicDocument>) -> NetlistResult {
    let schematic = schematic.as_ref();
    NetlistGenerator::new(schematic, crate::netlist_gen::NetlistSourceData::fixture())
        .finish(&[], &[])
}

/// Generate a netlist with project-cell hierarchy: placed cells whose
/// masters live in the workspace netlist as `.SUBCKT` definitions, so the
/// emitted deck is self-contained.
pub fn generate_netlist_hierarchical(
    schematic: &impl AsRef<SchematicDocument>,
    analysis_lines: &[String],
    hierarchy: &HierarchySource<'_>,
    source_data: &NetlistSourceData<'_>,
) -> NetlistResult {
    let schematic = schematic.as_ref();
    NetlistGenerator::with_hierarchy(schematic, hierarchy, *source_data).finish(analysis_lines, &[])
}

/// Generate a self-contained hierarchical deck of `active_cell` carrying every
/// design variable of the plan: a plan's variables are plan-wide.
pub fn generate_netlist_hierarchical_with_variables(
    schematic: &impl AsRef<SchematicDocument>,
    analysis_lines: &[String],
    hierarchy: &HierarchySource<'_>,
    variables: &[DesignVariable],
    active_cell: &CellViewRef,
    source_data: &NetlistSourceData<'_>,
) -> NetlistResult {
    generate_run_netlist(
        schematic,
        analysis_lines,
        hierarchy,
        variables,
        active_cell,
        source_data,
        None,
    )
}

/// [`generate_netlist_hierarchical_with_variables`] for a run that sweeps
/// the parts' parameters `part_sweeps` names: each is written as its own
/// deck parameter, which the run's points set.
pub fn generate_run_netlist(
    schematic: &impl AsRef<SchematicDocument>,
    analysis_lines: &[String],
    hierarchy: &HierarchySource<'_>,
    variables: &[DesignVariable],
    active_cell: &CellViewRef,
    source_data: &NetlistSourceData<'_>,
    part_sweeps: Option<&PartSweepRoutes>,
) -> NetlistResult {
    let schematic = schematic.as_ref();
    let parameter_lines = match design_variable_parameter_lines(variables) {
        Ok(mut lines) => {
            lines.extend(
                part_sweeps
                    .map(PartSweepRoutes::parameter_lines)
                    .unwrap_or_default(),
            );
            lines
        }
        Err(errors) => {
            let mut generator =
                NetlistGenerator::with_hierarchy(schematic, hierarchy, *source_data);
            generator.cell_view = Some(active_cell.clone());
            let mut result = generator.finish(analysis_lines, &[]);
            result
                .errors
                .extend(errors.into_iter().map(GenerationError::from));
            return result;
        }
    };
    let mut generator = NetlistGenerator::with_hierarchy(schematic, hierarchy, *source_data);
    generator.cell_view = Some(active_cell.clone());
    generator.part_sweeps = part_sweeps;
    generator.finish(analysis_lines, &parameter_lines)
}

/// The plan's `.param` cards, each after every variable it names and
/// otherwise in case-insensitive name order, so reordering equivalent project
/// rows cannot perturb executable source or its content digest. A variable
/// with no value (a name no variable defines, a loop, a value outside its
/// range) refuses the deck and says why.
pub fn design_variable_parameter_lines(
    variables: &[DesignVariable],
) -> Result<Vec<String>, Vec<String>> {
    let mut errors = Vec::new();
    let mut names = std::collections::HashSet::<String>::new();
    for (index, variable) in variables.iter().enumerate() {
        if let Err(error) = variable.validate() {
            errors.push(format!("design variable {} is invalid: {error}", index + 1));
            continue;
        }
        if !names.insert(variable.name.to_ascii_lowercase()) {
            errors.push(format!(
                "design variable '{}' duplicates another case-insensitive parameter name",
                variable.name
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let resolved =
        rspice_simulation_contract::design_variable_resolution::resolve_design_variables(variables);
    let errors = resolved
        .errors()
        .map(|(index, error)| format!("design variable {}: {error}", variables[index].name))
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(resolved
        .deck_order()
        .iter()
        .map(|&index| variables[index].netlist_statement())
        .collect())
}

impl NetlistGenerator<'_> {
    /// Emit a deck and its connectivity, diagnostics and occurrence mapping.
    pub fn finish(
        mut self,
        analysis_lines: &[String],
        parameter_lines: &[String],
    ) -> NetlistResult {
        let generator = &mut self;

        let (netlist, line_map) =
            generator.generate_with_analysis_and_parameters(analysis_lines, parameter_lines);

        let (point_to_net, nets, net_segments) = generator.net_maps();

        NetlistResult {
            netlist,
            nets,
            point_to_net,
            net_segments,
            warnings: generator.warnings().to_vec(),
            errors: generator.errors().to_vec(),
            defects: generator.defects.clone(),
            emission_map: generator.emission_map.clone(),
            line_map,
            master_geometry: std::mem::take(&mut generator.master_geometry),
        }
    }
}

//=============================================================================
// Netlist Generator
//=============================================================================

/// Commercial-grade SPICE netlist generator
///
/// Extracts node connectivity from schematic and generates standard SPICE netlist.
pub struct NetlistGenerator<'a> {
    /// Reference to the schematic
    schematic: &'a SchematicDocument,

    /// What the drawing connects, and what each net is called.
    connectivity: rspice_design::connectivity::ExtractedConnectivity,

    /// Generated netlist lines, each with what it was written for.
    lines: WrittenLines,
    /// The cell view this generator writes the netlist of, when it is known.
    cell_view: Option<CellViewRef>,
    /// The nets the card being written connects, in pin order.
    card_nets: Vec<String>,

    /// Model definitions needed
    models: BTreeMap<String, String>,

    /// Subcircuit definitions needed
    subcircuits: Vec<String>,
    /// The functional parts placements keep older text of than this build's
    /// library writes: each such text's deck name and its block, which the
    /// deck defines so those placements run the text they keep.
    kept_parts: BTreeMap<String, String>,
    /// Netlist generation warnings surfaced to simulation controller.
    warnings: Vec<String>,
    /// Netlist generation errors that should block simulation.
    errors: Vec<GenerationError>,
    /// Project cell masters for hierarchical generation (`.SUBCKT`
    /// emission and instance terminal resolution). `None` keeps the
    /// flat, single-schematic behavior.
    hierarchy: Option<&'a HierarchySource<'a>>,
    /// Project-relative paths and retained source tables for this generation.
    source_data: NetlistSourceData<'a>,
    /// Exact path of `schematic` inside a frozen configuration plan.
    /// Legacy generation keeps the design root and ignores it.
    hierarchy_path: InstancePath,
    /// Master identity for the whole deck, published by the definition pass
    /// and shared with every nested generator so an X-line and the definition
    /// it refers to are named by one authority.
    masters: Option<std::rc::Rc<MasterIndex<'a>>>,
    /// Typed defects raised while generating.
    defects: Vec<NetlistDefect>,
    /// The placements left out because they must be given a model first,
    /// by kind: each kind is stated as one error once the instances are
    /// written, however many placements it counts.
    unmodelled: BTreeMap<rspice_design::schematic::component::ModelRequirement, Vec<DrawnPart>>,
    /// The first placement of each compact model that this version has
    /// otherwise, with why it does not run: stated as one error for each
    /// model, as the ones without a model are.
    older_models: BTreeMap<String, (DrawnPart, String)>,
    /// Which master each occurrence was emitted against.
    emission_map: EmissionMap,
    /// Each emitted master's net geometry, published by the definition pass.
    master_geometry: Vec<MasterNetGeometry>,
    /// The placements this cell view writes of cells the deck defines.
    placed_masters: Vec<rspice_design::connectivity::shared_nodes::PlacedMaster>,
    /// The nodes each emitted master shares with the rest of the deck.
    view_nodes: Vec<shared_nodes::WrittenView>,
    /// The parts' parameters a run sweeps, which the deck writes as deck
    /// parameters; `None` writes every part as drawn.
    part_sweeps: Option<&'a PartSweepRoutes>,
    tolerances: passives::ToleranceRoutes,
    /// Each winding a core couples, by its written name without case, with
    /// its turns on the core.
    core_windings: HashMap<String, String>,
}

impl<'a> NetlistGenerator<'a> {
    /// Create a new netlist generator for the given schematic
    pub fn new(
        schematic: &'a impl AsRef<SchematicDocument>,
        source_data: NetlistSourceData<'a>,
    ) -> Self {
        Self {
            schematic: schematic.as_ref(),
            connectivity: Default::default(),
            lines: WrittenLines::default(),
            cell_view: None,
            card_nets: Vec::new(),
            models: BTreeMap::new(),
            subcircuits: Vec::new(),
            kept_parts: BTreeMap::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            hierarchy: None,
            source_data,
            hierarchy_path: InstancePath::root(),
            masters: None,
            defects: Vec::new(),
            unmodelled: BTreeMap::new(),
            older_models: BTreeMap::new(),
            emission_map: EmissionMap::default(),
            master_geometry: Vec::new(),
            placed_masters: Vec::new(),
            view_nodes: Vec::new(),
            part_sweeps: None,
            tolerances: Default::default(),
            core_windings: HashMap::new(),
        }
    }

    /// Create a generator that resolves placed project cells through the
    /// given hierarchy source.
    pub fn with_hierarchy(
        schematic: &'a impl AsRef<SchematicDocument>,
        hierarchy: &'a HierarchySource<'a>,
        source_data: NetlistSourceData<'a>,
    ) -> Self {
        let mut generator = Self::new(schematic, source_data);
        generator.hierarchy = Some(hierarchy);
        generator
    }

    /// A generator for one master's body, at the occurrence the deck emits it
    /// at, sharing the deck's one master index.
    fn with_master_index(
        schematic: &'a SchematicDocument,
        hierarchy: &'a HierarchySource<'a>,
        hierarchy_path: InstancePath,
        master: CellViewRef,
        masters: std::rc::Rc<MasterIndex<'a>>,
        source_data: NetlistSourceData<'a>,
        part_sweeps: Option<&'a PartSweepRoutes>,
    ) -> Self {
        let mut generator = Self::with_hierarchy(schematic, hierarchy, source_data);
        generator.cell_view = Some(master);
        generator.hierarchy_path = hierarchy_path;
        generator.masters = Some(masters);
        generator.part_sweeps = part_sweeps;
        generator
    }

    /// The path of a placed instance below this generator's own.
    ///
    /// An instance the hierarchy grammar cannot name has no path in the plan,
    /// so this reports rather than inventing one: emitting the cell under a
    /// repaired name would bind the deck to an instance the design does not
    /// contain.
    fn child_hierarchy_path(&self, component: &Component) -> Result<InstancePath, String> {
        self.hierarchy_path
            .child(&component.name)
            .map_err(|error| error.to_string())
    }

    /// The frozen resolved binding when a plan governs this instance.
    ///
    /// A rejected occurrence must not recover execution through its placed
    /// metadata. Standalone inspection can use that metadata without a plan.
    fn effective_library_binding<'b>(
        &'b self,
        component: &'b Component,
    ) -> Result<Option<&'b rspice_design::schematic::component::LibraryCellInstance>, String> {
        let Some(placed) = component.library_cell.as_ref() else {
            return Ok(None);
        };
        let Some(hierarchy) = self.hierarchy else {
            return Ok(Some(placed));
        };
        let path = self.child_hierarchy_path(component)?;
        Ok(hierarchy.materialized_binding(&path)?.or(Some(placed)))
    }

    /// Consume the generated lines (subcircuit-body assembly).
    pub(self) fn take_lines(&mut self) -> WrittenLines {
        std::mem::take(&mut self.lines)
    }

    /// What a line of this cell view's netlist that no component writes is
    /// written for.
    fn cell_origin(&self) -> WrittenLine {
        WrittenLine {
            cell_view: self.cell_view.clone(),
            ..WrittenLine::default()
        }
    }

    /// What `component`'s card is written for, given the nets it connects.
    fn component_origin(&self, component: &Component, nets: Vec<String>) -> WrittenLine {
        WrittenLine {
            cell_view: self.cell_view.clone(),
            component: Some(component.id),
            element: Some(component.written_element_name()),
            instance: self.child_hierarchy_path(component).ok(),
            nets,
            note: None,
        }
    }

    /// Generate the netlist body with no analysis or parameter cards.
    /// Production always goes through `finish`, which supplies
    /// both; the generator's own tests use this bare form.
    #[cfg(test)]
    pub fn generate(&mut self) -> String {
        self.generate_with_analysis_and_parameters(&[], &[]).0
    }

    fn reset_generation_state(&mut self) {
        self.connectivity = Default::default();
        self.placed_masters.clear();
        self.view_nodes.clear();
        self.lines.clear();
        self.models.clear();
        self.subcircuits.clear();
        self.kept_parts.clear();
        self.warnings.clear();
        self.errors.clear();
        self.defects.clear();
        self.unmodelled.clear();
        self.older_models.clear();
        self.emission_map = EmissionMap::default();
        self.master_geometry.clear();
        self.masters = None;
    }

    /// Read-only warnings collected during generation.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Read-only errors collected during generation.
    pub fn errors(&self) -> &[GenerationError] {
        &self.errors
    }

    fn generate_with_analysis_and_parameters(
        &mut self,
        analysis_lines: &[String],
        parameter_lines: &[String],
    ) -> (String, Vec<WrittenLine>) {
        self.reset_generation_state();
        self.lines.set_origin(self.cell_origin());
        let valid_parameters = self.validate_instance_parameters();

        // Phase 1: Adopt the design's one connectivity extraction — geometry,
        // interface ports, labels, typed bus members and ground, already
        // resolved against the single label-winner rule.
        self.extract_connectivity();

        // Phase 3: Generate header
        self.generate_header();
        if !valid_parameters {
            self.lines.push(
                "* Generation stopped: correct the reported parameter text errors.".to_owned(),
            );
            self.lines.push(".end".to_owned());
            return self.lines.deck();
        }

        // Phase 3b: Emit typed project parameters before any instance or
        // subcircuit can reference them.
        if !parameter_lines.is_empty() {
            self.lines.push("* Design variables".to_owned());
            self.lines.extend(parameter_lines.iter().cloned());
            self.lines.push(String::new());
        }

        // Phase 3c: The design's SPICE directive notes, after the design
        // variables their cards may read and before anything uses them.
        self.generate_directive_notes(DirectiveScope::Deck);

        // Phase 4: Generate include directives for library-bound instances
        self.generate_library_view_includes();

        // Phase 4b: Project-cell .SUBCKT definitions (hierarchical mode) —
        // before instances so every definition precedes its first use.
        self.generate_subcircuit_definitions();

        // Phase 5: Generate component instances
        self.generate_instances();
        self.refuse_split_globals();

        // Phase 6: Add models if needed
        self.generate_models();

        // Phase 6a: The functional parts kept as older text, as the project
        // keeps them, wherever in the hierarchy they are placed.
        self.generate_kept_parts();

        // Phase 6b: Verilog-A source registration is deck-global. Nested
        // hierarchy generators may discover the same source independently;
        // publish each exact identity once before any subcircuit definition.
        self.hoist_veriloga_directives();

        // Phase 7: Add analysis commands (if requested). They belong to the
        // deck, not to a cell view.
        self.lines.set_origin(WrittenLine::default());
        if !analysis_lines.is_empty() {
            self.lines.push(String::new());
            self.lines.push("* Analysis commands".to_string());
            for line in analysis_lines {
                self.lines.push(line.clone());
            }
        }

        // Phase 8: End statement
        self.lines.push(String::new());
        self.lines.push(".end".to_string());

        self.lines.deck()
    }
}

impl<'a> NetlistGenerator<'a> {
    pub(super) fn component_terminal_positions(
        &self,
        component: &Component,
    ) -> Vec<(String, Point)> {
        rspice_design::connectivity::terminal_positions_with_hierarchy(component, self.hierarchy)
    }

    pub fn nets(&self) -> &[Net] {
        &self.connectivity.nets
    }

    /// The extracted nets as geometry: the net at each node point, each net's
    /// node points, and the wire segments each net owns. A wire belongs to
    /// exactly one net, so its segments are indexed under that net's name and
    /// a probe between nodes resolves.
    #[allow(clippy::type_complexity)]
    fn net_maps(
        &self,
    ) -> (
        HashMap<Point, String>,
        HashMap<String, Vec<Point>>,
        HashMap<String, Vec<(Point, Point)>>,
    ) {
        let mut net_to_points: HashMap<String, Vec<Point>> = HashMap::new();
        let mut point_to_net: HashMap<Point, String> = HashMap::new();
        for net in &self.connectivity.nets {
            let name = net.spice_name();
            let points: Vec<Point> = net.points.iter().copied().collect();
            for &point in &points {
                point_to_net.insert(point, name.clone());
            }
            net_to_points.insert(name, points);
        }
        let mut net_segments: HashMap<String, Vec<(Point, Point)>> = HashMap::new();
        for wire in &self.schematic.wires {
            let Some(name) = wire
                .points
                .first()
                .and_then(|first| point_to_net.get(first))
            else {
                continue;
            };
            net_segments
                .entry(name.clone())
                .or_default()
                .extend(wire.points.windows(2).map(|w| (w[0], w[1])));
        }
        (point_to_net, net_to_points, net_segments)
    }

    /// [`Self::net_maps`] for the master drawn at `reference`.
    fn net_geometry(&self, reference: CellViewRef) -> MasterNetGeometry {
        let (point_to_net, net_to_points, net_segments) = self.net_maps();
        MasterNetGeometry {
            reference,
            point_to_net,
            net_to_points,
            net_segments,
        }
    }

    /// Get net for a point. Node points resolve directly; points between
    /// nodes resolve through the wire segment they lie on.
    pub fn net_at(&self, point: Point) -> Option<&Net> {
        rspice_design::connectivity::net_at_schematic_point(
            self.schematic,
            &self.connectivity.nets,
            &self.connectivity.point_to_net,
            point,
        )
    }
}
#[cfg(test)]
pub(crate) struct FixtureSourceFiles;

#[cfg(test)]
impl NetlistSourceHost for FixtureSourceFiles {
    fn route_retaining(
        &self,
        _: &str,
        _: Option<&std::path::Path>,
        _: Option<&rspice_design::stimulus_library::definition::StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        panic!("headless circuit fixture requested a file-backed source")
    }
    fn is_file(&self, _: &str) -> std::io::Result<bool> {
        panic!("unexpected file metadata request")
    }
    fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
        panic!("unexpected source-file load")
    }
    fn named_file_matches(
        &self,
        _: &str,
        _: &rspice_design::stimulus_library::definition::StoredDataFile,
    ) -> Option<bool> {
        panic!("unexpected stored-file comparison")
    }
    fn subcircuits_in(&self, _: &str) -> std::collections::BTreeSet<String> {
        std::collections::BTreeSet::new()
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

#[cfg(test)]
impl NetlistSourceData<'static> {
    /// A test circuit that belongs to no project: no data folder, no stimuli,
    /// and a file host that refuses to be asked anything.
    pub(crate) fn fixture() -> Self {
        Self::project(
            &FixtureSourceFiles,
            None,
            rspice_design::stimulus_library::library::StimulusLibrary::empty(),
        )
    }
}

#[cfg(test)]
pub(crate) fn test_placement(
    position: Point,
) -> rspice_design::schematic::component_edit::ComponentPlacement {
    rspice_design::schematic::component_edit::ComponentPlacement {
        position,
        rotation: rspice_design::schematic::rotation::Rotation::R0,
        mirror_h: false,
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::library::{Cell, Library, LibraryCatalog, View, ViewType};
    use rspice_design::schematic::bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
    use rspice_design::schematic::component::LibraryCellInstance;
    use rspice_design::schematic::net_label::NetLabel;
    use rspice_design::schematic::port::{PortDirection, PortSpec};
    use rspice_design::symbol::{SymbolDocument, SymbolPin};
    use rspice_design_model::cell_view::CellViewRef;
    use std::collections::HashMap;

    fn port(name: &str, direction: PortDirection) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            direction,
        }
    }

    fn library_with_authored_amp_symbol() -> (LibraryCatalog, HashMap<String, Schematic>) {
        let mut libraries = LibraryCatalog::default();
        let mut buffers = HashMap::new();
        add_authored_amp(&mut libraries, &mut buffers, "work");
        (libraries, buffers)
    }

    /// Cell `amp` in `library_name`: a symbol with IN and OUT pins and a
    /// schematic holding the two ports.
    fn add_authored_amp(
        libraries: &mut LibraryCatalog,
        buffers: &mut HashMap<String, Schematic>,
        library_name: &str,
    ) {
        let mut library = Library::new(library_name);
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));

        let document = SymbolDocument {
            pins: vec![
                SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(70, 20))),
                SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, -10))),
            ],
            ..SymbolDocument::default()
        };
        let mut symbol_view = View::new("symbol", ViewType::Symbol);
        document
            .store_in_view(&mut symbol_view)
            .expect("symbol stores");
        cell.add_view(symbol_view);
        library.add_cell(cell);
        libraries.add_library(library);

        let mut master = Schematic::default();
        for (idx, name) in ["IN", "OUT"].iter().enumerate() {
            let id = master.add_component(
                ComponentType::Port,
                crate::netlist_gen::test_placement(Point::new(idx as i32 * 40, 0)),
                None,
            );
            master
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("port component")
                .value = (*name).to_owned();
        }
        buffers.insert(
            CellViewRef::new(library_name, "amp", "schematic").key(),
            master,
        );
    }

    fn authored_amp_instance() -> Component {
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&[
            port("IN", PortDirection::In),
            port("OUT", PortDirection::Out),
        ]);
        Component::new(1, ComponentType::CellInstance, Point::new(100, 50))
            .with_library_cell(binding)
    }

    fn variable(name: &str, expression: &str) -> DesignVariable {
        DesignVariable::new(
            name,
            expression,
            rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity::Resistance,
            "netlist fixture",
            None,
            false,
        )
        .expect("fixture variable is valid")
    }

    /// Every variable of the plan is written, in name order, whatever order
    /// the plan holds them in.
    #[test]
    fn design_variable_parameter_lines_are_canonical_and_plan_wide() {
        let variables = vec![
            variable("ZLOAD", "20 kohm"),
            variable("ALOAD", "10 kohm"),
            variable("MLOAD", "30 kohm"),
        ];
        let lines = design_variable_parameter_lines(&variables).unwrap();
        assert_eq!(
            lines,
            [
                ".param ALOAD={10k}",
                ".param MLOAD={30k}",
                ".param ZLOAD={20k}",
            ]
        );
    }

    /// A variable that names another is written after it, whatever the
    /// names' order, and a loop refuses the deck naming both variables.
    #[test]
    fn a_variable_is_written_after_the_variables_it_names() {
        let lines = design_variable_parameter_lines(&[
            variable("A_LOAD", "2*Z_BASE"),
            variable("Z_BASE", "1k"),
        ])
        .unwrap();
        assert_eq!(lines, [".param Z_BASE={1k}", ".param A_LOAD={2*Z_BASE}"]);

        let errors =
            design_variable_parameter_lines(&[variable("A", "B"), variable("B", "A")]).unwrap_err();
        assert!(
            errors
                .iter()
                .all(|error| error.ends_with("A and B name each other")),
            "{errors:?}"
        );
    }

    /// One resistor named `name` placed in the `amp` schematic of `library`.
    fn place_resistor_in_amp(
        buffers: &mut HashMap<String, Schematic>,
        library: &str,
        name: &str,
    ) -> u64 {
        let master = buffers
            .get_mut(&CellViewRef::new(library, "amp", "schematic").key())
            .expect("amp schematic");
        let id = master.add_component(
            ComponentType::Resistor,
            crate::netlist_gen::test_placement(Point::new(200, 200)),
            None,
        );
        let component = master
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("placed resistor");
        component.name = name.to_owned();
        component.value = "1k".to_owned();
        id
    }

    #[test]
    fn every_written_line_says_which_cell_view_component_and_nets_it_was_written_for() {
        let mut libraries = LibraryCatalog::default();
        let mut buffers = HashMap::new();
        add_authored_amp(&mut libraries, &mut buffers, "work");
        add_authored_amp(&mut libraries, &mut buffers, "lab");
        let work_load = place_resistor_in_amp(&mut buffers, "work", "R5");
        let lab_load = place_resistor_in_amp(&mut buffers, "lab", "R6");
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);

        let mut schematic = Schematic::default();
        let mut work_amp = authored_amp_instance();
        work_amp.name = "XA".to_owned();
        let mut lab_binding = LibraryCellInstance::new("lab", "amp", "schematic");
        lab_binding.bind_interface(&[
            port("IN", PortDirection::In),
            port("OUT", PortDirection::Out),
        ]);
        let mut lab_amp = Component::new(2, ComponentType::CellInstance, Point::new(400, 50))
            .with_library_cell(lab_binding);
        lab_amp.name = "XB".to_owned();
        schematic.document_mut_for_test().components.extend([
            work_amp,
            lab_amp,
            Component::new(3, ComponentType::Resistor, Point::new(0, 300))
                .with_name_value("R1", "2k"),
        ]);
        let top = CellViewRef::new("user", "top", "schematic");
        let mut generator =
            NetlistGenerator::with_hierarchy(&schematic, &hierarchy, NetlistSourceData::fixture());
        generator.cell_view = Some(top.clone());
        let result = generator.finish(&[".op".to_owned()], &[]);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let lines = result.netlist.split('\n').collect::<Vec<_>>();
        assert_eq!(result.line_map.len(), lines.len());

        let written_for = |element: &str| {
            let at = result
                .line_map
                .iter()
                .position(|line| line.element.as_deref() == Some(element))
                .unwrap_or_else(|| panic!("no line for {element}:\n{}", result.netlist));
            (lines[at], &result.line_map[at])
        };

        // Two cells of one name in two libraries: each body line names its own.
        let (card, line) = written_for("R5");
        assert!(card.starts_with("R5 "), "{card}");
        assert_eq!(
            line.cell_view,
            Some(CellViewRef::new("work", "amp", "schematic"))
        );
        assert_eq!(line.component, Some(work_load));
        let (card, line) = written_for("R6");
        assert!(card.starts_with("R6 "), "{card}");
        assert_eq!(
            line.cell_view,
            Some(CellViewRef::new("lab", "amp", "schematic"))
        );
        assert_eq!(line.component, Some(lab_load));

        // A hierarchical instance is the design's own card, at its path.
        let (card, line) = written_for("XB");
        assert_eq!(line.cell_view, Some(top.clone()));
        assert_eq!(line.component, Some(2));
        assert_eq!(
            line.instance,
            Some(InstancePath::root().child("XB").expect("instance path"))
        );
        let fields = card.split_whitespace().collect::<Vec<_>>();
        assert_eq!(line.nets.len(), 2, "{card}");
        assert_eq!(
            fields[1..3],
            line.nets.iter().map(String::as_str).collect::<Vec<_>>()[..]
        );

        // A net: a card's nets are the nodes it writes.
        let (card, line) = written_for("R1");
        let fields = card.split_whitespace().collect::<Vec<_>>();
        assert_eq!(line.nets, [fields[1], fields[2]]);

        // A body's header names its master's cell view and its ports.
        let headers = lines
            .iter()
            .zip(&result.line_map)
            .filter(|(text, _)| text.starts_with(".subckt"))
            .map(|(_, line)| line.cell_view.clone())
            .collect::<Vec<_>>();
        assert!(headers.contains(&Some(CellViewRef::new("work", "amp", "schematic"))));
        assert!(headers.contains(&Some(CellViewRef::new("lab", "amp", "schematic"))));
        assert_eq!(headers.len(), 2);
        let analysis = lines
            .iter()
            .position(|text| *text == ".op")
            .expect("analysis");
        assert_eq!(
            result.line_map[analysis].cell_view, None,
            "an analysis card is the deck's"
        );
    }

    /// Each part that cannot be written is an error of its own, on the cell
    /// view that draws it: a part of a cell is on the cell's sheet, however
    /// the cell is placed, and what is wrong is said without the body it was
    /// met in.
    #[test]
    fn each_part_that_cannot_be_written_is_an_error_on_the_sheet_that_draws_it() {
        let refused_load = |id: u64, at: Point, name: &str| {
            let mut load =
                Component::new(id, ComponentType::ElectronicLoad, at).with_name_value(name, "");
            load.params = "mode=CR cr=0".to_owned();
            load
        };
        let mut libraries = LibraryCatalog::default();
        let mut buffers = HashMap::new();
        add_authored_amp(&mut libraries, &mut buffers, "work");
        let inner = place_resistor_in_amp(&mut buffers, "work", "R5");
        let sheet = buffers
            .get_mut(&CellViewRef::new("work", "amp", "schematic").key())
            .expect("the cell's schematic");
        for part in &mut sheet.document_mut_for_test().components {
            if part.id == inner {
                *part = refused_load(inner, part.pos, "I5");
            }
        }
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let mut amp_instance = authored_amp_instance();
        amp_instance.name = "XA".to_owned();
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.extend([
            amp_instance,
            refused_load(8, Point::new(0, 300), "I1"),
            refused_load(9, Point::new(0, 500), "I2"),
        ]);
        let top = CellViewRef::new("user", "top", "schematic");
        let result = generate_run_netlist(
            &schematic,
            &[],
            &hierarchy,
            &[],
            &top,
            &NetlistSourceData::fixture(),
            None,
        );

        let refusal = refusal_of(&result.errors, &[]).expect("the deck is refused");
        let causes = refusal
            .generation_errors()
            .iter()
            .map(|error| (error.cause(), error.place().cloned()))
            .collect::<Vec<_>>();
        let on = |cell_view: &CellViewRef, component: u64, name: &str| {
            Some(ErrorPlace::Part(DrawnPart {
                cell_view: Some(cell_view.clone()),
                component,
                name: name.to_owned(),
            }))
        };
        let amp = CellViewRef::new("work", "amp", "schematic");
        assert_eq!(
            causes,
            [
                (
                    "I5: The resistance must be more than zero.",
                    on(&amp, inner, "I5")
                ),
                (
                    "I1: The resistance must be more than zero.",
                    on(&top, 8, "I1")
                ),
                (
                    "I2: The resistance must be more than zero.",
                    on(&top, 9, "I2")
                ),
            ]
        );
        assert!(
            refusal.message().contains("(work/amp/schematic): I5: "),
            "a reader shown no place is told the body: {}",
            refusal.message()
        );
    }

    #[test]
    fn design_nets_with_hierarchy_counts_authored_symbol_pin_positions() {
        let (libraries, buffers) = library_with_authored_amp_symbol();
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let mut schematic = Schematic::default();
        schematic
            .document_mut_for_test()
            .components
            .push(authored_amp_instance());
        schematic.document_mut_for_test().wires.push(Wire::segment(
            2,
            Point::new(60, 40),
            Point::new(40, 40),
        ));
        schematic.document_mut_for_test().wires.push(Wire::segment(
            3,
            Point::new(170, 70),
            Point::new(190, 70),
        ));
        schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(4, Point::new(40, 40), "vin"));
        schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(5, Point::new(190, 70), "vout"));

        let nets = design_nets_with_hierarchy(&schematic, None, &hierarchy);
        let pin_counts: HashMap<_, _> = nets
            .iter()
            .map(|net| (net.name.as_str(), net.pin_count()))
            .collect();

        assert_eq!(pin_counts.get("vin"), Some(&1));
        assert_eq!(pin_counts.get("vout"), Some(&1));
    }

    #[test]
    fn any_angle_segment_interior_attachments_share_the_generated_net() {
        let mut state = Schematic::default();
        state.document_mut_for_test().wires.push(Wire::segment(
            1,
            Point::new(0, 0),
            Point::new(40, 40),
        ));
        state.document_mut_for_test().wires.push(Wire::segment(
            2,
            Point::new(20, 20),
            Point::new(20, 60),
        ));
        state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(3, Point::new(30, 30), "diag"));

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();
        let diagonal = generator
            .net_at(Point::new(0, 0))
            .expect("diagonal endpoint has a net")
            .id;
        assert_eq!(
            generator.net_at(Point::new(20, 60)).map(|net| net.id),
            Some(diagonal),
            "a wire endpoint on a diagonal interior is an electrical T attachment"
        );
        assert_eq!(
            generator.net_at(Point::new(30, 30)).map(|net| net.id),
            Some(diagonal),
            "a label on a diagonal interior names that net"
        );
        assert_eq!(
            generator.net_at(Point::new(30, 30)).unwrap().spice_name(),
            "diag"
        );
    }

    #[test]
    fn diagonal_crossings_require_an_explicit_junction() {
        let crossing = Point::new(20, 20);
        let mut state = Schematic::default();
        state.document_mut_for_test().wires.push(Wire::segment(
            1,
            Point::new(0, 0),
            Point::new(40, 40),
        ));
        state.document_mut_for_test().wires.push(Wire::segment(
            2,
            Point::new(0, 40),
            Point::new(40, 0),
        ));

        let mut disconnected =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        disconnected.generate();
        assert_ne!(
            disconnected.net_at(Point::new(0, 0)).map(|net| net.id),
            disconnected.net_at(Point::new(0, 40)).map(|net| net.id),
            "an unmarked interior crossing is not a connection"
        );

        state.add_junction(crossing);
        let mut connected =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        connected.generate();
        assert_eq!(
            connected.net_at(Point::new(0, 0)).map(|net| net.id),
            connected.net_at(Point::new(0, 40)).map(|net| net.id),
            "an explicit junction connects both diagonal segments"
        );
    }

    #[test]
    fn transient_source_formatter_uses_the_typed_property_contract() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        let mut voltage_pulse =
            Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
                .with_name_value("VPULSE", "0.2");
        voltage_pulse.params = "v2=1.8 td=3n tr=4n tf=5n pw=6n per=7n".to_owned();
        assert_eq!(
            generator.format_source_value(&voltage_pulse),
            "PULSE(0.2 1.8 3n 4n 5n 6n 7n)"
        );

        let mut current_pulse =
            Component::new(2, ComponentType::CurrentSourcePulse, Point::origin())
                .with_name_value("IPULSE", "2m");
        current_pulse.params = "i2=5m td=8n tr=9n tf=10n pw=11n per=12n".to_owned();
        assert_eq!(
            generator.format_source_value(&current_pulse),
            "PULSE(2m 5m 8n 9n 10n 11n 12n)"
        );

        let mut current_sin = Component::new(3, ComponentType::CurrentSourceSin, Point::origin())
            .with_name_value("ISIN", "3m");
        current_sin.params = "ia=4m freq=5Meg td=6n theta=7 phase=8".to_owned();
        assert_eq!(
            generator.format_source_value(&current_sin),
            "SIN(3m 4m 5Meg 6n 7 8)"
        );

        let mut current_exp = Component::new(4, ComponentType::CurrentSourceExp, Point::origin())
            .with_name_value("IEXP", "1m");
        current_exp.params = "i2=9m td1=1u tau1=2u td2=3u tau2=4u".to_owned();
        assert_eq!(
            generator.format_source_value(&current_exp),
            "EXP(1m 9m 1u 2u 3u 4u)"
        );
    }

    /// Positional tails are emitted only as far as the last field that carries
    /// information, so adding PHASE to the pulse sheet cannot append ` 0` to
    /// every deck RSpice has ever written.
    #[test]
    fn optional_waveform_tails_appear_only_when_they_are_set() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        let mut pulse = Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("VPULSE", "0");
        pulse.params = "v2=1.8 td=0 tr=1n tf=1n pw=5n per=10n phase=90".to_owned();
        assert_eq!(
            generator.format_source_value(&pulse),
            "PULSE(0 1.8 0 1n 1n 5n 10n 90)"
        );

        let mut sffm = Component::new(2, ComponentType::CurrentSourceSffm, Point::origin())
            .with_name_value("ISFFM", "0");
        sffm.params = "va=1m fc=1Meg mdi=3 fm=2k".to_owned();
        assert_eq!(
            generator.format_source_value(&sffm),
            "SFFM(0 1m 1Meg 3 2k)",
            "an unset delay and phases leave the classic five-argument form"
        );
        sffm.params = "va=1m fc=1Meg mdi=3 fm=2k phasec=45".to_owned();
        assert_eq!(
            generator.format_source_value(&sffm),
            "SFFM(0 1m 1Meg 3 2k 0 0 45)",
            "a set carrier phase drags its positional predecessors along"
        );
    }

    /// The app spelled `SFFM`'s modulating frequency `fs` and the engine spells
    /// it `fm`. The rename is a load-time migration, so a project authored
    /// under either spelling emits the same bytes and neither is a second
    /// parameter the emitter has to know about.
    #[test]
    fn an_sffm_source_authored_under_either_spelling_emits_the_same_card() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        let mut authored = Component::new(2, ComponentType::VoltageSourceSffm, Point::origin())
            .with_name_value("V2", "0");
        authored.params = "va=1m fc=1Meg mdi=3 fs=2k".to_owned();
        let legacy: Component =
            ron::from_str(&ron::ser::to_string(&authored).expect("serialize")).expect("decode");

        let mut current = Component::new(2, ComponentType::VoltageSourceSffm, Point::origin())
            .with_name_value("V2", "0");
        current.params = "va=1m fc=1Meg mdi=3 fm=2k".to_owned();

        assert_eq!(
            generator.format_source_value(&legacy),
            generator.format_source_value(&current)
        );
        assert_eq!(
            generator.format_source_value(&legacy),
            "SFFM(0 1m 1Meg 3 2k)"
        );
    }

    /// AM and PAT are the two families the engine has always parsed but no
    /// schematic component could produce.
    #[test]
    fn modulated_and_pattern_sources_emit_their_engine_spelling() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        let mut am = Component::new(1, ComponentType::VoltageSourceAm, Point::origin())
            .with_name_value("VAM", "0");
        am.params = "vmo=1 vma=0.5 fm=1k fc=1Meg".to_owned();
        assert_eq!(generator.format_source_value(&am), "AM(0 1 0.5 1k 1Meg)");

        let mut pat = Component::new(2, ComponentType::VoltageSourcePat, Point::origin())
            .with_name_value("VPAT", "1.8");
        pat.params = "vlo=0 td=1n tr=100p tf=100p tsample=2n data=1011".to_owned();
        assert_eq!(
            generator.format_source_value(&pat),
            "PAT(1.8 0 1n 100p 100p 2n b1011)",
            "a bit string typed without its leading B is normalized, not rejected"
        );

        pat.params.push_str(" repeat_count=-1");
        assert_eq!(
            generator.format_source_value(&pat),
            "PAT(1.8 0 1n 100p 100p 2n b1011 R=-1)"
        );

        let mut noise = Component::new(3, ComponentType::VoltageSourceNoise, Point::origin())
            .with_name_value("VNOISE", "10n");
        noise.params = "nt=1u nalpha=0 namp=0 dc=0".to_owned();
        assert_eq!(
            generator.format_source_value(&noise),
            "DC 0 TRNOISE(10n 1u 0 0)"
        );
    }

    #[test]
    fn transient_source_formatter_preserves_legacy_waveform_literals_once() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let pulse = Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("VIN", "pulse(0 1.8 0 1n 1n 5n 10n)");

        assert_eq!(
            generator.format_source_value(&pulse),
            "pulse(0 1.8 0 1n 1n 5n 10n)"
        );
    }

    /// An imported card's words follow the written waveform: the waveform is
    /// written once, not wrapped in the kind's named fields.
    #[test]
    fn transient_source_formatter_keeps_the_words_after_a_literal_waveform() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let load = Component::new(1, ComponentType::CurrentSourcePulse, Point::origin())
            .with_name_value("I1", "PULSE(.2 5 0 1u 1u 5u 10u) load");
        assert_eq!(
            generator.format_source_value(&load),
            "PULSE(.2 5 0 1u 1u 5u 10u) load"
        );
        let level = Component::new(2, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "pulse(0 1.8 0 1n 1n 5n 10n) DC 0");
        assert_eq!(
            generator.format_source_value(&level),
            "pulse(0 1.8 0 1n 1n 5n 10n) DC 0"
        );
        let pwl = Component::new(3, ComponentType::CurrentSourcePwl, Point::origin())
            .with_name_value("I2", "PWL(0 0 1m 1) load");
        assert_eq!(generator.format_source_value(&pwl), "PWL(0 0 1m 1) load");
    }

    /// Labels sharing a name connect otherwise-disjoint nets.
    #[test]
    fn same_name_labels_merge_nets() {
        let mut state = Schematic::default();
        state
            .document_mut_for_test()
            .wires
            .push(Wire::new(1, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .document_mut_for_test()
            .wires
            .push(Wire::new(2, vec![Point::new(0, 100), Point::new(40, 100)]));
        state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(1, Point::new(20, 0), "bus"));
        state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(2, Point::new(20, 100), "bus"));

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();
        let bus_nets = generator
            .nets()
            .iter()
            .filter(|n| n.spice_name() == "bus")
            .count();
        assert_eq!(bus_nets, 1, "same-name labels should fuse into one net");
        assert_eq!(
            generator.net_at(Point::new(0, 0)).map(|n| n.id),
            generator.net_at(Point::new(40, 100)).map(|n| n.id),
            "both wires should resolve to the same net id"
        );
    }

    fn add_scalar_bus_tap(
        state: &mut Schematic,
        bus_id: u64,
        tap_id: u64,
        bus_y: i32,
        wire_id: u64,
        wire_y: i32,
        member: &str,
    ) {
        let bus = Bus::segment(
            bus_id,
            Point::new(0, bus_y),
            Point::new(40, bus_y),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        let tap = BusTap::new(
            tap_id,
            &bus,
            Point::new(20, bus_y),
            Point::new(20, wire_y),
            BusSlice::parse(member).unwrap(),
            if wire_y < bus_y {
                BusTapOrientation::Up
            } else {
                BusTapOrientation::Down
            },
        )
        .unwrap();
        state.document_mut_for_test().buses.push(bus);
        state.document_mut_for_test().bus_taps.push(tap);
        state.document_mut_for_test().wires.push(Wire::segment(
            wire_id,
            Point::new(0, wire_y),
            Point::new(40, wire_y),
        ));
    }

    #[test]
    fn scalar_bus_tap_applies_exact_member_name_and_accepts_matching_label() {
        let mut state = Schematic::default();
        add_scalar_bus_tap(&mut state, 10, 11, -20, 12, 0, "DATA[3]");
        state.document_mut_for_test().net_labels.push(NetLabel::new(
            13,
            Point::new(30, 0),
            "DATA[3]",
        ));

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();

        // The label agrees with the tap, so it is not a conflict — and agreeing
        // does not rewrite the node back into delimiters the engine drops.
        assert!(generator.errors().is_empty(), "{:?}", generator.errors());
        assert_eq!(
            generator
                .net_at(Point::new(20, 0))
                .map(|net| net.spice_name()),
            Some("DATA#3".to_owned())
        );
    }

    #[test]
    fn scalar_bus_tap_conflicting_free_form_label_is_blocking() {
        let mut state = Schematic::default();
        add_scalar_bus_tap(&mut state, 20, 21, -20, 22, 0, "DATA[3]");
        state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(23, Point::new(30, 0), "FOO"));

        let result = generate_netlist(&state);

        assert!(result.errors.iter().any(|error| {
            error.contains("FOO") && error.contains("DATA[3]") && error.contains("conflicts")
        }));
    }

    /// A no-connect mark is for the drawing and the check only: the deck
    /// writes the marked pin as the node of its own it always was.
    #[test]
    fn a_no_connect_mark_leaves_the_deck_unchanged() {
        let mut state = Schematic::default();
        state.document_mut_for_test().components.extend([
            Component::new(1, ComponentType::Resistor, Point::new(0, 0))
                .with_name_value("R1", "1k"),
            Component::new(2, ComponentType::Ground, Point::new(20, 0)),
        ]);
        let plain = generate_netlist(&state).netlist;
        assert!(state.set_pin_no_connect(1, "+", true));
        assert_eq!(generate_netlist(&state).netlist, plain);
    }

    #[test]
    fn identical_scalar_bus_members_merge_disjoint_wire_nets() {
        let mut state = Schematic::default();
        add_scalar_bus_tap(&mut state, 30, 31, -20, 32, 0, "DATA[3]");
        add_scalar_bus_tap(&mut state, 40, 41, 80, 42, 100, "DATA[3]");

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();

        assert!(generator.errors().is_empty(), "{:?}", generator.errors());
        assert_eq!(
            generator.net_at(Point::new(0, 0)).map(|net| net.id),
            generator.net_at(Point::new(0, 100)).map(|net| net.id)
        );
    }

    #[test]
    fn different_scalar_bus_members_remain_distinct() {
        let mut state = Schematic::default();
        add_scalar_bus_tap(&mut state, 50, 51, -20, 52, 0, "DATA[3]");
        add_scalar_bus_tap(&mut state, 60, 61, 80, 62, 100, "DATA[4]");

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();

        assert!(generator.errors().is_empty(), "{:?}", generator.errors());
        assert_ne!(
            generator.net_at(Point::new(0, 0)).map(|net| net.id),
            generator.net_at(Point::new(0, 100)).map(|net| net.id)
        );
    }

    #[test]
    fn multi_bit_bus_tap_never_enters_scalar_spice_connectivity() {
        let source = Bus::segment(
            70,
            Point::new(0, 0),
            Point::new(40, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        let destination = Bus::segment(
            71,
            Point::new(0, 20),
            Point::new(40, 20),
            Some(BusDeclaration::parse("DATA[3:0]").unwrap()),
        )
        .unwrap();
        let tap = BusTap::new(
            72,
            &source,
            Point::new(20, 0),
            Point::new(20, 20),
            BusSlice::parse("DATA[3:0]").unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        let mut state = Schematic::default();
        state.document_mut_for_test().buses = vec![source, destination];
        state.document_mut_for_test().bus_taps.push(tap);

        let result = generate_netlist(&state);

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(result.nets.keys().all(|name| !name.starts_with("DATA[")));
        assert!(result.point_to_net.is_empty());
    }

    /// A label naming a net "gnd" maps to SPICE node 0.
    #[test]
    fn gnd_label_maps_to_node_zero() {
        let mut state = Schematic::default();
        state
            .document_mut_for_test()
            .wires
            .push(Wire::new(1, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(1, Point::new(20, 0), "GND"));

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();
        assert_eq!(
            generator.net_at(Point::new(20, 0)).map(|n| n.spice_name()),
            Some("0".to_string())
        );
    }

    fn netlist_for(components: Vec<Component>) -> String {
        let mut state = Schematic::default();
        state.document_mut_for_test().components = components;
        generate_netlist(&state).netlist
    }

    /// The `.MODEL` lines a deck states.
    fn model_cards(netlist: &str) -> Vec<&str> {
        netlist
            .lines()
            .filter(|l| l.trim_start().to_ascii_uppercase().starts_with(".MODEL "))
            .collect()
    }

    /// A bare diode placement names the generic junction card and writes no
    /// card beside it: the engine runs the standard SPICE defaults wherever
    /// the deck defines no model of that name, so a card of the user's own
    /// under that name always wins.
    #[test]
    fn bare_diode_names_the_generic_junction_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Diode, Point::origin()).with_name_value("D1", ""),
        ]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("D1 ") && l.ends_with(" D")),
            "diode line should name the generic card:\n{netlist}"
        );
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// Every bare placement of a family names the one generic card of that
    /// family.
    #[test]
    fn unbound_devices_of_one_family_share_the_generic_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::NpnBjt, Point::origin()).with_name_value("Q1", ""),
            Component::new(2, ComponentType::NpnBjt, Point::new(200, 0)).with_name_value("Q2", ""),
            Component::new(3, ComponentType::PnpBjt, Point::new(400, 0)).with_name_value("Q3", ""),
        ]);
        for instance in ["Q1", "Q2"] {
            assert!(
                netlist
                    .lines()
                    .any(|l| l.starts_with(&format!("{instance} ")) && l.ends_with(" NPN")),
                "{netlist}"
            );
        }
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("Q3 ") && l.ends_with(" PNP")),
            "{netlist}"
        );
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// A zener, Schottky diode or LED with no model has no generic card: the
    /// standard junction would misdescribe it. The deck refuses to carry it,
    /// and says why, rather than run a plain diode in its place.
    #[test]
    fn a_zener_with_no_model_is_refused_rather_than_run_as_a_plain_diode() {
        let mut zener =
            Component::new(1, ComponentType::Diode, Point::origin()).with_name_value("D2", "");
        zener.symbol_variant = Some("zener".to_owned());
        let mut state = Schematic::default();
        state.document_mut_for_test().components = vec![zener];
        let generated = generate_netlist(&state);
        assert!(
            !generated.netlist.lines().any(|l| l.starts_with("D2 ")),
            "{}",
            generated.netlist
        );
        assert!(
            generated
                .errors
                .iter()
                .any(|error| error.starts_with("D2 has no model") && error.contains("zener")),
            "{:?}",
            generated.errors
        );
    }

    /// Placements of one kind left out for want of a model are one error,
    /// however many there are: it counts them and names the first.
    #[test]
    fn placements_that_need_a_model_are_one_error_per_kind() {
        let diode = |id: u64, name: &str, variant: &str| {
            let mut part = Component::new(id, ComponentType::Diode, Point::new(100 * id as i32, 0))
                .with_name_value(name, "");
            part.symbol_variant = Some(variant.to_owned());
            part
        };
        let mut state = Schematic::default();
        state.document_mut_for_test().components = (1..=12)
            .map(|id| diode(id, &format!("D{id}"), "zener"))
            .chain([diode(20, "D20", "led")])
            .collect();
        let generated = generate_netlist(&state);
        let unmodelled = generated
            .errors
            .iter()
            .filter(|error| error.contains("no model"))
            .map(|error| &**error)
            .collect::<Vec<_>>();
        assert_eq!(
            unmodelled,
            [
                "12 zener diodes have no model, so the deck cannot carry them; the first is D1. \
                 The standard SPICE diode has no breakdown voltage, so a zener diode needs a \
                 model of its own.",
                "D20 has no model, so the deck cannot carry it: it is an LED, and the standard \
                 SPICE diode is a silicon junction. Choose a model for it in the inspector.",
            ],
            "{:?}",
            generated.errors
        );
    }

    /// An explicit diode model binding is trusted verbatim with no card.
    #[test]
    fn explicit_diode_model_is_trusted_without_a_generated_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Diode, Point::origin()).with_name_value("D1", "BAV99"),
        ]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("D1 ") && l.ends_with(" BAV99")),
            "{netlist}"
        );
        assert!(!netlist.contains(".MODEL"), "{netlist}");
    }

    /// MOSFET model overrides must reach the deck instead of being replaced
    /// by the generic card — the model-driven path for advanced compact
    /// models depends on this.
    #[test]
    fn mosfet_explicit_model_override_is_honored() {
        let mut mos =
            Component::new(1, ComponentType::Nmos, Point::origin()).with_name_value("M1", "");
        mos.params = "model=psp_nch w=1u l=100n".to_owned();
        let netlist = netlist_for(vec![mos]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("M1 "))
            .expect("mosfet line");
        assert!(line.contains(" psp_nch"), "{netlist}");
        assert!(line.contains("w=1u"), "{netlist}");
        assert!(!line.contains("model="), "{netlist}");
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// JFET model overrides are honored the same way.
    #[test]
    fn jfet_explicit_model_override_is_honored() {
        let mut jfet =
            Component::new(1, ComponentType::Njfet, Point::origin()).with_name_value("J1", "");
        jfet.params = "model=J2N5484".to_owned();
        let netlist = netlist_for(vec![jfet]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("J1 ") && l.ends_with(" J2N5484")),
            "{netlist}"
        );
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// VDMOS placements name the generic vertical power card of their
    /// polarity.
    #[test]
    fn vdmos_names_the_generic_card_of_its_polarity() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::NVdmos, Point::origin()).with_name_value("M1", ""),
            Component::new(2, ComponentType::PVdmos, Point::new(200, 0)).with_name_value("M2", ""),
        ]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("M1 ") && l.ends_with(" NVDMOS")),
            "{netlist}"
        );
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("M2 ") && l.ends_with(" PVDMOS")),
            "{netlist}"
        );
    }

    /// H/F elements reference a controlling V source by name; the schematic's
    /// control pins become a synthesized 0 V sense source.
    #[test]
    fn current_controlled_sources_synthesize_a_sense_source() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Ccvs, Point::origin()).with_name_value("H1", "100"),
            Component::new(2, ComponentType::Cccs, Point::new(200, 0)).with_name_value("F1", "2.5"),
        ]);
        let h_line = netlist
            .lines()
            .find(|l| l.starts_with("H1 "))
            .expect("ccvs line");
        assert!(h_line.contains(" VSENSE_H1 100"), "{netlist}");
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("VSENSE_H1 ") && l.ends_with(" 0")),
            "{netlist}"
        );
        let f_line = netlist
            .lines()
            .find(|l| l.starts_with("F1 "))
            .expect("cccs line");
        assert!(f_line.contains(" VSENSE_F1 2.5"), "{netlist}");
        // Exactly name + 2 nodes + control + gain: no trailing tokens, the
        // core rejects any tail after the gain.
        assert_eq!(h_line.split_whitespace().count(), 5, "{netlist}");
    }

    /// A current-controlled source may name another source's sense source as
    /// its controlling element. The deck writes that card beside the source it
    /// senses for, so the reference is written as the card is spelled.
    #[test]
    fn a_reference_to_a_synthesized_sense_source_names_that_card() {
        let mut follower =
            Component::new(2, ComponentType::Cccs, Point::new(200, 0)).with_name_value("F1", "2");
        follower.params = "vref=vsense_h1".to_owned();
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Ccvs, Point::origin()).with_name_value("H1", "100"),
            follower,
        ]);
        let f_line = netlist
            .lines()
            .find(|l| l.starts_with("F1 "))
            .expect("cccs line");
        assert!(f_line.ends_with(" VSENSE_H1 2"), "{netlist}");
        assert!(!netlist.contains("VSENSE_F1"), "{netlist}");
    }

    /// The deck heads every card with the name the design authority gives
    /// it, and those names are the ones decks have always been written with:
    /// sense sources, a transformer's windings and coupling, the coupling an
    /// inductor asks for, one card per winding set however many drawn
    /// couplings ask for it, and the parasitics written beside a source.
    #[test]
    fn every_card_is_written_under_the_name_the_design_authority_gives_it() {
        let drawn = |id: u64, kind: ComponentType, name: &str, value: &str, params: &str| {
            let mut component = Component::new(id, kind, Point::new(400 * id as i32, 0))
                .with_name_value(name, value);
            component.params = params.to_owned();
            component
        };
        let components = vec![
            drawn(1, ComponentType::Ccvs, "H1", "100", "vmax=1"),
            drawn(2, ComponentType::Cccs, "", "2", ""),
            drawn(3, ComponentType::ISwitch, "W1", "", ""),
            drawn(4, ComponentType::Transformer, "T.out", "1m", ""),
            drawn(
                5,
                ComponentType::Inductor,
                "L1",
                "1m",
                "coupled_to=L2 coupling_factor=0.5",
            ),
            drawn(6, ComponentType::Inductor, "L2", "1m", ""),
            drawn(7, ComponentType::Inductor, "A", "1m", ""),
            drawn(8, ComponentType::Inductor, "B", "1m", ""),
            drawn(
                9,
                ComponentType::CoupledInductor,
                "K1",
                "0.9",
                "inductors=\"A B\"",
            ),
            drawn(
                10,
                ComponentType::CoupledInductor,
                "K2",
                "0.9",
                "inductors=\"LB LA\"",
            ),
            drawn(
                11,
                ComponentType::VoltageSourcePulse,
                "V1",
                "0",
                "v2=5 pw=1u per=2u rs=5 rp=1k cpar=1p",
            ),
            drawn(
                12,
                ComponentType::CurrentSource,
                "I1",
                "1m",
                "rp=10k cpar=0",
            ),
            drawn(13, ComponentType::VoltageSource, "V2", "1", "rs=0 cpar=2p"),
        ];
        let mut state = Schematic::default();
        state.document_mut_for_test().components = components.clone();
        let result = generate_netlist(&state);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let mut written = result
            .netlist
            .lines()
            .skip_while(|line| *line != "* Circuit netlist")
            .skip(1)
            .take_while(|line| !line.is_empty())
            .filter(|line| !line.starts_with('+'))
            .filter_map(|line| line.split_whitespace().next())
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            written,
            [
                "VSENSE_H1",
                "B1",
                "VSENSE_F2",
                "F2",
                "VSENSE_W1",
                "W1",
                "L1",
                "L2",
                "LA",
                "LB",
                "R__RSPICE_SOURCE_11_RS",
                "R__RSPICE_SOURCE_11_RP",
                "C__RSPICE_SOURCE_11_CPAR",
                "V1",
                "R__RSPICE_SOURCE_12_RP",
                "I1",
                "C__RSPICE_SOURCE_13_CPAR",
                "V2",
                "LT_out_PRI",
                "LT_out_SEC",
                "KT_out",
                "KL1_L2",
                "K1",
            ],
            "{}",
            result.netlist
        );

        let mut named = rspice_design::schematic::component::written_cards(&components)
            .into_values()
            .flatten()
            .map(|card| card.name)
            .collect::<Vec<_>>();
        named.sort();
        written.sort();
        assert_eq!(named, written);
    }

    /// The random-telegraph tail reaches the engine, positionally, and the
    /// engine reads back exactly what the sheet was given.
    ///
    /// RTSAM/RTSCAPT/RTSEMT are the fifth, sixth and seventh positional
    /// arguments of the card (`netlist/parser/source_specs.rs:578-582`), and
    /// the transient lowers them into a real two-state telegraph rather than
    /// storing and ignoring them (`engine/transient/noise.rs:213-281`).
    #[test]
    fn noise_source_emits_the_rts_tail_the_engine_reads_back() {
        let mut noise = Component::new(1, ComponentType::VoltageSourceNoise, Point::origin())
            .with_name_value("V1", "10n");
        noise.params = "nt=1u nalpha=0 namp=0 dc=0 rtsam=5m rtscapt=2u rtsemt=3u".to_owned();
        let netlist = netlist_for(vec![noise]);
        let card = netlist
            .lines()
            .find(|line| line.starts_with("V1 "))
            .unwrap_or_else(|| panic!("{netlist}"));
        assert!(
            card.ends_with("DC 0 TRNOISE(10n 1u 0 0 5m 2u 3u)"),
            "{card}"
        );

        let parsed =
            rspice_core::netlist::parse_netlist(&netlist).expect("engine must accept the card");
        let spec = parsed
            .elements
            .iter()
            .find_map(|element| match &element.kind {
                rspice_core::netlist::ElementKind::VoltageSource(spec) if element.name == "V1" => {
                    Some(spec)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{netlist}"));
        // The card carries a DC level as well as the waveform, so the engine
        // reads it back as a `DcTransient` wrapping the TRNOISE spec.
        let rspice_core::netlist::SourceSpec::DcTransient { transient, .. } = spec else {
            panic!("a TRNOISE card with a DC level parses as a DC + transient pair: {spec:?}");
        };
        assert!(
            matches!(
                transient.as_ref(),
                rspice_core::netlist::SourceSpec::TrNoise {
                    rts_amplitude,
                    rts_capture,
                    rts_emit,
                    ..
                } if *rts_amplitude == 5e-3 && *rts_capture == 2e-6 && *rts_emit == 3e-6
            ),
            "{transient:?}"
        );
    }

    /// An RTS tail with one mean time still at zero is a hard parse error, not
    /// a silently disabled telegraph (`source_specs.rs:606-615`). The sheet
    /// refuses the same pair before it can be emitted — see
    /// `half_an_rts_dwell_pair_is_refused_and_neither_half_is` — and this is
    /// the pin that the two agree about which pairs are refusable.
    #[test]
    fn a_half_authored_rts_dwell_pair_is_refused_by_the_engine() {
        let mut noise = Component::new(1, ComponentType::VoltageSourceNoise, Point::origin())
            .with_name_value("V1", "10n");
        noise.params = "nt=1u rtsam=5m rtscapt=2u rtsemt=0".to_owned();
        let netlist = netlist_for(vec![noise]);
        let error = rspice_core::netlist::parse_netlist(&netlist)
            .expect_err("the engine refuses half an RTS dwell pair")
            .to_string();
        assert!(
            error.contains("capture and emission mean times"),
            "{error}\n{netlist}"
        );
    }

    /// An RTS tail nobody authored stays off the card entirely, so a project
    /// written before these fields existed emits exactly the deck it always
    /// did.
    #[test]
    fn an_unauthored_rts_tail_stays_off_the_card() {
        let mut noise = Component::new(1, ComponentType::VoltageSourceNoise, Point::origin())
            .with_name_value("V1", "10n");
        noise.params = "nt=1u nalpha=0 namp=0 dc=0".to_owned();
        let netlist = netlist_for(vec![noise]);
        let card = netlist
            .lines()
            .find(|line| line.starts_with("V1 "))
            .unwrap_or_else(|| panic!("{netlist}"));
        assert!(card.ends_with("DC 0 TRNOISE(10n 1u 0 0)"), "{card}");
        rspice_core::netlist::parse_netlist(&netlist).expect("engine must accept the card");
    }

    /// The noise source emits a TRNOISE spec, not a bare DC value.
    #[test]
    fn noise_current_source_emits_trnoise() {
        let mut noise = Component::new(1, ComponentType::CurrentSourceNoise, Point::origin())
            .with_name_value("I1", "2n");
        noise.params = "nt=0.5u".to_owned();
        let netlist = netlist_for(vec![noise]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("I1 ") && l.ends_with("DC 0 TRNOISE(2n 0.5u 0 0)")),
            "{netlist}"
        );
    }

    /// A placed random source emits all five TRRANDOM fields, with TYPE as the
    /// integer the parser reads and the rest as authored.
    ///
    /// The trailing three are positional and could be trimmed the way the pulse
    /// and FM tails are, but what PARAM1 and PARAM2 *mean* changes with TYPE, so
    /// the card states them rather than leaving a reader to recover them from
    /// the parser's defaults.
    #[test]
    fn a_random_source_emits_every_trrandom_field_the_engine_reads_back() {
        let mut random = Component::new(1, ComponentType::VoltageSourceRandom, Point::origin())
            .with_name_value("V1", "");
        random.params = "type=exponential ts=2u td=5u param1=3m param2=1".to_owned();
        let netlist = netlist_for(vec![random]);
        let card = netlist
            .lines()
            .find(|line| line.starts_with("V1 "))
            .unwrap_or_else(|| panic!("{netlist}"));
        assert!(card.ends_with("TRRANDOM(3 2u 5u 3m 1)"), "{card}");

        let parsed =
            rspice_core::netlist::parse_netlist(&netlist).expect("engine must accept the card");
        let spec = parsed
            .elements
            .iter()
            .find_map(|element| match &element.kind {
                rspice_core::netlist::ElementKind::VoltageSource(spec) if element.name == "V1" => {
                    Some(spec)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{netlist}"));
        let rspice_core::netlist::SourceSpec::TrRandom {
            distribution,
            sample_interval,
            delay,
            parameter1,
            parameter2,
        } = spec
        else {
            panic!("a TRRANDOM card parses as a TRRANDOM spec: {spec:?}");
        };
        assert_eq!(*distribution, 3);
        // The engineering suffixes are read by the engine's own lexer, so the
        // fields are compared to within its rounding rather than to the decimal
        // literal the card happens to spell.
        for (read, authored) in [
            (*sample_interval, 2e-6),
            (*delay, 5e-6),
            (*parameter1, 3e-3),
            (*parameter2, 1.0),
        ] {
            assert!(
                (read - authored).abs() <= authored.abs() * 1e-12,
                "{read} is not {authored}: {spec:?}"
            );
        }
    }

    /// The current form shares the card outright — ngspice gives TRRANDOM no
    /// `I`-spelled aliases — and a source nobody has edited emits the sheet's
    /// own defaults, which are the parser's.
    #[test]
    fn an_unedited_random_current_source_emits_the_sheets_defaults() {
        let random = Component::new(1, ComponentType::CurrentSourceRandom, Point::origin())
            .with_name_value("I1", "");
        let netlist = netlist_for(vec![random]);
        assert!(
            netlist
                .lines()
                .any(|line| line.starts_with("I1 ") && line.ends_with("TRRANDOM(1 1u 0 1 0)")),
            "{netlist}"
        );
        rspice_core::netlist::parse_netlist(&netlist).expect("engine must accept the card");
    }

    /// The saturable inductor binds a generated Jiles-Atherton CORE card.
    #[test]
    fn saturable_inductor_emits_core_model_card() {
        let mut sat = Component::new(1, ComponentType::SaturableInductor, Point::origin())
            .with_name_value("L1", "2m");
        for (params, tesla) in [
            ("ms=1.6 n=50", 1.6),
            ("ms={bsat + 100m} n=50", 0.7),
            ("n=50", 0.4),
        ] {
            sat.params = params.to_owned();
            let netlist = netlist_for(vec![sat.clone()]);
            assert!(
                netlist
                    .lines()
                    .any(|l| l.starts_with("L1 ") && l.ends_with(" 2m core_L1")),
                "{netlist}"
            );
            let card = netlist
                .lines()
                .find(|l| l.starts_with(".MODEL core_L1 CORE"))
                .expect("core card");
            assert!(card.contains("MS=") && card.contains("N=50"), "{netlist}");
            let deck = rspice_core::Netlist::parse(&format!(
                "Core\n.param bsat=0.6\nL1 p 0 2m core_L1\n{card}\n.end\n"
            ))
            .unwrap();
            let (_, ms) = deck.models[0]
                .params
                .iter()
                .find(|(key, _)| key == "MS")
                .unwrap();
            assert!(
                (ms * (4e-7 * std::f64::consts::PI) - tesla).abs() < 1e-12,
                "{card}"
            );
        }
        sat.params = "model=ferrite ms=1.6".to_owned();
        let netlist = netlist_for(vec![sat]);
        assert!(!netlist.contains(".MODEL core_L1 CORE"));
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("L1 ") && l.ends_with(" 2m ferrite")),
            "{netlist}"
        );
    }

    /// MESFETs emit the Z element naming the generic NMF/PMF card.
    #[test]
    fn mesfet_emits_z_element_naming_the_generic_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Nmesfet, Point::origin()).with_name_value("Z1", ""),
            Component::new(2, ComponentType::Pmesfet, Point::new(200, 0)).with_name_value("Z2", ""),
        ]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("Z1 "))
            .expect("mesfet line");
        assert_eq!(line.split_whitespace().count(), 5, "{netlist}");
        assert!(line.ends_with(" NMF"), "{netlist}");
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("Z2 ") && l.ends_with(" PMF")),
            "{netlist}"
        );
    }

    /// The current-controlled switch's sense-coil pins become a
    /// synthesized 0 V sense source, referenced by name on the W line.
    #[test]
    fn iswitch_synthesizes_its_sense_source() {
        let mut switch =
            Component::new(1, ComponentType::ISwitch, Point::origin()).with_name_value("W1", "");
        switch.params = "it=2m".to_owned();
        let netlist = netlist_for(vec![switch]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("W1 "))
            .expect("switch line");
        assert!(line.contains(" VSENSE_W1 isw_W1"), "{netlist}");
        // name + 2 nodes + control source + model: the core rejects tails.
        assert_eq!(line.split_whitespace().count(), 5, "{netlist}");
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("VSENSE_W1 ") && l.ends_with(" 0")),
            "{netlist}"
        );
        assert!(
            netlist.contains(".MODEL isw_W1 CSW (IT=2m IH=0 RON=1 ROFF=1meg)"),
            "{netlist}"
        );
    }

    /// A switch and an inductor given a model from the library name its card
    /// on their lines, with no card of their own beside it, and run on it.
    #[test]
    fn a_placed_switch_and_core_run_on_the_card_they_were_given() {
        let placed = |id: u64, kind: ComponentType, name: &str, model: &str| {
            let mut part = Component::new(id, kind, Point::new(200 * id as i32, 0))
                .with_name_value(name, kind.default_value());
            rspice_design::properties::component::place_model(&mut part, model);
            part
        };
        let netlist = netlist_for(vec![
            placed(1, ComponentType::VSwitch, "S1", "relay"),
            placed(2, ComponentType::SaturableInductor, "L1", "ferrite"),
        ]);
        let tail = |name: &str, nodes: usize| {
            let line = netlist.lines().find(|line| line.starts_with(name));
            let words = line.expect("the part's line").split_whitespace();
            words.skip(1 + nodes).collect::<Vec<_>>().join(" ")
        };
        let (switch, core) = (tail("S1 ", 4), tail("L1 ", 2));
        assert_eq!((switch.as_str(), core.as_str()), ("relay", "1m ferrite"));
        assert!(
            !netlist.to_ascii_uppercase().contains(".MODEL"),
            "{netlist}"
        );

        // 5 V on the control closes the card's 1 ohm switch: half of 1 V.
        let deck = rspice_core::Netlist::parse(&format!(
            "Placed\nVC c 0 5\nV1 in 0 1\nR1 in out 1\nS1 out 0 c 0 {switch}\n\
             V2 p 0 1\nR2 p q 1k\nL1 q 0 {core}\n\
             .model relay SW (RON=1 ROFF=1meg VT=2.5)\n\
             .model ferrite CORE (MS=4e5 A=26 K=18 C=0.1 AREA=1e-4 PATH=0.1)\n.op\n.end\n"
        ))
        .expect("the deck reads");
        let solved = rspice_core::Engine::default()
            .resolved_for_netlist(&deck)
            .run_dc_op(&deck)
            .expect("the deck runs");
        let out = solved.try_voltage_named("out").expect("the switch's node");
        assert!((out - 0.5).abs() < 1e-6, "{out}");
    }

    /// A voltage-controlled switch's initial state follows its model on the
    /// S line, where the engine reads it; auto writes nothing.
    #[test]
    fn vswitch_writes_its_initial_state_after_its_model() {
        let line = |params: &str| {
            let mut switch = Component::new(1, ComponentType::VSwitch, Point::origin())
                .with_name_value("S1", "");
            switch.params = params.to_owned();
            let netlist = netlist_for(vec![switch]);
            netlist
                .lines()
                .find(|line| line.starts_with("S1 "))
                .unwrap_or_else(|| panic!("no switch line: {netlist}"))
                .to_owned()
        };
        assert!(
            line("state=on").ends_with(" sw_S1 ON"),
            "{}",
            line("state=on")
        );
        assert!(
            line("state=off").ends_with(" sw_S1 OFF"),
            "{}",
            line("state=off")
        );
        assert!(
            line("state=auto").ends_with(" sw_S1"),
            "{}",
            line("state=auto")
        );
        assert!(line("vt=1").ends_with(" sw_S1"), "{}", line("vt=1"));
    }

    /// The lossy line's values choose its card: LTRA for a line with no
    /// shunt conductance and for an RG line, TXL for a line that needs G
    /// with L and C.
    #[test]
    fn lossy_line_emits_ltra_or_txl_card() {
        let line = |id: u64, at: Point, name: &str, params: &str| {
            let mut line = Component::new(id, ComponentType::LossyTransmissionLine, at)
                .with_name_value(name, "");
            line.params = params.to_owned();
            line
        };
        let netlist = netlist_for(vec![
            line(1, Point::origin(), "O1", "r=12.45 l=8.972n c=0.468p len=16"),
            line(2, Point::new(200, 0), "O2", "g=1u"),
            line(3, Point::new(400, 0), "O3", "r=10 l=0 g=1m c=0"),
        ]);
        let element = netlist
            .lines()
            .find(|l| l.starts_with("O1 "))
            .expect("ltra line");
        assert_eq!(element.split_whitespace().count(), 6, "{netlist}");
        assert!(element.ends_with(" ltra_O1"), "{netlist}");
        assert!(
            netlist.contains(".MODEL ltra_O1 LTRA (R=12.45 L=8.972n C=0.468p G=0 LEN=16)"),
            "{netlist}"
        );
        assert!(
            netlist.contains(".MODEL txl_O2 TXL (R=1 L=250n G=1u C=100p LENGTH=1)"),
            "{netlist}"
        );
        assert!(
            netlist.contains(".MODEL ltra_O3 LTRA (R=10 L=0 C=0 G=1m LEN=1)"),
            "{netlist}"
        );
    }

    /// A line naming a library model runs that model as its own type, with
    /// no card generated from its values.
    #[test]
    fn lossy_line_naming_a_library_model_keeps_its_type() {
        let mut line = Component::new(1, ComponentType::LossyTransmissionLine, Point::origin())
            .with_name_value("O1", "");
        line.params = "model=cable_txl g=1u".to_owned();
        let netlist = netlist_for(vec![line]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("O1 ") && l.ends_with(" cable_txl")),
            "{netlist}"
        );
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// A line whose values neither LTRA nor TXL solves is refused before the
    /// run, saying which values it sets and what each line takes.
    #[test]
    fn lossy_line_neither_line_solves_is_refused() {
        let mut line = Component::new(1, ComponentType::LossyTransmissionLine, Point::origin())
            .with_name_value("O1", "");
        line.params = "r=5 l=0 c=0".to_owned();
        let mut state = Schematic::default();
        state.document_mut_for_test().components = vec![line];
        let generated = generate_netlist(&state);
        assert!(
            !generated.netlist.lines().any(|l| l.starts_with("O1 ")),
            "{}",
            generated.netlist
        );
        assert!(
            generated.errors.iter().any(|error| {
                error.starts_with("Lossy transmission line 'O1' sets R alone")
                    && error.contains("TXL solves G with L and C")
            }),
            "{:?}",
            generated.errors
        );
    }

    /// The coupled line emits six nodes plus a CPL card with the three
    /// upper-triangle matrices and the length.
    #[test]
    fn coupled_line_emits_cpl_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::CoupledTransmissionLine, Point::origin())
                .with_name_value("P1", ""),
        ]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("P1 "))
            .expect("cpl line");
        // name + 6 nodes + model
        assert_eq!(line.split_whitespace().count(), 8, "{netlist}");
        assert!(line.ends_with(" cpl_P1"), "{netlist}");
        assert!(
            netlist.contains(
                ".MODEL cpl_P1 CPL\n+ R = (0.1 0 0.1)\n+ L = (380n 60n 380n)\n+ C = (120p -12p 120p)\n+ G = (0 0 0)\n+ LENGTH = 0.1"
            ),
            "{netlist}"
        );
    }

    /// The memristor emits the Xyce YMEMRISTOR element with a TEAM card.
    #[test]
    fn memristor_emits_ymemristor_and_team_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Memristor, Point::origin()).with_name_value("MR1", ""),
        ]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("YMEMRISTOR MR1 "))
            .expect("memristor line");
        assert!(line.ends_with(" mem_MR1"), "{netlist}");
        // A device left at its defaults restates none of them: the sheet's
        // defaults are the engine's, so writing them out could only ever drift
        // away from the values the engine would have used anyway.
        assert!(
            netlist.contains(".MODEL mem_MR1 MEMRISTOR (LEVEL=2)"),
            "{netlist}"
        );
    }

    /// Every TEAM field the sheet offers reaches the card, and IVRELATION —
    /// the memristor's only instance parameter — reaches the instance line.
    #[test]
    fn memristor_carries_its_configured_team_parameters() {
        let mut memristor =
            Component::new(1, ComponentType::Memristor, Point::origin()).with_name_value("MR1", "");
        memristor.params =
            "ron=100 roff=10k xon=1n xoff=5n wt=2 alphaon=4 wc=2p ivrelation=1".to_owned();
        let netlist = netlist_for(vec![memristor]);

        assert!(
            netlist.contains(
                ".MODEL mem_MR1 MEMRISTOR (LEVEL=2 RON=100 ROFF=10k XON=1n XOFF=5n \
                 ALPHAON=4 WT=2 WC=2p)"
            ),
            "{netlist}"
        );
        assert!(
            netlist
                .lines()
                .any(|line| line.starts_with("YMEMRISTOR MR1 ") && line.ends_with(" IVRELATION=1")),
            "{netlist}"
        );
    }

    /// A B line accepts M, TC1, and TC2 and rejects the deck on anything else,
    /// so the emitter forwards exactly those three and nothing more.
    #[test]
    fn behavioral_source_carries_its_multiplier_and_temperature_coefficients() {
        let mut plain = Component::new(1, ComponentType::BehavioralSource, Point::origin())
            .with_name_value("B1", "I=V(in)/100");
        plain.params = String::new();
        let netlist = netlist_for(vec![plain]);
        assert!(
            netlist
                .lines()
                .any(|line| line.starts_with("B1 ") && line.ends_with("I=V(in)/100")),
            "{netlist}"
        );

        let mut configured = Component::new(1, ComponentType::BehavioralSource, Point::origin())
            .with_name_value("B1", "I=V(in)/100");
        configured.params = "m=4 tc1=1m tc2=2u".to_owned();
        let netlist = netlist_for(vec![configured]);
        assert!(
            netlist
                .lines()
                .any(|line| line.ends_with("I=V(in)/100 M=4 TC1=1m TC2=2u")),
            "{netlist}"
        );
    }

    /// TD and F/NL are alternative specifications of the same lossless line
    /// and the engine takes TD as authoritative when both are present, so a
    /// card must never carry both — the reference frequency would be an input
    /// the editor accepts and the solver ignores.
    #[test]
    fn lossless_line_accepts_either_delay_or_electrical_length() {
        let mut delayed = Component::new(1, ComponentType::TransmissionLine, Point::origin())
            .with_name_value("T1", "");
        delayed.params = "z0=75 td=2n".to_owned();
        let netlist = netlist_for(vec![delayed]);
        assert!(
            netlist
                .lines()
                .any(|line| line.starts_with("T1 ") && line.ends_with("Z0=75 TD=2n")),
            "{netlist}"
        );

        let mut electrical = Component::new(1, ComponentType::TransmissionLine, Point::origin())
            .with_name_value("T1", "");
        electrical.params = "z0=50 td=2n f=1G nl=0.25".to_owned();
        let netlist = netlist_for(vec![electrical]);
        assert!(
            netlist
                .lines()
                .any(|line| line.starts_with("T1 ") && line.ends_with("Z0=50 F=1G NL=0.25")),
            "a set reference frequency replaces the delay rather than joining it: {netlist}"
        );
    }

    /// The RF port always carries Z0 (which also selects the port parse
    /// branch); DC/AC excitation is appended only when set.
    #[test]
    fn rf_port_emits_port_element() {
        let plain =
            Component::new(1, ComponentType::RfPort, Point::origin()).with_name_value("P1", "");
        let mut driven =
            Component::new(2, ComponentType::RfPort, Point::new(200, 0)).with_name_value("P2", "");
        driven.params = "port=2 z0=75 ac_mag=1".to_owned();
        let netlist = netlist_for(vec![plain, driven]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("P1 ") && l.ends_with("PORT=1 Z0=50")),
            "{netlist}"
        );
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("P2 ") && l.ends_with("PORT=2 Z0=75 AC 1")),
            "{netlist}"
        );
    }

    /// A driven port's phase rides behind its magnitude — and only behind it,
    /// since a bare phase has nothing to shift.
    #[test]
    fn rf_port_ac_phase_follows_its_magnitude() {
        let mut shifted =
            Component::new(1, ComponentType::RfPort, Point::origin()).with_name_value("P1", "");
        shifted.params = "port=1 z0=50 ac_mag=1 ac_phase=90".to_owned();
        let netlist = netlist_for(vec![shifted]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("P1 ") && l.ends_with("PORT=1 Z0=50 AC 1 90")),
            "{netlist}"
        );

        let mut phase_only =
            Component::new(1, ComponentType::RfPort, Point::origin()).with_name_value("P1", "");
        phase_only.params = "port=1 z0=50 ac_phase=90".to_owned();
        let netlist = netlist_for(vec![phase_only]);
        assert!(
            netlist
                .lines()
                .any(|l| l.starts_with("P1 ") && l.ends_with("PORT=1 Z0=50")),
            "an unmagnitudinal phase is not an excitation: {netlist}"
        );
    }

    /// Substrate and thermal BJTs emit 4/5 nodes. A substrate BJT names the
    /// generic card of its polarity; a thermal one carries the card it was
    /// bound to, since no generic card solves its dT terminal.
    #[test]
    fn substrate_and_thermal_bjts_emit_extra_nodes() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::NpnBjt4, Point::origin()).with_name_value("Q1", ""),
            Component::new(2, ComponentType::PnpBjt5, Point::new(200, 0))
                .with_name_value("Q2", "QV"),
        ]);
        let q1 = netlist
            .lines()
            .find(|l| l.starts_with("Q1 "))
            .expect("4T bjt line");
        assert_eq!(q1.split_whitespace().count(), 6, "{netlist}");
        assert!(q1.ends_with(" NPN"), "{netlist}");
        let q2 = netlist
            .lines()
            .find(|l| l.starts_with("Q2 "))
            .expect("5T bjt line");
        assert_eq!(q2.split_whitespace().count(), 7, "{netlist}");
        assert!(q2.ends_with(" QV"), "{netlist}");
    }

    /// A thermal BJT with no model is refused: VBIC's defaults carry no
    /// thermal resistance, so its dT terminal would join nothing.
    #[test]
    fn a_thermal_bjt_with_no_model_is_refused() {
        let mut state = Schematic::default();
        state.document_mut_for_test().components = vec![
            Component::new(1, ComponentType::NpnBjt5, Point::origin()).with_name_value("Q5", ""),
        ];
        let generated = generate_netlist(&state);
        assert!(
            !generated.netlist.lines().any(|l| l.starts_with("Q5 ")),
            "{}",
            generated.netlist
        );
        assert!(
            generated
                .errors
                .iter()
                .any(|error| error.starts_with("Q5 has no model")),
            "{:?}",
            generated.errors
        );
    }

    /// SOI MOSFETs emit five nodes naming the generic BSIMSOI card, and W/L
    /// always reach the instance line.
    #[test]
    fn soi_mosfet_emits_five_nodes_and_the_generic_bsimsoi_card() {
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::NmosSoi, Point::origin()).with_name_value("M1", ""),
        ]);
        let line = netlist
            .lines()
            .find(|l| l.starts_with("M1 "))
            .expect("soi line");
        // name + 5 nodes + model + w= + l=
        assert_eq!(line.split_whitespace().count(), 9, "{netlist}");
        assert!(line.contains(" NMOS_SOI "), "{netlist}");
        assert!(line.contains("w=1u"), "{netlist}");
        assert!(line.contains("l=180n"), "{netlist}");
        assert!(model_cards(&netlist).is_empty(), "{netlist}");
    }

    /// A placed K coupling references its windings by name.
    #[test]
    fn placed_k_coupling_emits_coupling_line() {
        let mut coupling = Component::new(3, ComponentType::CoupledInductor, Point::new(400, 0))
            .with_name_value("K1", "0.9");
        coupling.params = "inductors=\"L1 L2\"".to_owned();
        let netlist = netlist_for(vec![
            Component::new(1, ComponentType::Inductor, Point::origin()).with_name_value("L1", "1u"),
            Component::new(2, ComponentType::Inductor, Point::new(200, 0))
                .with_name_value("L2", "1u"),
            coupling,
        ]);
        assert!(
            netlist.lines().any(|l| l.trim() == "K1 L1 L2 0.9"),
            "{netlist}"
        );
    }

    /// A floating label warns instead of silently vanishing.
    #[test]
    fn floating_label_warns() {
        let mut state = Schematic::default();
        state
            .document_mut_for_test()
            .wires
            .push(Wire::new(1, vec![Point::new(0, 0), Point::new(40, 0)]));
        state.document_mut_for_test().net_labels.push(NetLabel::new(
            1,
            Point::new(500, 500),
            "lost",
        ));

        let mut generator =
            NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture());
        generator.generate();
        assert!(
            generator
                .warnings()
                .iter()
                .any(|w| w.contains("lost") && w.contains("not on a wire")),
            "expected a floating-label warning; got {:?}",
            generator.warnings()
        );
    }

    #[test]
    fn a_supply_symbol_declares_its_rail_global_without_a_bang() {
        use rspice_design::schematic::net_label::SupplyGlyph;
        let libraries = LibraryCatalog::default();
        let mut schematic = Schematic::default();
        for (id, y) in [(1, 0), (2, 40), (3, 80)] {
            schematic.document_mut_for_test().wires.push(Wire::segment(
                id,
                Point::new(0, y),
                Point::new(40, y),
            ));
        }
        let labels = &mut schematic.document_mut_for_test().net_labels;
        labels.push(NetLabel::supply(
            4,
            Point::new(0, 0),
            "VDD",
            SupplyGlyph::Bar,
        ));
        labels.push(NetLabel::supply(
            5,
            Point::new(40, 40),
            "VDD",
            SupplyGlyph::Bar,
        ));
        labels.push(NetLabel::supply(
            6,
            Point::new(0, 80),
            "VX",
            SupplyGlyph::Down,
        ));
        let mut buffers = HashMap::new();
        buffers.insert("user/top/schematic".to_owned(), schematic.clone());
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let result = generate_netlist_hierarchical(
            &schematic,
            &[],
            &hierarchy,
            &crate::netlist_gen::NetlistSourceData::fixture(),
        );

        // Declared by placement: both rails are global, and the two VDD
        // symbols on separate wires are one net.
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(
            result.netlist.contains(".GLOBAL VDD! VX!"),
            "{}",
            result.netlist
        );
        assert_eq!(result.nets.len(), 2, "{:?}", result.nets);
    }

    /// A net labelled by any ground name is written as node 0, flat and in a
    /// hierarchical deck, beside the net a ground symbol names; a supply rail
    /// is written under its own name.
    #[test]
    fn every_ground_name_is_written_as_node_zero() {
        let libraries = LibraryCatalog::default();
        for (ground, node) in [
            ("0", "0"),
            ("GND", "0"),
            ("gnd", "0"),
            ("GND!", "0"),
            ("gnd!", "0"),
            ("GROUND", "0"),
            ("ground", "0"),
            ("VSS", "VSS"),
        ] {
            let mut schematic = Schematic::default();
            let source = Component::new(1, ComponentType::VoltageSource, Point::new(0, 0))
                .with_name_value("V1", "1");
            let load = Component::new(2, ComponentType::Resistor, Point::new(200, 0))
                .with_name_value("R1", "1k");
            let tie = Component::new(3, ComponentType::Resistor, Point::new(400, 0))
                .with_name_value("R2", "2k");
            let symbol = Component::new(4, ComponentType::Ground, Point::new(600, 0));
            let mut labels = Vec::new();
            for (component, nodes) in [
                (&source, ["in", ground]),
                (&load, ["in", ground]),
                (&tie, ["in", "gsym"]),
            ] {
                for ((_, point), node) in component.terminal_positions().into_iter().zip(nodes) {
                    labels.push(NetLabel::new(labels.len() as u64 + 10, point, node));
                }
            }
            labels.push(NetLabel::new(99, symbol.terminal_positions()[0].1, "gsym"));
            let document = schematic.document_mut_for_test();
            document.components = vec![source, load, tie, symbol];
            document.net_labels = labels;
            let mut buffers = HashMap::new();
            buffers.insert("user/top/schematic".to_owned(), schematic.clone());
            let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
            let hierarchical = generate_netlist_hierarchical(
                &schematic,
                &[],
                &hierarchy,
                &crate::netlist_gen::NetlistSourceData::fixture(),
            );

            for result in [generate_netlist(&schematic), hierarchical] {
                assert!(result.errors.is_empty(), "{ground}: {:?}", result.errors);
                let returned_to = |card: &str| {
                    result
                        .netlist
                        .lines()
                        .find(|line| line.split_whitespace().next() == Some(card))
                        .and_then(|line| line.split_whitespace().nth(2))
                };
                assert_eq!(
                    [returned_to("V1"), returned_to("R1"), returned_to("R2")],
                    [Some(node), Some(node), Some("0")],
                    "{ground}:\n{}",
                    result.netlist
                );
            }
        }
    }

    /// A supply symbol drawn inside a child cell is the design's rail: the
    /// deck declares it once with `.GLOBAL`, the cell's subcircuit reaches it
    /// without a port, and the top drives the same node.
    #[test]
    fn a_supply_symbol_in_a_child_cell_is_the_top_level_rail() {
        use rspice_design::schematic::net_label::SupplyGlyph;
        let mut libraries = LibraryCatalog::default();
        let mut library = Library::new("work");
        let mut cell = Cell::new("rail");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
        libraries.add_library(library);

        let supplied = |components: Vec<(Component, [&str; 2])>| {
            let mut schematic = Schematic::default();
            let mut labels = Vec::new();
            for (component, nodes) in &components {
                for ((_, point), node) in component.terminal_positions().into_iter().zip(nodes) {
                    let id = labels.len() as u64 + 10;
                    labels.push(if *node == "VDD" {
                        NetLabel::supply(id, point, *node, SupplyGlyph::Bar)
                    } else {
                        NetLabel::new(id, point, *node)
                    });
                }
            }
            let document = schematic.document_mut_for_test();
            document.components = components
                .into_iter()
                .map(|(component, _)| component)
                .collect();
            document.net_labels = labels;
            schematic
        };
        let child = supplied(vec![(
            Component::new(1, ComponentType::Resistor, Point::new(0, 0))
                .with_name_value("R1", "1k"),
            ["VDD", "0"],
        )]);
        let mut top = supplied(vec![
            (
                Component::new(1, ComponentType::VoltageSource, Point::new(0, 0))
                    .with_name_value("V1", "5"),
                ["VDD", "0"],
            ),
            (
                Component::new(2, ComponentType::Resistor, Point::new(200, 0))
                    .with_name_value("RL", "2k"),
                ["VDD", "0"],
            ),
        ]);
        let mut binding = LibraryCellInstance::new("work", "rail", "schematic");
        binding.bind_interface(&[]);
        top.document_mut_for_test().components.push(
            Component::new(9, ComponentType::CellInstance, Point::new(600, 0))
                .with_library_cell(binding)
                .with_name_value("X1", "rail"),
        );
        let mut buffers = HashMap::new();
        buffers.insert(CellViewRef::new("work", "rail", "schematic").key(), child);
        buffers.insert("user/top/schematic".to_owned(), top.clone());
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let result = generate_netlist_hierarchical(
            &top,
            &[],
            &hierarchy,
            &crate::netlist_gen::NetlistSourceData::fixture(),
        );

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let deck = &result.netlist;
        assert_eq!(deck.matches(".GLOBAL VDD!").count(), 1, "{deck}");
        let subckt = deck
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with(".subckt"))
            .unwrap_or_else(|| panic!("the child cell is a subcircuit:\n{deck}"));
        assert!(!subckt.contains("VDD"), "the rail is not a port: {subckt}");
        for card in ["V1", "RL", "R1"] {
            let line = deck
                .lines()
                .find(|line| line.split_whitespace().next() == Some(card))
                .unwrap_or_else(|| panic!("{card} is written:\n{deck}"));
            assert_eq!(line.split_whitespace().nth(1), Some("VDD!"), "{line}");
        }
    }
}
