//! Materialization and atomic view/library publication of model-bound definitions.

use super::*;

pub fn materialize_symbol_document(definition: &ModelBoundSymbolDefinition) -> SymbolDocument {
    /// Each templated pin's lead, from its terminal to the body edge.
    const LEAD: i32 = crate::symbol::SYMBOL_PIN_LENGTH;
    if definition.imported_graphic.is_none()
        && let Some(drawn) =
            amplifier_document(definition).or_else(|| transistor_document(definition))
    {
        return drawn;
    }
    let half_width = 40;
    let half_height = 40.max(((definition.pins.len() as i32 + 1) / 2) * 10);
    // Any other template, and an amplifier's whose pins are not an
    // amplifier's, is a block.
    let body = if let Some(imported) = &definition.imported_graphic {
        imported.shapes.clone()
    } else {
        vec![SymbolShape::Rectangle {
            min: Point::new(-half_width, -half_height),
            max: Point::new(half_width, half_height),
            style: Default::default(),
        }]
    };
    if let Some(imported) = &definition.imported_graphic
        && !imported.pin_anchors.is_empty()
    {
        let pins = if definition.pins.is_empty() {
            imported
                .pin_anchors
                .iter()
                .map(|anchor| {
                    SymbolPin::new(&anchor.name, PortDirection::InOut, Some(anchor.position))
                })
                .collect()
        } else {
            let mut ordered = definition.pins.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|pin| pin.order);
            ordered
                .into_iter()
                .zip(&imported.pin_anchors)
                .map(|(pin, anchor)| {
                    SymbolPin::new(&pin.name, pin.direction, Some(anchor.position))
                        .with_contract(pin.electrical_type, pin.side)
                })
                .collect()
        };
        // The imported drawing draws its own leads: each pin is the bare
        // connection point the drawing marks.
        let mut document = SymbolDocument {
            pins,
            body,
            origin: Point::origin(),
            name_anchor: Point::new(-half_width, -half_height - 30),
            value_anchor: Point::new(-half_width, half_height + 30),
            pin_name_size: None,
            waivers: crate::drc::DrcWaivers::default(),
            name_hidden: false,
            value_hidden: false,
            model_anchor: None,
        };
        document.settle_drawn_pins();
        return document;
    }
    let mut side_counts = HashMap::<SymbolPinSide, usize>::new();
    for pin in &definition.pins {
        *side_counts.entry(pin.side).or_default() += 1;
    }
    let mut side_indexes = HashMap::<SymbolPinSide, usize>::new();
    let mut ordered = definition.pins.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|pin| pin.order);
    let pins = ordered
        .into_iter()
        .map(|pin| {
            let index = side_indexes.entry(pin.side).or_default();
            let count = side_counts[&pin.side];
            let centered = (*index as i32 * 2 + 1 - count as i32) * 10;
            *index += 1;
            let position = match pin.side {
                SymbolPinSide::Left => Point::new(-half_width - LEAD, centered),
                SymbolPinSide::Right => Point::new(half_width + LEAD, centered),
                SymbolPinSide::Top => Point::new(centered, -half_height - LEAD),
                SymbolPinSide::Bottom => Point::new(centered, half_height + LEAD),
            };
            SymbolPin::new(&pin.name, pin.direction, Some(position))
                .with_contract(pin.electrical_type, pin.side)
                .with_length(LEAD)
        })
        .collect();
    SymbolDocument {
        pins,
        body,
        origin: Point::origin(),
        name_anchor: Point::new(-half_width, -half_height - 30),
        value_anchor: Point::new(-half_width, half_height + 30),
        pin_name_size: None,
        waivers: crate::drc::DrcWaivers::default(),
        name_hidden: false,
        value_hidden: false,
        model_anchor: None,
    }
}

/// An amplifier template's symbol: the triangle every generated amplifier
/// draws, its pins where their roles put them, each typed as the definition
/// states. `None` unless every pin's role is known and they are an
/// amplifier's.
fn amplifier_document(definition: &ModelBoundSymbolDefinition) -> Option<SymbolDocument> {
    if definition.graphic_template != SymbolGraphicTemplate::OperationalAmplifier5Pin {
        return None;
    }
    let mut pins = definition.pins.iter().collect::<Vec<_>>();
    pins.sort_by_key(|pin| pin.order);
    let roles = pins
        .iter()
        .map(|pin| pin.role)
        .collect::<Option<Vec<_>>>()?;
    if !crate::symbol_generation::is_amplifier_pin_set(&roles) {
        return None;
    }
    let ports = pins.iter().map(|pin| pin.port_spec()).collect::<Vec<_>>();
    let mut document = SymbolDocument::generated_from_interface(&ports, &roles);
    for pin in pins {
        if let Some(drawn) = document.pin_mut(&pin.name) {
            drawn.electrical_type = Some(pin.electrical_type);
        }
    }
    Some(document)
}

/// A MOSFET template's symbol: the four-terminal MOSFET of the template's
/// channel, each pin where its role puts it and typed as the definition
/// states. `None` unless every pin's role is known and they are a
/// transistor's drain, gate, source and bulk.
fn transistor_document(definition: &ModelBoundSymbolDefinition) -> Option<SymbolDocument> {
    let channel = match definition.graphic_template {
        SymbolGraphicTemplate::NChannelMosfet => crate::symbol_generation::Channel::N,
        SymbolGraphicTemplate::PChannelMosfet => crate::symbol_generation::Channel::P,
        _ => return None,
    };
    let mut pins = definition.pins.iter().collect::<Vec<_>>();
    pins.sort_by_key(|pin| pin.order);
    let roles = pins
        .iter()
        .map(|pin| pin.role)
        .collect::<Option<Vec<_>>>()?;
    let ports = pins.iter().map(|pin| pin.port_spec()).collect::<Vec<_>>();
    let generated = crate::symbol_generation::generate_transistor(&ports, &roles, channel)?;
    let mut document = SymbolDocument::from_generated(generated);
    for pin in pins {
        if let Some(drawn) = document.pin_mut(&pin.name) {
            drawn.electrical_type = Some(pin.electrical_type);
        }
    }
    Some(document)
}

fn project_definition_metadata(
    definition: &ModelBoundSymbolDefinition,
    metadata: &mut HashMap<String, String>,
) -> Result<(), SymbolDefinitionError> {
    metadata.insert(
        MODEL_BOUND_SYMBOL_METADATA_KEY.to_owned(),
        serde_json::to_string(definition)
            .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
    );
    let mut pins = definition.pins.iter().collect::<Vec<_>>();
    pins.sort_by_key(|pin| pin.order);
    let names = pins.iter().map(|pin| pin.name.clone()).collect::<Vec<_>>();
    let encoded_ports = serde_json::to_string(&names)
        .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?;
    metadata.insert("netlist.ports".to_owned(), encoded_ports.clone());
    metadata.insert("netlist.terminals".to_owned(), encoded_ports);
    metadata.insert(
        "netlist.template".to_owned(),
        definition.netlist.template.clone(),
    );
    metadata.insert(
        "reference.prefix".to_owned(),
        definition.netlist.device_prefix.clone(),
    );
    metadata.insert(
        "netlist.parameter_order".to_owned(),
        serde_json::to_string(&definition.netlist.parameter_order)
            .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
    );
    metadata.insert(
        "model.family".to_owned(),
        definition
            .netlist
            .model
            .as_ref()
            .map(|model| model.model.clone())
            .unwrap_or_else(|| "unbound".to_owned()),
    );
    if let Some(model) = &definition.netlist.model {
        if let Some(source_path) = &model.source_path {
            metadata.insert("netlist.source_path".to_owned(), source_path.clone());
        }
        metadata.insert(
            "netlist.implementation_view".to_owned(),
            model.implementation_view.view_name().to_owned(),
        );
        if let Some(module_name) = &model.module_name {
            metadata.insert("veriloga.module".to_owned(), module_name.clone());
        }
    } else {
        metadata.remove("netlist.source_path");
        metadata.remove("netlist.implementation_view");
        metadata.remove("veriloga.module");
    }
    #[derive(Serialize)]
    struct PlacementParameter<'a> {
        name: &'a str,
        aliases: &'a [String],
        required: bool,
        default: String,
    }
    let parameters = definition
        .parameter_form
        .fields()
        .filter(|field| field.inheritance.emitted_by_rspice())
        .map(|field| PlacementParameter {
            name: &field.key,
            aliases: &field.aliases,
            required: field.required,
            default: field.default.display_string(),
        })
        .collect::<Vec<_>>();
    metadata.insert(
        "cdf.parameter_contract".to_owned(),
        serde_json::to_string(&parameters)
            .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
    );
    metadata.insert(
        "cdf.parameter_inheritance".to_owned(),
        serde_json::to_string(
            &definition
                .parameter_form
                .fields()
                .map(|field| (field.key.clone(), field.inheritance))
                .collect::<BTreeMap<_, _>>(),
        )
        .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
    );
    metadata.insert(
        "netlist.cell_defaults".to_owned(),
        serde_json::to_string(
            &definition
                .parameter_form
                .fields()
                .filter(|field| field.inheritance == ParameterInheritance::CellDefault)
                .map(|field| (field.key.clone(), field.default.display_string()))
                .collect::<BTreeMap<_, _>>(),
        )
        .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
    );
    if let Some(imported) = &definition.imported_graphic {
        metadata.insert(
            SYMBOL_IMPORT_SOURCE_METADATA_KEY.to_owned(),
            serde_json::to_string(imported)
                .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?,
        );
    } else {
        metadata.remove(SYMBOL_IMPORT_SOURCE_METADATA_KEY);
    }
    Ok(())
}

/// The binding id a model-bound symbol made in `project` for
/// `library`/`cell` carries: the same cell of the same project always gets
/// the same one, and a copy under another name gets its own.
pub fn model_bound_binding_id(
    project: impl std::fmt::Display,
    library: &str,
    cell: &str,
) -> String {
    let material = format!("rspice:model-bound-symbol:{project}:{library}/{cell}");
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, material.as_bytes()).to_string()
}

/// Point the model-bound symbol stored on `cell` and on each of its views
/// at `library` and the cell's own name, so a renamed or copied cell keeps
/// its parameter form. `binding_id` replaces the binding, for a copy, which
/// is a symbol of its own; a rename keeps it. A definition that does not
/// decode is left as it is: it was already unusable, and renaming must not
/// fail over it.
pub fn restamp_model_bound_identity(cell: &mut Cell, library: &str, binding_id: Option<&str>) {
    let name = cell.name.clone();
    restamp_identity_in(&mut cell.metadata, &name, library, &name, binding_id);
    for view in cell.views.values_mut() {
        let source = format!("{name}/{}", view.name);
        restamp_identity_in(&mut view.metadata, &source, library, &name, binding_id);
    }
}

fn restamp_identity_in(
    metadata: &mut HashMap<String, String>,
    source: &str,
    library: &str,
    cell: &str,
    binding_id: Option<&str>,
) {
    let Some(encoded) = metadata.get(MODEL_BOUND_SYMBOL_METADATA_KEY) else {
        return;
    };
    let Ok(mut definition) =
        ModelBoundSymbolDefinition::from_json_bytes(encoded.as_bytes(), source)
    else {
        return;
    };
    let identity = &mut definition.identity;
    if identity.library == library
        && identity.cell == cell
        && binding_id.is_none_or(|binding_id| identity.binding_id == binding_id)
    {
        return;
    }
    identity.library = library.to_owned();
    identity.cell = cell.to_owned();
    if let Some(binding_id) = binding_id {
        identity.binding_id = binding_id.to_owned();
    }
    if let Ok(encoded) = serde_json::to_string(&definition) {
        metadata.insert(MODEL_BOUND_SYMBOL_METADATA_KEY.to_owned(), encoded);
    }
}

fn definition_from_cell(
    cell: &Cell,
) -> Result<Option<ModelBoundSymbolDefinition>, SymbolDefinitionError> {
    let Some(encoded) = cell.metadata.get(MODEL_BOUND_SYMBOL_METADATA_KEY) else {
        return Ok(None);
    };
    ModelBoundSymbolDefinition::from_json_bytes(encoded.as_bytes(), &cell.name).map(Some)
}

pub(super) fn serialize_cell(cell: &Cell) -> Result<String, SymbolDefinitionError> {
    serde_json::to_string(cell)
        .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))
}

pub fn load_model_bound_symbol(
    view: &View,
) -> Result<Option<ModelBoundSymbolDefinition>, SymbolDefinitionError> {
    let Some(encoded) = view.metadata.get(MODEL_BOUND_SYMBOL_METADATA_KEY) else {
        return Ok(None);
    };

    // Counted below the guard on purpose: a legacy symbol carrying no typed
    // contract costs one map lookup, which is not what the counter watches.
    #[cfg(any(test, feature = "symbol-test-observation"))]
    crate::symbol::SYMBOL_VIEW_PARSES.with(|count| count.set(count.get() + 1));

    ModelBoundSymbolDefinition::from_json_bytes(encoded.as_bytes(), &view.name).map(Some)
}

/// The model file the symbol `binding` places was made from, by the name the
/// project lists it under, or why the symbol cannot be read. `None` for a
/// cell whose symbol was made from none.
pub fn symbol_model_library(
    libraries: &crate::library::LibraryCatalog,
    binding: &crate::schematic::component::LibraryCellInstance,
) -> Result<Option<String>, SymbolDefinitionError> {
    let Some(cell) = libraries
        .get_library(&binding.library)
        .and_then(|library| library.get_cell(&binding.cell))
    else {
        return Ok(None);
    };
    let preferred = cell.get_view(&binding.view).into_iter();
    let remaining = cell
        .views_sorted()
        .into_iter()
        .filter(|candidate| !candidate.name.eq_ignore_ascii_case(&binding.view));
    for candidate in preferred.chain(remaining) {
        if let Some(definition) = load_model_bound_symbol(candidate)? {
            return Ok(definition.netlist.model.map(|model| model.library));
        }
    }
    Ok(None)
}

/// Store `definition` on `view`, drawing the symbol its contract describes.
///
/// A drawing the view already holds is its author's and is kept when the
/// revision changes nothing the drawing is made from (the pins, the graphic
/// template, the imported graphic): a new parameter form is not a reason to
/// throw away the artwork and pin placement drawn since the symbol was made.
pub fn store_model_bound_symbol(
    definition: &ModelBoundSymbolDefinition,
    view: &mut View,
) -> Result<(), SymbolDefinitionError> {
    definition.validate()?;
    let keeps_drawing = view
        .metadata
        .contains_key(crate::symbol::SYMBOL_DOCUMENT_METADATA_KEY)
        && load_model_bound_symbol(view)
            .ok()
            .flatten()
            .is_some_and(|stored| draws_the_same_symbol(&stored, definition));
    let mut candidate = view.clone();
    project_definition_metadata(definition, &mut candidate.metadata)?;
    if !keeps_drawing {
        materialize_symbol_document(definition)
            .store_in_view(&mut candidate)
            .map_err(SymbolDefinitionError::Serialization)?;
    }
    candidate.modified = true;
    *view = candidate;
    Ok(())
}

/// Whether two revisions of a definition draw the same symbol: the same
/// pins, graphic template and imported graphic.
fn draws_the_same_symbol(
    stored: &ModelBoundSymbolDefinition,
    revision: &ModelBoundSymbolDefinition,
) -> bool {
    stored.pins == revision.pins
        && stored.graphic_template == revision.graphic_template
        && stored.imported_graphic == revision.imported_graphic
}

pub fn prepare_symbol_construction(
    definition: &ModelBoundSymbolDefinition,
    library: &Library,
) -> Result<SymbolConstructionPlan, SymbolDefinitionError> {
    definition.validate()?;

    if library.read_only {
        return Err(SymbolDefinitionError::ReadOnlyLibrary(library.name.clone()));
    }
    if library.name != definition.identity.library {
        return Err(SymbolDefinitionError::LibraryIdentityMismatch {
            expected: definition.identity.library.clone(),
            actual: library.name.clone(),
        });
    }
    let before = library.get_cell(&definition.identity.cell).cloned();
    if let Some(existing) = &before
        && let Some(current) = definition_from_cell(existing)?
        && current.identity.revision >= definition.identity.revision
    {
        return Err(SymbolDefinitionError::NonMonotonicRevision {
            current: current.identity.revision,
            proposed: definition.identity.revision,
        });
    }
    let mut after = before
        .clone()
        .unwrap_or_else(|| Cell::new(&definition.identity.cell));
    after.name = definition.identity.cell.clone();
    project_definition_metadata(definition, &mut after.metadata)?;

    let mut view = after
        .get_view(SYMBOL_VIEW_NAME)
        .cloned()
        .unwrap_or_else(|| View::new(SYMBOL_VIEW_NAME, ViewType::Symbol));
    view.view_type = ViewType::Symbol;
    store_model_bound_symbol(definition, &mut view)?;
    after.add_view(view);

    let SymbolSourceContract::Model { model, .. } = &definition.source;
    let view_name = model.implementation_view.view_name();
    let mut view = after.get_view(view_name).cloned().unwrap_or_else(|| {
        View::new(
            view_name,
            symbol_implementation_view_type(model.implementation_view),
        )
    });
    view.view_type = symbol_implementation_view_type(model.implementation_view);
    project_definition_metadata(definition, &mut view.metadata)?;
    view.file_path = model.source_path.as_ref().map(std::path::PathBuf::from);
    if let Some(module_name) = &model.module_name {
        view.metadata
            .insert("veriloga.module".to_owned(), module_name.clone());
    }
    view.modified = true;
    after.add_view(view);

    let expected_cell_json = before.map(|cell| serialize_cell(&cell)).transpose()?;
    Ok(SymbolConstructionPlan {
        library: library.name.clone(),
        cell: definition.identity.cell.clone(),
        expected_cell_json,
        after,
    })
}

const fn symbol_implementation_view_type(view: SymbolImplementationView) -> ViewType {
    match view {
        SymbolImplementationView::Spice => ViewType::Spice,
        SymbolImplementationView::VerilogA => ViewType::VerilogA,
    }
}
