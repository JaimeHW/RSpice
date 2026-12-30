//! The part of the drawing the pointer does not change, kept as it was last
//! painted.
//!
//! Wires, symbols, junctions and names change with the drawing, the view, the
//! selection and what the host lays over them, and not with the pointer. On a
//! sheet of thousands of parts, walking them and turning them into triangles
//! was most of every frame. They are painted once into a mesh for each layer,
//! which is painted again while everything it was painted from stands still,
//! and moved where a pan moves it. What follows the pointer, and the values
//! of a run, are painted live between and over the layers.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};

use egui::{
    Color32, Galley, Id, LayerId, Order, Painter, Pos2, Rect, Shape, Vec2,
    epaint::{ClippedShape, Primitive, TessellationOptions},
};
use rspice_design::schematic::{
    component_display::SchematicParameterLabelVisibility, off_sheet_references::PartnerReference,
    selection::Selection,
};
use rspice_design_model::Point;
use rspice_ui_kit::palette::Palette;
use std::collections::{HashMap, HashSet};

use super::{CULL_MARGIN, FollowerDrive, Viewport};
use crate::session::{
    drawing_inputs::DrawingInputs, net_highlight::NetHighlightState,
    selection::SchematicSelectionFilter, visibility::SchematicNetHighlighting,
};
use crate::view::symbol_context::SelectionWindow;

/// The layers of the still drawing, from the bottom up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layer {
    /// Buses, wires and bus taps.
    Conductors,
    /// Parts, and the junctions over them.
    Parts,
    /// Net labels, over the values of a run.
    Names,
}

/// What each [`Layer`] paints, in their order.
pub(super) type Layers = Arc<[Vec<Shape>; 3]>;

/// A painter for each [`Layer`], in their order.
pub(super) type LayerPainters = [Painter; 3];

/// The world rect a paint must cover: left, top, right and bottom.
pub(super) type WorldRect = (f32, f32, f32, f32);

/// The letters a paint was laid out with. The atlas they are drawn from grows,
/// which moves them in it, and is made afresh once it is full.
#[derive(Debug, Clone)]
pub(super) struct Letters {
    atlas: [usize; 2],
    /// Laid out again only for a new atlas.
    laid: Arc<Galley>,
}

impl Letters {
    pub(super) fn of(painter: &Painter) -> Self {
        let font = egui::FontId::monospace(10.0);
        painter.fonts_mut(|fonts| Self {
            laid: fonts.layout_no_wrap("x".to_owned(), font, Color32::PLACEHOLDER),
            atlas: fonts.font_image_size(),
        })
    }
}

impl PartialEq for Letters {
    fn eq(&self, other: &Self) -> bool {
        self.atlas == other.atlas && Arc::ptr_eq(&self.laid, &other.laid)
    }
}

/// Everything the still drawing is painted from but the pan, which moves it.
#[derive(Clone, PartialEq)]
pub(super) struct StillKey<'a> {
    pub(super) drawing: DrawingInputs,
    pub(super) zoom: f32,
    pub(super) corner: Pos2,
    pub(super) pixels_per_point: f32,
    pub(super) palette: Palette,
    pub(super) tessellation: TessellationOptions,
    pub(super) letters: Letters,
    /// The library the built-in symbols are drawn from, by its place: it is
    /// loaded once.
    pub(super) library: Option<usize>,
    pub(super) parameter_labels: SchematicParameterLabelVisibility,
    pub(super) net_highlighting: SchematicNetHighlighting,
    pub(super) net_highlight: Cow<'a, NetHighlightState>,
    pub(super) selection: Cow<'a, Selection>,
    /// The rubber band, which draws what its release will select.
    pub(super) band: Option<(SelectionWindow, SchematicSelectionFilter)>,
    pub(super) drawn_elsewhere: Option<u64>,
    /// The label whose name is being moved, which is painted live.
    pub(super) moving_name: Option<u64>,
    pub(super) net_class_colors: Arc<HashMap<u64, Color32>>,
    pub(super) wire_traces: Arc<HashMap<u64, (Color32, bool)>>,
    pub(super) open_pins: Arc<HashMap<u64, Vec<Point>>>,
    pub(super) stale_instances: Arc<HashSet<u64>>,
    pub(super) off_sheet_references: Arc<HashMap<u64, PartnerReference>>,
    pub(super) swept_values: Cow<'a, HashMap<u64, String>>,
    pub(super) drives: Cow<'a, HashMap<u64, FollowerDrive>>,
}

impl StillKey<'_> {
    fn into_owned(self) -> StillKey<'static> {
        StillKey {
            net_highlight: Cow::Owned(self.net_highlight.into_owned()),
            selection: Cow::Owned(self.selection.into_owned()),
            swept_values: Cow::Owned(self.swept_values.into_owned()),
            drives: Cow::Owned(self.drives.into_owned()),
            ..self
        }
    }
}

/// The still drawing last painted, and what it was painted from.
struct Held {
    key: StillKey<'static>,
    offset: Pos2,
    /// What of the sheet it covers.
    covers: WorldRect,
    layers: Layers,
    /// The same where the last pan moved it.
    panned: Option<(Pos2, Layers)>,
}

impl Held {
    fn covers(&self, view: WorldRect) -> bool {
        self.covers.0 <= view.0
            && self.covers.1 <= view.1
            && self.covers.2 >= view.2
            && self.covers.3 >= view.3
    }

    /// The layers with the sheet at `offset`. An offset is a whole number of
    /// pixels, so what was laid on pixels stays on them.
    fn at(&mut self, offset: Pos2) -> Layers {
        if offset == self.offset {
            self.panned = None;
            return Arc::clone(&self.layers);
        }
        if let Some((_, layers)) = self.panned.as_ref().filter(|(at, _)| *at == offset) {
            return Arc::clone(layers);
        }
        let by = offset - self.offset;
        let moved = self.layers.each_ref().map(|shapes| {
            let shapes = shapes.iter().cloned();
            shapes.map(|shape| moved(shape, by)).collect::<Vec<_>>()
        });
        let layers = Layers::new(moved);
        self.panned = Some((offset, Arc::clone(&layers)));
        layers
    }
}

/// `shape` moved by `by`. A text's letters stay as they were laid out.
fn moved(mut shape: Shape, by: Vec2) -> Shape {
    if let Shape::Text(text) = &mut shape {
        text.pos += by;
    } else {
        shape.translate(by);
    }
    shape
}

/// Holds the still drawing across frames. Behind a lock because the canvas
/// paints through shared borrows. A clone holds nothing, so a copied session
/// never paints another's drawing.
#[derive(Default)]
pub(super) struct StillPicture {
    held: Mutex<Option<Held>>,
}

impl Clone for StillPicture {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for StillPicture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let shapes = held
            .as_ref()
            .map(|held| held.layers.each_ref().map(Vec::len));
        formatter
            .debug_struct("StillPicture")
            .field("shapes", &shapes)
            .finish()
    }
}

impl StillPicture {
    /// The layers painted from `key`: the held ones if they were and cover
    /// what `viewport` shows, else as `paint` paints them, turned into
    /// triangles and held. A pan that runs out of what is held has half a
    /// window more painted on every side, so the next steps only move it.
    pub(super) fn layers(
        &self,
        painter: &Painter,
        viewport: &Viewport,
        key: StillKey<'_>,
        paint: impl FnOnce(&LayerPainters, WorldRect),
    ) -> Layers {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let view = viewport.visible_world_rect(CULL_MARGIN);
        let same = held.as_mut().filter(|held| held.key == key);
        let panned = same.is_some();
        if let Some(held) = same.filter(|held| held.covers(view)) {
            return held.at(viewport.offset);
        }
        let more = if panned { 0.5 } else { 0.0 };
        let (more_x, more_y) = ((view.2 - view.0) * more, (view.3 - view.1) * more);
        let covers = (
            view.0 - more_x,
            view.1 - more_y,
            view.2 + more_x,
            view.3 + more_y,
        );
        let layers = Layers::new(
            record(painter, |painters| paint(painters, covers))
                .map(|shapes| triangles(painter, shapes)),
        );
        *held = Some(Held {
            key: key.into_owned(),
            offset: viewport.offset,
            covers,
            layers: Arc::clone(&layers),
            panned: None,
        });
        layers
    }
}

/// What `paint` paints on each layer, none of it on the screen.
pub(super) fn record(painter: &Painter, paint: impl FnOnce(&LayerPainters)) -> [Vec<Shape>; 3] {
    let ids = [Layer::Conductors, Layer::Parts, Layer::Names].map(|layer| {
        let id = Id::new(("rspice.schematic.still", layer as usize));
        LayerId::new(Order::Background, id)
    });
    // Neither clipped nor faded: what is recorded is painted later, and is then.
    let painters = ids.map(|id| Painter::new(painter.ctx().clone(), id, Rect::EVERYTHING));
    paint(&painters);
    let lists =
        (painter.ctx()).graphics_mut(|graphics| ids.map(|id| std::mem::take(graphics.entry(id))));
    lists.map(|list| {
        let shapes = list.all_entries().map(|clipped| clipped.shape.clone());
        shapes.collect()
    })
}

/// `shapes` with each run of them between two texts turned into triangles, as
/// egui turns them. A text stays one: its letters are laid out already.
fn triangles(painter: &Painter, shapes: Vec<Shape>) -> Vec<Shape> {
    let mut kept = Vec::new();
    let mut run = Vec::new();
    let turn = |run: &mut Vec<ClippedShape>, kept: &mut Vec<Shape>| {
        if run.is_empty() {
            return;
        }
        let (ctx, ppp) = (painter.ctx(), painter.pixels_per_point());
        for clipped in ctx.tessellate(std::mem::take(run), ppp) {
            if let Primitive::Mesh(mesh) = clipped.primitive {
                kept.push(Shape::mesh(mesh));
            }
        }
    };
    for shape in shapes {
        if matches!(shape, Shape::Text(_)) {
            turn(&mut run, &mut kept);
            kept.push(shape);
        } else {
            run.push(ClippedShape {
                clip_rect: Rect::EVERYTHING,
                shape,
            });
        }
    }
    turn(&mut run, &mut kept);
    kept
}

#[cfg(test)]
mod tests {
    use rspice_design::schematic::{
        component::Component, component_type::ComponentType, document::SchematicDocument,
        label_layout::PartnerReferencePlace, net_label::Junction, net_label::NetLabel, wire::Wire,
    };
    use rspice_design_model::design_management::{CrossSheetPortDirection, SheetTextVariables};
    use rspice_ui_kit::{
        raster::{Canvas, HeadlessContext as _, rasterize},
        theme::Theme,
        tokens::Mode,
    };

    use super::super::{
        DesignView, KeptScene, PointerTarget, ProbeVisualStatus, SceneMemo, SceneOverlays,
        SceneSymbols, SceneView, SchematicSymbolContext, SolvedValues, draw_content,
    };
    use super::*;
    use crate::{session::EditorSession, symbols::SymbolLibrary};

    const SIZE: Vec2 = Vec2::new(360.0, 240.0);
    const RESISTOR: u64 = 1;
    const SOURCE: u64 = 2;
    const WIRE: u64 = 3;
    const NAME: u64 = 6;
    const CONNECTOR: u64 = 7;

    /// What a scene is painted from, each part of which a test changes.
    struct Scene {
        library: SymbolLibrary,
        document: SchematicDocument,
        version: u64,
        editor: EditorSession,
        viewport: Viewport,
        parameter_labels: SchematicParameterLabelVisibility,
        net_highlighting: SchematicNetHighlighting,
        hover: Option<PointerTarget>,
        drawn_elsewhere: Option<u64>,
        net_name_motion: Option<(u64, Point)>,
        net_class_colors: Arc<HashMap<u64, Color32>>,
        wire_traces: Arc<HashMap<u64, (Color32, bool)>>,
        open_pins: Arc<HashMap<u64, Vec<Point>>>,
        stale_instances: Arc<HashSet<u64>>,
        off_sheet_references: Arc<HashMap<u64, PartnerReference>>,
        swept_values: HashMap<u64, String>,
        drives: HashMap<u64, FollowerDrive>,
    }

    impl Scene {
        fn new() -> Self {
            let part = |id, kind, x, name, value| {
                Component::new(id, kind, Point::new(x, 70)).with_name_value(name, value)
            };
            let output = CrossSheetPortDirection::Output;
            Self {
                library: SymbolLibrary::load_embedded().expect("the symbols load"),
                document: SchematicDocument {
                    components: vec![
                        part(RESISTOR, ComponentType::Resistor, 80, "R1", "1k"),
                        part(SOURCE, ComponentType::VoltageSource, 220, "V1", "5"),
                    ],
                    wires: vec![
                        Wire::segment(WIRE, Point::new(40, 140), Point::new(160, 140)),
                        Wire::segment(4, Point::new(100, 140), Point::new(100, 200)),
                    ],
                    junctions: vec![Junction::new(5, Point::new(100, 140))],
                    net_labels: vec![
                        NetLabel::new(NAME, Point::new(140, 140), "OUT"),
                        NetLabel::off_sheet(CONNECTOR, Point::new(220, 180), "LINK", output),
                    ],
                    ..SchematicDocument::default()
                },
                version: 1,
                editor: EditorSession::default(),
                viewport: Viewport {
                    offset: Pos2::new(10.0, 10.0),
                    zoom: 1.0,
                    bounds: Rect::from_min_size(Pos2::ZERO, SIZE),
                },
                parameter_labels: SchematicParameterLabelVisibility::default(),
                net_highlighting: SchematicNetHighlighting::SelectedNet,
                hover: None,
                drawn_elsewhere: None,
                net_name_motion: None,
                net_class_colors: Arc::default(),
                wire_traces: Arc::default(),
                open_pins: Arc::default(),
                stale_instances: Arc::default(),
                off_sheet_references: Arc::default(),
                swept_values: HashMap::new(),
                drives: HashMap::new(),
            }
        }

        /// The picture of it, painted with what `memo` holds.
        fn painted(&self, ctx: &egui::Context, memo: Option<&SceneMemo>) -> Canvas {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
                ..egui::RawInput::default()
            };
            let symbols = SchematicSymbolContext::default();
            let output = ctx.run_headless(input, |ui| {
                draw_content(
                    ui.painter(),
                    self.viewport.bounds,
                    &self.viewport,
                    &SceneView {
                        design: DesignView {
                            document: &self.document,
                            canvas_cache: None,
                            sheet_catalog: None,
                            parameter_labels: self.parameter_labels,
                        },
                        editor: &self.editor,
                        net_highlighting: self.net_highlighting,
                        parameter_labels: self.parameter_labels,
                        hover_wire_vertex: None,
                        selection_filter: SchematicSelectionFilter::default(),
                        hover: self.hover,
                        drawn_elsewhere: self.drawn_elsewhere,
                        net_name_motion: self.net_name_motion,
                        kept: memo.map(|memo| KeptScene {
                            memo,
                            drawing: DrawingInputs {
                                content: self.version,
                                symbol_revision: 0,
                                active_sheet: None,
                                sheet_catalog_revision: None,
                            },
                        }),
                    },
                    SceneSymbols {
                        library: Some(&self.library),
                        context: &symbols,
                    },
                    SceneOverlays {
                        net_class_colors: &self.net_class_colors,
                        operating_point: SolvedValues::default(),
                        operating_point_stale: false,
                        probe_status: &|_| ProbeVisualStatus::Materialized,
                        selected_trace_expression: &|| None,
                        wire_traces: &self.wire_traces,
                        probe_trace: &|_| None,
                        open_pins: &self.open_pins,
                        stale_instances: &self.stale_instances,
                        off_sheet_references: &self.off_sheet_references,
                        swept_values: &self.swept_values,
                        drives: &self.drives,
                    },
                    SheetTextVariables::default,
                );
            });
            rasterize(ctx, SIZE, &output)
        }
    }

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        Theme::default().apply(&ctx);
        for _ in 0..2 {
            let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        }
        ctx
    }

    /// How many pixels two pictures differ in, by more than the rounding of
    /// an edge that was moved rather than painted in place.
    fn differing(one: &Canvas, other: &Canvas) -> usize {
        let all = |canvas: &Canvas| {
            let all = canvas.pixels_in(Rect::from_min_size(Pos2::ZERO, SIZE));
            all.collect::<Vec<_>>()
        };
        let apart = |(one, other): &(Color32, Color32)| {
            let pairs = one.to_array().into_iter().zip(other.to_array());
            pairs
                .into_iter()
                .any(|(one, other)| one.abs_diff(other) > 2)
        };
        (all(one).into_iter().zip(all(other)))
            .filter(|pair| apart(pair))
            .count()
    }

    fn held(memo: &SceneMemo) -> Layers {
        let held = memo.still.held.lock().expect("held");
        Arc::clone(&held.as_ref().expect("painted").layers)
    }

    type Change = (&'static str, fn(&mut Scene, &egui::Context));

    /// Whatever the drawing is painted from is changed alone, one thing after
    /// another: each time the picture changes, and is the one a drawing
    /// painted afresh gives.
    #[test]
    fn a_kept_drawing_is_painted_again_for_every_input_that_changes() {
        const PINK: Color32 = Color32::from_rgb(230, 40, 170);
        let changes: [Change; 20] = [
            ("the drawing", |scene, _| {
                scene.document.components[0].pos.y += 10;
                scene.version += 1;
            }),
            ("the zoom", |scene, _| scene.viewport.zoom = 1.1),
            ("the place of the canvas", |scene, _| {
                scene.viewport.bounds.min.x += 6.0;
            }),
            ("the theme", |_, ctx| {
                let light = Theme {
                    mode: Mode::Light,
                    ..Theme::default()
                };
                light.apply(ctx);
            }),
            ("smooth edges", |_, ctx| {
                ctx.tessellation_options_mut(|options| options.feathering = false);
            }),
            ("the names and values", |scene, _| {
                scene.parameter_labels = SchematicParameterLabelVisibility::ValuesOnly;
            }),
            ("the lit net", |scene, _| {
                (scene.editor.net_highlight).highlight_wires(HashSet::from([WIRE]));
            }),
            ("what is lit", |scene, _| {
                scene.net_highlighting = SchematicNetHighlighting::NetClassColors;
            }),
            ("the class colours", |scene, _| {
                scene.net_class_colors = Arc::new(HashMap::from([(WIRE, PINK)]));
            }),
            ("the selection", |scene, _| {
                scene.editor.selection.select_component(RESISTOR);
            }),
            ("a band", |scene, _| {
                let band = &mut scene.editor.selection_rect;
                band.start_at(Point::new(170, 10));
                band.update(Point::new(280, 150));
            }),
            ("the band let go", |scene, _| {
                scene.editor.selection_rect = Default::default();
            }),
            ("the plotted traces", |scene, _| {
                scene.wire_traces = Arc::new(HashMap::from([(WIRE, (PINK, true))]));
            }),
            ("the open pins", |scene, _| {
                let open = vec![Point::new(60, 40)];
                scene.open_pins = Arc::new(HashMap::from([(RESISTOR, open)]));
            }),
            ("the parts to update", |scene, _| {
                scene.stale_instances = Arc::new(HashSet::from([SOURCE]));
            }),
            ("where a connector leads", |scene, _| {
                let reference = PartnerReference {
                    text: "p2 B3".to_owned(),
                    place: PartnerReferencePlace::Behind,
                };
                scene.off_sheet_references = Arc::new(HashMap::from([(CONNECTOR, reference)]));
            }),
            ("the swept values", |scene, _| {
                scene.swept_values = HashMap::from([(RESISTOR, "1k…10k (4)".to_owned())]);
            }),
            ("what drives a source", |scene, _| {
                let driven = scene.document.components[1].clone();
                let drive = FollowerDrive {
                    driven: driven.with_name_value("V1", "SIN(0 1 1k)"),
                    stimulus: Some("clock".to_owned()),
                };
                scene.drives = HashMap::from([(SOURCE, drive)]);
            }),
            ("a name on the move", |scene, _| {
                scene.net_name_motion = Some((NAME, Point::new(20, 30)));
            }),
            ("a part drawn elsewhere", |scene, _| {
                scene.drawn_elsewhere = Some(RESISTOR);
            }),
        ];

        let ctx = context();
        let mut scene = Scene::new();
        let memo = SceneMemo::default();
        let mut before = scene.painted(&ctx, Some(&memo));
        assert_eq!(differing(&before, &scene.painted(&ctx, None)), 0);
        for (what, change) in changes {
            change(&mut scene, &ctx);
            let kept = scene.painted(&ctx, Some(&memo));
            let afresh = scene.painted(&ctx, None);
            assert_eq!(differing(&kept, &afresh), 0, "{what}: an old picture");
            assert!(differing(&kept, &before) > 0, "{what}: nothing changed");
            before = kept;
        }
    }

    /// The pointer over the drawing paints its mark and leaves the drawing
    /// itself alone, whatever it is on.
    #[test]
    fn a_kept_drawing_stands_while_only_the_pointer_moves() {
        let (ctx, beside) = (context(), context());
        let mut scene = Scene::new();
        let memo = SceneMemo::default();
        let still = scene.painted(&ctx, Some(&memo));
        let layers = held(&memo);
        for hover in [
            PointerTarget::Component(RESISTOR),
            PointerTarget::Wire(WIRE),
            PointerTarget::Junction(Point::new(100, 140)),
            PointerTarget::NetLabel(NAME),
        ] {
            scene.hover = Some(hover);
            let kept = scene.painted(&ctx, Some(&memo));
            assert!(differing(&kept, &still) > 0, "{hover:?} is marked");
            let afresh = scene.painted(&beside, None);
            assert_eq!(differing(&kept, &afresh), 0, "{hover:?}");
            assert!(Arc::ptr_eq(&layers, &held(&memo)), "{hover:?} painted it");
        }
    }

    /// A pan moves what was painted, and more is painted only where it runs
    /// out. Wherever it stops, the picture is the one painted there afresh.
    #[test]
    fn a_kept_drawing_is_moved_by_a_pan() {
        let (ctx, beside) = (context(), context());
        let mut scene = Scene::new();
        let memo = SceneMemo::default();
        let _ = scene.painted(&ctx, Some(&memo));
        let mut painted = 0;
        let mut layers = held(&memo);
        for _ in 0..12 {
            scene.viewport.offset += egui::vec2(-13.0, 4.0);
            let kept = scene.painted(&ctx, Some(&memo));
            assert_eq!(differing(&kept, &scene.painted(&beside, None)), 0);
            let now = held(&memo);
            painted += usize::from(!Arc::ptr_eq(&layers, &now));
            layers = now;
        }
        assert_eq!(painted, 1, "the first step paints what the next ones show");
    }
}
