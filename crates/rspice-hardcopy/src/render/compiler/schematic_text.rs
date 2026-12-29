//! Lettering a printed schematic where the canvas letters it.
//!
//! The positions are the shared layout's (`crate::sources::schematic_text`);
//! this sets them in the type and ink the SVG export uses (D1 section 11),
//! hung off their anchors by Plex's metrics, so a printed page and an
//! exported one read the same.

use super::*;
use crate::sources::{SchematicText, SchematicTextClass, SemanticComponent, instance_texts};
use rspice_design::resolved_symbol::ResolvedCellSymbol;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::design_note::{
    DESIGN_NOTE_FONT_WORLD, DESIGN_NOTE_LINE_ADVANCE_WORLD, DESIGN_NOTE_TEXT_OFFSET_WORLD,
    DesignNote, NoteLettering,
};
use rspice_design::schematic::label_layout::{self, LayoutPoint, PlacedText, TextEdge};
use rspice_design::schematic::sheet_values::{SHEET_VALUE_WORLD, SheetValues};
use rspice_design::symbol_generation::fit_pin_name;

/// The print palette's text inks: the light screen tokens the SVG export
/// letters a sheet in, whatever the theme.
pub(in crate::render) const NAME_INK: Rgb8 = Rgb8::new(0x1F, 0x25, 0x28);
pub(in crate::render) const VALUE_INK: Rgb8 = Rgb8::new(0x53, 0x59, 0x5D);
/// Net names, bus declarations and tap slices.
pub(in crate::render) const NET_INK: Rgb8 = Rgb8::new(0x7D, 0x52, 0x00);

/// The values a run solved: the canvas's ink for them on a light ground.
pub(in crate::render) const SOLVED_INK: Rgb8 = Rgb8::new(0x3D, 0x72, 0xA8);

/// A world-unit coordinate in exact micrometres.
fn world_um(value: f32) -> i64 {
    (f64::from(value) * SCHEMATIC_UNIT_UM as f64).round() as i64
}

impl SchematicTextClass {
    const fn font(self) -> SceneFont {
        match self {
            Self::Name => SceneFont::SansSemibold,
            Self::Value => SceneFont::Sans,
            Self::Slice | Self::NetName | Self::ConnectorName => SceneFont::MonospaceMedium,
            Self::PartnerReference => SceneFont::Monospace,
        }
    }

    const fn ink(self) -> Rgb8 {
        match self {
            Self::Name => NAME_INK,
            Self::Value | Self::PartnerReference => VALUE_INK,
            Self::Slice | Self::NetName | Self::ConnectorName => NET_INK,
        }
    }
}

impl SemanticSceneCompiler<'_> {
    /// An instance's name and value, outside its body for every turn and
    /// mirror, as the canvas sets them.
    pub(super) fn instance_labels(
        &mut self,
        semantic: &SemanticComponent,
        labels: SchematicParameterLabelVisibility,
    ) -> Result<(), HardcopyRenderError> {
        for text in instance_texts(semantic, labels) {
            self.schematic_text(&text)?;
        }
        Ok(())
    }

    /// One run of schematic text, a line per line, hung off its world anchor
    /// the way the canvas hangs a galley: justified by its anchor edge, each
    /// baseline Plex's ascent below its line's top, and a run read upward
    /// turned a quarter counter-clockwise about its anchor.
    pub(super) fn schematic_text(
        &mut self,
        text: &SchematicText,
    ) -> Result<(), HardcopyRenderError> {
        self.placed_lines(
            text.placed,
            &text.text,
            text.class.font(),
            text.size_world(),
            SemanticColor::Exact(text.class.ink()),
        )
    }

    /// A note from another tool's drawing, reading `text`, in the
    /// proportional face, every line justified about its point as the
    /// drawing set it.
    pub(super) fn lettered_note(
        &mut self,
        note: &DesignNote,
        lettering: NoteLettering,
        text: &str,
    ) -> Result<(), HardcopyRenderError> {
        let class = SchematicTextClass::Value;
        for (placed, line) in note.lettered_lines(lettering, text) {
            if !line.trim().is_empty() {
                self.placed_lines(
                    placed,
                    line,
                    class.font(),
                    note.lettered_size_world(),
                    SemanticColor::Exact(class.ink()),
                )?;
            }
        }
        Ok(())
    }

    /// A note of the schematic's own, reading `text`, in the mono face and
    /// at the size the canvas letters it: its first line's top the text
    /// offset below its point, each line the line advance below the last,
    /// and every line started by the edge the note is aligned by, the text
    /// offset clear of the point (or centred on it).
    pub(super) fn design_note_lines(
        &mut self,
        note: &DesignNote,
        text: &str,
        ink: SemanticColor,
    ) -> Result<(), HardcopyRenderError> {
        let scale = note.text_scale();
        let size = DESIGN_NOTE_FONT_WORLD * scale;
        let (offset_x, offset_y) = DESIGN_NOTE_TEXT_OFFSET_WORLD;
        let (x, y) = (note.pos.x as f32, note.pos.y as f32);
        let (x, anchor) = match note.align {
            SymbolTextAlign::Left => (x + offset_x, TextAnchor::Start),
            SymbolTextAlign::Center => (x, TextAnchor::Middle),
            SymbolTextAlign::Right => (x - offset_x, TextAnchor::End),
        };
        // A blank line letters nothing but keeps its place, as on the canvas.
        for (index, line) in text.split('\n').enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let top = y + offset_y + index as f32 * DESIGN_NOTE_LINE_ADVANCE_WORLD * scale;
            let baseline = top + label_layout::TEXT_ASCENT_EM * size;
            let origin = self.signed_micrometre_point(world_um(x), world_um(baseline))?;
            self.add_text_placed(
                origin,
                line,
                SceneFont::Monospace,
                world_um(size).unsigned_abs(),
                ink,
                (anchor, SceneTextRotation::Upright),
            )?;
        }
        Ok(())
    }

    /// `text` hung off its anchor, each line on the baseline the canvas sets
    /// it on.
    pub(super) fn placed_lines(
        &mut self,
        placed: PlacedText,
        text: &str,
        font: SceneFont,
        size: f32,
        ink: SemanticColor,
    ) -> Result<(), HardcopyRenderError> {
        let anchor = match placed.horizontal {
            TextEdge::Start => TextAnchor::Start,
            TextEdge::Center => TextAnchor::Middle,
            TextEdge::End => TextAnchor::End,
        };
        let lines = text.lines().collect::<Vec<_>>();
        let LayoutPoint { x, y } = placed.anchor;
        let rotation = if placed.upward {
            SceneTextRotation::CounterClockwise90
        } else {
            SceneTextRotation::Upright
        };
        for (line, baseline) in lines.iter().zip(label_layout::text_baselines(
            y,
            placed.vertical,
            size,
            lines.len(),
        )) {
            // Turned about the anchor, a line's baseline lies right of it.
            let (x, y) = if placed.upward {
                (x + (baseline - y), y)
            } else {
                (x, baseline)
            };
            let origin = self.signed_micrometre_point(world_um(x), world_um(y))?;
            self.add_text_placed(
                origin,
                line,
                font,
                world_um(size).unsigned_abs(),
                ink,
                (anchor, rotation),
            )?;
        }
        Ok(())
    }

    /// The values a run solved, over the rest of the drawing and each on the
    /// paper's own colour, as on the canvas; faded, as there, once the design
    /// has changed since the run.
    pub(super) fn solved_values(
        &mut self,
        solved: &SheetValues,
    ) -> Result<(), HardcopyRenderError> {
        let ink = if solved.out_of_date {
            SemanticColor::Faded(SOLVED_INK)
        } else {
            SemanticColor::Exact(SOLVED_INK)
        };
        let leader = StrokeStyle::try_new(
            ink,
            Length::from_micrometres(world_um(1.0).unsigned_abs()),
            StrokePattern::Solid,
            None,
        )?;
        // The lines first, so each ends under its value's ground.
        for [from, to] in solved.values.iter().filter_map(|value| value.leader) {
            self.primitives.push(ScenePrimitive::Line {
                from: self.layout_point(from)?,
                to: self.layout_point(to)?,
                stroke: leader,
            });
        }
        for value in &solved.values {
            let ground = value.ground();
            let corner = self.layout_point(ground.min)?;
            let side =
                |from: f32, to: f32| Length::from_micrometres(world_um(to - from).unsigned_abs());
            self.primitives.push(ScenePrimitive::Rect {
                rect: SceneRect::try_new(
                    corner.x,
                    corner.y,
                    side(ground.min.x, ground.max.x),
                    side(ground.min.y, ground.max.y),
                )?,
                stroke: None,
                fill: Some(SceneFill::Paper),
            });
            let font = if value.heavy {
                SceneFont::MonospaceMedium
            } else {
                SceneFont::Monospace
            };
            self.placed_lines(value.placed(), &value.text, font, SHEET_VALUE_WORLD, ink)?;
        }
        Ok(())
    }

    /// The names a placed part's symbol letters at its pins, where the canvas
    /// letters them.
    pub(super) fn symbol_pin_names(
        &mut self,
        document: &SymbolDocument,
        component: &Component,
    ) -> Result<(), HardcopyRenderError> {
        let symbol = ResolvedCellSymbol::from_authored_document(document.clone(), &[]);
        let lettered = document.pin_name_size.is_some();
        for pin in symbol.connectable_pins().filter(|pin| !pin.name_hidden) {
            let turned = component.transform_point(symbol.pin_label_anchor(pin));
            let hang = component.pin_name_hang(document, pin);
            let placed = PlacedText {
                anchor: LayoutPoint::new(
                    (component.pos.x + turned.x) as f32,
                    (component.pos.y + turned.y) as f32,
                ),
                horizontal: hang.horizontal,
                vertical: hang.vertical,
                upward: hang.upward,
            };
            let (name, font) = if lettered {
                (pin.name.clone(), SceneFont::Sans)
            } else {
                (fit_pin_name(&pin.name), SceneFont::Monospace)
            };
            self.placed_lines(
                placed,
                &name,
                font,
                document.pin_name_world(),
                SemanticColor::Exact(VALUE_INK),
            )?;
        }
        Ok(())
    }
}
