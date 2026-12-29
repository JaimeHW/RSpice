//! Schematic hardcopy resolution over borrowed design content and captured selection.

use super::*;
use rspice_design::resolved_symbol::{
    ResolvedCellSymbol, ResolvedSymbolIssueKind, ResolvedSymbolPin, ResolvedSymbolSource,
};
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::label_side::LabelGround;
use rspice_design::schematic::off_sheet_references::{
    PartnerReference, off_sheet_partner_places, partner_places_text, placed_partner_references,
};
use rspice_design::schematic::sheet_values::SheetValues;
use rspice_design::schematic::{component_type::ComponentType, owned::Schematic};
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_design_model::design_management::{
    DesignSheet, DrawingSheetInheritance, DrawingSheetOwnerLogo, DrawingSheetTitleFieldId,
    SheetCatalog, SheetId, validate_project_drawing_sheet_title_field_values,
};
use rspice_vocabulary::product::ObjectRevision;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

/// Durable objects selected for publication. Wire handles name their parent
/// wire; junctions retain the editor's position-based selection contract.
pub struct SchematicHardcopySelection<'a> {
    pub components: &'a HashSet<u64>,
    pub wires: HashSet<u64>,
    pub junctions: Vec<Point>,
    pub buses: &'a HashSet<u64>,
    pub bus_taps: &'a HashSet<u64>,
    pub net_labels: &'a HashSet<u64>,
    pub design_notes: &'a HashSet<u64>,
    pub documentation_shapes: &'a HashSet<u64>,
    pub has_probes: bool,
}

impl<'a> SchematicHardcopySelection<'a> {
    /// Capture the durable selected objects for the requested publication scope.
    pub fn capture(
        selection: &'a rspice_design::schematic::selection::Selection,
        scope: &HardcopyScope,
    ) -> Option<Self> {
        matches!(scope, HardcopyScope::Selection).then(|| SchematicHardcopySelection {
            components: &selection.components,
            wires: selection
                .wires
                .iter()
                .copied()
                .chain(selection.wire_segments.iter().map(|handle| handle.wire_id))
                .chain(selection.wire_vertices.iter().map(|handle| handle.wire_id))
                .collect(),
            junctions: selection
                .junctions
                .iter()
                .map(|junction| junction.pos)
                .collect(),
            buses: &selection.buses,
            bus_taps: &selection.bus_taps,
            net_labels: &selection.net_labels,
            design_notes: &selection.design_notes,
            documentation_shapes: &selection.documentation_shapes,
            has_probes: !selection.probes.is_empty(),
        })
    }

    fn is_empty(&self) -> bool {
        self.components.is_empty()
            && self.wires.is_empty()
            && self.junctions.is_empty()
            && self.buses.is_empty()
            && self.bus_taps.is_empty()
            && self.net_labels.is_empty()
            && self.design_notes.is_empty()
            && self.documentation_shapes.is_empty()
            && !self.has_probes
    }
}

pub struct SchematicHardcopySource<'a> {
    pub identity: HardcopySourceIdentity,
    pub schematic: &'a Schematic,
    pub selection: Option<SchematicHardcopySelection<'a>>,
    pub expected_topology_version: u64,
    pub symbol_resolver: Option<&'a SymbolResolver<'a, Schematic>>,
    /// Optional governed multi-sheet partition. Absence means the legacy
    /// single-sheet document. When present, `sheet_id` must name an exact
    /// retained catalog sheet and only objects owned by that sheet resolve.
    pub sheet_catalog: Option<&'a SheetCatalog>,
    pub sheet_id: Option<SheetId>,
    /// Current project default used by the canvas for ungoverned documents
    /// and for governed sheets that follow the project default.
    pub project_default_drawing_sheet: Option<&'a SchematicSheetFormat>,
    /// Canonical project-owned values used by every sheet title block.
    pub project_title_block_field_values:
        Option<&'a std::collections::BTreeMap<DrawingSheetTitleFieldId, String>>,
    /// The project's logo, which every sheet's title block seats in the
    /// cell that names the legal owner.
    pub project_owner_logo: Option<&'a DrawingSheetOwnerLogo>,
    pub scope: HardcopyScope,
    /// What the canvas letters on a part that inherits its labels, frozen
    /// into the page.
    pub parameter_labels: SchematicParameterLabelVisibility,
    /// What a follower letters under its values, by instance id: the name
    /// of the stimulus it follows, or that the stimulus was deleted.
    pub stimulus_marks: std::collections::BTreeMap<u64, String>,
    /// The pages printed before the first of this drawing, which its
    /// connectors count when they letter the page their partners stand on.
    pub pages_before: u32,
    /// The values a run solved for this sheet of the drawing.
    pub solved_values: Option<SheetValues>,
}

pub struct SchematicSheetSetHardcopySource<'a> {
    pub identity: HardcopySourceIdentity,
    pub schematic: &'a Schematic,
    pub expected_topology_version: u64,
    pub symbol_resolver: Option<&'a SymbolResolver<'a, Schematic>>,
    pub sheet_catalog: &'a SheetCatalog,
    pub project_default_drawing_sheet: &'a SchematicSheetFormat,
    pub project_title_block_field_values:
        &'a std::collections::BTreeMap<DrawingSheetTitleFieldId, String>,
    pub project_owner_logo: Option<&'a DrawingSheetOwnerLogo>,
    /// What the canvas letters on a part that inherits its labels, frozen
    /// into every page.
    pub parameter_labels: SchematicParameterLabelVisibility,
    /// What a follower letters under its values; see
    /// [`SchematicHardcopySource::stimulus_marks`].
    pub stimulus_marks: std::collections::BTreeMap<u64, String>,
    /// See [`SchematicHardcopySource::pages_before`].
    pub pages_before: u32,
    /// The values a run solved, sheet by sheet.
    pub solved_values: Vec<SheetValues>,
}

/// Resolve every governed schematic sheet in exact catalog order. Each sheet
/// is filtered independently before its authority is pinned into the
/// aggregate, so an assignment can never leak into a neighboring page.
pub fn resolve_all_schematic_sheets(
    source: SchematicSheetSetHardcopySource<'_>,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    validate_project_default_drawing_sheet(source.project_default_drawing_sheet)?;
    validate_project_drawing_sheet_title_field_values(source.project_title_block_field_values)
        .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
    source
        .sheet_catalog
        .validate()
        .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
    if source.sheet_catalog.sheets().is_empty() {
        return Err(HardcopySourceError::InvalidSourceSet(
            "all-sheets scope requires at least one governed sheet".to_owned(),
        ));
    }
    if source.schematic.topology_version() != source.expected_topology_version {
        return Err(HardcopySourceError::StaleSchematic {
            expected: source.expected_topology_version,
            actual: source.schematic.topology_version(),
        });
    }

    let aggregate_source_key = source.identity.source_key.clone();
    let mut resolved_sheets = Vec::with_capacity(source.sheet_catalog.sheets().len());
    for sheet in source.sheet_catalog.sheets() {
        let sheet_identity = schematic_sheet_identity(&source.identity, sheet)?;
        // Resolve empty sheets through the same governed path as populated
        // sheets. Besides eliminating a duplicate resolver, this preserves
        // catalog-aware automatic title values such as "3 / 3" and the
        // effective inherited project format on a deliberately blank page.
        resolved_sheets.push(resolve_schematic_source(SchematicHardcopySource {
            identity: sheet_identity,
            schematic: source.schematic,
            selection: None,
            expected_topology_version: source.expected_topology_version,
            symbol_resolver: source.symbol_resolver,
            sheet_catalog: Some(source.sheet_catalog),
            sheet_id: Some(sheet.id()),
            parameter_labels: source.parameter_labels,
            stimulus_marks: source.stimulus_marks.clone(),
            pages_before: source.pages_before,
            solved_values: source
                .solved_values
                .iter()
                .find(|values| values.sheet == Some(sheet.id()))
                .cloned(),
            project_default_drawing_sheet: Some(source.project_default_drawing_sheet),
            project_title_block_field_values: Some(source.project_title_block_field_values),
            project_owner_logo: source.project_owner_logo,
            scope: HardcopyScope::CurrentSheet,
        })?);
    }

    let members = resolved_sheets
        .iter()
        .map(source_set_member_from_resolved)
        .collect::<Result<Vec<_>, _>>()?;
    let mut set_identity_material = b"rspice-hardcopy-all-schematic-sheets-v1:".to_vec();
    set_identity_material.extend_from_slice(source.identity.document_id.as_uuid().as_bytes());
    let source_set = HardcopySourceSet::try_new(
        HardcopyDocumentId::try_from_uuid(Uuid::new_v5(
            &source.identity.document_id.as_uuid(),
            &set_identity_material,
        ))
        .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        ObjectRevision::new(source.sheet_catalog.revision())
            .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        compact_display(
            &format!("{} · All sheets", source.identity.display_name),
            "All schematic sheets",
        ),
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::AllSheetsOrPanes,
        members,
    )?;
    let mut resolved_sheets = resolved_sheets.into_iter();
    let mut resolved = resolve_hardcopy_source_set_with(&source_set, |expected| {
        let actual = resolved_sheets.next().ok_or_else(|| {
            HardcopySourceError::SourceNotRetained(expected.source_key().to_owned())
        })?;
        if actual.source_key() != expected.source_key() {
            return Err(HardcopySourceError::StaleSourceSetMember {
                source_key: expected.source_key().to_owned(),
            });
        }
        Ok(actual)
    })?;
    // `AllSheetsOrPanes` is a transient scope of the owning design
    // descriptor, not a separately persisted named set.
    resolved = resolved.with_source_key(aggregate_source_key)?;
    Ok(resolved)
}

pub fn resolve_schematic_source(
    source: SchematicHardcopySource<'_>,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    if let Some(project_default) = source.project_default_drawing_sheet {
        validate_project_default_drawing_sheet(project_default)?;
    }
    if let Some(project_values) = source.project_title_block_field_values {
        validate_project_drawing_sheet_title_field_values(project_values)
            .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
    }
    if source.schematic.topology_version() != source.expected_topology_version {
        return Err(HardcopySourceError::StaleSchematic {
            expected: source.expected_topology_version,
            actual: source.schematic.topology_version(),
        });
    }
    if !matches!(
        &source.scope,
        HardcopyScope::Selection | HardcopyScope::CurrentSheet | HardcopyScope::ActiveDocument
    ) {
        return Err(HardcopySourceError::UnsupportedScope(source.scope));
    }
    let selection_only = matches!(&source.scope, HardcopyScope::Selection);
    let selection = source.selection.as_ref().filter(|_| selection_only);
    if selection_only && selection.is_none_or(SchematicHardcopySelection::is_empty) {
        return Err(HardcopySourceError::EmptySelection);
    }
    if selection.is_some_and(|selection| selection.has_probes) {
        return Err(HardcopySourceError::ProbeSelectionUnsupported);
    }
    // Every sheet of a cell view shares one coordinate space, so the catalog
    // decides which objects a page may draw. A selection keeps the cell
    // view's identity but is held to the sheet in view, and prints without
    // that sheet's frame.
    let sheet_partition = match (source.sheet_catalog, source.sheet_id, &source.scope) {
        (Some(catalog), Some(sheet_id), HardcopyScope::CurrentSheet) => {
            catalog
                .validate()
                .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
            if catalog.find(sheet_id).is_none() {
                return Err(HardcopySourceError::InvalidSheetPartition(format!(
                    "sheet {sheet_id} is not retained in the supplied catalog"
                )));
            }
            Some((catalog, sheet_id))
        }
        (Some(catalog), None, HardcopyScope::Selection) => {
            catalog
                .validate()
                .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
            catalog
                .active_sheet_id()
                .map(|sheet_id| (catalog, sheet_id))
        }
        (None, None, _) => None,
        _ => {
            return Err(HardcopySourceError::InvalidSheetPartition(
                "a sheet identity needs its catalog and names only a current sheet; a catalog \
                 alone partitions only a selection"
                    .to_owned(),
            ));
        }
    };
    let governed_sheet =
        sheet_partition.filter(|_| matches!(source.scope, HardcopyScope::CurrentSheet));
    let object_is_in_scope = |object_id: u64| {
        sheet_partition.is_none_or(|(catalog, sheet_id)| {
            // The canvas's existing governed-sheet contract assigns legacy
            // unassigned objects to the active sheet. Reusing it here makes
            // every object publish on exactly one sheet without leakage.
            catalog
                .sheet_for_object(object_id)
                .or(catalog.active_sheet_id())
                == Some(sheet_id)
        })
    };

    let drawing_sheet = governed_sheet
        .and_then(|(catalog, sheet_id)| catalog.find(sheet_id))
        .map(|sheet| {
            source.project_default_drawing_sheet.map_or_else(
                || sheet.page_format().clone(),
                |project_default| {
                    effective_governed_sheet_format(sheet.page_format(), project_default)
                },
            )
        })
        .or_else(|| {
            matches!(
                source.scope,
                HardcopyScope::CurrentSheet | HardcopyScope::ActiveDocument
            )
            .then(|| source.project_default_drawing_sheet.cloned())
            .flatten()
        });
    let mut semantic = SemanticSchematic {
        view_path: governed_sheet.map_or_else(
            || source.identity.source_key.clone(),
            |(_, sheet_id)| format!("{}:sheet:{sheet_id}", source.identity.source_key),
        ),
        drawing_sheet_title_values: drawing_sheet.as_ref().map_or_else(BTreeMap::new, |format| {
            drawing_sheet_title_values(
                &source.identity,
                format,
                governed_sheet,
                source.project_title_block_field_values,
            )
        }),
        drawing_sheet_owner_logo: drawing_sheet
            .as_ref()
            .and(source.project_owner_logo)
            .cloned(),
        off_sheet_references: BTreeMap::new(),
        drawing_sheet,
        grid_pitch_units: source.schematic.document().grid_size.max(1),
        components: Vec::new(),
        wires: Vec::new(),
        buses: Vec::new(),
        bus_taps: Vec::new(),
        junctions: Vec::new(),
        net_labels: Vec::new(),
        design_notes: Vec::new(),
        documentation_shapes: Vec::new(),
        open_terminals: Vec::new(),
        no_connect_terminals: Vec::new(),
        parameter_labels: source.parameter_labels,
        solved_values: None,
    };
    // A governed sheet letters where each of its off-sheet connectors'
    // partners stand on the other sheets, as the canvas does, from the zones
    // of the format each of those sheets prints on.
    if let Some((catalog, sheet_id)) = governed_sheet {
        let mut formats: HashMap<SheetId, Option<SchematicSheetFormat>> = HashMap::new();
        let places = off_sheet_partner_places(
            &source.schematic.document().net_labels,
            catalog,
            sheet_id,
            |sheet, point| {
                formats
                    .entry(sheet)
                    .or_insert_with(|| {
                        catalog.find(sheet).map(|sheet| {
                            source.project_default_drawing_sheet.map_or_else(
                                || sheet.page_format().clone(),
                                |project_default| {
                                    effective_governed_sheet_format(
                                        sheet.page_format(),
                                        project_default,
                                    )
                                },
                            )
                        })
                    })
                    .as_ref()
                    .and_then(|format| zone_on_sheet(format, point))
            },
        );
        if !places.is_empty() {
            let references = places.into_iter().map(|(connector, mut places)| {
                for place in &mut places {
                    place.page = place.page.saturating_add(source.pages_before);
                }
                (connector, partner_places_text(&places))
            });
            semantic.off_sheet_references =
                sheet_partner_references(&source, references.collect(), &object_is_in_scope);
        }
    }
    let open_terminals = sheet_open_terminals(&source, &object_is_in_scope);
    for component in &source.schematic.document().components {
        if !object_is_in_scope(component.id) {
            continue;
        }
        if selection_only
            && !selection
                .expect("validated selection")
                .components
                .contains(&component.id)
        {
            continue;
        }
        let (resolved_symbol, symbol_source) =
            resolve_component_symbol(component, source.symbol_resolver)?;
        semantic.open_terminals.extend(
            open_terminals
                .iter()
                .filter(|(id, _)| *id == component.id)
                .map(|(_, terminal)| *terminal),
        );
        if component.has_no_connects() {
            let resolved = component.library_cell.as_ref().and_then(|binding| {
                source
                    .symbol_resolver
                    .and_then(|resolver| resolver.resolve_binding(binding))
            });
            semantic
                .no_connect_terminals
                .extend(component.no_connect_terminals(resolved.as_ref()));
        }
        semantic.components.push(SemanticComponent {
            component: component.clone(),
            resolved_symbol,
            symbol_source,
            stimulus: source.stimulus_marks.get(&component.id).cloned(),
        });
    }
    let selected_wire_ids = selection.map(|selection| &selection.wires);
    semantic.wires.extend(
        source
            .schematic
            .document()
            .wires
            .iter()
            .filter(|wire| {
                object_is_in_scope(wire.id)
                    && selected_wire_ids
                        .as_ref()
                        .is_none_or(|selected| selected.contains(&wire.id))
            })
            .cloned(),
    );
    semantic.buses.extend(
        source
            .schematic
            .document()
            .buses
            .iter()
            .filter(|bus| {
                object_is_in_scope(bus.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .buses
                            .contains(&bus.id))
            })
            .cloned(),
    );
    semantic.bus_taps.extend(
        source
            .schematic
            .document()
            .bus_taps
            .iter()
            .filter(|tap| {
                object_is_in_scope(tap.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .bus_taps
                            .contains(&tap.id))
            })
            .cloned(),
    );
    semantic.junctions.extend(
        source
            .schematic
            .document()
            .junctions
            .iter()
            .filter(|junction| {
                object_is_in_scope(junction.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .junctions
                            .contains(&junction.pos))
            })
            .copied(),
    );
    semantic.net_labels.extend(
        source
            .schematic
            .document()
            .net_labels
            .iter()
            .filter(|label| {
                object_is_in_scope(label.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .net_labels
                            .contains(&label.id))
            })
            .cloned(),
    );
    semantic.design_notes.extend(
        source
            .schematic
            .document()
            .design_notes
            .iter()
            .filter(|note| {
                object_is_in_scope(note.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .design_notes
                            .contains(&note.id))
            })
            .cloned(),
    );
    semantic.documentation_shapes.extend(
        source
            .schematic
            .document()
            .documentation_shapes
            .iter()
            .filter(|shape| {
                object_is_in_scope(shape.id)
                    && (!selection_only
                        || selection
                            .expect("validated selection")
                            .documentation_shapes
                            .contains(&shape.id))
            })
            .cloned(),
    );
    if let Some(solved) = source.solved_values {
        semantic.solved_values = printed_values(solved, &semantic, selection_only);
    }
    let content_empty = semantic_is_empty(&semantic);
    if content_empty && (selection_only || semantic.drawing_sheet.is_none()) {
        return Err(HardcopySourceError::EmptyContent);
    }

    let bounds = if content_empty {
        authored_sheet_bounds(
            semantic
                .drawing_sheet
                .as_ref()
                .expect("empty authored sheet was validated above"),
        )?
    } else {
        let content_bounds = drawn_bounds(&semantic)?;
        semantic
            .drawing_sheet
            .as_ref()
            .map_or(Ok(content_bounds), |format| {
                authored_sheet_bounds(format)
                    .map(|sheet_bounds| union_bounds(content_bounds, sheet_bounds))
            })?
    };
    let digest = canonical_digest(b"rspice-hardcopy-schematic-v1", &semantic)?;
    resolve_semantic_source(
        source.identity,
        digest,
        HardcopyDocumentKind::SchematicOrSymbol,
        source.scope,
        HardcopySemanticDocument::Schematic(Box::new(semantic)),
        bounds,
    )
}

/// The values of `solved` that belong to what `page` draws, or none. Those of
/// a net with neither wire nor label stand on the page of its whole sheet.
fn printed_values(
    mut solved: SheetValues,
    page: &SemanticSchematic,
    selection_only: bool,
) -> Option<SheetValues> {
    let drawn: HashSet<u64> = page
        .components
        .iter()
        .map(|part| part.component.id)
        .chain(page.wires.iter().map(|wire| wire.id))
        .chain(page.net_labels.iter().map(|label| label.id))
        .collect();
    solved.values.retain_mut(|value| {
        let of = std::mem::take(&mut value.of);
        (of.is_empty() && !selection_only) || of.iter().any(|id| drawn.contains(id))
    });
    (!solved.values.is_empty()).then_some(solved)
}

/// The terminals on the printed sheet that nothing meets, by the judgement
/// the canvas marks them with: the sheet's own objects, each instance's pins
/// resolved through the symbols it draws, and a net name never deciding
/// whether anything meets a pin.
fn sheet_open_terminals(
    source: &SchematicHardcopySource<'_>,
    object_is_in_scope: &impl Fn(u64) -> bool,
) -> Vec<(u64, Point)> {
    use rspice_design::schematic::document::SchematicDocument;
    let document = source.schematic.document();
    fn kept<T: Clone>(objects: &[T], id: impl Fn(&T) -> u64, keep: impl Fn(u64) -> bool) -> Vec<T> {
        objects
            .iter()
            .filter(|object| keep(id(object)))
            .cloned()
            .collect()
    }
    let sheet = SchematicDocument {
        components: kept(&document.components, |object| object.id, object_is_in_scope),
        wires: kept(&document.wires, |object| object.id, object_is_in_scope),
        buses: kept(&document.buses, |object| object.id, object_is_in_scope),
        bus_taps: kept(&document.bus_taps, |object| object.id, object_is_in_scope),
        net_labels: kept(&document.net_labels, |object| object.id, object_is_in_scope),
        junctions: kept(&document.junctions, |object| object.id, object_is_in_scope),
        grid_size: document.grid_size,
        document_policy: document.document_policy,
        ..Default::default()
    };
    rspice_design::connectivity::open_terminals(
        &sheet,
        |binding| {
            source
                .symbol_resolver
                .and_then(|resolver| resolver.resolve_binding(binding))
        },
        |_| None,
    )
}

/// Where each connector of the printed sheet letters its reference: judged
/// against all the sheet draws, with each part's symbol resolved as the
/// canvas resolves it.
fn sheet_partner_references(
    source: &SchematicHardcopySource<'_>,
    references: HashMap<u64, String>,
    object_is_in_scope: &impl Fn(u64) -> bool,
) -> BTreeMap<u64, PartnerReference> {
    let document = source.schematic.document();
    let symbols = (document.components.iter())
        .filter(|part| object_is_in_scope(part.id))
        .filter_map(|part| {
            let resolver = source.symbol_resolver?;
            let symbol = resolver.resolve_binding(part.library_cell.as_ref()?)?;
            Some((part.id, symbol))
        })
        .collect::<HashMap<_, _>>();
    placed_partner_references(
        LabelGround::of(document, &|id| !object_is_in_scope(id)),
        references,
        |part| symbols.get(&part.id),
    )
    .into_iter()
    .collect()
}

/// The zone `point`, in world units, stands in on a sheet printed on
/// `format`, such as `B3`; `None` where the format draws no zones or the
/// point is outside its frame.
fn zone_on_sheet(format: &SchematicSheetFormat, point: Point) -> Option<String> {
    let geometry = format.geometry().ok()?;
    format.zone_layout(&geometry)?.reference_at(
        (i64::from(point.x) - SCHEMATIC_SHEET_ORIGIN_X_UNITS) * SCHEMATIC_UNIT_UM,
        (i64::from(point.y) - SCHEMATIC_SHEET_ORIGIN_Y_UNITS) * SCHEMATIC_UNIT_UM,
    )
}

fn effective_governed_sheet_format(
    sheet_format: &SchematicSheetFormat,
    project_default: &SchematicSheetFormat,
) -> SchematicSheetFormat {
    match sheet_format.inheritance {
        DrawingSheetInheritance::ProjectDefault => {
            project_default.with_target_sheet_title_fields(sheet_format)
        }
        DrawingSheetInheritance::Explicit | DrawingSheetInheritance::UserDefault => {
            sheet_format.clone()
        }
    }
}

fn validate_project_default_drawing_sheet(
    format: &SchematicSheetFormat,
) -> Result<(), HardcopySourceError> {
    format
        .validate()
        .map_err(|error| HardcopySourceError::InvalidSheetPartition(error.to_string()))?;
    if format.inheritance != DrawingSheetInheritance::ProjectDefault {
        return Err(HardcopySourceError::InvalidSheetPartition(
            "project drawing-sheet default has non-default inheritance".to_owned(),
        ));
    }
    Ok(())
}

pub fn schematic_sheet_identity(
    base: &HardcopySourceIdentity,
    sheet: &DesignSheet,
) -> Result<HardcopySourceIdentity, HardcopySourceError> {
    let mut identity_material = b"rspice-hardcopy-schematic-sheet-v1:".to_vec();
    identity_material.extend_from_slice(sheet.id().as_uuid().as_bytes());
    let mut identity = HardcopySourceIdentity::try_new(
        format!("{}:sheet:{}", base.source_key, sheet.id()),
        HardcopyDocumentId::try_from_uuid(Uuid::new_v5(
            &base.document_id.as_uuid(),
            &identity_material,
        ))
        .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        ObjectRevision::new(sheet.revision())
            .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        compact_display(
            &format!("{} · {}", base.display_name, sheet.name()),
            "Schematic sheet",
        ),
    )?;
    identity.publication.clone_from(&base.publication);
    Ok(identity)
}

fn resolve_component_symbol(
    component: &Component,
    resolver: Option<&SymbolResolver<'_, Schematic>>,
) -> Result<(Option<SymbolDocument>, Option<SemanticSymbolSource>), HardcopySourceError> {
    if let Some(symbol) = component.source_symbol() {
        return Ok((
            Some(printable_symbol(symbol)),
            Some(SemanticSymbolSource::Authored),
        ));
    }
    if component.kind != ComponentType::CellInstance {
        return Ok((None, None));
    }
    let binding = component.library_cell.as_ref().ok_or_else(|| {
        HardcopySourceError::UnresolvedCellSymbol {
            component_id: component.id,
            reason: "cell instance has no library/cell/view binding".to_owned(),
        }
    })?;
    if binding.is_executable_builtin() {
        // Compiled catalog devices are not authored project masters. Preserve
        // the instance for deterministic catalog/fallback rendering.
        return Ok((None, None));
    }
    let resolver = resolver.ok_or_else(|| HardcopySourceError::UnresolvedCellSymbol {
        component_id: component.id,
        reason: "no symbol resolver was supplied for the active project snapshot".to_owned(),
    })?;
    let resolved = resolver.resolve_binding(binding).ok_or_else(|| {
        HardcopySourceError::UnresolvedCellSymbol {
            component_id: component.id,
            reason: format!(
                "no authored or generated symbol is retained for {}/{}",
                binding.library, binding.cell
            ),
        }
    })?;
    if resolved
        .issues()
        .iter()
        .any(|issue| issue.kind == ResolvedSymbolIssueKind::InvalidMetadata)
    {
        return Err(HardcopySourceError::InvalidAuthoredSymbol(component.id));
    }
    let source = match resolved.source() {
        ResolvedSymbolSource::Authored => SemanticSymbolSource::Authored,
        ResolvedSymbolSource::Generated => SemanticSymbolSource::Generated,
    };
    Ok((Some(printable_symbol(&resolved)), Some(source)))
}

/// The reconciled pin contract, not orphan metadata, is what the schematic
/// renderer exposes. Freeze exactly that connectable set.
fn printable_symbol(resolved: &ResolvedCellSymbol) -> SymbolDocument {
    let mut printable_document = resolved.document().clone();
    printable_document.pins = resolved
        .connectable_pins()
        .map(ResolvedSymbolPin::to_symbol_pin)
        .collect();
    printable_document
}

#[cfg(test)]
mod tests;
