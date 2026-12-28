//! Drawing a printed schematic's connectivity the way the canvas draws it.
//!
//! A bus is one bold line with its declaration beside it, and a tap takes
//! the canvas's angled breakout with its bit slice at its end, so nets a bus
//! joins read as joined on paper. A net label carries its attachment mark,
//! an off-sheet connector its direction tab, and a port its direction
//! arrow, so nets joined by a name read as joined too. Geometry comes from
//! `rspice_design::schematic` (`bus_route`, `label_layout`, `port_overlay`),
//! the strokes are the SVG export's nominal widths (D1 section 1) and the
//! lettering its classes (section 11).

use super::*;
use crate::sources::{bus_declaration_text, net_label_text, tap_slice_text};
use rspice_design::schematic::{
    bus::{Bus, BusTap},
    bus_route,
    label_layout::{self, LayoutPoint},
    net_label::{NetLabel, NetLabelDrawing},
    port_overlay,
};

/// The print palette's conductor and symbol inks, which the default print
/// mapping also gives the electrical layers.
pub(in crate::render) const WIRE_INK: Rgb8 = ink(crate::sources::WIRE_PRINT_INK);
pub(in crate::render) const SYMBOL_INK: Rgb8 = ink(crate::sources::SYMBOL_PRINT_INK);

const fn ink(rgb: [u8; 3]) -> Rgb8 {
    Rgb8::new(rgb[0], rgb[1], rgb[2])
}

/// A nominal world-unit size in exact micrometres.
pub(super) fn width_um(world: f32) -> Length {
    Length::from_micrometres((f64::from(world) * SCHEMATIC_UNIT_UM as f64).round() as u64)
}

impl SemanticSceneCompiler<'_> {
    /// A single bus path with pin tapers in the mapped conductor ink.
    pub(super) fn schematic_bus(
        &mut self,
        bus: &Bus,
        stroke: StrokeStyle,
        pin_width: Length,
        ends: &bus_route::BusPinEnds,
    ) -> Result<(), HardcopyRenderError> {
        if bus.points.len() >= 2 {
            let mut centreline = bus
                .points
                .iter()
                .map(|point| {
                    (
                        f64::from(point.x) * SCHEMATIC_UNIT_UM as f64,
                        f64::from(point.y) * SCHEMATIC_UNIT_UM as f64,
                    )
                })
                .collect::<Vec<_>>();
            let last = centreline.len() - 1;
            let runs = [(0, centreline[1]), (last, centreline[last - 1])];
            let unit = SCHEMATIC_UNIT_UM as f64;
            for (end, next) in runs {
                if ends.meets(bus, bus.points[end])
                    && let Some(taper) = bus_route::pin_taper(
                        centreline[end],
                        next,
                        stroke.width.micrometres() as f64,
                        pin_width.micrometres() as f64,
                        unit,
                    )
                {
                    centreline[end] = taper.heel;
                    let points = taper
                        .corners
                        .into_iter()
                        .map(|(x, y)| {
                            self.signed_micrometre_point(x.round() as i64, y.round() as i64)
                        })
                        .collect::<Result<_, _>>()?;
                    self.primitives.push(ScenePrimitive::Polyline {
                        points,
                        closed: true,
                        // A polygon needs a stroke. Its fill defines the
                        // whole silhouette, so use the smallest outline.
                        stroke: StrokeStyle::try_new(
                            stroke.color,
                            Length::from_micrometres(1),
                            StrokePattern::Solid,
                            None,
                        )?,
                        fill: Some(SceneFill::solid(stroke.color)),
                    });
                }
            }
            let points = centreline
                .into_iter()
                .map(|(x, y)| self.signed_micrometre_point(x.round() as i64, y.round() as i64))
                .collect::<Result<_, _>>()?;
            self.primitives.push(ScenePrimitive::Polyline {
                points,
                closed: false,
                stroke,
                fill: None,
            });
        }
        if let Some(declaration) = bus_declaration_text(bus) {
            self.schematic_text(&declaration)?;
        }
        Ok(())
    }

    /// A tap along the canvas's route, breakout and all, and the bit it
    /// carries beside its connection point.
    pub(super) fn schematic_bus_tap(
        &mut self,
        tap: &BusTap,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        self.primitives.push(ScenePrimitive::Polyline {
            points: self.schematic_polyline(&bus_route::bus_tap_route_points(tap))?,
            closed: false,
            stroke,
            fill: None,
        });
        self.schematic_text(&tap_slice_text(tap))
    }

    /// A world-unit point of the shared layout in this scene.
    pub(super) fn layout_point(
        &self,
        point: LayoutPoint,
    ) -> Result<ScenePoint, HardcopyRenderError> {
        let um = |value: f32| (f64::from(value) * SCHEMATIC_UNIT_UM as f64).round() as i64;
        self.signed_micrometre_point(um(point.x), um(point.y))
    }

    /// A net label as the canvas draws it: the filled diamond that marks
    /// where it attaches, its name up and right of the mark, and for an
    /// off-sheet connector the tab whose arrow says which way the signal
    /// goes.
    pub(super) fn schematic_net_label(
        &mut self,
        label: &NetLabel,
    ) -> Result<(), HardcopyRenderError> {
        let ink = SemanticColor::Exact(super::schematic_text::NET_INK);
        let layout = label_layout::net_label_layout(label);
        let (x, y) = (label.pos.x as f32, label.pos.y as f32);
        // The diamond an RSpice label attaches by, or the open-pin square of
        // a pin a drawing left open; a flag from a drawing draws neither.
        let (half, open_pin) = (layout.diamond_half, layout.open_pin_half);
        let mark = if half > 0.0 {
            Some((
                [(x, y - half), (x + half, y), (x, y + half), (x - half, y)],
                true,
            ))
        } else if open_pin > 0.0 {
            Some((
                [
                    (x - open_pin, y - open_pin),
                    (x + open_pin, y - open_pin),
                    (x + open_pin, y + open_pin),
                    (x - open_pin, y + open_pin),
                ],
                false,
            ))
        } else {
            None
        };
        if let Some((corners, filled)) = mark {
            let points = corners
                .into_iter()
                .map(|(x, y)| self.layout_point(LayoutPoint::new(x, y)))
                .collect::<Result<_, _>>()?;
            self.primitives.push(ScenePrimitive::Polyline {
                points,
                closed: true,
                // A hairline in the fill's ink, so the mark is its own size.
                stroke: StrokeStyle::try_new(
                    ink,
                    Length::from_micrometres(25),
                    StrokePattern::Solid,
                    None,
                )?,
                fill: filled.then(|| SceneFill::solid(ink)),
            });
        }
        if !layout.name.is_empty() {
            self.schematic_text(&net_label_text(label))?;
        }
        let mut supply = label_layout::supply_glyph_marks(label);
        supply.extend(label_layout::net_label_outline(label));
        supply.extend(label_layout::net_label_leader(label));
        let fills = label_layout::net_label_fills(label);
        if !supply.is_empty() {
            // A supply's stem and bar, or a global label's outline, at the
            // weight of a connector's tab; a drawing's power symbol at the
            // weight of the parts it stands among.
            let width = if matches!(label.drawing, NetLabelDrawing::Artwork(_)) {
                drawing_metrics::SYMBOL_WIDTH_WORLD
            } else {
                label_layout::NET_LABEL_FONT_WORLD
                    * label_layout::LINE_BOX_EM
                    * label_layout::CONNECTOR_TAB_STROKE_PER_HEIGHT
            };
            let stroke = StrokeStyle::try_new(ink, width_um(width), StrokePattern::Solid, None)?;
            for [start, end] in supply {
                self.primitives.push(ScenePrimitive::Line {
                    from: self.layout_point(start)?,
                    to: self.layout_point(end)?,
                    stroke,
                });
            }
        }
        for triangle in fills {
            let points = triangle
                .into_iter()
                .map(|point| self.layout_point(point))
                .collect::<Result<_, _>>()?;
            self.primitives.push(ScenePrimitive::Polyline {
                points,
                closed: true,
                // A hairline in the fill's ink, so the mark is its own size.
                stroke: StrokeStyle::try_new(
                    ink,
                    Length::from_micrometres(25),
                    StrokePattern::Solid,
                    None,
                )?,
                fill: Some(SceneFill::solid(ink)),
            });
        }
        if let Some((tab, direction)) = layout.tab {
            let stroke = StrokeStyle::try_new(
                ink,
                width_um(tab.height() * label_layout::CONNECTOR_TAB_STROKE_PER_HEIGHT),
                StrokePattern::Solid,
                None,
            )?;
            let corners = [
                tab.min,
                LayoutPoint::new(tab.max.x, tab.min.y),
                tab.max,
                LayoutPoint::new(tab.min.x, tab.max.y),
            ]
            .into_iter()
            .map(|corner| self.layout_point(corner))
            .collect::<Result<_, _>>()?;
            self.primitives.push(ScenePrimitive::Polyline {
                points: corners,
                closed: true,
                stroke,
                fill: None,
            });
            for [start, end] in label_layout::connector_tab_marks(
                tab,
                direction,
                label_layout::connector_tab_leads(label),
            ) {
                self.primitives.push(ScenePrimitive::Line {
                    from: self.layout_point(start)?,
                    to: self.layout_point(end)?,
                    stroke,
                });
            }
        }
        Ok(())
    }

    /// The hollow square the canvas marks a pin nothing meets with, centred
    /// on its `terminal` and outlined in `stroke`.
    pub(super) fn open_pin_mark(
        &mut self,
        terminal: SchematicPoint,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let half = drawing_metrics::OPEN_PIN_SIDE_WORLD / 2.0;
        let (x, y) = (terminal.x as f32, terminal.y as f32);
        let points = [(-half, -half), (half, -half), (half, half), (-half, half)]
            .into_iter()
            .map(|(dx, dy)| self.layout_point(LayoutPoint::new(x + dx, y + dy)))
            .collect::<Result<_, _>>()?;
        self.primitives.push(ScenePrimitive::Polyline {
            points,
            closed: true,
            stroke: StrokeStyle {
                pattern: StrokePattern::Solid,
                exact_dash: None,
                exact_dot_spacing: None,
                ..stroke
            },
            fill: None,
        });
        Ok(())
    }

    /// The cross the canvas marks a pin no-connect with, centred on its
    /// `terminal` and drawn in `stroke`.
    pub(super) fn no_connect_mark(
        &mut self,
        terminal: SchematicPoint,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let half = drawing_metrics::NO_CONNECT_HALF_WORLD;
        let (x, y) = (terminal.x as f32, terminal.y as f32);
        for (dx, dy) in [(half, half), (half, -half)] {
            let from = self.layout_point(LayoutPoint::new(x - dx, y - dy))?;
            let to = self.layout_point(LayoutPoint::new(x + dx, y + dy))?;
            self.primitives
                .push(ScenePrimitive::Line { from, to, stroke });
        }
        Ok(())
    }

    /// A port's direction arrow over its body, turned and mirrored with the
    /// symbol variant the body was drawn from, as the canvas draws it.
    pub(super) fn port_direction_marks(
        &mut self,
        library: &SymbolLibrary,
        component: &Component,
        stroke: StrokeStyle,
    ) -> Result<(), HardcopyRenderError> {
        let Some((_, rotation)) = library.get_with_rotation_variant(
            component.kind,
            component.rotation.degrees(),
            component.symbol_variant.as_deref(),
        ) else {
            return Ok(());
        };
        let direction = component
            .port_spec()
            .map(|port| port.direction)
            .unwrap_or_default();
        let place = |point| {
            let point = port_overlay::transform_point(
                point,
                rotation,
                component.mirror_h,
                component.mirror_v,
            );
            LayoutPoint::new(
                component.pos.x as f32 + point.x,
                component.pos.y as f32 + point.y,
            )
        };
        for segment in port_overlay::direction_segments(direction) {
            self.primitives.push(ScenePrimitive::Line {
                from: self.layout_point(place(segment.start))?,
                to: self.layout_point(place(segment.end))?,
                stroke,
            });
        }
        Ok(())
    }
}
