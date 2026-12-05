//! Compiling a semantic document into printable scene primitives.
//!
//! The compiler is the only place model coordinates become page coordinates,
//! and it lays content out in exact micrometres rather than device pixels — so
//! the same document compiles to the same scene at any resolution. Text that
//! does not fit is wrapped or reported, never clipped silently, because a
//! truncated value on a printed page is indistinguishable from a real one.

use super::*;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::{component_type::ComponentType, drawing_metrics};

pub(super) struct SemanticSceneCompiler<'a> {
    pub(super) bounds: SemanticBounds,
    pub(super) extent: ContentExtent,
    pub(super) mapping: &'a PrintMappingTable,
    pub(super) schematic_output: SchematicHardcopySetup,
    pub(super) primitives: Vec<ScenePrimitive>,
    pub(super) legend: Vec<LegendEntry>,
    pub(super) coordinate_offset: ScenePoint,
    pub(super) aggregate_sections: Vec<AggregateSection>,
    pub(super) mapping_ordinal: Option<u32>,
    /// Whether a plot's cursors and markers are drawn.
    pub(super) cursors_and_markers: bool,
    /// Whether a plot's notes are drawn.
    pub(super) notes: bool,
}

impl<'a> SemanticSceneCompiler<'a> {
    pub(super) fn new(
        bounds: SemanticBounds,
        extent: ContentExtent,
        mapping: &'a PrintMappingTable,
        schematic_output: SchematicHardcopySetup,
    ) -> Self {
        Self {
            bounds,
            extent,
            mapping,
            schematic_output,
            primitives: Vec::new(),
            legend: Vec::new(),
            coordinate_offset: ScenePoint::new(Length::ZERO, Length::ZERO),
            aggregate_sections: Vec::new(),
            mapping_ordinal: None,
            cursors_and_markers: true,
            notes: true,
        }
    }

    fn semantic_point(&self, point: SemanticPoint) -> Result<ScenePoint, HardcopyRenderError> {
        self.signed_micrometre_point(point.x_um, point.y_um)
    }

    fn schematic_point(&self, point: SchematicPoint) -> Result<ScenePoint, HardcopyRenderError> {
        let x = i64::from(point.x)
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("schematic X coordinate overflow"))?;
        let y = i64::from(point.y)
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("schematic Y coordinate overflow"))?;
        self.signed_micrometre_point(x, y)
    }

    fn signed_micrometre_point(&self, x: i64, y: i64) -> Result<ScenePoint, HardcopyRenderError> {
        let x = x
            .checked_sub(self.bounds.minimum.x_um)
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(|| conversion_error("source X coordinate precedes frozen bounds"))?;
        let y = y
            .checked_sub(self.bounds.minimum.y_um)
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(|| conversion_error("source Y coordinate precedes frozen bounds"))?;
        let x = x
            .checked_add(self.coordinate_offset.x.micrometres())
            .ok_or_else(|| conversion_error("aggregate X placement overflow"))?;
        let y = y
            .checked_add(self.coordinate_offset.y.micrometres())
            .ok_or_else(|| conversion_error("aggregate Y placement overflow"))?;
        if x > self.extent.width().micrometres() || y > self.extent.height().micrometres() {
            return Err(conversion_error(
                "source coordinate exceeds its authenticated physical bounds",
            ));
        }
        Ok(ScenePoint::new(
            Length::from_micrometres(x),
            Length::from_micrometres(y),
        ))
    }

    fn compile_document(
        &mut self,
        document: &HardcopySemanticDocument,
    ) -> Result<(), HardcopyRenderError> {
        match document {
            HardcopySemanticDocument::Schematic(schematic) => self.schematic(schematic),
            HardcopySemanticDocument::Symbol(symbol) => {
                self.symbol_document(symbol, None, SchematicParameterLabelVisibility::default())
            }
            HardcopySemanticDocument::Plot(plot) => self.plot(plot),
            HardcopySemanticDocument::ResultSummary(summary) => self.result_summary(summary, None),
            HardcopySemanticDocument::Report(report) => self.report(report, None),
            HardcopySemanticDocument::Aggregate(_) => Err(conversion_error(
                "nested semantic aggregates are not supported",
            )),
        }
    }

    pub(super) fn aggregate(
        &mut self,
        aggregate: &SemanticAggregate,
    ) -> Result<(), HardcopyRenderError> {
        if aggregate.children.is_empty() || aggregate.children.len() > 4_096 {
            return Err(HardcopyRenderError::ResourceLimit {
                scope: "aggregate children",
                maximum: 4_096,
            });
        }
        for (index, child) in aggregate.children.iter().enumerate() {
            let expected_ordinal =
                u32::try_from(index).map_err(|_| conversion_error("aggregate ordinal overflow"))?;
            if child.ordinal != expected_ordinal {
                return Err(conversion_error(
                    "aggregate children are not in canonical ordinal order",
                ));
            }
            let offset_x = child
                .placement_origin
                .x_um
                .checked_sub(self.bounds.minimum.x_um)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| conversion_error("aggregate child X placement precedes bounds"))?;
            let offset_y = child
                .placement_origin
                .y_um
                .checked_sub(self.bounds.minimum.y_um)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| conversion_error("aggregate child Y placement precedes bounds"))?;
            let mut compiler = Self {
                bounds: child.local_bounds,
                extent: self.extent,
                mapping: self.mapping,
                schematic_output: self.schematic_output,
                primitives: Vec::new(),
                legend: Vec::new(),
                coordinate_offset: ScenePoint::new(
                    Length::from_micrometres(offset_x),
                    Length::from_micrometres(offset_y),
                ),
                aggregate_sections: Vec::new(),
                mapping_ordinal: Some(child.ordinal),
                cursors_and_markers: self.cursors_and_markers,
                notes: self.notes,
            };
            match (
                child.document.as_ref(),
                child.publication_page_label.as_deref(),
            ) {
                (HardcopySemanticDocument::Schematic(schematic), Some(page_label)) => {
                    compiler.schematic_with_page_label(schematic, Some(page_label))?;
                }
                _ => compiler.compile_document(&child.document)?,
            }
            let primitive_start = self.primitives.len();
            let primitive_end = primitive_start
                .checked_add(compiler.primitives.len())
                .ok_or(HardcopyRenderError::ResourceLimit {
                    scope: "scene primitives",
                    maximum: MAX_SCENE_PRIMITIVES as u64,
                })?;
            let width = child
                .local_bounds
                .maximum
                .x_um
                .checked_sub(child.local_bounds.minimum.x_um)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| conversion_error("aggregate child width is invalid"))?;
            let height = child
                .local_bounds
                .maximum
                .y_um
                .checked_sub(child.local_bounds.minimum.y_um)
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| conversion_error("aggregate child height is invalid"))?;
            let extent = ContentExtent::try_new(
                Length::from_micrometres(width),
                Length::from_micrometres(height),
            )
            .map_err(|error| conversion_error(error.to_string()))?;
            self.aggregate_sections.push(AggregateSection {
                ordinal: child.ordinal,
                source_key: child.source_key.clone(),
                display_name: child.display_name.clone(),
                content_digest: child.content_digest,
                origin: compiler.coordinate_offset,
                extent,
                page_break_before: child.page_break_before,
                primitive_start,
                primitive_end,
            });
            self.primitives.extend(compiler.primitives);
            for legend in compiler.legend {
                if !self.legend.iter().any(|existing| existing == &legend) {
                    self.legend.push(legend);
                }
            }
        }
        Ok(())
    }

    fn schematic_polyline(
        &self,
        points: &[SchematicPoint],
    ) -> Result<Vec<ScenePoint>, HardcopyRenderError> {
        points
            .iter()
            .copied()
            .map(|point| self.schematic_point(point))
            .collect()
    }

    pub(super) fn mapped_stroke(
        &self,
        kind: PrintObjectKind,
        stable_id: &str,
        fallback: StrokeStyle,
    ) -> StrokeStyle {
        let mapped_id = self.mapping_stable_id(stable_id);
        let Some(entry) =
            self.mapping.entries().iter().find(|entry| {
                entry.object().kind() == kind && entry.object().stable_id() == mapped_id
            })
        else {
            return fallback;
        };
        let color = SemanticColor::Exact(print_color_rgb(entry.print_color()));
        let (width, pattern, exact_dash, exact_dot_spacing) = match entry.redundancy() {
            PrintRedundancy::SolidLine { width } => (width, StrokePattern::Solid, None, None),
            PrintRedundancy::DashedLine { width, dash, gap } => {
                (width, StrokePattern::Dashed, Some((dash, gap)), None)
            }
            PrintRedundancy::DottedLeader { width, spacing } => {
                (width, StrokePattern::Dotted, None, Some(spacing))
            }
            PrintRedundancy::CrossHatch { line_width, .. } => {
                (line_width, StrokePattern::Solid, None, None)
            }
            PrintRedundancy::TriangleWithId { .. }
            | PrintRedundancy::SolidFill
            | PrintRedundancy::SourceStyle => (
                fallback.width,
                fallback.pattern,
                fallback.exact_dash,
                fallback.exact_dot_spacing,
            ),
        };
        StrokeStyle {
            color,
            width,
            pattern,
            series_index: fallback.series_index,
            exact_dash,
            exact_dot_spacing,
        }
    }

    fn mapped_redundancy(&self, kind: PrintObjectKind, stable_id: &str) -> Option<PrintRedundancy> {
        let mapped_id = self.mapping_stable_id(stable_id);
        self.mapping
            .entries()
            .iter()
            .find(|entry| entry.object().kind() == kind && entry.object().stable_id() == mapped_id)
            .map(|entry| entry.redundancy())
    }

    fn mapped_fill(
        &self,
        kind: PrintObjectKind,
        stable_id: &str,
        fallback: Option<SceneFill>,
    ) -> Option<SceneFill> {
        let mapped_id = self.mapping_stable_id(stable_id);
        // A layer the mapping leaves out keeps its own fill, as it keeps its
        // own stroke: a dot is all fill, and would not print at all.
        let Some(entry) =
            self.mapping.entries().iter().find(|entry| {
                entry.object().kind() == kind && entry.object().stable_id() == mapped_id
            })
        else {
            return fallback;
        };
        let color = SemanticColor::Exact(print_color_rgb(entry.print_color()));
        match entry.redundancy() {
            PrintRedundancy::SolidFill => Some(SceneFill::solid(color)),
            PrintRedundancy::CrossHatch {
                line_width,
                spacing,
            } => Some(SceneFill::CrossHatch {
                color,
                line_width,
                spacing,
            }),
            _ => fallback,
        }
    }

    fn add_mapping_legend(
        &mut self,
        kind: PrintObjectKind,
        stable_id: &str,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let mapped_id = self.mapping_stable_id(stable_id);
        let Some(entry) = self.mapping.entries().iter().find(|entry| {
            entry.object().kind() == kind
                && entry.object().stable_id() == mapped_id
                && entry.include_in_legend()
        }) else {
            return Ok(());
        };
        if self
            .legend
            .iter()
            .any(|existing| existing.label == entry.object().display_name())
        {
            return Ok(());
        }
        let display_name = entry.object().display_name().to_owned();
        let fill = self.mapped_fill(kind, stable_id, None);
        self.legend
            .push(LegendEntry::try_new_with_fill(display_name, stroke, fill)?);
        Ok(())
    }

    pub(super) fn mapping_stable_id(&self, stable_id: &str) -> String {
        let Some(ordinal) = self.mapping_ordinal else {
            return stable_id.to_owned();
        };
        let stable_digest = Sha256::digest(
            [
                b"rspice-aggregate-print-object-v1:".as_slice(),
                &ordinal.to_be_bytes(),
                stable_id.as_bytes(),
            ]
            .concat(),
        );
        let stable_suffix = stable_digest[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("aggregate:{ordinal}:{stable_suffix}")
    }

    pub(super) fn schematic(
        &mut self,
        schematic: &SemanticSchematic,
    ) -> Result<(), HardcopyRenderError> {
        self.schematic_with_page_label(schematic, None)
    }

    pub(super) fn schematic_with_page_label(
        &mut self,
        schematic: &SemanticSchematic,
        page_label: Option<&str>,
    ) -> Result<(), HardcopyRenderError> {
        if let Some(format) = &schematic.drawing_sheet {
            if let Some(page_label) = page_label {
                let mut title_values = schematic.drawing_sheet_title_values.clone();
                title_values.insert(DrawingSheetTitleFieldId::Page, page_label.to_owned());
                self.drawing_sheet(
                    format,
                    &title_values,
                    schematic.drawing_sheet_owner_logo.as_ref(),
                    schematic.grid_pitch_units,
                )?;
            } else {
                self.drawing_sheet(
                    format,
                    &schematic.drawing_sheet_title_values,
                    schematic.drawing_sheet_owner_logo.as_ref(),
                    schematic.grid_pitch_units,
                )?;
            }
        }
        // The SVG export's inks and nominal weights (D1 sections 1 and 11);
        // a print mapping entry for the layer still overrides them.
        let print_stroke = |ink: Rgb8, world: f32| {
            StrokeStyle::try_new(
                SemanticColor::Exact(ink),
                schematic_marks::width_um(world),
                StrokePattern::Solid,
                None,
            )
        };
        let component_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:schematic-components",
            print_stroke(
                schematic_marks::SYMBOL_INK,
                drawing_metrics::SYMBOL_WIDTH_WORLD,
            )?,
        );
        let component_fill = self.mapped_fill(
            PrintObjectKind::Layer,
            "layer:schematic-components",
            Some(SceneFill::solid(component_stroke.color)),
        );
        let wire_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:schematic-wiring",
            print_stroke(schematic_marks::WIRE_INK, drawing_metrics::WIRE_WIDTH_WORLD)?,
        );
        let bus_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:schematic-buses",
            print_stroke(
                schematic_marks::WIRE_INK,
                drawing_metrics::BUS_STRAND_WIDTH_WORLD,
            )?,
        );
        let tap_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:schematic-buses",
            print_stroke(
                schematic_marks::WIRE_INK,
                drawing_metrics::BUS_TAP_WIDTH_WORLD,
            )?,
        );
        let documentation_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:drawing-documentation",
            StrokeStyle::try_new(
                SemanticColor::Secondary,
                Length::from_micrometres(220),
                StrokePattern::Solid,
                None,
            )?,
        );
        // A filled shape's inside prints first, under every wire, part and
        // line of lettering, as the canvas lays it.
        for shape in &schematic.documentation_shapes {
            self.documentation_shape_fill(shape, documentation_stroke)?;
        }
        for wire in &schematic.wires {
            if let Some(bridge) = wire.drawn_bridge() {
                self.wire_bridge(wire.points[0], bridge)?;
            } else if wire.points.len() >= 2 {
                self.primitives.push(ScenePrimitive::Polyline {
                    points: self.schematic_polyline(&wire.points)?,
                    closed: false,
                    stroke: wire_stroke,
                    fill: None,
                });
            }
        }
        for bus in &schematic.buses {
            self.schematic_bus(bus, bus_stroke)?;
        }
        for tap in &schematic.bus_taps {
            self.schematic_bus_tap(tap, tap_stroke)?;
        }
        for junction in &schematic.junctions {
            self.primitives.push(ScenePrimitive::Circle {
                center: self.schematic_point(junction.pos)?,
                radius: schematic_marks::width_um(drawing_metrics::JUNCTION_RADIUS_WORLD),
                stroke: None,
                fill: self.mapped_fill(
                    PrintObjectKind::Layer,
                    "layer:schematic-wiring",
                    Some(SceneFill::solid(wire_stroke.color)),
                ),
            });
        }
        for label in &schematic.net_labels {
            self.schematic_net_label(label)?;
            // Where an off-sheet connector's partners stand, after its tab.
            if let Some(text) = schematic
                .off_sheet_references
                .get(&label.id)
                .and_then(|partners| crate::sources::partner_reference_text(label, partners))
            {
                self.schematic_text(&text)?;
            }
        }

        let library = SymbolLibrary::load_embedded()
            .map_err(|error| conversion_error(format!("embedded symbol library: {error}")))?;
        for semantic in &schematic.components {
            if let Some(symbol) = &semantic.resolved_symbol {
                self.symbol_document(
                    symbol,
                    Some(&semantic.component),
                    schematic.parameter_labels,
                )?;
            } else {
                self.library_component(
                    &library,
                    &semantic.component,
                    component_stroke,
                    component_fill,
                )?;
                if semantic.component.kind == ComponentType::Port {
                    self.port_direction_marks(&library, &semantic.component, component_stroke)?;
                }
            }
            self.instance_labels(semantic, schematic.parameter_labels)?;
        }
        // A pin nothing meets carries the canvas's hollow square, outlined in
        // the part's ink; a connected pin carries none.
        for terminal in &schematic.open_terminals {
            self.open_pin_mark(*terminal, component_stroke)?;
        }
        // A pin marked no-connect carries the canvas's cross, in the wire ink
        // at a wire's weight.
        for terminal in &schematic.no_connect_terminals {
            self.no_connect_mark(*terminal, wire_stroke)?;
        }

        let annotation_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:drawing-annotation",
            StrokeStyle::try_new(
                SemanticColor::Secondary,
                Length::from_micrometres(200),
                StrokePattern::Dotted,
                None,
            )?,
        );
        let variables = schematic.sheet_text_variables(page_label);
        let note_context = schematic.note_render_context(&variables);
        for note in &schematic.design_notes {
            let text = note.rendered_text(&note_context);
            if let Some(lettering) = note.lettering {
                self.lettered_note(note, lettering, &text)?;
                continue;
            }
            let scale = f64::from(note.text_scale());
            let mut origin = self.schematic_point(note.pos)?;
            // Each line stands on the note's point by the edge it is aligned by.
            let anchor = match note.align {
                SymbolTextAlign::Left => TextAnchor::Start,
                SymbolTextAlign::Center => TextAnchor::Middle,
                SymbolTextAlign::Right => TextAnchor::End,
            };
            for line in text.lines() {
                self.add_text_placed(
                    origin,
                    line,
                    SceneFont::Sans,
                    (2_800.0 * scale).round() as u64,
                    annotation_stroke.color,
                    (anchor, SceneTextRotation::Upright),
                )?;
                origin = self.offset_scene_point(origin, 0, (3_400.0 * scale).round() as i64)?;
            }
        }
        for shape in &schematic.documentation_shapes {
            self.documentation_shape(
                &shape.geometry,
                symbol_document::styled_print_stroke(documentation_stroke, shape.style),
            )?;
        }
        self.add_mapping_legend(
            PrintObjectKind::Layer,
            "layer:schematic-components",
            component_stroke,
        )?;
        self.add_mapping_legend(
            PrintObjectKind::Layer,
            "layer:schematic-wiring",
            wire_stroke,
        )?;
        self.add_mapping_legend(PrintObjectKind::Layer, "layer:schematic-buses", bus_stroke)?;
        self.add_mapping_legend(
            PrintObjectKind::Layer,
            "layer:drawing-annotation",
            annotation_stroke,
        )?;
        self.add_mapping_legend(
            PrintObjectKind::Layer,
            "layer:drawing-documentation",
            documentation_stroke,
        )?;
        Ok(())
    }

    fn drawing_sheet(
        &mut self,
        format: &SchematicSheetFormat,
        title_values: &BTreeMap<DrawingSheetTitleFieldId, String>,
        owner_logo: Option<&rspice_design_model::design_management::DrawingSheetOwnerLogo>,
        grid_pitch_units: i32,
    ) -> Result<(), HardcopyRenderError> {
        let geometry = format
            .geometry()
            .map_err(|error| conversion_error(format!("drawing-sheet geometry: {error}")))?;
        let paper_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:drawing-sheet-paper",
            StrokeStyle::try_new(
                SemanticColor::Foreground,
                Length::from_micrometres(180),
                StrokePattern::Solid,
                None,
            )?,
        );
        let title_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:drawing-sheet-title-block",
            StrokeStyle::try_new(
                SemanticColor::Foreground,
                Length::from_micrometres(geometry.effective_title_block_template.outline_um()),
                StrokePattern::Solid,
                None,
            )?,
        );
        let grid_stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:schematic-grid",
            StrokeStyle::try_new(
                SemanticColor::Secondary,
                Length::from_micrometres(60),
                StrokePattern::Dotted,
                None,
            )?,
        );

        if self.schematic_output.includes_paper() {
            self.primitives.push(ScenePrimitive::Rect {
                rect: self.drawing_sheet_rect(geometry.paper)?,
                stroke: Some(paper_stroke),
                fill: None,
            });
        }
        let frame_stroke = self.drawing_sheet_frame(format, &geometry)?;
        if self.schematic_output.includes_grid() {
            // The title block covers the grid, as it does on the canvas.
            let block = geometry
                .title_block
                .filter(|_| self.schematic_output.includes_title_block());
            self.drawing_sheet_grid(geometry.drawing_area, block, grid_pitch_units, grid_stroke)?;
        }
        if self.schematic_output.includes_title_block()
            && let Some(title_block) = geometry.title_block
        {
            self.drawing_sheet_title_block(
                format,
                geometry.effective_title_block_template,
                title_values,
                owner_logo,
                title_block,
                title_stroke,
            )?;
            // Sheet one of several on the ASME form says every sheet is at
            // the same revision, where the canvas letters it.
            if let Some(note) = title_values
                .get(&DrawingSheetTitleFieldId::Page)
                .and_then(|page| format.same_revision_note(&geometry, page))
            {
                let baseline_um =
                    note.seat_um + drawing_sheet_mono_baseline_offset_um(note.lettering_um) as i64;
                self.add_text_rotated(
                    self.drawing_sheet_point(note.x_um, baseline_um)?,
                    note.text,
                    SceneFont::Monospace,
                    drawing_sheet_mono_em_um(note.lettering_um),
                    title_stroke.color,
                    SceneTextRotation::Upright,
                )?;
            }
        }
        if self.schematic_output.includes_paper() {
            self.add_mapping_legend(
                PrintObjectKind::Layer,
                "layer:drawing-sheet-paper",
                paper_stroke,
            )?;
        }
        if self.schematic_output.includes_border()
            || self.schematic_output.includes_zones()
            || self.schematic_output.crop_marks()
        {
            self.add_mapping_legend(
                PrintObjectKind::Layer,
                "layer:drawing-sheet-frame",
                frame_stroke,
            )?;
        }
        if self.schematic_output.includes_title_block() {
            self.add_mapping_legend(
                PrintObjectKind::Layer,
                "layer:drawing-sheet-title-block",
                title_stroke,
            )?;
        }
        if self.schematic_output.includes_grid() {
            self.add_mapping_legend(PrintObjectKind::Layer, "layer:schematic-grid", grid_stroke)?;
        }
        Ok(())
    }

    fn drawing_sheet_point(&self, x_um: i64, y_um: i64) -> Result<ScenePoint, HardcopyRenderError> {
        let origin_x = SCHEMATIC_SHEET_ORIGIN_X_UNITS
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("drawing-sheet X origin overflow"))?;
        let origin_y = SCHEMATIC_SHEET_ORIGIN_Y_UNITS
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("drawing-sheet Y origin overflow"))?;
        self.signed_micrometre_point(
            origin_x
                .checked_add(x_um)
                .ok_or_else(|| conversion_error("drawing-sheet X coordinate overflow"))?,
            origin_y
                .checked_add(y_um)
                .ok_or_else(|| conversion_error("drawing-sheet Y coordinate overflow"))?,
        )
    }

    fn drawing_sheet_rect(&self, rect: DrawingSheetRect) -> Result<SceneRect, HardcopyRenderError> {
        let origin = self.drawing_sheet_point(rect.x_um, rect.y_um)?;
        SceneRect::try_new(
            origin.x,
            origin.y,
            Length::from_micrometres(rect.width_um),
            Length::from_micrometres(rect.height_um),
        )
    }

    /// The grid's rules over `drawing_area`, broken off at the edges of
    /// `block`, the title block, which stands over them.
    fn drawing_sheet_grid(
        &mut self,
        drawing_area: DrawingSheetRect,
        block: Option<DrawingSheetRect>,
        grid_pitch_units: i32,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let pitch_um = i64::from(grid_pitch_units)
            .checked_mul(SCHEMATIC_UNIT_UM)
            .filter(|pitch| *pitch > 0)
            .ok_or_else(|| conversion_error("schematic grid pitch must be positive"))?;
        let right = drawing_area
            .x_um
            .checked_add(
                i64::try_from(drawing_area.width_um)
                    .map_err(|_| conversion_error("drawing-sheet grid width overflow"))?,
            )
            .ok_or_else(|| conversion_error("drawing-sheet grid width overflow"))?;
        let bottom = drawing_area
            .y_um
            .checked_add(
                i64::try_from(drawing_area.height_um)
                    .map_err(|_| conversion_error("drawing-sheet grid height overflow"))?,
            )
            .ok_or_else(|| conversion_error("drawing-sheet grid height overflow"))?;
        let columns = drawing_area.width_um / pitch_um as u64 + 2;
        let rows = drawing_area.height_um / pitch_um as u64 + 2;
        const MAX_GRID_RULES: u64 = 100_000;
        if columns.saturating_add(rows) > MAX_GRID_RULES {
            return Err(HardcopyRenderError::ResourceLimit {
                scope: "schematic grid rules",
                maximum: MAX_GRID_RULES,
            });
        }

        let sheet_origin_x = SCHEMATIC_SHEET_ORIGIN_X_UNITS
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("drawing-sheet grid X origin overflow"))?;
        let sheet_origin_y = SCHEMATIC_SHEET_ORIGIN_Y_UNITS
            .checked_mul(SCHEMATIC_UNIT_UM)
            .ok_or_else(|| conversion_error("drawing-sheet grid Y origin overflow"))?;
        let first_x = drawing_area.x_um
            + (pitch_um - (sheet_origin_x + drawing_area.x_um).rem_euclid(pitch_um))
                .rem_euclid(pitch_um);
        let first_y = drawing_area.y_um
            + (pitch_um - (sheet_origin_y + drawing_area.y_um).rem_euclid(pitch_um))
                .rem_euclid(pitch_um);

        // The block as left, top, right and bottom.
        let block = block
            .map(|block| {
                let edge = |origin: i64, extent: u64| {
                    i64::try_from(extent)
                        .ok()
                        .and_then(|extent| origin.checked_add(extent))
                        .ok_or_else(|| {
                            conversion_error("drawing-sheet title-block geometry overflow")
                        })
                };
                Ok::<_, HardcopyRenderError>((
                    block.x_um,
                    block.y_um,
                    edge(block.x_um, block.width_um)?,
                    edge(block.y_um, block.height_um)?,
                ))
            })
            .transpose()?;
        let mut x = first_x;
        while x <= right {
            let cut = block
                .filter(|&(left, _, block_right, _)| (left..=block_right).contains(&x))
                .map(|(_, top, _, block_bottom)| (top, block_bottom));
            for (from, to) in outside_span(drawing_area.y_um, bottom, cut) {
                self.primitives.push(ScenePrimitive::Line {
                    from: self.drawing_sheet_point(x, from)?,
                    to: self.drawing_sheet_point(x, to)?,
                    stroke,
                });
            }
            x = x
                .checked_add(pitch_um)
                .ok_or_else(|| conversion_error("drawing-sheet grid X overflow"))?;
        }
        let mut y = first_y;
        while y <= bottom {
            let cut = block
                .filter(|&(_, top, _, block_bottom)| (top..=block_bottom).contains(&y))
                .map(|(left, _, block_right, _)| (left, block_right));
            for (from, to) in outside_span(drawing_area.x_um, right, cut) {
                self.primitives.push(ScenePrimitive::Line {
                    from: self.drawing_sheet_point(from, y)?,
                    to: self.drawing_sheet_point(to, y)?,
                    stroke,
                });
            }
            y = y
                .checked_add(pitch_um)
                .ok_or_else(|| conversion_error("drawing-sheet grid Y overflow"))?;
        }
        Ok(())
    }

    fn offset_scene_point(
        &self,
        point: ScenePoint,
        dx: i64,
        dy: i64,
    ) -> Result<ScenePoint, HardcopyRenderError> {
        let axis = |value: u64, delta: i64, maximum: u64| {
            let adjusted = i128::from(value) + i128::from(delta);
            if adjusted < 0 || adjusted > i128::from(maximum) {
                None
            } else {
                Some(adjusted as u64)
            }
        };
        Ok(ScenePoint::new(
            Length::from_micrometres(
                axis(point.x.micrometres(), dx, self.extent.width().micrometres())
                    .ok_or_else(|| conversion_error("text anchor exceeds source bounds"))?,
            ),
            Length::from_micrometres(
                axis(
                    point.y.micrometres(),
                    dy,
                    self.extent.height().micrometres(),
                )
                .ok_or_else(|| conversion_error("text anchor exceeds source bounds"))?,
            ),
        ))
    }

    fn add_text(
        &mut self,
        origin: ScenePoint,
        text: &str,
        font: SceneFont,
        size_um: u64,
        color: SemanticColor,
    ) -> Result<(), HardcopyRenderError> {
        self.add_text_placed(
            origin,
            text,
            font,
            size_um,
            color,
            (TextAnchor::Start, SceneTextRotation::Upright),
        )
    }

    fn add_text_rotated(
        &mut self,
        origin: ScenePoint,
        text: &str,
        font: SceneFont,
        size_um: u64,
        color: SemanticColor,
        rotation: SceneTextRotation,
    ) -> Result<(), HardcopyRenderError> {
        self.add_text_placed(
            origin,
            text,
            font,
            size_um,
            color,
            (TextAnchor::Start, rotation),
        )
    }

    fn add_text_placed(
        &mut self,
        origin: ScenePoint,
        text: &str,
        font: SceneFont,
        size_um: u64,
        color: SemanticColor,
        (anchor, rotation): (TextAnchor, SceneTextRotation),
    ) -> Result<(), HardcopyRenderError> {
        let normalized = text.replace(['\r', '\n', '\t'], " ");
        if normalized.trim().is_empty() {
            return Ok(());
        }
        validate_text("semantic source text", &normalized, 65_536)?;
        self.primitives.push(ScenePrimitive::Text {
            origin,
            text: normalized,
            font,
            size: Length::from_micrometres(size_um),
            color,
            anchor,
            rotation,
        });
        Ok(())
    }

    fn library_component(
        &mut self,
        library: &SymbolLibrary,
        component: &Component,
        stroke: StrokeStyle,
        mapped_fill: Option<SceneFill>,
    ) -> Result<(), HardcopyRenderError> {
        let builtin_asset = component
            .library_cell
            .as_ref()
            .and_then(|binding| {
                binding
                    .builtin_xspice
                    .as_ref()
                    .map(|contract| contract.symbol_asset.as_str())
                    .or_else(|| {
                        component
                            .device_glyph()
                            .map(|glyph| glyph.asset(binding, &component.params))
                    })
            })
            .and_then(|asset| {
                let (width, height) = component.artwork_dimensions();
                library
                    .artwork_fits(component, asset, width as f32, height as f32)
                    .then(|| {
                        library.get_asset(asset).map(|symbol| {
                            (
                                symbol,
                                component.rotation.degrees(),
                                width as f32,
                                height as f32,
                            )
                        })
                    })
                    .flatten()
            });
        let drew_builtin_asset = builtin_asset.is_some();
        let (symbol, rotation, target_width, target_height) = if let Some(asset) = builtin_asset {
            asset
        } else if component
            .library_cell
            .as_ref()
            .is_some_and(|binding| binding.is_executable_builtin())
        {
            return self.generated_cell_instance(component, stroke);
        } else {
            let (symbol, rotation) = library.component_symbol(component).ok_or_else(|| {
                conversion_error(format!(
                    "no production symbol is registered for {:?}",
                    component.kind
                ))
            })?;
            (symbol, rotation, symbol.target_width, symbol.target_height)
        };
        let (cx, cy) = symbol.center();
        let scale_x = f64::from(target_width / symbol.width().max(0.001));
        let scale_y = f64::from(target_height / symbol.height().max(0.001));
        // A quarter turn is exact: the sine of a half turn in floating point
        // is not zero, and would tilt a level line.
        let (cosine, sine) = match rotation.rem_euclid(360) {
            0 => (1.0, 0.0),
            90 => (0.0, 1.0),
            180 => (-1.0, 0.0),
            270 => (0.0, -1.0),
            degrees => {
                let radians = f64::from(degrees).to_radians();
                (radians.cos(), radians.sin())
            }
        };
        // The artwork lands in micrometres, as the canvas draws it, not on
        // the schematic's whole units: a circle stays round and a curve
        // smooth instead of stepping a quarter millimetre at a time.
        let unit = SCHEMATIC_UNIT_UM as f64;
        let transform = |x: f32, y: f32| {
            let mut x = (f64::from(x) - f64::from(cx)) * scale_x;
            let mut y = (f64::from(y) - f64::from(cy)) * scale_y;
            if component.mirror_h {
                x = -x;
            }
            if component.mirror_v {
                y = -y;
            }
            let rotated_x = x * cosine - y * sine;
            let rotated_y = x * sine + y * cosine;
            (
                ((f64::from(component.pos.x) + rotated_x) * unit).round() as i64,
                ((f64::from(component.pos.y) + rotated_y) * unit).round() as i64,
            )
        };
        for path in &symbol.paths {
            let mut points = Vec::<(i64, i64)>::new();
            let mut current = (0.0_f32, 0.0_f32);
            let flush = |this: &mut Self,
                         points: &mut Vec<(i64, i64)>|
             -> Result<(), HardcopyRenderError> {
                if points.len() >= 2 {
                    let closed = points.first() == points.last() && points.len() >= 4;
                    if closed {
                        points.pop();
                    }
                    this.primitives.push(ScenePrimitive::Polyline {
                        points: points
                            .drain(..)
                            .map(|(x, y)| this.signed_micrometre_point(x, y))
                            .collect::<Result<_, _>>()?,
                        closed,
                        stroke,
                        fill: if path.filled { mapped_fill } else { None },
                    });
                } else {
                    points.clear();
                }
                Ok(())
            };
            for command in &path.commands {
                match command {
                    PathCommand::MoveTo(x, y) => {
                        flush(self, &mut points)?;
                        points.push(transform(*x, *y));
                        current = (*x, *y);
                    }
                    PathCommand::LineTo(x, y) => {
                        points.push(transform(*x, *y));
                        current = (*x, *y);
                    }
                    PathCommand::CurveTo { ctrl1, ctrl2, end } => {
                        for index in 1..=16 {
                            let t = index as f32 / 16.0;
                            let one_minus_t = 1.0 - t;
                            let x = one_minus_t.powi(3) * current.0
                                + 3.0 * one_minus_t.powi(2) * t * ctrl1.0
                                + 3.0 * one_minus_t * t.powi(2) * ctrl2.0
                                + t.powi(3) * end.0;
                            let y = one_minus_t.powi(3) * current.1
                                + 3.0 * one_minus_t.powi(2) * t * ctrl1.1
                                + 3.0 * one_minus_t * t.powi(2) * ctrl2.1
                                + t.powi(3) * end.1;
                            points.push(transform(x, y));
                        }
                        current = *end;
                    }
                    PathCommand::Close => {
                        if let Some(first) = points.first().copied() {
                            points.push(first);
                        }
                    }
                }
            }
            flush(self, &mut points)?;
        }
        if drew_builtin_asset {
            self.artwork_lead_extensions(component, stroke)?;
        }
        Ok(())
    }

    fn generated_cell_instance(
        &mut self,
        component: &Component,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let world = |local: rspice_design_model::Point| {
            let transformed = component.transform_point(local);
            SchematicPoint::new(
                component.pos.x.saturating_add(transformed.x),
                component.pos.y.saturating_add(transformed.y),
            )
        };
        let block = component.instance_block();
        for (points, closed) in &block.outline {
            self.primitives.push(ScenePrimitive::Polyline {
                points: points
                    .iter()
                    .map(|point| self.schematic_point(world(*point)))
                    .collect::<Result<_, _>>()?,
                closed: *closed,
                stroke,
                fill: None,
            });
        }

        for pin in block.pins {
            let inner = rspice_design::symbol_generation::lead_inner(
                pin.offset,
                pin.side,
                Some(block.body),
            );
            self.primitives.push(ScenePrimitive::Line {
                from: self.schematic_point(world(pin.offset))?,
                to: self.schematic_point(world(inner))?,
                stroke,
            });
            self.primitives.push(ScenePrimitive::Circle {
                center: self.schematic_point(world(pin.offset))?,
                radius: Length::from_micrometres(500),
                stroke: Some(stroke),
                fill: None,
            });
            if !pin.name.is_empty() {
                let anchor = rspice_design::symbol_generation::pin_label_anchor(
                    pin.offset,
                    pin.side,
                    Some(block.body),
                );
                self.add_text(
                    self.schematic_point(world(anchor))?,
                    &rspice_design::symbol_generation::fit_pin_name(&pin.name),
                    SceneFont::Sans,
                    1_900,
                    stroke.color,
                )?;
            }
        }
        Ok(())
    }

    /// Carry artwork leads out to terminals the drawing itself does not
    /// reach, draw a device glyph's extras, and letter the terminals the
    /// artwork names.
    fn artwork_lead_extensions(
        &mut self,
        component: &Component,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let world = |local: rspice_design_model::Point| {
            let transformed = component.transform_point(local);
            SchematicPoint::new(
                component.pos.x.saturating_add(transformed.x),
                component.pos.y.saturating_add(transformed.y),
            )
        };
        for (edge, terminal) in component.artwork_lead_extensions() {
            self.primitives.push(ScenePrimitive::Line {
                from: self.schematic_point(world(edge))?,
                to: self.schematic_point(world(terminal))?,
                stroke,
            });
        }
        for name in component.artwork_terminal_names() {
            let anchor = if component.transform_point(name.reach).x < 0 {
                TextAnchor::End
            } else {
                TextAnchor::Start
            };
            self.add_text_placed(
                self.schematic_point(world(name.at))?,
                &name.text,
                SceneFont::Sans,
                1_900,
                stroke.color,
                (anchor, SceneTextRotation::Upright),
            )?;
        }
        Ok(())
    }

    /// The inside of a closed shape its style fills: a light tint of the
    /// outline's ink, or the ink itself through the layer's print mapping.
    fn documentation_shape_fill(
        &mut self,
        shape: &DocumentationShape,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let fill = match shape.style.fill {
            SymbolFill::None => return Ok(()),
            SymbolFill::Background => SceneFill::Tint {
                color: stroke.color,
            },
            SymbolFill::Solid => {
                match self.mapped_fill(
                    PrintObjectKind::Layer,
                    "layer:drawing-documentation",
                    Some(SceneFill::solid(stroke.color)),
                ) {
                    Some(fill) => fill,
                    None => return Ok(()),
                }
            }
        };
        let rect = |this: &Self, first: SchematicPoint, opposite: SchematicPoint| {
            let first = this.schematic_point(first)?;
            let opposite = this.schematic_point(opposite)?;
            SceneRect::try_new(
                first.x.min(opposite.x),
                first.y.min(opposite.y),
                Length::from_micrometres(first.x.micrometres().abs_diff(opposite.x.micrometres())),
                Length::from_micrometres(first.y.micrometres().abs_diff(opposite.y.micrometres())),
            )
        };
        let primitive = match &shape.geometry {
            DocumentationShapeGeometry::Rectangle { first, opposite } => ScenePrimitive::Rect {
                rect: rect(self, *first, *opposite)?,
                stroke: None,
                fill: Some(fill),
            },
            DocumentationShapeGeometry::Callout {
                elbow, box_corner, ..
            } => ScenePrimitive::Rect {
                rect: rect(self, *elbow, *box_corner)?,
                stroke: None,
                fill: Some(fill),
            },
            DocumentationShapeGeometry::Polygon { points } => ScenePrimitive::Polyline {
                points: self.schematic_polyline(points)?,
                closed: true,
                stroke: symbol_document::styled_print_stroke(stroke, shape.style),
                fill: Some(fill),
            },
            DocumentationShapeGeometry::Line { .. } | DocumentationShapeGeometry::Arc { .. } => {
                return Ok(());
            }
        };
        self.primitives.push(primitive);
        Ok(())
    }

    fn documentation_shape(
        &mut self,
        geometry: &DocumentationShapeGeometry,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        match geometry {
            DocumentationShapeGeometry::Rectangle { first, opposite } => {
                let first = self.schematic_point(*first)?;
                let opposite = self.schematic_point(*opposite)?;
                let x = first.x.min(opposite.x);
                let y = first.y.min(opposite.y);
                let width = Length::from_micrometres(
                    first.x.micrometres().abs_diff(opposite.x.micrometres()),
                );
                let height = Length::from_micrometres(
                    first.y.micrometres().abs_diff(opposite.y.micrometres()),
                );
                self.primitives.push(ScenePrimitive::Rect {
                    rect: SceneRect::try_new(x, y, width, height)?,
                    stroke: Some(stroke),
                    fill: None,
                });
            }
            DocumentationShapeGeometry::Line { start, end } => {
                self.primitives.push(ScenePrimitive::Line {
                    from: self.schematic_point(*start)?,
                    to: self.schematic_point(*end)?,
                    stroke,
                });
            }
            DocumentationShapeGeometry::Polygon { points } => {
                self.primitives.push(ScenePrimitive::Polyline {
                    points: self.schematic_polyline(points)?,
                    closed: true,
                    stroke,
                    fill: None,
                });
            }
            DocumentationShapeGeometry::Arc {
                start,
                through,
                end,
            } => {
                let points = circular_arc_points(*start, *through, *end)?;
                self.primitives.push(ScenePrimitive::Polyline {
                    points: self.schematic_polyline(&points)?,
                    closed: false,
                    stroke,
                    fill: None,
                });
            }
            DocumentationShapeGeometry::Callout {
                tip,
                elbow,
                box_corner,
            } => {
                self.primitives.push(ScenePrimitive::Polyline {
                    points: self.schematic_polyline(&[*tip, *elbow])?,
                    closed: false,
                    stroke,
                    fill: None,
                });
                let first = self.schematic_point(*elbow)?;
                let opposite = self.schematic_point(*box_corner)?;
                self.primitives.push(ScenePrimitive::Rect {
                    rect: SceneRect::try_new(
                        first.x.min(opposite.x),
                        first.y.min(opposite.y),
                        Length::from_micrometres(
                            first.x.micrometres().abs_diff(opposite.x.micrometres()),
                        ),
                        Length::from_micrometres(
                            first.y.micrometres().abs_diff(opposite.y.micrometres()),
                        ),
                    )?,
                    stroke: Some(stroke),
                    fill: None,
                });
            }
        }
        Ok(())
    }

    pub(super) fn plot(&mut self, plot: &SemanticPlot) -> Result<(), HardcopyRenderError> {
        let frame_stroke = StrokeStyle::try_new(
            SemanticColor::Secondary,
            Length::from_micrometres(220),
            StrokePattern::Solid,
            None,
        )?;
        // The frame the plot's strips declare, or for a plot that declares
        // none, its page inset by a margin.
        let frame = match (plot.frames.first(), plot.frames.last()) {
            (Some(first), Some(last)) => {
                let top_left = self.semantic_point(first.minimum)?;
                let bottom_right = self.semantic_point(last.maximum)?;
                SceneRect::try_new(
                    top_left.x,
                    top_left.y,
                    Length::from_micrometres(
                        bottom_right
                            .x
                            .micrometres()
                            .saturating_sub(top_left.x.micrometres()),
                    ),
                    Length::from_micrometres(
                        bottom_right
                            .y
                            .micrometres()
                            .saturating_sub(top_left.y.micrometres()),
                    ),
                )?
            }
            _ => SceneRect::try_new(
                Length::from_micrometres(12_700),
                Length::from_micrometres(12_700),
                Length::from_micrometres(self.extent.width().micrometres().saturating_sub(25_400)),
                Length::from_micrometres(self.extent.height().micrometres().saturating_sub(25_400)),
            )?,
        };
        // Each strip is boxed on its own; a plot that declares no strips is
        // boxed by its page.
        if plot.frames.is_empty() {
            self.primitives.push(ScenePrimitive::Rect {
                rect: frame,
                stroke: Some(frame_stroke),
                fill: None,
            });
        }
        for strip in &plot.frames {
            let (minimum, maximum) = (
                self.semantic_point(strip.minimum)?,
                self.semantic_point(strip.maximum)?,
            );
            self.primitives.push(ScenePrimitive::Rect {
                rect: SceneRect::try_new(
                    minimum.x,
                    minimum.y,
                    Length::from_micrometres(
                        maximum
                            .x
                            .micrometres()
                            .saturating_sub(minimum.x.micrometres()),
                    ),
                    Length::from_micrometres(
                        maximum
                            .y
                            .micrometres()
                            .saturating_sub(minimum.y.micrometres()),
                    ),
                )?,
                stroke: Some(frame_stroke),
                fill: None,
            });
        }
        self.plot_grid(plot, frame)?;
        for (trace, slot) in plot.traces.iter().zip(plot.trace_slots()) {
            let stable_id = format!("trace:{}", trace.trace_id);
            // Solid in its series colour, as the sheet draws it; a page
            // without colour draws the series' own line instead. A companion
            // closes the series before it, thin and dashed in its colour.
            let style = if trace.companion {
                StrokeStyle::try_new(
                    SemanticColor::Trace(slot),
                    Length::from_micrometres(200),
                    StrokePattern::Dashed,
                    None,
                )?
            } else {
                StrokeStyle::try_new(
                    SemanticColor::Trace(slot),
                    Length::from_micrometres(300),
                    StrokePattern::Solid,
                    Some(slot),
                )?
            };
            let stroke = self.mapped_stroke(PrintObjectKind::Trace, &stable_id, style);
            for path in &trace.paths {
                if let [point] = path.as_slice() {
                    self.primitives.push(ScenePrimitive::Circle {
                        center: self.semantic_point(*point)?,
                        radius: Length::from_micrometres(500),
                        stroke: Some(stroke),
                        fill: None,
                    });
                } else if path.len() >= 2 {
                    self.primitives.push(ScenePrimitive::Polyline {
                        points: path
                            .iter()
                            .copied()
                            .map(|point| self.semantic_point(point))
                            .collect::<Result<_, _>>()?,
                        closed: false,
                        stroke,
                        fill: None,
                    });
                }
            }
            self.add_mapping_legend(PrintObjectKind::Trace, &stable_id, stroke)?;
            let mapped_id = self.mapping_stable_id(&stable_id);
            // A series drawn in several lines, as an eye's folds are, is
            // named once.
            if !self.mapping.entries().iter().any(|entry| {
                entry.object().kind() == PrintObjectKind::Trace
                    && entry.object().stable_id() == mapped_id
            }) && !self
                .legend
                .iter()
                .any(|entry| entry.label == trace.key_label() && entry.stroke == stroke)
            {
                self.legend
                    .push(LegendEntry::try_new(trace.key_label(), stroke)?);
            }
        }
        let (cursors, markers): (&[_], &[_]) = if self.cursors_and_markers {
            (&plot.cursors, &plot.markers)
        } else {
            (&[], &[])
        };
        for cursor in cursors {
            let start = self.semantic_point(cursor.start)?;
            let end = self.semantic_point(cursor.end)?;
            let stable_id = format!("cursor:{}", cursor.cursor_id);
            let stroke = self.mapped_stroke(
                PrintObjectKind::Marker,
                &stable_id,
                StrokeStyle::try_new(
                    SemanticColor::Accent,
                    Length::from_micrometres(200),
                    StrokePattern::Dashed,
                    None,
                )?,
            );
            self.primitives.push(ScenePrimitive::Polyline {
                points: vec![start, end],
                closed: false,
                stroke,
                fill: None,
            });
            let label = self.offset_scene_point(end, 600, 2_400)?;
            self.add_text(
                label,
                &cursor.label,
                SceneFont::Monospace,
                2_300,
                stroke.color,
            )?;
            self.add_mapping_legend(PrintObjectKind::Marker, &stable_id, stroke)?;
        }
        for marker in markers {
            let position = marker.position.ok_or_else(|| {
                conversion_error(format!(
                    "plot marker {} has no authenticated physical position",
                    marker.marker_id
                ))
            })?;
            let center = self.semantic_point(position)?;
            let stable_id = format!("marker:{}", marker.marker_id);
            let size = match self.mapped_redundancy(PrintObjectKind::Marker, &stable_id) {
                Some(PrintRedundancy::TriangleWithId { size }) => i64::try_from(size.micrometres())
                    .map_err(|_| conversion_error("mapped marker size exceeds signed geometry"))?,
                _ => 2_500_i64,
            };
            let points = [
                self.offset_scene_point(center, 0, -size)?,
                self.offset_scene_point(center, -size, size)?,
                self.offset_scene_point(center, size, size)?,
            ];
            let stroke = self.mapped_stroke(
                PrintObjectKind::Marker,
                &stable_id,
                StrokeStyle::try_new(
                    SemanticColor::Accent,
                    Length::from_micrometres(250),
                    StrokePattern::Solid,
                    None,
                )?,
            );
            self.primitives.push(ScenePrimitive::Polyline {
                points: points.to_vec(),
                closed: true,
                stroke,
                fill: self.mapped_fill(
                    PrintObjectKind::Marker,
                    &stable_id,
                    Some(SceneFill::solid(stroke.color)),
                ),
            });
            let label = self.offset_scene_point(center, size + 800, -size)?;
            let mapped_marker_id = marker.marker_id.to_string();
            self.add_text(
                label,
                if matches!(
                    self.mapped_redundancy(PrintObjectKind::Marker, &stable_id),
                    Some(PrintRedundancy::TriangleWithId { .. })
                ) {
                    &mapped_marker_id
                } else {
                    &marker.label
                },
                SceneFont::Monospace,
                2_300,
                stroke.color,
            )?;
            self.add_mapping_legend(PrintObjectKind::Marker, &stable_id, stroke)?;
        }
        for caption in &plot.captions {
            use crate::sources::SemanticCaptionAnchor;
            let (anchor, font, size, color) = match caption.anchor {
                SemanticCaptionAnchor::Start => (
                    TextAnchor::Start,
                    SceneFont::Sans,
                    2_300,
                    SemanticColor::Secondary,
                ),
                SemanticCaptionAnchor::End => (
                    TextAnchor::End,
                    SceneFont::Sans,
                    2_300,
                    SemanticColor::Secondary,
                ),
                // The screen letters an abscissa's values 11 px high in its
                // dim text and the name beside them 10 px high in its faint
                // text, whose ink is 110 parts of the dim text's 121 over the
                // panel. The page keeps both: the values' face a pixel
                // smaller, in the values' ink eased toward the paper by as
                // much.
                SemanticCaptionAnchor::Abscissa => (
                    TextAnchor::End,
                    SceneFont::Monospace,
                    10 * crate::sources::AXIS_PIXEL_UM.unsigned_abs(),
                    SemanticColor::Exact(Rgb8::new(106, 116, 125)),
                ),
            };
            self.add_text_placed(
                self.semantic_point(caption.position)?,
                &caption.text,
                font,
                size,
                color,
                (anchor, SceneTextRotation::Upright),
            )?;
        }
        let annotations: &[_] = if self.notes { &plot.annotations } else { &[] };
        for annotation in annotations {
            let position = annotation.position.ok_or_else(|| {
                conversion_error(format!(
                    "plot annotation {} has no authenticated physical position",
                    annotation.annotation_id
                ))
            })?;
            let origin = self.semantic_point(position)?;
            let stable_id = format!("annotation:{}", annotation.annotation_id);
            let stroke = self.mapped_stroke(
                PrintObjectKind::ReviewAnnotation,
                &stable_id,
                StrokeStyle::try_new(
                    SemanticColor::Secondary,
                    Length::from_micrometres(200),
                    StrokePattern::Dotted,
                    None,
                )?,
            );
            if annotation.placed {
                self.add_text(
                    origin,
                    &annotation.text,
                    SceneFont::Sans,
                    2_400,
                    stroke.color,
                )?;
                continue;
            }
            let label = self.offset_scene_point(origin, 4_000, -4_000)?;
            self.primitives.push(ScenePrimitive::Line {
                from: origin,
                to: label,
                stroke,
            });
            // The point itself, marked as the screen marks it: a dot of the
            // screen's 2.5 px radius, where the leader starts.
            self.primitives.push(ScenePrimitive::Circle {
                center: origin,
                radius: Length::from_micrometres(
                    5 * crate::sources::AXIS_PIXEL_UM.unsigned_abs() / 2,
                ),
                stroke: None,
                fill: self.mapped_fill(
                    PrintObjectKind::ReviewAnnotation,
                    &stable_id,
                    Some(SceneFill::solid(stroke.color)),
                ),
            });
            self.add_text(
                label,
                &annotation.text,
                SceneFont::Sans,
                2_400,
                stroke.color,
            )?;
        }
        Ok(())
    }

    pub(super) fn result_summary(
        &mut self,
        summary: &SemanticResultSummary,
        sections: Option<PageSections<'_>>,
    ) -> Result<(), HardcopyRenderError> {
        use crate::sources::result_summary_layout::{
            LaidSummary, SUMMARY_MARGIN_UM, SUMMARY_TITLE_UM, TABLE_TITLE_UM, lay_out_summary,
        };
        let stable_id = format!(
            "layer:result-summary:{}",
            summary.viewer.label().to_ascii_lowercase()
        );
        // A table has no traces, so its page carries no key.
        let stroke = self.mapped_stroke(PrintObjectKind::Layer, &stable_id, StrokeStyle::default());
        let at = |x: u64, y: u64| {
            ScenePoint::new(Length::from_micrometres(x), Length::from_micrometres(y))
        };
        let layout = lay_out_summary(summary);
        if sections
            .as_ref()
            .is_some_and(|sections| sections.pages.len() as u64 != layout.pages)
        {
            return Err(HardcopyRenderError::AggregatePaginationMismatch);
        }
        // The pages are drawn in turn, so each page's primitives are the
        // section the plan prints on its sheet.
        let mut page = 0;
        let mut primitive_start = self.primitives.len();
        for item in layout.items {
            while page < item.page() {
                self.close_page_section(sections.as_ref(), page, primitive_start);
                page += 1;
                primitive_start = self.primitives.len();
            }
            match item {
                LaidSummary::Title { y, text } => self.add_text(
                    at(SUMMARY_MARGIN_UM, y),
                    &text,
                    SceneFont::SansSemibold,
                    SUMMARY_TITLE_UM,
                    stroke.color,
                )?,
                LaidSummary::TableTitle { y, text } => self.add_text(
                    at(SUMMARY_MARGIN_UM, y),
                    &text,
                    SceneFont::SansSemibold,
                    TABLE_TITLE_UM,
                    stroke.color,
                )?,
                LaidSummary::Row {
                    y,
                    height,
                    size,
                    pad,
                    header,
                    cells,
                } => {
                    let font = if header {
                        SceneFont::SansSemibold
                    } else {
                        SceneFont::Monospace
                    };
                    let baseline = y + height * 2 / 3;
                    for cell in cells {
                        self.primitives.push(ScenePrimitive::Rect {
                            rect: SceneRect::try_new(
                                Length::from_micrometres(cell.x),
                                Length::from_micrometres(y),
                                Length::from_micrometres(cell.width),
                                Length::from_micrometres(height),
                            )?,
                            stroke: Some(stroke),
                            fill: None,
                        });
                        let (x, anchor) = if cell.right {
                            (
                                cell.x + cell.width.saturating_sub(pad + cell.slot),
                                TextAnchor::End,
                            )
                        } else {
                            (cell.x + pad, TextAnchor::Start)
                        };
                        self.add_text_placed(
                            at(x, baseline),
                            &cell.text,
                            font,
                            size,
                            stroke.color,
                            (anchor, SceneTextRotation::Upright),
                        )?;
                    }
                }
            }
        }
        while page < layout.pages {
            self.close_page_section(sections.as_ref(), page, primitive_start);
            page += 1;
            primitive_start = self.primitives.len();
        }
        Ok(())
    }

    /// Close `page`, whose primitives run from `primitive_start` to the end,
    /// as the plan's section for it.
    fn close_page_section(
        &mut self,
        sections: Option<&PageSections<'_>>,
        page: u64,
        primitive_start: usize,
    ) {
        let Some(sections) = sections else {
            return;
        };
        let section = &sections.pages[page as usize];
        let (x, y) = section.origin();
        self.aggregate_sections.push(AggregateSection {
            ordinal: section.ordinal(),
            source_key: sections.source_key.to_owned(),
            display_name: sections.display_name.to_owned(),
            content_digest: section.content_digest(),
            origin: ScenePoint::new(x, y),
            extent: section.extent(),
            page_break_before: section.page_break_before(),
            primitive_start,
            primitive_end: self.primitives.len(),
        });
    }

    pub(super) fn report(
        &mut self,
        report: &SemanticReport,
        sections: Option<PageSections<'_>>,
    ) -> Result<(), HardcopyRenderError> {
        use crate::sources::report_layout::{Laid, lay_out};
        const PAGE_GAP: u64 = 5_000;
        let stroke = self.mapped_stroke(
            PrintObjectKind::Layer,
            "layer:report-content",
            StrokeStyle::default(),
        );
        for block in report
            .pages
            .iter()
            .flat_map(|page| page.sections())
            .flat_map(|section| section.blocks())
        {
            authenticate_report_block(report, block)?;
        }
        let layout = lay_out(report);
        if sections
            .as_ref()
            .is_some_and(|sections| sections.pages.len() != layout.pages.len())
        {
            return Err(HardcopyRenderError::AggregatePaginationMismatch);
        }
        for (page_index, page) in layout.pages.iter().enumerate() {
            let top = page_index as u64 * (layout.height + PAGE_GAP);
            let primitive_start = self.primitives.len();
            let at = |x: u64, y: u64| {
                ScenePoint::new(
                    Length::from_micrometres(x),
                    Length::from_micrometres(top + y),
                )
            };
            self.primitives.push(ScenePrimitive::Rect {
                rect: SceneRect::try_new(
                    Length::from_micrometres(0),
                    Length::from_micrometres(top),
                    Length::from_micrometres(layout.width),
                    Length::from_micrometres(layout.height),
                )?,
                stroke: Some(stroke),
                fill: None,
            });
            for item in &page.items {
                match item {
                    Laid::Text {
                        x,
                        y,
                        size,
                        role,
                        text,
                    } => {
                        let font = match role {
                            rspice_fonts::Role::SansSemibold | rspice_fonts::Role::SansMedium => {
                                SceneFont::SansSemibold
                            }
                            rspice_fonts::Role::Mono | rspice_fonts::Role::MonoMedium => {
                                SceneFont::Monospace
                            }
                            rspice_fonts::Role::Sans => SceneFont::Sans,
                        };
                        self.add_text(at(*x, *y), text, font, *size, stroke.color)?;
                    }
                    Laid::Rule { x, y, width, heavy } => {
                        self.primitives.push(ScenePrimitive::Line {
                            from: at(*x, *y),
                            to: at(x + width, *y),
                            stroke: StrokeStyle {
                                width: Length::from_micrometres(if *heavy { 250 } else { 120 }),
                                ..stroke
                            },
                        });
                    }
                    Laid::Figure {
                        figure,
                        x,
                        y,
                        width,
                        height,
                    } => {
                        self.report_figure(
                            &report.figures[*figure],
                            at(*x, *y),
                            (*width, *height),
                        )?;
                    }
                }
            }
            self.close_page_section(sections.as_ref(), page_index as u64, primitive_start);
        }
        self.add_mapping_legend(PrintObjectKind::Layer, "layer:report-content", stroke)?;
        Ok(())
    }
}

/// Refuse a report block print cannot reproduce faithfully, naming it: a
/// reference that is not the one the snapshot authenticated, or a figure
/// whose payload is not the one its block describes.
fn authenticate_report_block(
    report: &SemanticReport,
    block: &ReportBlock,
) -> Result<(), HardcopyRenderError> {
    let block_id = block.id();
    if let Some(reference) = block.kind().reference() {
        let authenticated = report
            .authenticated_references
            .iter()
            .find(|candidate| candidate.block_id == block_id);
        if authenticated.is_none_or(|authenticated| &authenticated.reference != reference) {
            return Err(HardcopyRenderError::UnauthenticatedReportReference(
                block_id.to_string(),
            ));
        }
    }
    let ReportBlockKind::PlotFigure(value) = block.kind() else {
        return Ok(());
    };
    let refuse = |reason| HardcopyRenderError::UnsupportedAuthenticatedReportBlock {
        block: block_id.to_string(),
        reason,
    };
    let figure = report
        .figures
        .iter()
        .find(|figure| figure.block_id == block_id)
        .ok_or_else(|| refuse("has no resolved figure"))?;
    if figure.media_type != rspice_results::report_figure::REPORT_FIGURE_MEDIA_TYPE
        || figure.caption != value.caption
        || figure.alternative_text != value.alternative_text
        || figure.sizing != value.sizing
    {
        return Err(refuse(
            "holds a figure that differs from the one it describes",
        ));
    }
    Ok(())
}

/// The pieces of a rule from `start` to `end` that stand outside `cut`, the
/// span of it something covers: the whole rule, the piece on either side of
/// the cut, or nothing.
fn outside_span(start: i64, end: i64, cut: Option<(i64, i64)>) -> impl Iterator<Item = (i64, i64)> {
    let pieces = match cut {
        Some((from, to)) if from < end && to > start => [(start, from), (to, end)],
        _ => [(start, end), (end, end)],
    };
    pieces.into_iter().filter(|(from, to)| from < to)
}

mod plot_grid;
mod report_figure;
mod schematic_marks;
mod schematic_text;
mod sheet_frame;
mod symbol_document;
mod title_block;

#[cfg(test)]
pub(super) use title_block::PrintedTitleWidth;
