//! Shared engineering panel controls, typography and icon painting.
//!
//! These controls are intentionally small and stateless.  They render from
//! the shared palette and typography assets, but none of the retired layout's
//! layout or widget implementations are reused.

mod body;
mod captioned;
mod fact_links;
mod form_rows;
pub mod inspector;
mod row_grid;
mod section;

pub(crate) use body::end_flush_band;
pub use body::{
    PANEL_INSET, PANEL_ROW_H, PANEL_SECTION_GAP, panel_bleed, panel_body, panel_inset,
    property_row_height, rule_over_row, section_block_gap,
};
pub use captioned::{
    ParameterCard, ParameterNote, ParameterRow, ParameterRowResponse, PropertyRowCaption,
    parameter_name_width, property_row_captioned, property_row_captioned_default,
    property_row_input_captioned, property_row_input_parameter, property_row_noted,
    property_row_reading,
};
pub use fact_links::{FactLinks, LinkRun, LinksFact, fact_row_links_on};
pub use form_rows::{
    field_refusal, field_warning, fold_band_fill, fold_is_open, fold_pressed, group_fold,
    group_fold_across, inspector_title, property_row_actions, property_row_switch,
    property_row_switch_labelled, property_row_switch_noted, remember_fold, title_menu,
    title_menu_button,
};
pub use row_grid::{grid_row, row_grid};
pub use section::{
    code_inspector_section, section_band_fill, section_header, section_header_action,
    section_header_explained, section_header_folding, section_header_removable,
    section_header_words, subsection_header,
};

use egui::emath::GuiRounding as _;
use egui::{Align2, Color32, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use std::hash::Hash;
use unicode_segmentation::UnicodeSegmentation;

use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

// The chrome bars size themselves from their own content and tokens, so the
// fixed heights that used to sit here (title 35, toolbar 45, document bar 34,
// status 25, phone nav 54, touch target 44) had no reader — a second, silently
// diverging copy of numbers `workbench::chrome` already owns.
pub const ACTIVITY_RAIL_W: f32 = 51.0;
/// A section header's height: one line, and taller only when its title and
/// metadata genuinely need a second.
pub const PANEL_SECTION_H: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchIcon {
    Brand,
    Project,
    Design,
    Simulate,
    /// A dashed square: the touch latch that turns a one-finger drag into
    /// a selection box.
    SelectBox,
    /// A dashed square with a plus: the touch latch that makes a tap add to
    /// the selection, as Shift+click does.
    SelectAdd,
    /// The independent-source mark — a circle around one cycle of a wave.
    /// It is the schematic symbol for a source, so Place and the rows that
    /// stand for one source wear the same thing the sheet draws.
    Source,
    /// The Stimulus Library: a stack of two sheets, the front one holding a
    /// pulse. A shelf of waveforms rather than one source, so the rail entry
    /// does not read as Place.
    StimulusLibrary,
    Results,
    Verify,
    Models,
    Netlist,
    Search,
    Settings,
    User,
    Navigator,
    Inspector,
    Console,
    Select,
    Instance,
    /// An arrow coming down onto a bar: put a device down on a schematic
    /// from its own view. Distinct from [`Self::Instance`], the way to the
    /// device's symbol beside it.
    Place,
    Wire,
    Bus,
    BusTap,
    Junction,
    /// A pin's lead ending in a cross: a pin marked as meant to stay open.
    NoConnect,
    Label,
    Pin,
    Text,
    Probe,
    /// A symbol's pin: a lead from the body edge to its terminal, the
    /// symbol editor's pin tool.
    SymbolPin,
    /// A straight segment between two points, the symbol editor's line tool.
    Line,
    /// The symbol editor's rectangle tool.
    Rectangle,
    /// The symbol editor's circle tool.
    Circle,
    /// A half circle between two points, the symbol editor's arc tool.
    Arc,
    /// An irregular closed outline, the symbol editor's polygon tool.
    Polygon,
    /// A magnet: snap to grid.
    Snap,
    Rotate,
    Mirror,
    MirrorVertical,
    Undo,
    Redo,
    ZoomOut,
    ZoomIn,
    /// Fit: the zoom magnifier around a small frame.
    ZoomFit,
    Grid,
    Visibility,
    Check,
    /// Four corner brackets: the bottom dock's maximize.
    Focus,
    Run,
    Stop,
    ChevronDown,
    ChevronUp,
    ChevronRight,
    Close,
    More,
    Add,
    Folder,
    Save,
    History,
    Refresh,
    Copy,
    Paste,
    Trash,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Supply,
    Layers,
    Component,
    Code,
    /// A Verilog-A module: code brackets around one cycle of a wave, the
    /// analog behaviour the source describes. Distinct from [`Self::Code`]
    /// so a module's document tab never reads as a netlist or a script.
    VerilogA,
    /// Format a source document: ragged lines brought to one indentation.
    Format,
    Terminal,
    Compare,
    Info,
    Warning,
    Success,
    File,
    /// A document with a plus in it: one started from nothing.
    NewFile,
    Sliders,
    Target,
    Export,
    Star,
    StarFilled,
    /// Find: match case. A capital and a small letter.
    MatchCase,
    /// Find: whole words only. Two letters over a bracket underneath.
    WholeWord,
    /// Find: a regular expression. A dot and a star.
    RegularExpression,
    /// Find: in the selection. Lines of text inside a frame.
    FindInSelection,
    /// A calendar page: fill in today's date.
    Calendar,
    /// An analysis of the circuit at rest, an operating point or a DC
    /// sweep: the supply's bars.
    AnalysisDc,
    /// A small-signal analysis, AC, noise or stability: a source with a
    /// small wave in it.
    AnalysisSmallSignal,
    /// An analysis in time, a transient: a clock face.
    AnalysisTime,
    /// A periodic analysis, a steady state and the small-signal analyses
    /// run on it: two arcs chasing each other round, with angled heads that
    /// read as a cycle at a row's icon size, where [`Self::Refresh`]'s flat
    /// tails read as a minus.
    AnalysisPeriodic,
    /// Monte Carlo: a bell curve over its baseline, the spread the trials
    /// draw.
    Distribution,
    /// An optimization: a valley with its lowest point marked.
    Optimum,
    /// Stop following a shared definition: the two halves of a link, apart,
    /// and the stroke between them.
    Unlink,
}

/// The kit's status marks, under the name every workbench surface already
/// imports them by.
///
/// They moved down to [`crate::widgets`] when a painter below the shell
/// needed the same warning triangle: a mini that cannot draw the engine's
/// refusal has to say so with the mark the row beside it uses.
pub use crate::widgets::{
    PROBLEM_MARK_ADVANCE, PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, Problem, StatusMark,
    paint_problem_mark, paint_status_mark, problem_line,
};

/// The neutral text ramp a value is painted in.
///
/// Text is never coloured to say how things stand: a warning or a failure is a
/// [`Problem`] mark in front of neutral text. What a value may still say with
/// its ink is how much it matters beside its neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    /// Primary text: a value the row exists to show.
    Text,
    /// Secondary text: a value that qualifies another.
    Dim,
    /// Tertiary text: metadata, or a value that is absent.
    Faint,
}

impl Ink {
    /// The palette colour this ink names.
    pub fn color(self, palette: &crate::palette::Palette) -> Color32 {
        match self {
            Self::Text => palette.text,
            Self::Dim => palette.text_dim,
            Self::Faint => palette.text_faint,
        }
    }
}

impl WorkbenchIcon {
    pub fn paint(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        let side = rect.width().min(rect.height());
        let scale = side / 24.0;
        let origin = rect.center() - Vec2::splat(side * 0.5);
        let p = |x: f32, y: f32| Pos2::new(origin.x + x * scale, origin.y + y * scale);
        let stroke = Stroke::new((1.6 * scale).max(1.0), color);
        let line = |points: &[(f32, f32)]| {
            painter.add(Shape::line(
                points.iter().map(|&(x, y)| p(x, y)).collect(),
                stroke,
            ));
        };
        let closed = |points: &[(f32, f32)]| {
            painter.add(Shape::closed_line(
                points.iter().map(|&(x, y)| p(x, y)).collect(),
                stroke,
            ));
        };

        // A dashed square from `lo` to `hi`: solid corners and one dash in
        // the middle of each side, the marquee's mark.
        let marquee = |lo: f32, hi: f32| {
            let arm = (hi - lo) * 0.2;
            let mid = (lo + hi) * 0.5;
            let half = (hi - lo) * 0.125;
            line(&[(lo, lo + arm), (lo, lo), (lo + arm, lo)]);
            line(&[(hi - arm, lo), (hi, lo), (hi, lo + arm)]);
            line(&[(hi, hi - arm), (hi, hi), (hi - arm, hi)]);
            line(&[(lo + arm, hi), (lo, hi), (lo, hi - arm)]);
            line(&[(mid - half, lo), (mid + half, lo)]);
            line(&[(hi, mid - half), (hi, mid + half)]);
            line(&[(mid - half, hi), (mid + half, hi)]);
            line(&[(lo, mid - half), (lo, mid + half)]);
        };

        match self {
            Self::SelectBox => marquee(4.0, 20.0),
            Self::SelectAdd => {
                marquee(3.0, 15.0);
                line(&[(18.5, 14.0), (18.5, 23.0)]);
                line(&[(14.0, 18.5), (23.0, 18.5)]);
            }
            Self::Brand => {
                paint_brand_mark(painter, Rect::from_min_size(origin, Vec2::splat(side)))
            }
            Self::Project => {
                line(&[(4.0, 10.0), (12.0, 4.0), (20.0, 10.0)]);
                closed(&[(6.0, 9.0), (18.0, 9.0), (18.0, 20.0), (6.0, 20.0)]);
            }
            Self::Design => {
                line(&[
                    (4.0, 18.0),
                    (9.0, 18.0),
                    (9.0, 12.0),
                    (15.0, 12.0),
                    (15.0, 6.0),
                    (20.0, 6.0),
                ]);
                painter.circle_filled(p(4.0, 18.0), 1.5 * scale, color);
                painter.circle_filled(p(20.0, 6.0), 1.5 * scale, color);
            }
            Self::Simulate => line(&[
                (3.0, 13.0),
                (7.0, 13.0),
                (10.0, 5.0),
                (14.0, 19.0),
                (17.0, 11.0),
                (21.0, 11.0),
            ]),
            Self::Source | Self::AnalysisSmallSignal => {
                painter.circle_stroke(p(12.0, 12.0), 8.5 * scale, stroke);
                line(&[
                    (8.0, 12.0),
                    (8.5, 11.0),
                    (9.0, 10.16),
                    (9.5, 9.6),
                    (10.0, 9.4),
                    (10.5, 9.6),
                    (11.0, 10.16),
                    (11.5, 11.0),
                    (12.0, 12.0),
                    (12.5, 13.0),
                    (13.0, 13.84),
                    (13.5, 14.4),
                    (14.0, 14.6),
                    (14.5, 14.4),
                    (15.0, 13.84),
                    (15.5, 13.0),
                    (16.0, 12.0),
                ]);
            }
            Self::StimulusLibrary => {
                // The sheet behind shows only its top and right edges.
                line(&[(7.0, 4.5), (20.5, 4.5), (20.5, 15.5)]);
                closed(&[(3.5, 8.0), (17.0, 8.0), (17.0, 20.0), (3.5, 20.0)]);
                line(&[
                    (5.5, 16.5),
                    (8.0, 16.5),
                    (8.0, 11.5),
                    (12.5, 11.5),
                    (12.5, 16.5),
                    (15.0, 16.5),
                ]);
            }
            Self::Results => {
                line(&[
                    (4.0, 18.0),
                    (4.0, 11.0),
                    (9.0, 11.0),
                    (9.0, 6.0),
                    (14.0, 6.0),
                    (14.0, 14.0),
                    (20.0, 14.0),
                ]);
                line(&[(4.0, 20.0), (20.0, 20.0)]);
            }
            Self::Verify => {
                closed(&[
                    (12.0, 3.0),
                    (20.0, 6.0),
                    (18.5, 16.0),
                    (12.0, 21.0),
                    (5.5, 16.0),
                    (4.0, 6.0),
                ]);
                line(&[(8.0, 12.0), (11.0, 15.0), (16.0, 9.0)]);
            }
            Self::Models => {
                closed(&[(4.0, 5.0), (20.0, 5.0), (20.0, 10.0), (4.0, 10.0)]);
                closed(&[(4.0, 14.0), (20.0, 14.0), (20.0, 19.0), (4.0, 19.0)]);
                line(&[(8.0, 5.0), (8.0, 10.0), (8.0, 14.0), (8.0, 19.0)]);
            }
            Self::Netlist => {
                line(&[(8.0, 5.0), (3.0, 12.0), (8.0, 19.0)]);
                line(&[(16.0, 5.0), (21.0, 12.0), (16.0, 19.0)]);
                line(&[(14.0, 4.0), (10.0, 20.0)]);
            }
            Self::Search => {
                painter.circle_stroke(p(10.0, 10.0), 5.5 * scale, stroke);
                line(&[(14.0, 14.0), (20.0, 20.0)]);
            }
            Self::Settings => {
                // A filled gear: at the size of a button's icon the outline
                // of a tooth is thinner than a pixel and reads as fuzz. Its
                // middle stands on the pixel grid, so that opposite teeth
                // come out alike.
                let middle = p(12.0, 12.0).round_to_pixels(painter.pixels_per_point());
                painter.circle_stroke(middle, 5.5 * scale, Stroke::new(3.0 * scale, color));
                for tooth in 0..8 {
                    let turn =
                        egui::emath::Rot2::from_angle(std::f32::consts::FRAC_PI_4 * tooth as f32);
                    let corners = [(-2.2, -5.5), (-1.9, -11.8), (1.9, -11.8), (2.2, -5.5)];
                    painter.add(Shape::convex_polygon(
                        corners
                            .map(|(x, y)| middle + turn * (Vec2::new(x, y) * scale))
                            .to_vec(),
                        color,
                        Stroke::NONE,
                    ));
                }
            }
            Self::Sliders => {
                for (y, x) in [(6.0, 9.0), (12.0, 15.0), (18.0, 11.0)] {
                    line(&[(4.0, y), (20.0, y)]);
                    painter.circle_filled(p(x, y), 2.0 * scale, color);
                }
            }
            Self::User => {
                painter.circle_stroke(p(12.0, 8.0), 3.0 * scale, stroke);
                // The shoulders are the top of a circle, cut at the grid's
                // edge, so head and body never close into a figure eight.
                line(&[
                    (5.0, 21.0),
                    (5.0, 20.0),
                    (5.53, 17.32),
                    (7.05, 15.05),
                    (9.32, 13.53),
                    (12.0, 13.0),
                    (14.68, 13.53),
                    (16.95, 15.05),
                    (18.47, 17.32),
                    (19.0, 20.0),
                    (19.0, 21.0),
                ]);
            }
            Self::Navigator => {
                closed(&[(4.0, 5.0), (20.0, 5.0), (20.0, 19.0), (4.0, 19.0)]);
                line(&[(9.0, 5.0), (9.0, 19.0)]);
            }
            Self::Inspector => {
                closed(&[(4.0, 5.0), (20.0, 5.0), (20.0, 19.0), (4.0, 19.0)]);
                line(&[(15.0, 5.0), (15.0, 19.0)]);
            }
            Self::Console => {
                closed(&[(4.0, 5.0), (20.0, 5.0), (20.0, 19.0), (4.0, 19.0)]);
                line(&[(4.0, 14.0), (20.0, 14.0)]);
            }
            Self::Select => closed(&[(5.0, 3.0), (19.0, 11.0), (12.5, 12.5), (9.0, 19.0)]),
            Self::Instance => {
                closed(&[(7.0, 6.0), (17.0, 6.0), (17.0, 18.0), (7.0, 18.0)]);
                line(&[(3.0, 9.0), (7.0, 9.0)]);
                line(&[(3.0, 15.0), (7.0, 15.0)]);
                line(&[(17.0, 9.0), (21.0, 9.0)]);
                line(&[(17.0, 15.0), (21.0, 15.0)]);
            }
            Self::Place => {
                line(&[(12.0, 4.0), (12.0, 15.0)]);
                line(&[(7.5, 10.5), (12.0, 15.0), (16.5, 10.5)]);
                line(&[(5.0, 20.0), (19.0, 20.0)]);
            }
            Self::Wire => {
                line(&[(4.0, 18.0), (11.0, 18.0), (11.0, 6.0), (20.0, 6.0)]);
                painter.circle_filled(p(4.0, 18.0), 1.5 * scale, color);
                painter.circle_filled(p(20.0, 6.0), 1.5 * scale, color);
            }
            Self::Bus => {
                line(&[(3.0, 17.0), (17.0, 3.0)]);
                line(&[(7.0, 21.0), (21.0, 7.0)]);
                line(&[(3.0, 9.0), (15.0, 21.0)]);
            }
            Self::BusTap => {
                line(&[(4.0, 4.0), (4.0, 20.0)]);
                line(&[(8.0, 4.0), (8.0, 20.0)]);
                line(&[(8.0, 12.0), (13.0, 12.0), (19.0, 7.0)]);
                painter.circle_stroke(p(19.0, 7.0), 1.8 * scale, stroke);
            }
            Self::Junction => {
                line(&[(3.0, 12.0), (21.0, 12.0)]);
                line(&[(12.0, 3.0), (12.0, 21.0)]);
                painter.circle_filled(p(12.0, 12.0), 2.6 * scale, color);
            }
            Self::NoConnect => {
                line(&[(3.0, 12.0), (15.0, 12.0)]);
                line(&[(10.0, 7.0), (20.0, 17.0)]);
                line(&[(20.0, 7.0), (10.0, 17.0)]);
            }
            // A name tag whose point sits on the net, so it reads apart
            // from Text's letter T.
            Self::Label => {
                closed(&[
                    (3.0, 12.0),
                    (8.0, 7.0),
                    (21.0, 7.0),
                    (21.0, 17.0),
                    (8.0, 17.0),
                ]);
            }
            Self::Pin => {
                closed(&[(9.0, 4.0), (15.0, 4.0), (15.0, 10.0), (9.0, 10.0)]);
                line(&[(12.0, 10.0), (12.0, 20.0)]);
                line(&[(8.0, 20.0), (16.0, 20.0)]);
            }
            Self::Text => {
                line(&[(5.0, 5.0), (19.0, 5.0)]);
                line(&[(12.0, 5.0), (12.0, 20.0)]);
                line(&[(9.0, 20.0), (15.0, 20.0)]);
            }
            Self::Probe => {
                painter.circle_stroke(p(10.0, 10.0), 5.5 * scale, stroke);
                line(&[(14.5, 14.5), (20.0, 20.0)]);
            }
            Self::SymbolPin => {
                line(&[(19.0, 4.0), (19.0, 20.0)]);
                line(&[(8.0, 12.0), (19.0, 12.0)]);
                closed(&[(4.0, 10.0), (8.0, 10.0), (8.0, 14.0), (4.0, 14.0)]);
            }
            Self::Line => {
                line(&[(5.0, 19.0), (19.0, 5.0)]);
                painter.circle_filled(p(5.0, 19.0), 1.6 * scale, color);
                painter.circle_filled(p(19.0, 5.0), 1.6 * scale, color);
            }
            Self::Rectangle => {
                closed(&[(4.0, 6.0), (20.0, 6.0), (20.0, 18.0), (4.0, 18.0)]);
            }
            Self::Circle => {
                painter.circle_stroke(p(12.0, 12.0), 8.0 * scale, stroke);
            }
            Self::Arc => {
                painter.add(Shape::line(
                    (0..=12)
                        .map(|i| {
                            let a = std::f32::consts::PI * i as f32 / 12.0;
                            p(12.0 - 8.0 * a.cos(), 16.0 - 8.0 * a.sin())
                        })
                        .collect(),
                    stroke,
                ));
                painter.circle_filled(p(4.0, 16.0), 1.6 * scale, color);
                painter.circle_filled(p(20.0, 16.0), 1.6 * scale, color);
            }
            Self::Polygon => {
                closed(&[
                    (12.0, 4.0),
                    (20.0, 10.0),
                    (17.0, 20.0),
                    (7.0, 20.0),
                    (4.0, 10.0),
                ]);
            }
            Self::Snap => {
                let mut magnet = vec![p(6.0, 4.0)];
                magnet.extend((0..=12).map(|i| {
                    let a = std::f32::consts::PI * i as f32 / 12.0;
                    p(12.0 - 6.0 * a.cos(), 13.0 + 6.0 * a.sin())
                }));
                magnet.push(p(18.0, 4.0));
                painter.add(Shape::line(magnet, stroke));
                line(&[(4.0, 8.0), (8.0, 8.0)]);
                line(&[(16.0, 8.0), (20.0, 8.0)]);
            }
            // Selection transforms share their art with the design-system
            // icon set so the toolbar, the inspector action stack, and the
            // context menu can never drift apart.
            Self::Rotate => crate::icons::Icon::Rotate.paint(painter, rect, color),
            Self::Mirror => crate::icons::Icon::Mirror.paint(painter, rect, color),
            Self::MirrorVertical => {
                line(&[(3.0, 12.0), (21.0, 12.0)]);
                closed(&[(8.0, 9.0), (12.0, 4.0), (16.0, 9.0)]);
                closed(&[(8.0, 15.0), (16.0, 15.0), (12.0, 20.0)]);
            }
            Self::Undo => {
                line(&[(8.0, 5.0), (3.0, 10.0), (8.0, 15.0)]);
                line(&[(3.0, 10.0), (14.0, 10.0), (19.0, 14.0), (19.0, 19.0)]);
            }
            Self::Redo => {
                line(&[(16.0, 5.0), (21.0, 10.0), (16.0, 15.0)]);
                line(&[(21.0, 10.0), (10.0, 10.0), (5.0, 14.0), (5.0, 19.0)]);
            }
            Self::ZoomOut | Self::ZoomIn => {
                painter.circle_stroke(p(10.0, 10.0), 5.5 * scale, stroke);
                line(&[(14.0, 14.0), (20.0, 20.0)]);
                line(&[(7.0, 10.0), (13.0, 10.0)]);
                if self == Self::ZoomIn {
                    line(&[(10.0, 7.0), (10.0, 13.0)]);
                }
            }
            // Zoom in's and zoom out's magnifier around a small frame, one
            // family with them.
            Self::ZoomFit => {
                painter.circle_stroke(p(10.0, 10.0), 5.5 * scale, stroke);
                line(&[(14.0, 14.0), (20.0, 20.0)]);
                closed(&[(8.0, 8.0), (12.0, 8.0), (12.0, 12.0), (8.0, 12.0)]);
            }
            // Corner brackets: the bottom dock's maximize.
            Self::Focus => {
                line(&[(4.0, 9.0), (4.0, 4.0), (9.0, 4.0)]);
                line(&[(20.0, 9.0), (20.0, 4.0), (15.0, 4.0)]);
                line(&[(4.0, 15.0), (4.0, 20.0), (9.0, 20.0)]);
                line(&[(20.0, 15.0), (20.0, 20.0), (15.0, 20.0)]);
            }
            Self::Grid => {
                for x in [7.0, 12.0, 17.0] {
                    for y in [7.0, 12.0, 17.0] {
                        painter.circle_filled(p(x, y), 1.0 * scale, color);
                    }
                }
            }
            Self::Visibility => {
                let mut outline = (0..=12)
                    .map(|step| {
                        let t = step as f32 / 12.0;
                        p(
                            2.0 + 20.0 * t,
                            12.0 - 6.5 * (std::f32::consts::PI * t).sin(),
                        )
                    })
                    .collect::<Vec<_>>();
                outline.extend((0..=12).rev().map(|step| {
                    let t = step as f32 / 12.0;
                    p(
                        2.0 + 20.0 * t,
                        12.0 + 6.5 * (std::f32::consts::PI * t).sin(),
                    )
                }));
                outline.push(outline[0]);
                painter.add(Shape::line(outline, stroke));
                painter.circle_stroke(p(12.0, 12.0), 2.8 * scale, stroke);
            }
            Self::Check | Self::Success => line(&[(5.0, 12.0), (10.0, 17.0), (20.0, 6.0)]),
            Self::Run => {
                painter.add(Shape::convex_polygon(
                    vec![p(7.0, 4.0), p(20.0, 12.0), p(7.0, 20.0)],
                    color,
                    Stroke::NONE,
                ));
            }
            Self::Stop => {
                painter.rect_filled(Rect::from_min_max(p(7.0, 7.0), p(17.0, 17.0)), 1.0, color);
            }
            Self::ChevronDown => line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
            Self::ChevronUp => line(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
            Self::ChevronRight => line(&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]),
            Self::Close => {
                line(&[(6.0, 6.0), (18.0, 18.0)]);
                line(&[(18.0, 6.0), (6.0, 18.0)]);
            }
            Self::More => {
                for x in [6.0, 12.0, 18.0] {
                    painter.circle_filled(p(x, 12.0), 1.5 * scale, color);
                }
            }
            Self::Add => {
                line(&[(12.0, 5.0), (12.0, 19.0)]);
                line(&[(5.0, 12.0), (19.0, 12.0)]);
            }
            Self::Folder => closed(&[
                (3.0, 7.0),
                (10.0, 7.0),
                (12.0, 10.0),
                (21.0, 10.0),
                (19.0, 19.0),
                (3.0, 19.0),
            ]),
            Self::Save => {
                closed(&[
                    (4.0, 4.0),
                    (18.0, 4.0),
                    (20.0, 6.0),
                    (20.0, 20.0),
                    (4.0, 20.0),
                ]);
                closed(&[(8.0, 4.0), (16.0, 4.0), (16.0, 10.0), (8.0, 10.0)]);
                closed(&[(8.0, 14.0), (16.0, 14.0), (16.0, 20.0), (8.0, 20.0)]);
            }
            Self::History | Self::AnalysisTime => {
                painter.circle_stroke(p(12.0, 12.0), 8.0 * scale, stroke);
                line(&[(12.0, 7.0), (12.0, 12.0), (16.0, 14.0)]);
            }
            Self::Refresh => {
                painter.add(Shape::line(
                    (0..=12)
                        .map(|index| {
                            let angle = -2.7 + 4.15 * index as f32 / 12.0;
                            p(12.0 + 8.0 * angle.cos(), 12.0 + 8.0 * angle.sin())
                        })
                        .collect(),
                    stroke,
                ));
                line(&[(20.0, 7.0), (20.0, 12.0), (15.0, 12.0)]);
                painter.add(Shape::line(
                    (0..=12)
                        .map(|index| {
                            let angle = 0.45 + 4.15 * index as f32 / 12.0;
                            p(12.0 + 8.0 * angle.cos(), 12.0 + 8.0 * angle.sin())
                        })
                        .collect(),
                    stroke,
                ));
                line(&[(4.0, 17.0), (4.0, 12.0), (9.0, 12.0)]);
            }
            Self::Copy => {
                painter.rect_stroke(
                    Rect::from_min_max(p(8.0, 8.0), p(19.0, 20.0)),
                    1.0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                line(&[
                    (15.0, 5.0),
                    (15.0, 4.0),
                    (4.0, 4.0),
                    (4.0, 16.0),
                    (5.0, 16.0),
                ]);
            }
            Self::Paste => {
                line(&[
                    (8.0, 5.0),
                    (5.0, 5.0),
                    (5.0, 21.0),
                    (19.0, 21.0),
                    (19.0, 5.0),
                    (16.0, 5.0),
                ]);
                closed(&[(8.0, 3.0), (16.0, 3.0), (16.0, 7.0), (8.0, 7.0)]);
                line(&[(9.0, 12.0), (15.0, 12.0)]);
                line(&[(9.0, 16.0), (13.0, 16.0)]);
            }
            Self::Trash => {
                line(&[(4.0, 7.0), (20.0, 7.0)]);
                line(&[(9.0, 3.0), (15.0, 3.0), (16.0, 7.0), (8.0, 7.0)]);
                closed(&[(6.0, 7.0), (7.0, 21.0), (17.0, 21.0), (18.0, 7.0)]);
                line(&[(10.0, 11.0), (10.0, 17.0)]);
                line(&[(14.0, 11.0), (14.0, 17.0)]);
            }
            Self::ArrowLeft => {
                line(&[(15.0, 5.0), (8.0, 12.0), (15.0, 19.0)]);
                line(&[(8.0, 12.0), (21.0, 12.0)]);
            }
            Self::ArrowRight => {
                line(&[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)]);
                line(&[(3.0, 12.0), (16.0, 12.0)]);
            }
            Self::ArrowUp => {
                line(&[(5.0, 11.0), (12.0, 4.0), (19.0, 11.0)]);
                line(&[(12.0, 4.0), (12.0, 20.0)]);
            }
            Self::Supply | Self::AnalysisDc => {
                line(&[(4.0, 8.0), (20.0, 8.0)]);
                line(&[(6.5, 12.0), (17.5, 12.0)]);
                line(&[(9.0, 16.0), (15.0, 16.0)]);
            }
            // Descending into an instance opens the sheet beneath it.
            Self::Layers => {
                closed(&[(12.0, 3.0), (21.0, 8.0), (12.0, 13.0), (3.0, 8.0)]);
                line(&[(3.0, 13.0), (12.0, 18.0), (21.0, 13.0)]);
                line(&[(3.0, 17.0), (12.0, 22.0), (21.0, 17.0)]);
            }
            Self::Component => {
                line(&[(2.0, 12.0), (6.0, 12.0)]);
                line(&[(18.0, 12.0), (22.0, 12.0)]);
                closed(&[(6.0, 7.0), (6.0, 17.0), (18.0, 12.0)]);
            }
            Self::Code => {
                line(&[(8.0, 5.0), (2.0, 12.0), (8.0, 19.0)]);
                line(&[(16.0, 5.0), (22.0, 12.0), (16.0, 19.0)]);
                line(&[(14.0, 3.0), (10.0, 21.0)]);
            }
            Self::VerilogA => {
                line(&[(6.5, 6.0), (2.0, 12.0), (6.5, 18.0)]);
                line(&[(17.5, 6.0), (22.0, 12.0), (17.5, 18.0)]);
                // One full sine period between the brackets, shallow and wide
                // enough to stay a wave rather than a zigzag at a 14 px tab.
                painter.add(Shape::line(
                    (0..=24)
                        .map(|step| {
                            let phase = step as f32 / 24.0;
                            p(
                                6.5 + 11.0 * phase,
                                12.0 - 3.0 * (std::f32::consts::TAU * phase).sin(),
                            )
                        })
                        .collect(),
                    stroke,
                ));
            }
            Self::Format => {
                line(&[(4.0, 6.0), (20.0, 6.0)]);
                line(&[(9.0, 10.0), (20.0, 10.0)]);
                line(&[(9.0, 14.0), (20.0, 14.0)]);
                line(&[(4.0, 18.0), (16.0, 18.0)]);
            }
            Self::Terminal => {
                line(&[(4.0, 6.0), (9.0, 11.0), (4.0, 16.0)]);
                line(&[(11.0, 17.0), (19.0, 17.0)]);
            }
            Self::Compare => {
                line(&[(8.0, 4.0), (8.0, 20.0)]);
                line(&[(16.0, 4.0), (16.0, 20.0)]);
                line(&[(4.0, 8.0), (8.0, 4.0), (12.0, 8.0)]);
                line(&[(12.0, 16.0), (16.0, 20.0), (20.0, 16.0)]);
            }
            Self::Info => {
                painter.circle_stroke(p(12.0, 12.0), 8.0 * scale, stroke);
                painter.circle_filled(p(12.0, 7.5), 1.0 * scale, color);
                line(&[(12.0, 11.0), (12.0, 17.0)]);
            }
            Self::Warning => {
                closed(&[(12.0, 3.0), (22.0, 20.0), (2.0, 20.0)]);
                line(&[(12.0, 8.0), (12.0, 14.0)]);
                painter.circle_filled(p(12.0, 17.0), 1.0 * scale, color);
            }
            Self::File | Self::NewFile => {
                closed(&[
                    (6.0, 3.0),
                    (15.0, 3.0),
                    (20.0, 8.0),
                    (20.0, 21.0),
                    (6.0, 21.0),
                ]);
                line(&[(15.0, 3.0), (15.0, 8.0), (20.0, 8.0)]);
                if matches!(self, Self::NewFile) {
                    line(&[(13.0, 11.0), (13.0, 18.0)]);
                    line(&[(9.5, 14.5), (16.5, 14.5)]);
                }
            }
            Self::Target => {
                painter.circle_stroke(p(12.0, 12.0), 8.0 * scale, stroke);
                painter.circle_stroke(p(12.0, 12.0), 4.0 * scale, stroke);
                line(&[(12.0, 2.0), (12.0, 6.0)]);
                line(&[(12.0, 18.0), (12.0, 22.0)]);
                line(&[(2.0, 12.0), (6.0, 12.0)]);
                line(&[(18.0, 12.0), (22.0, 12.0)]);
            }
            Self::Export => {
                closed(&[(4.0, 10.0), (4.0, 20.0), (20.0, 20.0), (20.0, 10.0)]);
                line(&[(12.0, 16.0), (12.0, 3.0), (7.0, 8.0)]);
                line(&[(12.0, 3.0), (17.0, 8.0)]);
            }
            // A five-pointed star on the 24-unit grid, stroked hollow and
            // filled when set. The bundled faces carry neither U+2605 nor
            // U+2606, so a starred row used to paint a missing-glyph box.
            Self::MatchCase => {
                line(&[(3.0, 18.0), (7.5, 6.0), (12.0, 18.0)]);
                line(&[(4.7, 13.5), (10.3, 13.5)]);
                painter.circle_stroke(p(17.0, 15.0), 3.0 * scale, stroke);
                line(&[(20.0, 11.5), (20.0, 18.0)]);
            }
            Self::WholeWord => {
                painter.circle_stroke(p(7.5, 11.0), 3.0 * scale, stroke);
                line(&[(10.5, 7.5), (10.5, 14.0)]);
                line(&[(13.5, 4.0), (13.5, 14.0)]);
                painter.circle_stroke(p(16.5, 11.0), 3.0 * scale, stroke);
                line(&[(3.0, 16.5), (3.0, 19.5), (21.0, 19.5), (21.0, 16.5)]);
            }
            Self::FindInSelection => {
                closed(&[(3.0, 5.0), (21.0, 5.0), (21.0, 19.0), (3.0, 19.0)]);
                line(&[(7.0, 9.5), (17.0, 9.5)]);
                line(&[(7.0, 14.5), (13.0, 14.5)]);
            }
            Self::RegularExpression => {
                line(&[(15.0, 4.0), (15.0, 13.0)]);
                line(&[(11.1, 6.25), (18.9, 10.75)]);
                line(&[(11.1, 10.75), (18.9, 6.25)]);
                painter.circle_filled(p(7.0, 17.5), 2.0 * scale, color);
            }
            Self::AnalysisPeriodic => {
                for (start, heads) in [
                    (-50.0_f32, [(5.1, 12.8), (4.3, 17.1), (8.6, 16.5)]),
                    (130.0_f32, [(18.9, 11.2), (19.7, 6.9), (15.4, 7.5)]),
                ] {
                    painter.add(Shape::line(
                        (0..=16)
                            .map(|step| {
                                let angle = (start + 205.0 * step as f32 / 16.0).to_radians();
                                p(12.0 + 7.0 * angle.cos(), 12.0 + 7.0 * angle.sin())
                            })
                            .collect(),
                        stroke,
                    ));
                    line(&heads);
                }
            }
            Self::Calendar => {
                closed(&[(4.0, 6.0), (20.0, 6.0), (20.0, 20.0), (4.0, 20.0)]);
                line(&[(4.0, 10.0), (20.0, 10.0)]);
                line(&[(8.0, 4.0), (8.0, 8.0)]);
                line(&[(16.0, 4.0), (16.0, 8.0)]);
                painter.circle_filled(p(9.0, 15.0), 1.4 * scale, color);
            }
            Self::Distribution => {
                line(&[(3.0, 20.0), (21.0, 20.0)]);
                painter.add(Shape::line(
                    (0..=24)
                        .map(|step| {
                            let x = 3.0 + 18.0 * step as f32 / 24.0;
                            let spread = (x - 12.0) / 3.6;
                            p(x, 19.0 - 14.0 * (-spread * spread).exp())
                        })
                        .collect(),
                    stroke,
                ));
            }
            Self::Optimum => {
                painter.add(Shape::line(
                    (0..=24)
                        .map(|step| {
                            let x = 3.0 + 18.0 * step as f32 / 24.0;
                            let from = (x - 14.0) / 11.0;
                            p(x, 17.0 - 13.0 * from * from)
                        })
                        .collect(),
                    stroke,
                ));
                painter.circle_filled(p(14.0, 17.0), 2.2 * scale, color);
            }
            Self::Unlink => {
                // Two half links on the rising diagonal, apart, with the marks
                // of the break on either side of the gap.
                let diagonal = std::f32::consts::FRAC_1_SQRT_2;
                for side in [1.0, -1.0] {
                    let bend = (0..=12).map(|step| {
                        let turn = std::f32::consts::PI * step as f32 / 12.0;
                        (6.2 + 3.6 * turn.sin(), -3.6 * turn.cos())
                    });
                    let half: Vec<_> = std::iter::once((2.6, -3.6))
                        .chain(bend)
                        .chain(std::iter::once((2.6, 3.6)))
                        .map(|(along, across)| {
                            let along = side * along;
                            (
                                12.0 + (along + across) * diagonal,
                                12.0 + (across - along) * diagonal,
                            )
                        })
                        .collect();
                    line(&half);
                    let from = |offset: f32| 12.0 - side * offset;
                    line(&[(from(4.0), from(9.5)), (from(4.0), from(6.5))]);
                    line(&[(from(9.5), from(4.0)), (from(6.5), from(4.0))]);
                }
            }
            Self::Star | Self::StarFilled => {
                let points = STAR_POINTS.map(|(x, y)| p(x, y)).to_vec();
                if matches!(self, Self::StarFilled) {
                    painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
                } else {
                    closed(&STAR_POINTS);
                }
            }
        }
    }
}

/// Outer radius 9.5, inner 4.0, first point straight up on the 24-unit grid.
const STAR_POINTS: [(f32, f32); 10] = [
    (12.0, 2.5),
    (13.8, 9.2),
    (20.8, 9.2),
    (15.2, 13.4),
    (17.2, 20.1),
    (12.0, 15.9),
    (6.8, 20.1),
    (8.8, 13.4),
    (3.2, 9.2),
    (10.2, 9.2),
];

/// A square button that draws `icon` and says `label` on hover.
pub fn icon_button(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    size: Vec2,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let highlighted = enabled && (selected || response.hovered());
        let fill = if highlighted {
            t.color.bg_hover
        } else {
            Color32::TRANSPARENT
        };
        if highlighted {
            ui.painter().rect(
                rect,
                t.radius,
                fill,
                Stroke::new(1.0, t.color.border),
                egui::StrokeKind::Inside,
            );
        }
        if selected {
            ui.painter().rect_filled(
                Rect::from_min_max(
                    Pos2::new(rect.left() + 4.0, rect.bottom() - 4.0),
                    Pos2::new(rect.right() - 4.0, rect.bottom() - 3.0),
                ),
                0.0,
                t.color.accent,
            );
        }
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(16.0));
        icon.paint(
            ui.painter(),
            icon_rect,
            if !enabled {
                t.color.text_faint
            } else if highlighted {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        theme::paint_focus_ring_outset(ui, &response, rect);
    }
    response.on_hover_text(label)
}

pub fn labeled_icon_button(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    width: f32,
) -> Response {
    let height = Tokens::get(ui.ctx()).metrics.ctl_h.max(28.0);
    labeled_icon_button_sized(ui, icon, label, selected, width, height)
}

/// Where a labelled icon button starts its label, past its icon.
const LABELED_BUTTON_TEXT_START: f32 = 29.0;
/// How far a labelled icon button's label stops short of its right edge.
const LABELED_BUTTON_TEXT_END: f32 = 8.0;

/// The font a labelled icon button draws its label in.
fn labeled_button_font(selected: bool) -> egui::FontId {
    theme::sans(
        // `.tool-text-button` inherits the mockup's 12 px body type;
        // compactness comes from its 29 px box, not smaller copy.
        tokens::FS_1,
        if selected {
            FontWeight::SemiBold
        } else {
            FontWeight::Regular
        },
    )
}

/// How wide a labelled icon button is that shows all of `label`: its icon,
/// the label in the font the button draws it in, and the padding after it,
/// to the next whole point.
pub fn labeled_icon_button_width(ui: &Ui, label: &str, selected: bool) -> f32 {
    let text = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            labeled_button_font(selected),
            Color32::PLACEHOLDER,
        )
        .size()
        .x;
    (LABELED_BUTTON_TEXT_START + text + LABELED_BUTTON_TEXT_END).ceil()
}

pub fn labeled_icon_button_sized(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    width: f32,
    height: f32,
) -> Response {
    labeled_icon_button_named(ui, icon, label, label, selected, width, height)
}

/// A labelled icon button that says `label` and is named `name`, which its
/// hover gives and a screen reader reads: a tool's verb on the button, and
/// the verb with its key as its name.
pub fn labeled_icon_button_named(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    name: &str,
    selected: bool,
    width: f32,
    height: f32,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name));
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let fill = if enabled && selected {
            t.color.accent_dim
        } else if enabled && response.hovered() {
            t.color.bg_hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, t.radius, fill);
        icon.paint(
            ui.painter(),
            Rect::from_center_size(
                Pos2::new(rect.left() + 15.0, rect.center().y),
                Vec2::splat(16.0),
            ),
            if !enabled {
                t.color.text_faint
            } else if selected {
                t.color.accent
            } else {
                t.color.text_dim
            },
        );
        let label_font = labeled_button_font(selected);
        let text_rect = Rect::from_min_max(
            Pos2::new(rect.left() + LABELED_BUTTON_TEXT_START, rect.top()),
            Pos2::new(rect.right() - LABELED_BUTTON_TEXT_END, rect.bottom()),
        );
        let visible_label = elide_text(ui, label, &label_font, text_rect.width().max(0.0));
        ui.painter().with_clip_rect(text_rect).text(
            Pos2::new(rect.left() + LABELED_BUTTON_TEXT_START, rect.center().y),
            Align2::LEFT_CENTER,
            visible_label,
            label_font,
            if !enabled {
                t.color.text_faint
            } else if selected {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        theme::paint_focus_ring_outset(ui, &response, rect);
    }
    response.on_hover_text(name)
}

/// A read-only property row. Its value reads at the size a field beside it
/// holds a typed value, so a fact and an edit in one inspector read as one
/// column; the label keeps the caption size. The value's face follows what
/// it says: see [`value_face`].
pub fn property_row(ui: &mut Ui, label: &str, value: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let face = value_face(value);
    property_row_with_tone(ui, label, value, t.color.text, None, elide_text, face, None)
}

/// A read-only property row whose value is words, set in the interface face
/// whatever it spells: a state named in lower case ("sheet-local") that
/// [`value_face`] would read as a token.
pub fn property_row_words(ui: &mut Ui, label: &str, value: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    property_row_with_tone(
        ui,
        label,
        value,
        t.color.text,
        None,
        elide_text,
        theme::field_sans(),
        None,
    )
}

/// Property row whose value is a file-system path. A long path is shortened
/// from the middle, so the folder it names stays in view. A path is set in
/// mono whatever it spells.
pub fn property_row_path(ui: &mut Ui, label: &str, path: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let face = theme::field_mono();
    property_row_with_tone(ui, label, path, t.color.text, None, elide_path, face, None)
}

/// A read-only property row whose value is one name, such as a foundry's
/// model: a name too long for its column is cut in the middle, as a typed
/// name's field cuts it, so the end that tells it from its neighbours stays
/// in view. Its hover says it whole.
pub fn property_row_name(ui: &mut Ui, label: &str, name: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let face = value_face(name);
    property_row_with_tone(
        ui,
        label,
        name,
        t.color.text,
        None,
        elide_middle,
        face,
        None,
    )
}

/// A read-only property row whose value is a list of links, such as the
/// pages a signal continues on: each item reads as [`property_row`]'s value
/// does, the items parted by commas, and each is a link whose hover says
/// what following it does. Returns the index of the item followed.
pub fn property_row_links(ui: &mut Ui, label: &str, links: &[(String, String)]) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let whole = links
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let font = value_face(&whole);
    let (slot, response) = row_slot(ui, None, Sense::hover());
    let value_rect = slot
        .value
        .with_min_x(slot.value.left() + tokens::FIELD_TEXT_INSET);
    row_label(ui, slot.label, label);
    let painter = ui.painter().with_clip_rect(value_rect);
    let mut x = value_rect.left();
    let mut followed = None;
    for (index, (text, action)) in links.iter().enumerate() {
        if index > 0 {
            let comma = painter.text(
                Pos2::new(x, value_rect.center().y),
                Align2::LEFT_CENTER,
                ", ",
                font.clone(),
                t.color.text,
            );
            x = comma.right();
        }
        let words = painter.text(
            Pos2::new(x, value_rect.center().y),
            Align2::LEFT_CENTER,
            text,
            font.clone(),
            t.color.text,
        );
        x = words.right();
        let id = response.id.with(("link", index));
        if link_over(ui, words, value_rect, id, text, action).clicked() {
            followed = Some(index);
        }
    }
    announce_row(ui, &response, label, &whole);
    followed
}

/// Makes `words`, painted in a row's column `within`, a link called `name`
/// whose hover says `action`, what following it does. It is underlined only
/// while the pointer is over it or it has the keyboard's focus.
fn link_over(
    ui: &Ui,
    words: Rect,
    within: Rect,
    id: egui::Id,
    name: &str,
    action: &str,
) -> Response {
    let link = ui
        .interact(words.intersect(within), id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(action);
    link.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, ui.is_enabled(), name));
    if link.hovered() || link.has_focus() {
        ui.painter().with_clip_rect(within).hline(
            words.x_range(),
            words.bottom() - 0.5,
            Stroke::new(1.0, Tokens::get(ui.ctx()).color.text),
        );
    }
    theme::paint_focus_ring(ui, &link, link.rect);
    link
}

/// One fact in a [`fact_rows`] list: its label, its value, whether the
/// value is a file's path, the problem it states, what its hover says when
/// the value is a short form of something longer, and where its value
/// leads, in the words of what following it does.
#[derive(Debug, Clone, Copy)]
pub struct Fact<'a> {
    pub label: &'a str,
    pub value: &'a str,
    pub path: bool,
    /// An identifier, such as a run's ID or a digest: set in mono, where 0
    /// and O differ, and shortened from the middle, so both its ends stay in
    /// view.
    pub code: bool,
    /// A problem the value states: its mark hangs in front of the value,
    /// which stays in the list's one face and ink.
    pub problem: Option<Problem>,
    /// The whole of what the value shortens, such as the absolute path of a
    /// file named relative to its project. The hover says it instead of the
    /// value.
    pub whole: Option<&'a str>,
    /// What following the value does: the value is a link, and its hover
    /// says this.
    pub link: Option<&'a str>,
}

impl<'a> Fact<'a> {
    pub const fn new(label: &'a str, value: &'a str) -> Self {
        Self {
            label,
            value,
            path: false,
            code: false,
            problem: None,
            whole: None,
            link: None,
        }
    }

    /// A fact whose value is an identifier, in mono and shortened from the
    /// middle.
    pub const fn code(label: &'a str, value: &'a str) -> Self {
        Self {
            code: true,
            ..Self::new(label, value)
        }
    }

    pub const fn path(label: &'a str, value: &'a str) -> Self {
        Self {
            label,
            value,
            path: true,
            code: false,
            problem: None,
            whole: None,
            link: None,
        }
    }

    /// The fact states `problem`.
    pub const fn problem(mut self, problem: Problem) -> Self {
        self.problem = Some(problem);
        self
    }

    /// The same fact behind `problem`'s mark, which is the only colour on
    /// its row; `None` leaves it plain.
    pub const fn marked(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// The hover says `whole`, of which the value is a short form.
    pub const fn whole(mut self, whole: &'a str) -> Self {
        self.whole = Some(whole);
        self
    }

    /// The same fact, its value a link that does `action`; `None` leaves
    /// it a plain value.
    pub const fn linked(mut self, action: Option<&'a str>) -> Self {
        self.link = action;
        self
    }
}

/// A list of read-only facts: each label and value set in one face and
/// size, the label secondary, on one label column as wide as the widest
/// label. A list of counts and names is one table, so it reads as one; a
/// [`property_row`]'s value is set at a typed field's size, and its label
/// column is a share of the row however short the labels. A path elides
/// from the front, so its file's name stays in view; every row's whole text
/// is in its hover.
pub fn fact_rows(ui: &mut Ui, facts: &[Fact<'_>]) {
    let marked = facts.iter().any(|fact| fact.problem.is_some());
    let label_width = fact_label_width(ui, facts.iter().map(|fact| fact.label))
        + if marked { FACT_MARK_ROOM } else { 0.0 };
    let _ = fact_rows_on(ui, facts, label_width);
}

/// How much wider than its widest label a label column of facts is kept
/// where a value can be marked: the mark hangs there, in front of the value.
pub const FACT_MARK_ROOM: f32 = PROBLEM_MARK_ADVANCE;

/// The gap between one column of facts and the next in a band of facts,
/// from the end of one column's values to the next column's labels: wide
/// enough that a value reads with its own label, not the next column's.
pub const FACT_GROUP_GAP: f32 = 32.0;

/// How wide a label column of facts has to be for the widest of `labels`:
/// what lists of facts that read as one, side by side or one under the
/// next, set their labels on. Facts that can be marked add
/// [`FACT_MARK_ROOM`].
pub fn fact_label_width<'a>(ui: &Ui, labels: impl IntoIterator<Item = &'a str>) -> f32 {
    let font = fact_font();
    labels
        .into_iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
                .ceil()
        })
        .fold(0.0, f32::max)
}

/// [`fact_rows`] on a label column `label_width` wide, which other lists of
/// facts on the page share. The fact whose linked value was followed, by a
/// click or by Enter on it.
///
/// A linked value is underlined only while the pointer is over it or it
/// has the keyboard's focus, as only a strip's tabs are underlined at
/// rest; the pointing hand and its hover say what following it does. A
/// marked value's mark hangs in front of it, in the label column's last
/// [`FACT_MARK_ROOM`].
pub fn fact_rows_on(ui: &mut Ui, facts: &[Fact<'_>], label_width: f32) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let font = fact_font();
    let mut followed = None;
    for (index, fact) in facts.iter().enumerate() {
        let (slot, response) = row_slot(ui, Some(label_width), Sense::hover());
        let painter = ui.painter();
        let label = elide_text(ui, fact.label, &font, slot.label.width());
        painter.with_clip_rect(slot.label).text(
            Pos2::new(slot.label.left(), slot.label.center().y),
            Align2::LEFT_CENTER,
            label,
            font.clone(),
            t.color.text_dim,
        );
        let elide = if fact.path {
            elide_path_front
        } else if fact.code {
            elide_middle
        } else {
            elide_text
        };
        let value_font = if fact.code {
            theme::mono(tokens::FS_1, FontWeight::Regular)
        } else {
            font.clone()
        };
        if let Some(problem) = fact.problem {
            // The mark hangs in front of the value, in the room the label
            // column keeps for it, so a marked value starts where a plain
            // one does.
            let side = PROBLEM_MARK_SIDE;
            paint_problem_mark(
                &painter.with_clip_rect(slot.rect),
                Rect::from_center_size(
                    Pos2::new(
                        slot.value.left() - PROBLEM_MARK_GAP - side * 0.5,
                        slot.value.center().y,
                    ),
                    Vec2::splat(side),
                ),
                problem,
            );
        }
        let value = elide(ui, fact.value, &value_font, slot.value.width());
        let words = painter.with_clip_rect(slot.value).text(
            Pos2::new(slot.value.left(), slot.value.center().y),
            Align2::LEFT_CENTER,
            value,
            value_font,
            t.color.text,
        );
        if let Some(action) = fact.link {
            let id = response.id.with("link");
            if link_over(ui, words, slot.value, id, fact.value, action).clicked() {
                followed = Some(index);
            }
        }
        let whole = fact.whole.unwrap_or(fact.value);
        announce_row(ui, &response, fact.label, whole);
        if let Some(problem) = fact.problem {
            // The mark is the row's only statement of severity, and a screen
            // reader cannot see it.
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_description(problem.announcement());
            });
        }
        response.on_hover_text(format!("{}: {}", fact.label, whole));
    }
    followed
}

/// One plain fact of a [`fact_rows_on`] list whose value takes the lines it
/// needs instead of eliding, for a value whose end says as much as its
/// start: "Edited since the last compile: 2 errors" cut to "2 err…" loses
/// the count. The label, and a marked value's mark, sit on the first line,
/// where a one-line fact's do; further lines grow the row downwards.
pub fn fact_row_wrapped_on(ui: &mut Ui, fact: &Fact<'_>, label_width: f32) {
    let t = Tokens::get(ui.ctx());
    let font = fact_font();
    let columns = RowColumns::of(ui, Some(label_width));
    let value = ui.painter().layout(
        fact.value.to_owned(),
        font.clone(),
        t.color.text,
        columns.value,
    );
    let row_height = property_row_height(ui);
    let value_pad = text_pad(row_height, &value);
    let height = (value.size().y + 2.0 * value_pad).max(row_height);
    let (slot, response) = columns.allocate(ui, height, Sense::hover());
    body::after_row(ui, slot.rect.bottom());
    let first_line = slot.rect.top() + row_height * 0.5;
    let label = elide_text(ui, fact.label, &font, slot.label.width());
    let painter = ui.painter();
    painter.with_clip_rect(slot.label).text(
        Pos2::new(slot.label.left(), first_line),
        Align2::LEFT_CENTER,
        label,
        font,
        t.color.text_dim,
    );
    if let Some(problem) = fact.problem {
        let side = PROBLEM_MARK_SIDE;
        paint_problem_mark(
            &painter.with_clip_rect(slot.rect),
            Rect::from_center_size(
                Pos2::new(
                    slot.value.left() - PROBLEM_MARK_GAP - side * 0.5,
                    first_line,
                ),
                Vec2::splat(side),
            ),
            problem,
        );
    }
    painter.galley(
        Pos2::new(slot.value.left(), slot.rect.top() + value_pad),
        value,
        t.color.text,
    );
    announce_row(ui, &response, fact.label, fact.value);
    if let Some(problem) = fact.problem {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(problem.announcement());
        });
    }
}

/// A row of a [`fact_rows_on`] list whose value is a control its caller
/// draws, such as a figure the reader drags or types: the label on the
/// list's label column `label_width` wide, and `control` laid out where the
/// list's values start, a field tall, so the settings the facts depend on
/// read as part of the same list.
pub fn fact_row_control_on<R>(
    ui: &mut Ui,
    label: &str,
    label_width: f32,
    control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let t = Tokens::get(ui.ctx());
    let font = fact_font();
    let (slot, _) = row_slot(ui, Some(label_width), Sense::hover());
    let words = elide_text(ui, label, &font, slot.label.width());
    ui.painter().with_clip_rect(slot.label).text(
        Pos2::new(slot.label.left(), slot.label.center().y),
        Align2::LEFT_CENTER,
        words,
        font.clone(),
        t.color.text_dim,
    );
    let field = slot.field();
    let inner = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(field)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                // A figure typed in the row is set as the facts' values are,
                // its line centred in the field.
                let line = ui.fonts_mut(|fonts| fonts.row_height(&font));
                ui.spacing_mut().button_padding.y = ((field.height() - line) * 0.5).max(0.0);
                ui.style_mut().override_font_id = Some(font);
                ui.spacing_mut().interact_size.y = field.height();
                control(ui)
            },
        )
        .inner;
    slot.close(ui);
    inner
}

/// The one face a [`fact_rows`] list sets its labels and values in.
fn fact_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

/// Property row whose value communicates an explicit semantic tone.
pub fn property_row_toned(ui: &mut Ui, label: &str, value: &str, value_tone: Color32) -> Response {
    let face = value_face(value);
    property_row_with_tone(ui, label, value, value_tone, None, elide_text, face, None)
}

/// The face a read-only value is set in, from what it says, as a
/// professional tool's property sheet sets it: a value of words (a state
/// such as "Found" or "Read-only", a name written as prose such as "Vendor
/// filter", a sentence) reads in the interface face like the label beside
/// it; a token (an instance or net name, a number, a quantity with its
/// unit, a digest, a deck statement) reads in mono, where 0 and O, 1 and l
/// differ and a column of them aligns.
pub fn value_face(value: &str) -> egui::FontId {
    if reads_as_words(value) {
        theme::field_sans()
    } else {
        theme::field_mono()
    }
}

/// Whether `value` is words: one capitalised word, or several of which one
/// at least is a word of prose.
fn reads_as_words(value: &str) -> bool {
    let mut tokens = value.split_whitespace();
    match (tokens.next(), tokens.next()) {
        (None, _) => false,
        (Some(only), None) => {
            let word = without_sentence_marks(only);
            is_prose_word(word)
                && word.chars().skip(1).all(|c| !c.is_uppercase())
                && word.chars().next().is_some_and(char::is_uppercase)
        }
        (Some(_), Some(_)) => value
            .split_whitespace()
            .any(|token| is_prose_word(without_sentence_marks(token))),
    }
}

/// `token` without the marks a sentence puts around a word: an opening
/// bracket or quote before it, a closing one or a stop after it. A mark
/// inside a token (".tran", "V(out)", "amp_core") is the token's own.
fn without_sentence_marks(token: &str) -> &str {
    token
        .trim_start_matches(['(', '"', '\u{201c}', '\u{2018}'])
        .trim_end_matches([
            ',', '.', ';', ':', '!', '?', ')', '"', '\u{201d}', '\u{2019}',
        ])
}

/// A word of prose: letters, with a hyphen or apostrophe inside, two at
/// least, some lower case (an all-capital token such as VDD names a net);
/// not a unit, so "1.2 V" and "100 MHz" stay quantities.
fn is_prose_word(word: &str) -> bool {
    word.chars().filter(|c| c.is_alphabetic()).count() >= 2
        && word.chars().any(char::is_lowercase)
        && word
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '-' | '\'' | '\u{2019}'))
        && !is_unit(word)
}

/// Whether `word` is a unit, with an SI prefix or without.
fn is_unit(word: &str) -> bool {
    const UNITS: [&str; 16] = [
        "Hz", "dB", "dBm", "dBV", "Ohm", "ohm", "V", "A", "W", "F", "H", "s", "S", "K", "m", "g",
    ];
    let bare = word
        .strip_prefix([
            'f', 'p', 'n', 'u', '\u{b5}', '\u{3bc}', 'm', 'k', 'M', 'G', 'T',
        ])
        .unwrap_or(word);
    UNITS.contains(&word) || UNITS.contains(&bare)
}

/// Property row whose value may carry a problem.
///
/// The value is always primary text. A [`Problem`] paints its mark in front of
/// the value, and is the only colour on the row; with none the row is a plain
/// [`property_row`], to the pixel.
pub fn property_row_problem(
    ui: &mut Ui,
    label: &str,
    value: &str,
    problem: Option<Problem>,
) -> Response {
    property_row_with_problem(ui, label, value, problem, None)
}

/// [`property_row_problem`] whose hover is `explanation` alone: the sentence
/// that says what the value means and where to deal with it, in place of a
/// tooltip that would repeat the row.
pub fn property_row_problem_explained(
    ui: &mut Ui,
    label: &str,
    value: &str,
    problem: Option<Problem>,
    explanation: &str,
) -> Response {
    property_row_with_problem(ui, label, value, problem, Some(explanation))
}

fn property_row_with_problem(
    ui: &mut Ui,
    label: &str,
    value: &str,
    problem: Option<Problem>,
    hover: Option<&str>,
) -> Response {
    let palette = Tokens::get(ui.ctx()).color;
    let response = property_row_with_tone(
        ui,
        label,
        value,
        palette.text,
        problem.map(|problem| (problem.mark(), problem.color(&palette))),
        // A status is words: cut after a whole one, never inside it.
        elide_at_words,
        value_face(value),
        hover,
    );
    if let Some(problem) = problem {
        // The mark is the row's only statement of severity, and a screen
        // reader cannot see it.
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(problem.announcement());
        });
    }
    response
}

/// Gap between a property row's label and value columns.
const PROPERTY_ROW_GAP: f32 = 8.0;
/// Share of the column space the label takes while the row is narrow enough
/// for the share to stay readable.
const PROPERTY_LABEL_FRACTION: f32 = 0.4;
/// Widest the label column is ever drawn.
///
/// The proportional share alone tracks the row forever, so a wide row pushes
/// every value roughly 40% across and opens a gap that reads as unfinished
/// layout — most visible when a two-column dialog collapses to one column at
/// its breakpoint and an aside's property list inherits the full dialog width.
/// The cap clears the widest label the workbench ships with room to spare, so
/// no label that fits today begins to elide; below roughly 470 px of row it
/// never binds, leaving inspector docks and narrow asides untouched.
const PROPERTY_LABEL_MAX_W: f32 = 176.0;

/// How wide a form's number field stands where the form asks for one
/// ([`property_row_number_input`]): room for the figures it holds and no
/// more, however wide its value column. A value column narrower than this is
/// the field's width, as in an inspector.
pub const FORM_NUMBER_W: f32 = 124.0;

/// Label and value column widths, and the gap between them, for a row whose
/// text spans `inner_width`: shared by every property row so a read-only row
/// and an editable row in the same list line up to the pixel.
pub(crate) fn property_row_columns(inner_width: f32) -> (f32, f32, f32) {
    let inner_width = inner_width.max(1.0);
    let gap = PROPERTY_ROW_GAP.min(inner_width);
    let columns_width = (inner_width - gap).max(1.0);
    let label_column = (columns_width * PROPERTY_LABEL_FRACTION).min(PROPERTY_LABEL_MAX_W);
    let value_column = (columns_width - label_column).max(1.0);
    (label_column, gap, value_column)
}

/// The horizontal geometry a control row needs to sit inside a property list:
/// where the label starts, and where the value column it has to line up with
/// begins, both measured from the left of a row `width` wide laid out in `ui`.
/// The value column ends [`panel_inset`] short of the row's right edge.
///
/// A row that carries a live control rather than a painted value cannot use
/// [`property_row`], but it is read as part of the same block, and a block with
/// two label columns reads as two blocks. The only honest source for that
/// offset is the arithmetic the painted rows already use.
pub fn property_row_control_columns(ui: &Ui, width: f32) -> (f32, f32) {
    let pad = panel_inset(ui);
    let (label_column, gap, _) = property_row_columns(width - 2.0 * pad);
    (pad, pad + label_column + gap)
}

/// [`property_row_columns`] for a caller that knows how wide its labels are.
///
/// The proportional label share suits a list whose rows were never measured.
/// A grid of short cells is the other case: two fifths of a 260 point cell is
/// narrower than `Emission Mean Time` while the value beside it has room to
/// spare, so a grid that has measured its labels states the width they need
/// and the value takes the rest. The stated width is held to what leaves a
/// value column worth typing in.
fn property_row_columns_with(inner_width: f32, label_width: Option<f32>) -> (f32, f32, f32) {
    let (label_column, gap, value_column) = property_row_columns(inner_width);
    let Some(stated) = label_width else {
        return (label_column, gap, value_column);
    };
    let columns_width = label_column + value_column;
    let label_column = stated.clamp(0.0, (columns_width - PROPERTY_VALUE_MIN_W).max(0.0));
    (label_column, gap, (columns_width - label_column).max(1.0))
}

/// Narrowest value column a row with a stated label width is left with.
const PROPERTY_VALUE_MIN_W: f32 = 96.0;

/// How wide a property row has to be to show a label `label_width` wide
/// beside the narrowest value column, outside a panel body.
pub fn property_row_width_for_label(label_width: f32) -> f32 {
    2.0 * PANEL_INSET + label_width + PROPERTY_ROW_GAP + PROPERTY_VALUE_MIN_W
}

/// One property row's slot: the whole row, and its label and value columns
/// on the panel inset.
#[derive(Debug, Clone, Copy)]
struct RowSlot {
    rect: Rect,
    label: Rect,
    value: Rect,
}

impl RowSlot {
    /// Where a field goes in the row's value column: a pixel in from the
    /// row's top and bottom.
    fn field(&self) -> Rect {
        body::row_field(self.value)
    }

    /// [`Self::field`] no wider than `most`, from the value column's left.
    fn field_at_most(&self, most: f32) -> Rect {
        let field = self.field();
        Rect::from_min_size(
            field.min,
            Vec2::new(field.width().min(most), field.height()),
        )
    }

    /// Put the cursor back under the row once a widget has been placed in it.
    /// Placing a field leaves the cursor under the field, a pixel above the
    /// row's bottom, so the next row would start a pixel inside this one.
    fn close(&self, ui: &mut Ui) {
        let _ = ui.advance_cursor_after_rect(self.rect);
    }
}

/// A row's column widths before it is allocated, so a row that measures its
/// text against its columns can size itself first.
#[derive(Debug, Clone, Copy)]
struct RowColumns {
    pad: f32,
    width: f32,
    label: f32,
    gap: f32,
    value: f32,
}

/// The labels of a block of rows drawn in [`fitted_label_column`]: the
/// column the block states for its rows, and the widest label drawn in it
/// so far this frame.
#[derive(Debug, Clone, Copy, Default)]
struct FittedLabels {
    stated: Option<f32>,
    widest: f32,
}

fn fitted_labels_id() -> egui::Id {
    egui::Id::new("rspice.kit.fitted-label-column")
}

/// Draw `add`'s property rows on one label column as wide as their widest
/// label, not two fifths of the row: every value in the block starts at one
/// x, and a field that holds a long value, an axis range, gets the room the
/// labels leave. The width is the widest label the block drew the frame
/// before, so a block's first frame takes the proportional column and the
/// next settles; a row that states its own label width keeps it.
pub fn fitted_label_column<R>(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let key = fitted_labels_id().with(id);
    let stated = ui.data(|data| data.get_temp::<f32>(key));
    let outer = ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id()));
    ui.data_mut(|data| {
        data.insert_temp(
            fitted_labels_id(),
            FittedLabels {
                stated,
                widest: 0.0,
            },
        );
    });
    let inner = add(ui);
    let drawn = ui.data_mut(|data| {
        let drawn = data.get_temp::<FittedLabels>(fitted_labels_id());
        match outer {
            Some(outer) => {
                data.insert_temp(fitted_labels_id(), outer);
            }
            None => data.remove::<FittedLabels>(fitted_labels_id()),
        }
        drawn
    });
    if let Some(drawn) = drawn.filter(|drawn| drawn.widest > 0.0) {
        let widest = drawn.widest.ceil();
        if stated != Some(widest) {
            ui.data_mut(|data| data.insert_temp(key, widest));
            ui.ctx().request_repaint();
        }
    }
    inner
}

/// The face a property row sets its label in.
pub fn property_label_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

/// How wide a property row's label column has to be for the widest of
/// `labels`, in the face a row sets its label in.
pub fn property_label_width<'a>(ui: &Ui, labels: impl IntoIterator<Item = &'a str>) -> f32 {
    let font = property_label_font();
    labels
        .into_iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
                .ceil()
        })
        .fold(0.0, f32::max)
}

/// How far in from the panel's left edge a field's text starts, in a row
/// laid out in `ui` now: where a table read as part of the form starts its
/// second column's words, so they stand under the fields' text.
pub fn field_text_offset(ui: &Ui) -> f32 {
    let columns = RowColumns::of(ui, None);
    // In a panel body the row starts on the body's inset, which a table
    // bleeds back out of.
    let bleed = if columns.pad == 0.0 { PANEL_INSET } else { 0.0 };
    bleed + columns.pad + columns.label + columns.gap + tokens::FIELD_TEXT_INSET
}

/// Draw `add`'s property rows on a label column `width` wide, as long as that
/// leaves the value column its narrowest width: a panel that states its
/// column from something other than the rows it holds, so that every value
/// in it starts on one x whatever it shows.
pub fn label_column<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let outer = ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id()));
    ui.data_mut(|data| {
        data.insert_temp(
            fitted_labels_id(),
            FittedLabels {
                stated: Some(width.max(0.0)),
                widest: 0.0,
            },
        );
    });
    let inner = add(ui);
    ui.data_mut(|data| match outer {
        Some(outer) => {
            data.insert_temp(fitted_labels_id(), outer);
        }
        None => {
            data.remove::<FittedLabels>(fitted_labels_id());
        }
    });
    inner
}

/// [`label_column`] at least `width` wide, and wider where one of `add`'s
/// own labels is: a panel that shares another's column but whose rows are
/// its own, so none of them is cut to align. The block's widest label is
/// the one it drew the frame before, under `id`, so a block whose label
/// outgrows `width` settles on its second frame.
pub fn label_column_at_least<R>(
    ui: &mut Ui,
    id: &str,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let key = fitted_labels_id().with(id);
    let drawn_before = ui.data(|data| data.get_temp::<f32>(key)).unwrap_or(0.0);
    let stated = width.max(drawn_before).max(0.0);
    let outer = ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id()));
    ui.data_mut(|data| {
        data.insert_temp(
            fitted_labels_id(),
            FittedLabels {
                stated: Some(stated),
                widest: 0.0,
            },
        );
    });
    let inner = add(ui);
    let drawn = ui.data_mut(|data| {
        let drawn = data.get_temp::<FittedLabels>(fitted_labels_id());
        match outer {
            Some(outer) => {
                data.insert_temp(fitted_labels_id(), outer);
            }
            None => data.remove::<FittedLabels>(fitted_labels_id()),
        }
        drawn
    });
    let widest = drawn.map_or(0.0, |drawn| drawn.widest.ceil());
    if widest != drawn_before {
        ui.data_mut(|data| data.insert_temp(key, widest));
        if width.max(widest) != stated {
            ui.ctx().request_repaint();
        }
    }
    inner
}

/// Draw `add`'s property rows with their value column starting `value_left`
/// in from each row's left edge, as long as that leaves the value column its
/// narrowest width: rows opened inside a table, their fields on the rule of
/// the table's second column, so a field's text starts where that column's
/// cells start theirs.
pub fn value_column_at<R>(ui: &mut Ui, value_left: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let label = (value_left - panel_inset(ui) - PROPERTY_ROW_GAP).max(0.0);
    let outer = ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id()));
    ui.data_mut(|data| {
        data.insert_temp(
            fitted_labels_id(),
            FittedLabels {
                stated: Some(label),
                widest: 0.0,
            },
        );
    });
    let inner = add(ui);
    ui.data_mut(|data| match outer {
        Some(outer) => {
            data.insert_temp(fitted_labels_id(), outer);
        }
        None => {
            data.remove::<FittedLabels>(fitted_labels_id());
        }
    });
    inner
}

/// Inside [`fitted_label_column`], count `label` in the width the block's
/// labels need.
fn fit_label(ui: &Ui, label: &str, font: &egui::FontId) {
    let Some(mut fitted) = ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id())) else {
        return;
    };
    let width = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x;
    if width > fitted.widest {
        fitted.widest = width;
        ui.data_mut(|data| data.insert_temp(fitted_labels_id(), fitted));
    }
}

impl RowColumns {
    fn of(ui: &Ui, label_width: Option<f32>) -> Self {
        let label_width = label_width.or_else(|| {
            ui.data(|data| data.get_temp::<FittedLabels>(fitted_labels_id()))
                .and_then(|fitted| fitted.stated)
        });
        let pad = panel_inset(ui);
        let width = ui.available_width().max(1.0);
        let (label, gap, value) = property_row_columns_with(width - 2.0 * pad, label_width);
        Self {
            pad,
            width,
            label,
            gap,
            value,
        }
    }

    /// Allocate a row `height` tall on these columns.
    fn allocate(self, ui: &mut Ui, height: f32, sense: Sense) -> (RowSlot, Response) {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(self.width, height), sense);
        let label_left = rect.left() + self.pad;
        let label = Rect::from_x_y_ranges(label_left..=label_left + self.label, rect.y_range());
        let value_left = label.right() + self.gap;
        let value = Rect::from_x_y_ranges(
            value_left..=(rect.right() - self.pad).max(value_left),
            rect.y_range(),
        );
        (RowSlot { rect, label, value }, response)
    }
}

/// A one-line row's slot, `property_row_height` tall.
fn row_slot(ui: &mut Ui, label_width: Option<f32>, sense: Sense) -> (RowSlot, Response) {
    let height = property_row_height(ui);
    let (slot, response) = RowColumns::of(ui, label_width).allocate(ui, height, sense);
    body::after_row(ui, slot.rect.bottom());
    (slot, response)
}

/// [`row_slot`] for a row that holds a field: the field keeps
/// [`tokens::FORM_ROW_GAP`] clear of the field or the header band above it.
fn field_slot(ui: &mut Ui, label_width: Option<f32>, sense: Sense) -> (RowSlot, Response) {
    body::before_field_row(ui);
    row_slot(ui, label_width, sense)
}

/// Publish a row's bounds and words for assistive technology: the row is
/// painted rather than laid out from widgets, so nothing else would.
pub(crate) fn announce_row(ui: &Ui, response: &Response, label: &str, value: &str) {
    let rect = response.rect;
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_value(value);
        node.set_bounds(egui::accesskit::Rect {
            x0: rect.min.x.into(),
            y0: rect.min.y.into(),
            x1: rect.max.x.into(),
            y1: rect.max.y.into(),
        });
    });
}

/// How far a property field's text stands in from the field's left edge,
/// typed or chosen, as egui's margins count.
const FIELD_TEXT_INSET: i8 = tokens::FIELD_TEXT_INSET as i8;

/// The margin a single-line field takes so its text sits centred in `field`.
fn field_margin(ui: &Ui, field: Rect, horizontal: i8) -> egui::Margin {
    hinted_field_margin(ui, field, horizontal, false)
}

/// [`field_margin`] for a field that may be showing its hint. egui sets a hint
/// in the body face, whose line can be taller than the field's mono face, so
/// while the hint shows the margin is measured against the taller of the two. Either way the margins
/// fill `field` exactly, the odd pixel below, so an empty field and a filled
/// one are one height.
fn hinted_field_margin(ui: &Ui, field: Rect, horizontal: i8, hint_shown: bool) -> egui::Margin {
    let mut text = ui.fonts_mut(|fonts| fonts.row_height(&theme::field_mono()));
    if hint_shown {
        let hint_font = egui::FontSelection::Default.resolve(ui.style());
        text = text.max(ui.fonts_mut(|fonts| fonts.row_height(&hint_font)));
    }
    let room = (field.height() - text).clamp(0.0, 24.0);
    let top = (room * 0.5).floor();
    egui::Margin {
        left: horizontal,
        right: horizontal,
        top: top as i8,
        bottom: (room - top).floor() as i8,
    }
}

/// Property row whose right-hand column is a sentence or a list rather than a
/// value.
///
/// The single-line row elides, which is right for a value: a clipped number is
/// obviously clipped, and the whole one is a click away. It is wrong for prose.
/// "keep each member's own contra…" is a rule stated up to its first clause,
/// and nothing else on the surface finishes it. This row keeps the same label
/// column and lets the value column take the lines it needs. Sans rather than
/// the mono a value gets — the distinction is the point: a mono cell holds a
/// value, this one holds a sentence. Its lines start where a value does.
pub fn property_row_wrapped(ui: &mut Ui, label: &str, text: &str) -> Response {
    let t = Tokens::get(ui.ctx());
    let label_font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let value_font = theme::field_sans();
    let columns = RowColumns::of(ui, None);
    fit_label(ui, label, &label_font);
    let label_galley = ui.painter().layout_no_wrap(
        elide_text(ui, label, &label_font, columns.label),
        label_font,
        t.color.text_dim,
    );
    let value_width = (columns.value - tokens::FIELD_TEXT_INSET).max(1.0);
    let value_galley = ui
        .painter()
        .layout(text.to_owned(), value_font, t.color.text, value_width);
    // The label and the value's first line each sit where a one-line row's
    // text sits, centred on the row by their own line height (the value is a
    // size above the label); further lines grow the row downwards.
    let row_height = property_row_height(ui);
    let label_pad = text_pad(row_height, &label_galley);
    let value_pad = text_pad(row_height, &value_galley);
    let height = (value_galley.size().y + 2.0 * value_pad).max(row_height);
    let (slot, response) = columns.allocate(ui, height, Sense::hover());
    ui.painter().galley(
        Pos2::new(slot.label.left(), slot.rect.top() + label_pad),
        label_galley,
        t.color.text_dim,
    );
    ui.painter().galley(
        Pos2::new(
            slot.value.left() + tokens::FIELD_TEXT_INSET,
            slot.rect.top() + value_pad,
        ),
        value_galley,
        t.color.text,
    );
    announce_row(ui, &response, label, text);
    response
}

/// A read-only property row whose value is a name to be read whole: a
/// [`property_row`] while it fits its column, else wrapped onto the lines it
/// needs, as [`property_row_wrapped`] wraps a sentence, never elided. A
/// name that must not break between two words joins them with a no-break
/// space.
pub fn property_row_whole(ui: &mut Ui, label: &str, value: &str) -> Response {
    let columns = RowColumns::of(ui, None);
    let width = ui
        .painter()
        .layout_no_wrap(value.to_owned(), value_face(value), Color32::PLACEHOLDER)
        .size()
        .x;
    if width <= columns.value - tokens::FIELD_TEXT_INSET {
        property_row(ui, label, value)
    } else {
        property_row_wrapped(ui, label, value)
    }
}

/// A row's label, in its column: secondary sans, centred on the row, elided
/// when the column is too narrow for it.
pub(crate) fn row_label(ui: &Ui, column: Rect, label: &str) {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    fit_label(ui, label, &font);
    let shown = elide_text(ui, label, &font, column.width());
    ui.painter().with_clip_rect(column).text(
        Pos2::new(column.left(), column.center().y),
        Align2::LEFT_CENTER,
        shown,
        font,
        t.color.text_dim,
    );
}

/// Space above a line of text set in a row `row_height` tall so the line sits
/// centred in it, as a one-line row's text does.
pub(crate) fn text_pad(row_height: f32, line: &egui::Galley) -> f32 {
    let first = line
        .rows
        .first()
        .map_or(line.size().y, |row| row.rect().height());
    ((row_height - first) * 0.5).max(2.0)
}

/// Editable twin of [`property_row`]: the same label column and value
/// column, with a compact mono input in place of the painted value.
///
/// `invalid` outlines the input in the error tone — the typed text has not
/// been applied to the design.
///
/// Escape puts back what the field held when it was given the keyboard, here
/// and in every row below that is typed in, so a caller that keeps the text
/// once the field lets go keeps nothing of what was given up.
pub fn property_row_input(ui: &mut Ui, label: &str, value: &mut String, invalid: bool) -> Response {
    property_row_input_with_hint(ui, label, value, "", invalid)
}

/// Editable property row that keeps inherited/default copy inside the input
/// without making that presentation text part of the authoritative value.
///
/// This is important for override fields: focusing an inherited value must
/// not itself materialize an override; only authored text may do that.
pub fn property_row_input_with_hint(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    invalid: bool,
) -> Response {
    let before = value.clone();
    let stand_in = hint_shows(value, hint).then_some(StandIn::Form);
    let field = FieldText::new(ui, value, invalid);
    let mut layout = field.layouter();
    let mut response = property_row_text_edit_in(
        ui,
        label,
        hinted_edit(value, hint),
        Some((&field, &mut layout)),
        invalid,
        None,
        stand_in,
        None,
    );
    give_back_on_escape(ui, &mut response, value, before);
    response
}

/// [`property_row_input`] for a number: the field is [`FORM_NUMBER_W`] wide,
/// room for its figures, not a text field's width.
pub fn property_row_number_input(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    invalid: bool,
) -> Response {
    let before = value.clone();
    let field = FieldText::new(ui, value, invalid);
    let mut layout = field.layouter();
    let mut response = property_row_text_edit_in(
        ui,
        label,
        hinted_edit(value, ""),
        Some((&field, &mut layout)),
        invalid,
        None,
        None,
        Some(FORM_NUMBER_W),
    );
    give_back_on_escape(ui, &mut response, value, before);
    response
}

/// [`property_row_input_with_hint`] where what stands in for an empty value
/// is `default`, the value that applies while the field is empty: inherited,
/// or what prints in its place. It reads a step below an authored value and
/// a step above the form a value is written in, so a default is taken for
/// neither.
pub fn property_row_input_with_default(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    default: &str,
    invalid: bool,
) -> Response {
    let before = value.clone();
    let stand_in = hint_shows(value, default).then_some(StandIn::Default);
    let field = FieldText::new(ui, value, invalid);
    let mut layout = field.layouter();
    let mut response = property_row_text_edit_in(
        ui,
        label,
        hinted_edit(value, default),
        Some((&field, &mut layout)),
        invalid,
        None,
        stand_in,
        None,
    );
    give_back_on_escape(ui, &mut response, value, before);
    response
}

/// What an empty field shows in its value's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StandIn {
    /// The form a value is written in, such as "YYYY-MM-DD": the faintest
    /// tone, so it never reads as a value.
    Form,
    /// The value that applies while the field is empty: the secondary tone.
    Default,
}

/// [`property_row_input_with_hint`] with the label column its caller measured.
pub fn property_row_input_with_hint_labelled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    invalid: bool,
    label_width: f32,
) -> Response {
    let before = value.clone();
    let stand_in = hint_shows(value, hint).then_some(StandIn::Form);
    let field = FieldText::new(ui, value, invalid);
    let mut layout = field.layouter();
    let mut response = property_row_text_edit_in(
        ui,
        label,
        hinted_edit(value, hint),
        Some((&field, &mut layout)),
        invalid,
        Some(label_width),
        stand_in,
        None,
    );
    give_back_on_escape(ui, &mut response, value, before);
    response
}

/// Whether Escape was pressed this frame, read off the frame's raw events:
/// where Escape names a command, as Design's Cancel, the shortcut takes it
/// from the frame's keys before a field drawn in a dock reads them.
#[must_use]
pub fn escape_pressed(ui: &Ui) -> bool {
    ui.input(|input| {
        input.raw.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::Escape,
                    pressed: true,
                    ..
                }
            )
        })
    })
}

/// Put back in `value` what its field held when it was given the keyboard,
/// where Escape took the keyboard away: egui ends the typing on Escape as on
/// Enter, and whoever keeps a text on leaving its field would keep the one
/// given up. `before` is what the field held before it was shown this frame.
fn give_back_on_escape(ui: &Ui, response: &mut Response, value: &mut String, before: String) {
    let opened = response.id.with("opened-with");
    if response.has_focus() {
        let taken = response.gained_focus();
        ui.data_mut(|data| {
            if taken {
                data.insert_temp(opened, before);
            } else {
                data.get_temp_mut_or_insert_with(opened, || before);
            }
        });
    } else if response.lost_focus() {
        let held = ui.data_mut(|data| {
            let held = data.get_temp::<String>(opened);
            data.remove::<String>(opened);
            held
        });
        if let Some(held) = held.filter(|held| held != value)
            && escape_pressed(ui)
        {
            *value = held;
            response.mark_changed();
        }
    }
}

/// Whether a field holding `value` shows `hint` in its place.
pub(crate) fn hint_shows(value: &str, hint: &str) -> bool {
    value.is_empty() && !hint.is_empty()
}

/// A single-line editor over `value`, with `hint` only when there is one: egui
/// lays even an empty hint out in place of empty text, in a taller face than
/// the field's, so an empty field given `""` grew a pixel past its row.
pub(crate) fn hinted_edit<'t>(value: &'t mut String, hint: &str) -> egui::TextEdit<'t> {
    let edit = egui::TextEdit::singleline(value);
    if hint.is_empty() {
        edit
    } else {
        edit.hint_text(hint.to_owned())
    }
}

/// Show a property-row field with the palette's own tones on both the value
/// and the hint standing in for it.
///
/// egui decides neither for us the way we want them. The value it paints in
/// `widgets.inactive`, the tone a resting button gets, so an authored value
/// came out two steps below the same fact on the read-only row above it. The
/// hint it paints in `Visuals::weak_text_color`, which it derives by fading
/// the body tone rather than reading the palette, and which it overwrites on
/// the atoms afterwards, so `RichText::color` on a hint does not survive:
/// stating the tone on the style for the length of the put is the only way to
/// reach it. Unstated, the hint landed about a tenth below the value — a
/// column of inherited defaults every one of which read as declared.
///
/// Both ends of that gap move here, and nothing about the field's geometry
/// does: a row whose value is inherited is still an empty field.
fn show_property_field(ui: &mut Ui, rect: Rect, edit: egui::TextEdit<'_>) -> Response {
    let faint = Tokens::get(ui.ctx()).color.text_faint;
    show_property_field_toned(ui, rect, edit, faint, None)
}

/// [`show_property_field`] with what stands in for an empty value painted in
/// `stand_in`, and shown through `reading` where the editor lays its text
/// out in the order it is read.
fn show_property_field_toned(
    ui: &mut Ui,
    rect: Rect,
    edit: egui::TextEdit<'_>,
    stand_in: Color32,
    reading: Option<&crate::text::ReadingOrderEdit>,
) -> Response {
    let restored = ui.visuals_mut().weak_text_color.replace(stand_in);
    let response =
        match reading {
            // `Ui::put`, keeping the editor's output.
            Some(reading) => {
                let builder = egui::UiBuilder::new().max_rect(rect).layout(
                    egui::Layout::centered_and_justified(egui::Direction::TopDown),
                );
                reading
                    .show(ui, |ui| ui.scope_builder(builder, |ui| edit.show(ui)).inner)
                    .response
                    .response
            }
            None => ui.put(rect, edit),
        };
    ui.visuals_mut().weak_text_color = restored;
    response
}

/// A [`FieldText`]'s layout, handed to the field's editor.
type FieldLayout<'t> =
    &'t mut dyn FnMut(&Ui, &dyn egui::TextBuffer, f32) -> std::sync::Arc<egui::Galley>;

/// How a property field lays its value out, in its own face and in value
/// ink, or in the error tone where its text is `invalid`. Resting: on one
/// line, cut to the field with an ellipsis ending what is cut, in the order
/// it is read. Being edited: whole, as egui's editor lays it out, or for
/// text holding right-to-left characters in the order it is read, with the
/// caret and selection [`crate::text::ReadingOrderEdit`] draws over it.
struct FieldText {
    font: egui::FontId,
    ink: Color32,
    editing: std::cell::Cell<bool>,
    reading: Option<crate::text::ReadingOrderEdit>,
}

impl FieldText {
    fn new(ui: &Ui, value: &str, invalid: bool) -> Self {
        let t = Tokens::get(ui.ctx());
        let ink = if invalid { t.color.err } else { t.color.text };
        let font = theme::field_mono();
        Self {
            reading: crate::text::ReadingOrderEdit::new(ui, value, font.clone(), Some(ink), false),
            font,
            ink,
            editing: std::cell::Cell::new(false),
        }
    }

    /// The layout to give the field's editor: the resting one, or while
    /// [`Self::editing`] is set, the one [`Self::reading`] lays out.
    fn layouter(
        &self,
    ) -> impl FnMut(&Ui, &dyn egui::TextBuffer, f32) -> std::sync::Arc<egui::Galley> + '_ {
        let mut reading = self
            .reading
            .as_ref()
            .map(crate::text::ReadingOrderEdit::layouter);
        move |ui: &Ui, text: &dyn egui::TextBuffer, wrap_width: f32| {
            if let Some(reading) = reading.as_mut().filter(|_| self.editing.get()) {
                return reading(ui, text, wrap_width);
            }
            ui.fonts_mut(|fonts| {
                crate::text::layout(
                    fonts,
                    text.as_str(),
                    egui::TextFormat::simple(self.font.clone(), self.ink),
                    egui::text::TextWrapping::truncate_at_width(wrap_width),
                )
            })
        }
    }
}

/// A text row's field, no wider than `most` where the form asks.
#[expect(clippy::too_many_arguments)]
fn property_row_text_edit_in<'t>(
    ui: &mut Ui,
    label: &str,
    edit: egui::TextEdit<'t>,
    field: Option<(&'t FieldText, FieldLayout<'t>)>,
    invalid: bool,
    label_width: Option<f32>,
    stand_in: Option<StandIn>,
    most: Option<f32>,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, row) = field_slot(ui, label_width, Sense::hover());
    row_label(ui, slot.label, label);
    let value_rect = most.map_or_else(|| slot.field(), |most| slot.field_at_most(most));
    let ink = if invalid { t.color.err } else { t.color.text };
    // A value longer than its field ends in an ellipsis while the field
    // rests, so a cut reads as a cut, as it does on a read-only row. Being
    // edited, it is laid out whole: the caret and the selection index its
    // characters, and the field scrolls to them. The row remembers which
    // editor is its field, so whether that editor holds the focus is read
    // before it is shown, and read without side effects: a response read
    // ahead would surrender a focus the press of that pass took elsewhere.
    let editing = field.is_some()
        && ui
            .data_mut(|data| data.get_temp::<egui::Id>(row.id))
            .is_some_and(|field| ui.memory(|memory| memory.has_focus(field)));
    let mut edit = edit
        .font(theme::field_mono())
        .margin(hinted_field_margin(
            ui,
            value_rect,
            FIELD_TEXT_INSET,
            stand_in.is_some(),
        ))
        .desired_width(value_rect.width())
        .text_color(ink);
    let rests = field.is_some();
    let mut reading = None;
    if let Some((text, layout)) = field {
        // A press on a resting field of right-to-left text lays it out as
        // being edited already, so the caret lands where the press was.
        let editing = editing
            || (text.reading.is_some()
                && ui.rect_contains_pointer(value_rect)
                && ui.input(|input| input.pointer.primary_pressed()));
        text.editing.set(editing);
        if !editing {
            edit = edit.layouter(layout);
        } else if let Some(text_reading) = &text.reading {
            edit = edit.layouter(layout);
            reading = Some(text_reading);
        }
    }
    let stand_in_tone = if stand_in == Some(StandIn::Default) {
        t.color.text_dim
    } else {
        t.color.text_faint
    };
    let response = show_property_field_toned(ui, value_rect, edit, stand_in_tone, reading);
    if rests {
        ui.data_mut(|data| data.insert_temp(row.id, response.id));
    }
    slot.close(ui);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_description(if invalid {
            "Editable engineering value with a validation error"
        } else {
            "Editable engineering value"
        });
        if invalid {
            node.set_invalid(egui::accesskit::Invalid::True);
        } else {
            node.clear_invalid();
        }
    });
    if invalid {
        ui.painter().rect_stroke(
            value_rect,
            t.radius,
            egui::Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
    }
    response
}

/// A named action drawn as a square bordered icon button: beside an
/// editable property value, or at the right end of a header.
#[derive(Debug, Clone, Copy)]
pub struct PropertyRowAction<'a> {
    pub icon: WorkbenchIcon,
    pub label: &'a str,
    pub enabled: bool,
    pub disabled_reason: Option<&'a str>,
}

/// A read-only value with one action on it at the field's trailing edge: the
/// value stands in the text column, cut at its end where the button leaves it
/// no room, and marked where it carries a problem.
pub fn property_row_action(
    ui: &mut Ui,
    label: &str,
    value: &str,
    problem: Option<Problem>,
    action: PropertyRowAction<'_>,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let field = slot.field();
    let button = Rect::from_min_max(
        Pos2::new(field.right() - field.height(), field.top()),
        field.max,
    );
    let mut left = slot.value.left();
    if let Some(problem) = problem {
        let mark = Rect::from_min_size(
            Pos2::new(left, slot.value.center().y - PROBLEM_MARK_SIDE * 0.5),
            Vec2::splat(PROBLEM_MARK_SIDE),
        );
        paint_problem_mark(ui.painter(), mark, problem);
        left += PROBLEM_MARK_ADVANCE;
    }
    let font = value_face(value);
    let shown = elide_text(ui, value, &font, (button.left() - 4.0 - left).max(1.0));
    let galley = ui.painter().layout_no_wrap(shown, font, t.color.text);
    let at = Pos2::new(left, slot.value.center().y - galley.size().y * 0.5);
    let words = ui.interact(
        Rect::from_min_size(at, galley.size()),
        ui.id().with(("property-row-value", label)),
        Sense::hover(),
    );
    ui.painter().galley(at, galley, t.color.text);
    ui.ctx().accesskit_node_builder(words.id, |node| {
        node.set_role(egui::accesskit::Role::Label);
        node.set_label(format!("{label}: {value}"));
        if let Some(problem) = problem {
            node.set_description(problem.announcement());
        }
    });
    let _ = words.on_hover_text(value);
    let response = bordered_icon_button(
        ui,
        button,
        ui.id().with(("property-row-action", label, action.label)),
        action,
    );
    slot.close(ui);
    response
}

/// Editable property row with one compact trailing action. The action owns
/// fixed width so focusing or editing the text field never shifts adjacent
/// rows.
///
/// `shorter` are shorter spellings of `value`, most precise first. At rest a
/// value too wide for its field shows the first of them that fits, and only
/// past the last is it cut from the middle; hovering shows `value` whole and
/// editing gets it back.
pub fn property_row_input_action(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    invalid: bool,
    action: PropertyRowAction<'_>,
    shorter: &[String],
) -> (Response, Response) {
    input_action_row(ui, label, value, None, None, invalid, action, shorter, None)
}

/// [`property_row_input_action`] that states `note` after its value at rest,
/// muted, where the value leaves room for it: what the value is drawn from,
/// such as the library a model comes from. The note is not part of the value
/// and editing the field does not show it.
pub fn property_row_input_action_noted(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    note: Option<&str>,
    invalid: bool,
    action: PropertyRowAction<'_>,
) -> (Response, Response) {
    input_action_row(ui, label, value, None, note, invalid, action, &[], None)
}

/// [`property_row_input_action`] whose empty value shows `hint`, the form a
/// value is written in, in the faintest tone, as
/// [`property_row_input_with_hint`] does.
pub fn property_row_input_action_with_hint(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    invalid: bool,
    action: PropertyRowAction<'_>,
) -> (Response, Response) {
    input_action_row(
        ui,
        label,
        value,
        Some((hint, StandIn::Form)),
        None,
        invalid,
        action,
        &[],
        None,
    )
}

/// [`property_row_input_action_with_hint`] with the label column its caller
/// measured.
pub fn property_row_input_action_with_hint_labelled(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    invalid: bool,
    action: PropertyRowAction<'_>,
    label_width: f32,
) -> (Response, Response) {
    input_action_row(
        ui,
        label,
        value,
        Some((hint, StandIn::Form)),
        None,
        invalid,
        action,
        &[],
        Some(label_width),
    )
}

/// [`property_row_input_action`] whose empty value shows `default`, the
/// value that applies while the field is empty, a step below an authored
/// value, as [`property_row_input_with_default`] does.
pub fn property_row_input_action_with_default(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    default: &str,
    invalid: bool,
    action: PropertyRowAction<'_>,
) -> (Response, Response) {
    input_action_row(
        ui,
        label,
        value,
        Some((default, StandIn::Default)),
        None,
        invalid,
        action,
        &[],
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the row's label and value, what stands in for an empty value, the note after it, its state, its action, its shorter spellings and its label's column"
)]
fn input_action_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    stand_in: Option<(&str, StandIn)>,
    note: Option<&str>,
    invalid: bool,
    action: PropertyRowAction<'_>,
    shorter: &[String],
    label_width: Option<f32>,
) -> (Response, Response) {
    let action_label = action.label;
    let before = value.clone();
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, label_width, Sense::hover());
    row_label(ui, slot.label, label);

    // The action is a square as tall as the field beside it, ending on the
    // inset where every other row's value ends.
    let field = slot.field();
    let action_size = field.height();
    let action_gap = 4.0;
    let action_rect = Rect::from_min_max(
        Pos2::new(field.right() - action_size, field.top()),
        field.max,
    );
    let value_rect = Rect::from_min_max(
        field.min,
        Pos2::new(
            (action_rect.left() - action_gap).max(field.left()),
            field.bottom(),
        ),
    );
    let text_color = if invalid {
        t.color.err
    } else {
        ui.visuals().override_text_color.unwrap_or(t.color.text)
    };
    let (hint, stand_in_tone) = match stand_in {
        Some((hint, StandIn::Default)) => (hint, t.color.text_dim),
        Some((hint, StandIn::Form)) => (hint, t.color.text_faint),
        None => ("", t.color.text_faint),
    };
    let margin = field_margin(ui, value_rect, 7);
    let edit = hinted_edit(value, hint)
        .font(theme::field_mono())
        .desired_width(value_rect.width())
        .margin(margin);
    let restored = ui.visuals_mut().weak_text_color.replace(stand_in_tone);
    let (edit_response, elided) = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(value_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                // The id the field is about to take, so it can be asked
                // whether it is being edited before it paints anything.
                let id = ui.next_auto_id();
                if ui.memory(|memory| memory.has_focus(id)) {
                    return (edit.text_color(text_color).show(ui).response.response, None);
                }
                // At rest the field paints its text itself, shortened from
                // the middle when it would not fit: a value clipped at its
                // right edge looks complete and is not. Editing gets the
                // whole text back, scrolled the way any field scrolls.
                let output = edit.text_color(Color32::TRANSPARENT).show(ui);
                let font = theme::field_mono();
                let full = output.galley.text();
                let width = output.text_clip_rect.width();
                let shown = at_rest_text(ui, full, shorter, &font, text_color, width);
                let note = note.filter(|note| !note.is_empty() && !full.is_empty());
                // What the field could not show whole, its value or the note
                // after it, its hover says in full.
                let whole = match note {
                    Some(note) => format!("{full} \u{b7} {note}"),
                    None => full.to_owned(),
                };
                let mut elided = (shown != full).then(|| whole.clone());
                // An empty field paints nothing of its own: the form a value
                // is written in, when there is one, stands in its place.
                if !shown.is_empty() {
                    let painter = ui.painter().with_clip_rect(output.text_clip_rect);
                    let drawn = painter.text(
                        output.galley_pos,
                        Align2::LEFT_TOP,
                        &shown,
                        font.clone(),
                        text_color,
                    );
                    // The note follows a value shown whole, and only where
                    // all of it fits: a cut note would read as part of it.
                    // It is set in the label face, which also says it is
                    // not part of what is typed.
                    if let Some(note) = note.filter(|_| shown == full) {
                        let note = painter.layout_no_wrap(
                            format!(" \u{b7} {note}"),
                            theme::sans(tokens::FS_0, FontWeight::Regular),
                            t.color.text_faint,
                        );
                        // The value's clip hugs its own text, so the room is
                        // measured to the field's inner edge, and the note is
                        // painted outside that clip.
                        let room = output.response.response.rect.right()
                            - f32::from(margin.right)
                            - drawn.right();
                        if note.size().x <= room {
                            ui.painter().galley(
                                Pos2::new(drawn.right(), drawn.center().y - note.size().y / 2.0),
                                note,
                                t.color.text_faint,
                            );
                        } else {
                            elided = Some(whole);
                        }
                    }
                }
                (output.response.response, elided)
            },
        )
        .inner;
    ui.visuals_mut().weak_text_color = restored;
    slot.close(ui);
    let mut edit_response = match elided {
        Some(full) => edit_response.on_hover_text(full),
        None => edit_response,
    };
    give_back_on_escape(ui, &mut edit_response, value, before);
    ui.ctx().accesskit_node_builder(edit_response.id, |node| {
        node.set_label(label);
        node.set_description(if invalid {
            "Editable engineering value with a validation error"
        } else {
            "Editable engineering value"
        });
        if invalid {
            node.set_invalid(egui::accesskit::Invalid::True);
        } else {
            node.clear_invalid();
        }
    });
    if invalid {
        ui.painter().rect_stroke(
            value_rect,
            t.radius,
            Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
    }

    let action_response = bordered_icon_button(
        ui,
        action_rect,
        ui.id().with(("property-row-action", label, action_label)),
        action,
    );
    (edit_response, action_response)
}

/// `action` as a square bordered button over `rect`, its icon centred in
/// it: the one action of a property row or of a header. Its hover names
/// the action, or says why it cannot be taken while it cannot.
pub fn bordered_icon_button(
    ui: &mut Ui,
    rect: Rect,
    id: egui::Id,
    action: PropertyRowAction<'_>,
) -> Response {
    let PropertyRowAction {
        icon,
        label,
        enabled,
        disabled_reason,
    } = action;
    let t = Tokens::get(ui.ctx());
    let response = ui.interact(
        rect,
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label.to_owned())
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        if !enabled && let Some(reason) = disabled_reason {
            node.set_description(reason);
        }
    });
    let fill = if response.hovered() && enabled {
        t.color.bg_hover
    } else {
        t.color.bg_elevated
    };
    ui.painter().rect(
        rect,
        t.radius,
        fill,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    icon.paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
        if enabled {
            t.color.text_dim
        } else {
            t.color.text_faint
        },
    );
    theme::paint_focus_ring_outset(ui, &response, rect);
    if enabled {
        response.on_hover_text(label)
    } else if let Some(reason) = disabled_reason {
        response.on_hover_text(reason)
    } else {
        response.on_hover_text(label)
    }
}

/// What a field shows at rest: its text when that fits, else the first of
/// the shorter spellings that fits, else the shortest cut from the middle.
fn at_rest_text(
    ui: &Ui,
    full: &str,
    shorter: &[String],
    font: &egui::FontId,
    color: Color32,
    width: f32,
) -> String {
    let fits = |text: &str| {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font.clone(), color)
                .size()
                .x
        }) <= width
    };
    if fits(full) {
        return full.to_owned();
    }
    if let Some(text) = shorter.iter().find(|text| fits(text)) {
        return text.clone();
    }
    let last = shorter.last().map_or(full, String::as_str);
    crate::widgets::middle_elided(ui, last, font, color, width)
}

/// What a [`property_row_pair_input`] row answered: its two fields and its
/// trailing action, when it has one.
#[derive(Debug)]
pub struct PropertyRowPair {
    pub first: Response,
    pub second: Response,
    pub action: Option<Response>,
}

/// Editable property row holding two values side by side, such as one
/// point's X and Y in a table of points, with an optional trailing action
/// (remove the row). The fields share the value column equally; the action
/// is a square as tall as them, ending on the inset every row ends on.
///
/// `names` are the fields' accessible names; `invalid` outlines a field
/// whose typed text has not been applied.
pub fn property_row_pair_input(
    ui: &mut Ui,
    label: &str,
    values: [&mut String; 2],
    names: [&str; 2],
    invalid: [bool; 2],
    action: Option<PropertyRowAction<'_>>,
) -> PropertyRowPair {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let field = slot.field();
    let gap = 4.0;
    let action_rect = action.map(|_| {
        Rect::from_min_max(
            Pos2::new(field.right() - field.height(), field.top()),
            field.max,
        )
    });
    let fields_right = action_rect.map_or(field.right(), |rect| rect.left() - gap);
    let half = ((fields_right - field.left() - gap) * 0.5).max(1.0);
    let rects = [
        Rect::from_min_max(field.min, Pos2::new(field.left() + half, field.bottom())),
        Rect::from_min_max(
            Pos2::new(fields_right - half, field.top()),
            Pos2::new(fields_right, field.bottom()),
        ),
    ];
    let [first_value, second_value] = values;
    let mut responses = Vec::with_capacity(2);
    for ((value, rect), (name, invalid)) in [first_value, second_value]
        .into_iter()
        .zip(rects)
        .zip(names.into_iter().zip(invalid))
    {
        let text_color = if invalid {
            t.color.err
        } else {
            ui.visuals().override_text_color.unwrap_or(t.color.text)
        };
        let before = value.clone();
        let edit = egui::TextEdit::singleline(value)
            .font(theme::field_mono())
            .text_color(text_color)
            .desired_width(rect.width())
            .margin(field_margin(ui, rect, 7));
        let mut response = ui
            .scope_builder(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| ui.add(edit),
            )
            .inner;
        give_back_on_escape(ui, &mut response, value, before);
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(format!("{label} {name}"));
            if invalid {
                node.set_invalid(egui::accesskit::Invalid::True);
            } else {
                node.clear_invalid();
            }
        });
        if invalid {
            ui.painter().rect_stroke(
                rect,
                t.radius,
                Stroke::new(1.0, t.color.err),
                egui::StrokeKind::Inside,
            );
        }
        responses.push(response);
    }
    slot.close(ui);
    let action = action.zip(action_rect).map(|(action, rect)| {
        let response = ui.interact(
            rect,
            ui.id()
                .with(("property-row-pair-action", label, action.label)),
            if action.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                action.enabled,
                format!("{} {label}", action.label),
            )
        });
        let fill = if response.hovered() && action.enabled {
            t.color.bg_hover
        } else {
            t.color.bg_elevated
        };
        ui.painter().rect(
            rect,
            t.radius,
            fill,
            Stroke::new(1.0, t.color.border),
            egui::StrokeKind::Inside,
        );
        action.icon.paint(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
            if action.enabled {
                t.color.text_dim
            } else {
                t.color.text_faint
            },
        );
        theme::paint_focus_ring_outset(ui, &response, rect);
        match (action.enabled, action.disabled_reason) {
            (false, Some(reason)) => response.on_hover_text(reason),
            _ => response.on_hover_text(action.label),
        }
    });
    let second = responses.pop().expect("two fields");
    let first = responses.pop().expect("two fields");
    PropertyRowPair {
        first,
        second,
        action,
    }
}

/// A property row whose value column holds a control its caller draws, such
/// as a check box: the label in the row's label column, and `control` laid
/// out in the field the row's value column gives it, so the row lines up
/// with the typed and chosen rows around it.
pub fn property_row_control<R>(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    let (slot, _) = field_slot(ui, None, Sense::hover());
    row_label(ui, slot.label, label);
    let field = slot.field();
    let inner = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(field)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                // A control is a field tall: a segmented group or a button
                // in the row keeps the gap a field keeps to its neighbours.
                ui.spacing_mut().interact_size.y = field.height();
                control(ui)
            },
        )
        .inner;
    slot.close(ui);
    inner
}

/// Selectable twin of [`property_row`], with the same fixed label/value
/// columns as read-only rows and text inputs. `options` carries a durable
/// value and its presentation label; the returned flag is true only when the
/// selected value changed.
pub fn property_row_combo(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    selected: &mut String,
    options: &[(String, String)],
    enabled: bool,
) -> bool {
    property_row_combo_in(ui, label, id_source, selected, options, enabled, None)
}

/// [`property_row_combo`] with the label column its caller measured.
pub fn property_row_combo_labelled(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    selected: &mut String,
    options: &[(String, String)],
    enabled: bool,
    label_width: f32,
) -> bool {
    property_row_combo_in(
        ui,
        label,
        id_source,
        selected,
        options,
        enabled,
        Some(label_width),
    )
}

fn property_row_combo_in(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    selected: &mut String,
    options: &[(String, String)],
    enabled: bool,
    label_width: Option<f32>,
) -> bool {
    let selected_label = options
        .iter()
        .find(|(value, _)| value == selected)
        .map_or_else(|| selected.clone(), |(_, display)| display.clone());
    let before = selected.clone();
    property_row_dropdown_in(
        ui,
        id_source,
        DropdownRow {
            label,
            closed: &selected_label,
            note: None,
            named: &selected_label,
            enabled,
            label_width,
            close_behavior: egui::PopupCloseBehavior::CloseOnClick,
        },
        |ui| {
            for (value, display) in options {
                ui.selectable_value(selected, value.clone(), display);
            }
        },
    );
    *selected != before
}

/// A property row choosing among values read only while its menu is open:
/// for a list too costly to build on every frame just to state the one value
/// chosen. The closed field states `shown`; `choices` lists each value with
/// its name, and the one named `shown` is marked. Returns the value picked
/// this frame.
pub fn property_row_choice<T>(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    shown: &str,
    enabled: bool,
    choices: impl FnOnce() -> Vec<(T, String)>,
) -> Option<T> {
    let mut picked = None;
    property_row_dropdown_in(
        ui,
        id_source,
        DropdownRow {
            label,
            closed: shown,
            note: None,
            named: shown,
            enabled,
            label_width: None,
            close_behavior: egui::PopupCloseBehavior::CloseOnClick,
        },
        |ui| {
            for (value, name) in choices() {
                if ui.selectable_label(name == shown, &name).clicked() {
                    picked = Some(value);
                }
            }
        },
    );
    picked
}

/// [`property_row_combo`] whose choices each carry a note after their name in
/// the secondary tone, the chosen one's in the closed field too: a source's
/// Function row names each type by its plain name and the keyword its
/// netlist line spells it with. `options` holds each value, its name and its
/// note.
pub fn property_row_combo_noted(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    selected: &mut String,
    options: &[(String, String, Option<String>)],
    enabled: bool,
) -> bool {
    let (closed, note) = options
        .iter()
        .find(|(value, _, _)| value == selected)
        .map_or_else(
            || (selected.clone(), None),
            |(_, name, note)| (name.clone(), note.clone()),
        );
    let before = selected.clone();
    property_row_dropdown_in(
        ui,
        id_source,
        DropdownRow {
            label,
            closed: &closed,
            note: note.as_deref(),
            named: &closed,
            enabled,
            label_width: None,
            close_behavior: egui::PopupCloseBehavior::CloseOnClick,
        },
        |ui| {
            let entries = options
                .iter()
                .map(|(value, name, note)| {
                    (value, crate::widgets::noted(ui, name, note.as_deref()))
                })
                .collect::<Vec<_>>();
            crate::widgets::fit_list(ui, entries.iter().map(|(_, entry)| entry));
            for (value, entry) in entries {
                ui.selectable_value(selected, value.clone(), entry);
            }
        },
    );
    *selected != before
}

/// [`property_row_combo`] whose closed field states `shown`, the choice's
/// short name, while its menu names every choice in full. Hovering the field
/// names the chosen one in full. For choices whose full names outrun a
/// panel's field, such as a sheet size and its dimensions.
pub fn property_row_combo_showing(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    selected: &mut String,
    options: &[(String, String)],
    shown: &str,
    enabled: bool,
) -> bool {
    let named = options
        .iter()
        .find(|(value, _)| value == selected)
        .map_or_else(|| shown.to_owned(), |(_, display)| display.clone());
    let before = selected.clone();
    property_row_dropdown_in(
        ui,
        id_source,
        DropdownRow {
            label,
            closed: shown,
            note: None,
            named: &named,
            enabled,
            label_width: None,
            close_behavior: egui::PopupCloseBehavior::CloseOnClick,
        },
        |ui| {
            for (value, display) in options {
                ui.selectable_value(selected, value.clone(), display);
            }
        },
    );
    *selected != before
}

/// A row turning each of `items` on or off, each a name and whether it is on.
/// Its menu is a checklist, one box per item, that stays open while boxes are
/// ticked; the closed field states `summary`, such as how many are on.
/// Returns the index of the item ticked or unticked this frame.
pub fn property_row_checklist(
    ui: &mut Ui,
    label: &str,
    id_source: impl Hash + std::fmt::Debug,
    summary: &str,
    items: &[(String, bool)],
    enabled: bool,
) -> Option<usize> {
    let mut toggled = None;
    property_row_dropdown_in(
        ui,
        id_source,
        DropdownRow {
            label,
            closed: summary,
            note: None,
            named: summary,
            enabled,
            label_width: None,
            close_behavior: egui::PopupCloseBehavior::CloseOnClickOutside,
        },
        |ui| {
            for (index, (name, on)) in items.iter().enumerate() {
                let mut ticked = *on;
                if ui.checkbox(&mut ticked, name.as_str()).changed() {
                    toggled = Some(index);
                }
            }
        },
    );
    toggled
}

/// A property row's dropdown as it stands closed.
struct DropdownRow<'a> {
    label: &'a str,
    /// The closed field's text, painted in value ink.
    closed: &'a str,
    /// What follows `closed` in the secondary tone, such as a type's
    /// netlist keyword after its plain name.
    note: Option<&'a str>,
    /// What hovering the closed field names: `closed` whole where the field
    /// cuts it, or the choice in full where `closed` is its short name.
    named: &'a str,
    enabled: bool,
    label_width: Option<f32>,
    close_behavior: egui::PopupCloseBehavior,
}

/// The label and value columns every property-row dropdown shares, with
/// `menu` as the dropdown's contents.
fn property_row_dropdown_in(
    ui: &mut Ui,
    id_source: impl Hash + std::fmt::Debug,
    row: DropdownRow<'_>,
    menu: impl FnOnce(&mut Ui),
) {
    let t = Tokens::get(ui.ctx());
    let (slot, _) = field_slot(ui, row.label_width, Sense::hover());
    row_label(ui, slot.label, row.label);
    let value_rect = slot.field();
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(value_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_width(value_rect.width());
            // The combo's frame is the field's: its padding shrinks to what
            // centres its text in the row's field height, and its text starts
            // where a typed field's does.
            let text = ui.fonts_mut(|fonts| fonts.row_height(&theme::field_sans()));
            let spacing = ui.spacing_mut();
            spacing.button_padding.x = f32::from(FIELD_TEXT_INSET);
            spacing.button_padding.y = ((value_rect.height() - text) * 0.5).max(0.0);
            spacing.interact_size.y = value_rect.height();
            // A choice longer than its field is cut to the field and named
            // whole on hover. Laid out at its own width, it widened the row,
            // and every row after it ran past the panel's edge.
            let room = value_rect.width()
                - 2.0 * spacing.button_padding.x
                - spacing.icon_spacing
                - spacing.icon_width;
            let font = theme::field_sans();
            let measured = row.note.map_or_else(
                || row.closed.to_owned(),
                |note| format!("{} {note}", row.closed),
            );
            let cut = ui
                .painter()
                .layout_no_wrap(measured, font, Color32::PLACEHOLDER)
                .size()
                .x
                > room;
            ui.add_enabled_ui(row.enabled, |ui| {
                // The choice is the row's value and reads in value ink, as a
                // typed value and a read-only one do. Left to egui it takes
                // the resting-button tone, the label column's grey.
                let closed: egui::WidgetText = match row.note {
                    Some(note) => crate::widgets::noted(ui, row.closed, Some(note)).into(),
                    None => egui::RichText::new(row.closed).color(t.color.text).into(),
                };
                let output = crate::widgets::Combo::from_id_salt(id_source)
                    .width(value_rect.width())
                    .truncate()
                    .close_behavior(row.close_behavior)
                    .selected_text(closed)
                    .show_ui(ui, menu);
                let response = if cut || row.named != row.closed {
                    output.response.on_hover_text(row.named)
                } else {
                    output.response
                };
                ui.ctx()
                    .accesskit_node_builder(response.id, |node| node.set_label(row.label));
            });
        },
    );
    slot.close(ui);
}

/// `hover` is the row's one tooltip; with none it says the row in full.
#[allow(clippy::too_many_arguments)]
fn property_row_with_tone(
    ui: &mut Ui,
    label: &str,
    value: &str,
    value_tone: Color32,
    mark: Option<(StatusMark, Color32)>,
    elide_value: fn(&Ui, &str, &egui::FontId, f32) -> String,
    value_font: egui::FontId,
    hover: Option<&str>,
) -> Response {
    let full_label = label;
    let full_value = value;
    // Read-only property cells share the editable row's invariant geometry.
    // Both columns are one line and ellipsized so changing the selected object
    // can never move the rows below it. The value starts where a field's
    // text does, so a fact and an edit in one column share one text edge.
    let (slot, response) = row_slot(ui, None, Sense::hover());
    let value_rect = slot
        .value
        .with_min_x(slot.value.left() + tokens::FIELD_TEXT_INSET);
    let rect = slot.rect;
    let status_prefix = if mark.is_some() {
        PROBLEM_MARK_ADVANCE
    } else {
        0.0
    };
    let value_width = (value_rect.width() - status_prefix).max(1.0);
    let display_value = elide_value(ui, value, &value_font, value_width);
    let value_galley = ui.fonts_mut(|fonts| {
        crate::text::layout_no_wrap(fonts, &display_value, value_font, value_tone)
    });
    row_label(ui, slot.label, label);
    if let Some((mark, mark_tone)) = mark {
        let side = PROBLEM_MARK_SIDE;
        paint_status_mark(
            &ui.painter().with_clip_rect(value_rect),
            Rect::from_center_size(
                Pos2::new(value_rect.left() + side * 0.5, rect.center().y),
                Vec2::splat(side),
            ),
            mark,
            mark_tone,
        );
    }
    ui.painter().with_clip_rect(value_rect).galley(
        Pos2::new(
            value_rect.left() + status_prefix,
            value_rect.center().y - value_galley.size().y * 0.5,
        ),
        value_galley,
        value_tone,
    );
    announce_row(ui, &response, full_label, full_value);
    match hover {
        Some(hover) => response.on_hover_text(hover),
        None => response.on_hover_text(format!("{full_label}: {full_value}")),
    }
}

/// One deck line in the inset well every surface shows a card in.
///
/// The well is what says "this is text the netlister wrote" rather than a
/// sentence about it, and it is sized to the card so a short one does not leave
/// a slab of inset beside it. `trailing_inset` is the room the caller's row
/// keeps at its right edge, so the elision happens against the track the card
/// really has rather than against the whole row.
///
/// Shared because the Stimulus Library's realization band and its inspector
/// show the same instance's card side by side: two wells with two paddings read
/// as two different kinds of text.
///
/// `Ok` is the card. `Err` is why there is none, behind a failure mark; its
/// words are as neutral as a card's, because the mark already says what they
/// are.
pub fn card_well(ui: &mut Ui, card: Result<&str, &str>, trailing_inset: f32) -> Response {
    const PAD: f32 = 6.0;
    let palette = Tokens::get(ui.ctx()).color;
    let (text, problem) = match card {
        Ok(text) => (text, None),
        Err(text) => (text, Some(Problem::Failure)),
    };
    let mark_room = if problem.is_some() {
        PROBLEM_MARK_ADVANCE
    } else {
        0.0
    };
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let room = (ui.available_width() - 2.0 * PAD - mark_room - trailing_inset).max(0.0);
    let shown = elide_text(ui, text, &font, room);
    let elided = shown != text;
    let galley = ui.painter().layout_no_wrap(shown, font, palette.text);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(galley.size().x + 2.0 * PAD + mark_room, CARD_WELL_HEIGHT),
        Sense::hover(),
    );
    ui.painter().rect_filled(rect, 2.0, palette.bg_inset);
    if let Some(problem) = problem {
        let side = PROBLEM_MARK_SIDE;
        paint_problem_mark(
            ui.painter(),
            Rect::from_center_size(
                Pos2::new(rect.left() + PAD + side * 0.5, rect.center().y),
                Vec2::splat(side),
            ),
            problem,
        );
    }
    ui.painter().galley(
        Pos2::new(
            rect.left() + PAD + mark_room,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        palette.text,
    );
    let announced = problem.map_or_else(|| text.to_owned(), |problem| problem.announce(text));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
    });
    if elided {
        return response.on_hover_text(text);
    }
    response
}

/// The height a [`card_well`] claims, so a band can reserve its rows before it
/// paints them.
pub const CARD_WELL_HEIGHT: f32 = 18.0;

/// How wide `text` lays out on one line in `font`, for placing what follows it.
pub fn measured_text_width(ui: &mut Ui, text: &str, font: egui::FontId) -> f32 {
    ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
            .size()
            .x
    })
}

/// `text` cut to `room` where a reader expects a cut: after the last whole
/// item of a list its middle dots set apart, else after the last whole word,
/// and inside a word only when the first is too long for the room alone.
pub fn elide_at_words(ui: &Ui, text: &str, font: &egui::FontId, room: f32) -> String {
    const ELLIPSIS: char = '\u{2026}';
    let cut = elide_text(ui, text, font, room);
    // Words that fit stay whole, an ellipsis of their own included.
    if cut == text {
        return cut;
    }
    let Some(kept) = cut.strip_suffix(ELLIPSIS) else {
        return cut;
    };
    let rest = &text[kept.len()..];
    let before = |boundary: &str| {
        if rest.starts_with(boundary) {
            Some(kept)
        } else {
            kept.rfind(boundary).map(|at| &kept[..at])
        }
    };
    let head = before(" \u{b7} ")
        .or_else(|| before(" "))
        .unwrap_or_default()
        .trim_end_matches([',', ';', ':', '\u{b7}', ' ']);
    if head.is_empty() {
        cut
    } else {
        format!("{head}{ELLIPSIS}")
    }
}

pub fn elide_text(ui: &Ui, text: &str, font: &egui::FontId, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let fits = |candidate: &str| {
        ui.painter()
            .layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_width
    };
    if fits(text) {
        return text.to_owned();
    }
    let ellipsis = "…";
    if !fits(ellipsis) {
        return String::new();
    }
    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    let mut low = 0;
    let mut high = graphemes.len();
    while low < high {
        let middle = (low + high).div_ceil(2);
        let candidate = format!("{}{}", graphemes[..middle].concat(), ellipsis);
        if fits(&candidate) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    format!("{}{}", graphemes[..low].concat(), ellipsis)
}

/// Shorten `text` from the middle to fit `max_width`, keeping its start and
/// more of its end: a hierarchical signal name is told apart by its leaf, so
/// the tail is the part an end-truncation must not cut. Returns the text as
/// it is when it fits.
pub fn elide_middle(ui: &Ui, text: &str, font: &egui::FontId, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let fits = |candidate: &str| {
        ui.painter()
            .layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_width
    };
    if fits(text) {
        return text.to_owned();
    }
    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    let candidate = |kept: usize| {
        let head = kept * 2 / 5;
        format!(
            "{}\u{2026}{}",
            graphemes[..head].concat(),
            graphemes[graphemes.len() - (kept - head)..].concat()
        )
    };
    let mut low = 0;
    let mut high = graphemes.len().saturating_sub(1);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(&candidate(middle)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    if low == 0 && !fits("\u{2026}") {
        return String::new();
    }
    candidate(low)
}

/// Shorten `text` to at most `max` characters, the last of them a typographic
/// ellipsis: for a label budgeted in characters rather than in points, which
/// [`elide_text`] fits.
pub fn elide_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A path written with one separator: a Windows path that mixes `/` and `\`
/// shows `\` throughout, as Windows writes it, while a path that uses one
/// kind keeps it. Elsewhere a backslash is part of a name, not a separator.
fn one_separator(text: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) && text.contains('/') && text.contains('\\') {
        std::borrow::Cow::Owned(text.replace('/', "\\"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Shorten a path from the middle: its root stays, and as many of its
/// trailing components as fit, starting on a separator.
///
/// The end of a path is the part that names what it points at, so the
/// end-truncation [`elide_text`] applies to a label would cut exactly that.
pub fn elide_path(ui: &Ui, text: &str, font: &egui::FontId, max_width: f32) -> String {
    let text = one_separator(text);
    let text = text.as_ref();
    let fits = |candidate: &str| {
        ui.painter()
            .layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_width
    };
    if max_width <= 0.0 {
        return String::new();
    }
    if fits(text) {
        return text.to_owned();
    }
    let is_separator = |grapheme: &str| grapheme == "/" || grapheme == "\\";
    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    // The root: everything up to and including the first separator.
    let root_len = graphemes
        .iter()
        .position(|grapheme| is_separator(grapheme))
        .map_or(0, |index| index + 1)
        .min(graphemes.len() / 2);
    let root = graphemes[..root_len].concat();
    let candidate = |tail: usize| {
        format!(
            "{root}\u{2026}{}",
            graphemes[graphemes.len() - tail..].concat()
        )
    };
    let mut low = 0;
    let mut high = graphemes.len() - root_len;
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(&candidate(middle)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    if low == 0 {
        return elide_text(ui, text, font, max_width);
    }
    // Start the kept tail on a component boundary when one is in it.
    let tail = &graphemes[graphemes.len() - low..];
    let tail = tail
        .iter()
        .position(|grapheme| is_separator(grapheme))
        .filter(|&start| start + 1 < tail.len())
        .map_or(tail, |start| &tail[start..]);
    format!("{root}\u{2026}{}", tail.concat())
}

/// Shorten a path from the front: as many of its trailing components as
/// fit after an ellipsis, starting on a separator, so the file's name always
/// shows while there is room for it. Where no folder fits before the name,
/// the name stands alone, cut at its end only when it is too long itself.
pub fn elide_path_front(ui: &Ui, text: &str, font: &egui::FontId, max_width: f32) -> String {
    let text = one_separator(text);
    let text = text.as_ref();
    let fits = |candidate: &str| {
        ui.painter()
            .layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_width
    };
    if max_width <= 0.0 {
        return String::new();
    }
    if fits(text) {
        return text.to_owned();
    }
    let is_separator = |grapheme: &str| grapheme == "/" || grapheme == "\\";
    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    let candidate =
        |tail: usize| format!("\u{2026}{}", graphemes[graphemes.len() - tail..].concat());
    let mut low = 0;
    let mut high = graphemes.len();
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(&candidate(middle)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    // Start the kept tail on a component boundary when one is in it.
    let tail = &graphemes[graphemes.len() - low..];
    if let Some(start) = tail
        .iter()
        .position(|grapheme| is_separator(grapheme))
        .filter(|&start| start + 1 < tail.len())
    {
        return format!("\u{2026}{}", tail[start..].concat());
    }
    // No folder fits before the name: the name alone. Words with no folder
    // in them keep their end.
    match graphemes
        .iter()
        .rposition(|grapheme| is_separator(grapheme))
    {
        Some(last) if last + 1 < graphemes.len() => {
            elide_text(ui, &graphemes[last + 1..].concat(), font, max_width)
        }
        _ if low == 0 => String::new(),
        _ => format!("\u{2026}{}", tail.concat()),
    }
}

pub fn card(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    const BODY_MARGIN: i8 = 11;
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let (head_rect, head) = ui.allocate_exact_size(Vec2::new(width, 37.0), Sense::hover());
    head.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), title));
    ui.painter().hline(
        head_rect.x_range(),
        head_rect.top(),
        Stroke::new(1.0, t.color.border_strong),
    );
    ui.painter().hline(
        head_rect.x_range(),
        head_rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let title_font = theme::sans(tokens::FS_0, FontWeight::SemiBold);
    let title_rect = Rect::from_min_max(
        Pos2::new(head_rect.left() + 11.0, head_rect.top()),
        Pos2::new(head_rect.right() - 11.0, head_rect.bottom()),
    );
    let title = elide_text(ui, title, &title_font, title_rect.width());
    ui.painter().with_clip_rect(title_rect).text(
        title_rect.left_center(),
        Align2::LEFT_CENTER,
        title,
        title_font,
        t.color.text,
    );
    egui::Frame::new()
        .inner_margin(egui::Margin::same(BODY_MARGIN))
        .show(ui, |ui| {
            ui.set_width((width - f32::from(BODY_MARGIN) * 2.0).max(1.0));
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), body);
        });
}

/// A workspace page's heading: its title, and the sentence under it when the
/// page needs one.
///
/// There is no eyebrow above the title. A page is named once, by its title.
pub fn heading(ui: &mut Ui, title: &str, description: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(title)
            .font(theme::sans(15.0, FontWeight::SemiBold))
            .color(t.color.text),
    );
    if let Some(description) = description {
        ui.add_space(3.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(description)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim),
            )
            .wrap(),
        );
    }
}

/// Full-width title row used by non-project workspaces in the reference shell.
pub fn workspace_title_row(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let t = Tokens::get(ui.ctx());
    let shown = egui::Frame::new()
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            // Some workbench surfaces deliberately retain a wider minimum
            // document extent for horizontal scrolling. A title bar belongs
            // to the visible pane, not that off-screen content extent.
            let available = ui.available_rect_before_wrap();
            let visible = available.intersect(ui.clip_rect()).intersect(ui.max_rect());
            // When the clip boundary, rather than the ordinary available
            // rectangle, limits the row, Frame has already advanced past its
            // left inset but its right inset still lies beyond the clip.
            // Reserve that trailing eight points explicitly.
            let clipped_on_right = visible.right() + f32::EPSILON < available.right();
            let visible_width =
                (visible.width() - if clipped_on_right { 8.0 } else { 0.0 }).max(1.0);
            ui.set_width(visible_width);
            content(ui);
        });
    ui.painter().hline(
        shown.response.rect.x_range(),
        shown.response.rect.bottom(),
        Stroke::new(1.0, t.color.border),
    );
}

/// The landing surfaces' centered content column: at most `max_width` wide,
/// inset from `rect` by `minimum_gutter` on either side (16 on phone widths),
/// and centered.
pub fn centered_content_rect(rect: Rect, minimum_gutter: f32, max_width: f32) -> Rect {
    let gutter = if rect.width() <= 560.0 {
        16.0
    } else {
        minimum_gutter
    };
    let width = (rect.width() - gutter * 2.0).clamp(1.0, max_width);
    Rect::from_center_size(rect.center(), Vec2::new(width, rect.height()))
}

/// Height of a landing action row before the touch target raises it.
const ACTION_ROW_HEIGHT: f32 = 51.0;

/// Text laid out and placed exactly as an `egui::Label` would be, but inert.
///
/// A label is a widget of its own, and selectable by default. Laid over a
/// control that allocated its click-sensing rect first, it sits above that
/// rect in egui's hit test and takes every press that lands on the text, so
/// the control never sees the click. This claims the label's own slot with a
/// hover sense, which the hit test passes over, and paints the galley into it.
/// Text the slot elides stays one hover away, as a truncated label's does.
/// The RSpice mark as `assets/brand/logo.svg` draws it (the DIP package:
/// steel leads, an ink body with its pin-1 notch and dot, on the signal
/// yellow tile), in the largest square centred in `rect`. It keeps its own
/// colours under every theme: it is the logo, not an icon tinted to the
/// chrome.
pub fn paint_brand_mark(painter: &egui::Painter, rect: Rect) {
    let square =
        Rect::from_center_size(rect.center(), Vec2::splat(rect.width().min(rect.height())));
    let scale = square.width() / 96.0;
    let gold = Color32::from_rgb(0xF2, 0xB8, 0x24);
    let steel = Color32::from_rgb(0x86, 0x8E, 0x94);
    let ink = Color32::from_rgb(0x17, 0x18, 0x1A);
    let silkscreen = Color32::from_rgb(0xE6, 0xE9, 0xEB);
    painter.rect_filled(square, 21.0 * scale, gold);

    // The mark stands at `translate(2.88 2.88) scale(0.94)` on the tile.
    let mark = 0.94 * scale;
    let point = |x: f32, y: f32| square.min + Vec2::splat(2.88 * scale) + Vec2::new(x, y) * mark;
    let span = |x: f32, y: f32, width: f32, height: f32| {
        Rect::from_min_max(point(x, y), point(x + width, y + height))
    };
    for y in [28.0, 44.0, 60.0] {
        for x in [13.0, 66.0] {
            painter.rect_filled(span(x, y, 17.0, 8.0), 1.5 * mark, steel);
        }
    }
    painter.rect_filled(span(28.0, 20.0, 40.0, 56.0), 4.0 * mark, ink);
    // The pin-1 notch is the tile showing through the body's top edge.
    painter.circle_filled(point(48.0, 20.0), 6.0 * mark, gold);
    painter.circle_filled(point(35.0, 29.0), 3.2 * mark, silkscreen);
}

pub fn painted_label(
    ui: &mut Ui,
    text: impl Into<egui::WidgetText>,
    wrap_mode: egui::TextWrapMode,
) -> Response {
    let galley = text.into().into_galley(
        ui,
        Some(wrap_mode),
        ui.available_width(),
        egui::FontSelection::Default,
    );
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    let elided = galley.elided.then(|| galley.text().to_owned());
    ui.painter()
        .galley(rect.min, galley, ui.visuals().text_color());
    match elided {
        Some(full_text) => response.on_hover_text(full_text),
        None => response,
    }
}

/// One landing-style action row: an icon, a title, and a one-line detail.
///
/// This is the shared action idiom of the workbench landing surfaces — the
/// no-project landing and the netlist-first design surface dispatch their
/// primary routes through the same row, so the two pages read as one product.
/// `primary` marks the row a reader should take first.
pub fn action_row(
    ui: &mut Ui,
    title: &str,
    detail: &str,
    icon: WorkbenchIcon,
    primary: bool,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let height = ACTION_ROW_HEIGHT.max(if t.metrics.ctl_h >= 44.0 { 56.0 } else { 0.0 });
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let border = if primary {
        t.color.accent.gamma_multiply(0.58)
    } else if response.hovered() {
        t.color.accent
    } else {
        t.color.border
    };
    let fill = if primary {
        t.color.accent_dim
    } else if response.hovered() {
        t.color.bg_hover
    } else {
        t.color.bg_panel
    };
    ui.painter().rect(
        rect,
        t.radius,
        fill,
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        Vec2::splat(16.0),
    );
    icon.paint(ui.painter(), icon_rect, t.color.text_dim);
    let text_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 38.0, rect.top() + 7.0),
        Pos2::new(rect.right() - 10.0, rect.bottom() - 6.0),
    );
    let mut copy = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    copy.spacing_mut().item_spacing.y = 1.0;
    // Painted, not labels: a label over the row takes the presses on its text.
    painted_label(
        &mut copy,
        egui::RichText::new(title)
            .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
            .color(t.color.text),
        egui::TextWrapMode::Truncate,
    );
    painted_label(
        &mut copy,
        egui::RichText::new(detail)
            .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
            .color(t.color.text_faint),
        egui::TextWrapMode::Truncate,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title.to_owned())
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_description(detail);
    });
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn empty_state(ui: &mut Ui, icon: WorkbenchIcon, title: &str, description: &str) {
    let t = Tokens::get(ui.ctx());
    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
        ui.add_space((ui.available_height() * 0.18).min(100.0));
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
        icon.paint(ui.painter(), rect.shrink(8.0), t.color.text_faint);
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(title)
                .font(theme::sans(tokens::FS_4, FontWeight::SemiBold))
                .color(t.color.text),
        );
        empty_description(ui, description);
    });
}

/// Empty document state with a compact, caller-owned recovery action row.
/// Actions are part of the state rather than permanent workspace chrome and
/// disappear as soon as the missing source authority is created or imported.
///
/// The row is centred by the width it drew at last. A row whose width is new
/// asks egui to lay the pass out again, so the frame shows it centred and the
/// actions are drawn, and published to assistive technology, once.
pub fn empty_state_with_actions(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    title: &str,
    description: &str,
    actions: impl FnMut(&mut Ui),
) {
    stated_empty(ui, EmptyLead::Glyph(icon), title, description, actions);
}

/// [`empty_state_with_actions`] held tight and without a glyph: a small
/// fixed gap over the title and under the actions, rather than room that
/// grows with the space given, so an empty section stands between its
/// header and the next section without a tall blank.
pub fn compact_empty_state_with_actions(
    ui: &mut Ui,
    title: &str,
    description: &str,
    actions: impl FnMut(&mut Ui),
) {
    stated_empty(ui, EmptyLead::Compact, title, description, actions);
}

/// The gap over a compact empty state's title and under its actions. Under
/// them it leaves this less the section gap, which the next section's header
/// adds over itself.
const COMPACT_EMPTY_GAP: f32 = 12.0;

/// The widest an empty state sets its description, in points: about eighty
/// characters, past which a line's end is far from the next one's start.
const EMPTY_DESCRIPTION_WIDTH: f32 = 480.0;

/// What an empty state says under its title, centred in a column no wider
/// than reads well.
fn empty_description(ui: &mut Ui, description: &str) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().min(EMPTY_DESCRIPTION_WIDTH);
    ui.allocate_ui_with_layout(
        Vec2::new(width, 0.0),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.label(
                egui::RichText::new(description)
                    .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
        },
    );
}

/// What stands over an empty state's words.
#[derive(Clone, Copy)]
enum EmptyLead {
    /// Its glyph, under room that grows with the space given.
    Glyph(WorkbenchIcon),
    /// A small fixed gap, a smaller one between its words and its actions,
    /// and the first gap again under them.
    Compact,
}

fn stated_empty(
    ui: &mut Ui,
    lead: EmptyLead,
    title: &str,
    description: &str,
    mut actions: impl FnMut(&mut Ui),
) {
    let t = Tokens::get(ui.ctx());
    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
        match lead {
            EmptyLead::Glyph(icon) => {
                ui.add_space((ui.available_height() * 0.18).min(100.0));
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
                icon.paint(ui.painter(), rect.shrink(8.0), t.color.text_faint);
                ui.add_space(8.0);
            }
            EmptyLead::Compact => ui.add_space(COMPACT_EMPTY_GAP),
        }
        ui.label(
            egui::RichText::new(title)
                .font(theme::sans(tokens::FS_4, FontWeight::SemiBold))
                .color(t.color.text),
        );
        empty_description(ui, description);
        ui.add_space(match lead {
            EmptyLead::Glyph(_) => 12.0,
            EmptyLead::Compact => 8.0,
        });
        let width_id = ui.id().with("empty-state-recovery-action-width");
        let last_width = ui.ctx().data(|data| data.get_temp::<f32>(width_id));
        let drawn_width = ui
            .horizontal(|ui| {
                let leading_space =
                    last_width.map_or(0.0, |width| ((ui.available_width() - width) * 0.5).max(0.0));
                if leading_space > 0.0 {
                    ui.add_space(leading_space);
                }
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    actions(ui);
                })
                .response
                .rect
                .width()
            })
            .inner;
        if last_width.is_none_or(|width| (width - drawn_width).abs() > 0.5) {
            ui.ctx()
                .data_mut(|data| data.insert_temp(width_id, drawn_width));
            ui.ctx()
                .request_discard("the empty state's recovery actions changed width");
        }
        if let EmptyLead::Compact = lead {
            ui.add_space(COMPACT_EMPTY_GAP - PANEL_SECTION_GAP);
        }
    });
}

#[cfg(test)]
mod tests;
