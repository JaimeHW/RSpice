//! The active sheet's objects near a place.
//!
//! What the pointer is on is asked on every frame it moves. Only an object
//! drawn near it can be the answer, so each question is put to the objects
//! whose bounds reach there, found in the canvas cache's bins. Without a
//! current cache the whole sheet is asked, which gives the same answer.

use super::{
    coordinates::screen_to_schematic, design_view::DesignView, drawing::probe_flag_name,
    instance_text::lettering_boxes, net_labels, symbol_context::SchematicSymbolContext,
    viewport::Viewport,
};
use crate::session::bins::Bins;
use rspice_design::schematic::{
    component::Component, component_display::SchematicParameterLabelVisibility,
    net_label::NetLabel, probe::SchematicProbe, wire::Wire,
};
use rspice_design_model::Point;

/// A box of world space, its edges included.
#[derive(Debug, Clone, Copy)]
pub struct Reach {
    min: Point,
    max: Point,
}

impl Reach {
    /// The box that holds every point within `radius` of `centre`.
    pub fn around(centre: Point, radius: i32) -> Self {
        Self {
            min: Point::new(
                centre.x.saturating_sub(radius),
                centre.y.saturating_sub(radius),
            ),
            max: Point::new(
                centre.x.saturating_add(radius),
                centre.y.saturating_add(radius),
            ),
        }
    }

    /// The box that holds everything drawn within `points` of `pointer`.
    pub fn on_screen(viewport: &Viewport, pointer: egui::Pos2, points: f32) -> Self {
        // One unit more, for the pointer's place rounded to whole units.
        let radius = points / viewport.zoom.max(f32::EPSILON) + 1.0;
        Self::around(screen_to_schematic(viewport, pointer), radius.ceil() as i32)
    }

    /// This box grown to hold `point` too.
    pub fn holding(self, point: Point) -> Self {
        let (min, max) = hull([self.min, self.max, point]);
        Self { min, max }
    }

    pub fn contains(self, point: Point) -> bool {
        (self.min.x..=self.max.x).contains(&point.x) && (self.min.y..=self.max.y).contains(&point.y)
    }
}

/// The smallest box that holds `points`: an empty one, its corners the wrong
/// way round, for none.
fn hull(points: impl IntoIterator<Item = Point>) -> (Point, Point) {
    points.into_iter().fold(
        (
            Point::new(i32::MAX, i32::MAX),
            Point::new(i32::MIN, i32::MIN),
        ),
        |(min, max), point| {
            (
                Point::new(min.x.min(point.x), min.y.min(point.y)),
                Point::new(max.x.max(point.x), max.y.max(point.y)),
            )
        },
    )
}

/// All that a pick can take of `part`: its artwork, its pin ends, and its
/// name and value where the canvas letters them.
fn part_extent(
    part: &Component,
    symbols: &SchematicSymbolContext,
    labels: SchematicParameterLabelVisibility,
) -> (Point, Point) {
    let (min, max) = symbols.component_bounds(part);
    let lettering = lettering_boxes(part, symbols, labels);
    let lettering = lettering.into_iter().flat_map(|area| {
        [
            Point::new(area.min.x.floor() as i32, area.min.y.floor() as i32),
            Point::new(area.max.x.ceil() as i32, area.max.y.ceil() as i32),
        ]
    });
    hull(
        [min, max]
            .into_iter()
            .chain(symbols.terminal_points(part))
            .chain(lettering),
    )
}

/// All that a pick can take of `label`. A pick reads the shaped name, which
/// can run past the box the name's length gives it and may be turned about
/// its corner, so the box is grown by its own length all round.
fn label_extent(label: &NetLabel) -> (Point, Point) {
    let (min, max) = net_labels::world_bounds(label);
    let grown = (max.x.saturating_sub(min.x)).max(max.y.saturating_sub(min.y));
    hull([
        Reach::around(min, grown).min,
        Reach::around(max, grown).max,
        label.pos,
    ])
}

fn probe_extent(probe: &SchematicProbe) -> (Point, Point) {
    probe.drawn_bounds(probe_flag_name(probe).chars().count())
}

impl<'a> DesignView<'a> {
    /// The objects of `list` that `found` names and this sheet draws.
    fn drawn_among<T>(
        &self,
        list: &'a [T],
        found: Vec<usize>,
        id: impl Fn(&T) -> u64,
    ) -> Vec<&'a T> {
        found
            .into_iter()
            .filter_map(|index| list.get(index))
            .filter(|object| self.object_is_visible(id(object)))
            .collect()
    }

    /// This sheet's parts with artwork, a pin end or lettering in `reach`, in
    /// document order.
    pub fn parts_within(
        &self,
        symbols: &SchematicSymbolContext,
        reach: Reach,
    ) -> Vec<&'a Component> {
        let parts = &self.document.components;
        let Some(cache) = self.canvas_cache else {
            return self.visible_objects(parts, |part| part.id);
        };
        let labels = self.parameter_labels;
        let bins = cache.part_bins((symbols.revision(), labels), || {
            parts
                .iter()
                .map(|part| part_extent(part, symbols, labels))
                .collect()
        });
        self.drawn_among(parts, bins.touching(reach.min, reach.max), |part| part.id)
    }

    /// This sheet's net labels drawn in `reach`, in document order. A label's
    /// marks have a smallest size on the screen, which `reach` allows for
    /// ([`net_labels::PICK_REACH_POINTS`]).
    pub fn labels_within(&self, reach: Reach) -> Vec<&'a NetLabel> {
        let labels = &self.document.net_labels;
        let Some(cache) = self.canvas_cache else {
            return self.visible_objects(labels, |label| label.id);
        };
        let bins = cache.label_bins(|| labels.iter().map(label_extent).collect::<Bins>());
        self.drawn_among(labels, bins.touching(reach.min, reach.max), |label| {
            label.id
        })
    }

    /// This sheet's probes drawn in `reach`, in document order. A probe's dot
    /// has a smallest size on the screen, which `reach` allows for
    /// ([`super::drawing::PROBE_PICK_REACH_POINTS`]).
    pub fn probes_within(&self, reach: Reach) -> Vec<&'a SchematicProbe> {
        let probes = &self.document.probes;
        let Some(cache) = self.canvas_cache else {
            return self.visible_objects(probes, |probe| probe.id);
        };
        let bins = cache.probe_bins(|| probes.iter().map(probe_extent).collect::<Bins>());
        self.drawn_among(probes, bins.touching(reach.min, reach.max), |probe| {
            probe.id
        })
    }

    /// This sheet's wires that may pass through `reach`, in document order.
    pub fn wires_within(&self, reach: Reach) -> Vec<&'a Wire> {
        let wires = &self.document.wires;
        let Some(cache) = self.canvas_cache else {
            return self.visible_objects(wires, |wire| wire.id);
        };
        let found = cache.wires.touching(reach.min, reach.max);
        self.drawn_among(wires, found, |wire| wire.id)
    }

    /// This sheet's topmost part with a pin end at `point`, else its topmost
    /// part drawn there.
    pub fn part_at(&self, symbols: &SchematicSymbolContext, point: Point) -> Option<u64> {
        let near = self.parts_within(symbols, Reach::around(point, 0));
        symbols.component_at_resolved_symbol(&near, point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{EditorSession, selection::SchematicSelectionFilter};
    use crate::view::{
        pointer_target::{PointerHit, PointerQuery, pointer_targets_all},
        snap_resolution::{nearest_active_wire_screen_hit, target_acquisition_radius},
    };
    use egui::{Pos2, Rect, Vec2};
    use rspice_design::schematic::{
        component_type::ComponentType,
        document::SchematicDocument,
        net_label::{Junction, NetLabelSide, SupplyGlyph},
    };
    use rspice_design_model::design_management::{
        CrossSheetPortDirection, SheetCatalog, SheetDefinition, SheetTextVariables,
    };
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// A drawing of two sheets, every fifth object on the second, with
    /// labels of every form and names from one letter to forty.
    fn two_sheets() -> (SchematicDocument, SheetCatalog) {
        let mut document = SchematicDocument::default();
        let kinds = [
            ComponentType::Resistor,
            ComponentType::Nmos,
            ComponentType::VoltageSource,
            ComponentType::Capacitor,
        ];
        for index in 0..12_u64 {
            let at = Point::new(
                90 * i32::try_from(index % 4).unwrap(),
                110 * i32::try_from(index / 4).unwrap(),
            );
            let kind = kinds[usize::try_from(index % 4).unwrap()];
            let mut part = Component::new(1 + index, kind, at);
            part.name = format!("PART{index}");
            part.value = "2.2k".to_owned();
            document.components.push(part);
            document.wires.push(Wire::new(
                100 + index,
                vec![at + Point::new(20, 45), at + Point::new(70, 45)],
            ));
            let at = at + Point::new(45, 45);
            document.junctions.push(Junction::new(200 + index, at));
            let name = "n".repeat(1 + usize::try_from(index).unwrap() * 3);
            let mut label = match index % 4 {
                0 => NetLabel::new(300 + index, at, &name),
                1 => NetLabel::supply(300 + index, at, &name, SupplyGlyph::Bar),
                2 => NetLabel::off_sheet(300 + index, at, &name, CrossSheetPortDirection::Output),
                _ => NetLabel::new(300 + index, at, &"\u{7535}\u{538b}".repeat(4)),
            };
            if index % 8 == 6 {
                label.side = NetLabelSide::Above;
            }
            document.net_labels.push(label);
            document.probes.push(
                SchematicProbe::new(400 + index, at + Point::new(-20, 0), "V(out)", None).unwrap(),
            );
        }
        let mut catalog = SheetCatalog::default();
        let mut sheets = Vec::new();
        for page in [1, 2] {
            let definition = SheetDefinition {
                name: format!("Sheet {page}"),
            };
            let after = sheets.last().copied();
            sheets.push(catalog.create_sheet(definition, after).unwrap());
        }
        let second = [1, 100, 200, 300, 400]
            .into_iter()
            .flat_map(|first| [first, first + 5, first + 10]);
        catalog
            .assign_objects(catalog.revision(), sheets[1], second)
            .unwrap();
        catalog.set_active(sheets[0]).unwrap();
        (document, catalog)
    }

    /// A pick that asks only the objects near the pointer takes what one that
    /// asks the whole sheet takes, in the same order, at every zoom.
    #[test]
    fn a_pick_near_the_pointer_takes_what_a_pick_over_the_sheet_takes() {
        let (document, catalog) = two_sheets();
        let mut session = EditorSession::default();
        session.ensure_canvas_cache(&document, 1);
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        let symbols = SchematicSymbolContext::default();
        let mut hits = 0;
        for zoom in [0.12, 0.4, 1.0, 3.0] {
            let viewport = Viewport {
                offset: Pos2::new(60.0, 60.0),
                zoom,
                bounds: Rect::from_min_size(Pos2::ZERO, Vec2::splat(1200.0)),
            };
            for step in 0..2_500 {
                let world = Vec2::new((step % 50) as f32 * 9.0, (step / 50) as f32 * 8.0);
                let pointer = viewport.offset + (world - Vec2::new(60.0, 70.0)) * zoom;
                let raw = screen_to_schematic(&viewport, pointer);
                let at = |canvas_cache| {
                    let view = DesignView {
                        document: &document,
                        canvas_cache,
                        sheet_catalog: Some(&catalog),
                        parameter_labels: SchematicParameterLabelVisibility::NamesAndValues,
                    };
                    let query = PointerQuery {
                        hit: PointerHit::new(raw, raw),
                        radius: target_acquisition_radius(&viewport),
                        position: pointer,
                    };
                    (
                        pointer_targets_all(
                            &view,
                            query,
                            SchematicSelectionFilter::default(),
                            &symbols,
                            &ctx,
                            &viewport,
                            SheetTextVariables::default,
                        ),
                        nearest_active_wire_screen_hit(
                            &view,
                            &session.snap_engine,
                            &viewport,
                            pointer,
                        )
                        .map(|hit| (hit.wire_id, hit.attachment)),
                        view.pin_end_near(&symbols, raw, query.radius),
                        view.part_at(&symbols, raw),
                    )
                };
                let near = at(Some(session.canvas_cache(1).expect("built")));
                hits += near.0.len();
                assert_eq!(near, at(None), "pointer at {pointer:?}, zoom {zoom}");
            }
        }
        assert!(hits > 2_000, "the pointer went over the drawing: {hits}");
    }

    /// On a large sheet a question about one place is put to what lies there.
    #[test]
    fn a_pick_on_a_large_sheet_asks_only_the_objects_near_it() {
        let mut document = SchematicDocument::default();
        for index in 0..4_000_u64 {
            let at = Point::new(
                120 * i32::try_from(index % 80).unwrap(),
                160 * i32::try_from(index / 80).unwrap(),
            );
            let part = Component::new(1 + index, ComponentType::Resistor, at);
            document.components.push(part);
            let label = NetLabel::new(10_000 + index, at + Point::new(0, 60), "node");
            document.net_labels.push(label);
        }
        let mut session = EditorSession::default();
        session.ensure_canvas_cache(&document, 1);
        let view = DesignView {
            document: &document,
            canvas_cache: session.canvas_cache(1),
            sheet_catalog: None,
            parameter_labels: SchematicParameterLabelVisibility::NamesAndValues,
        };
        let symbols = SchematicSymbolContext::default();
        let reach = Reach::around(Point::new(4_800, 4_000), 10);
        let parts = view.parts_within(&symbols, reach);
        assert!((1..=6).contains(&parts.len()), "{} parts", parts.len());
        let labels = view.labels_within(reach);
        assert!((1..=6).contains(&labels.len()), "{} labels", labels.len());
    }
}
