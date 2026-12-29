//! Vector icon set.
//!
//! Icons are 1.7 pt stroke drawings authored on a 24 × 24 grid, transcribed
//! from the design specification's SVG paths. They are painted directly as
//! tessellated polylines — no rasterized assets, so they stay crisp at every
//! DPI and inherit color from the caller.

use egui::{Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

/// Logical canvas size icons are authored on.
const GRID: f32 = 24.0;

/// One drawing primitive in icon space.
enum Seg {
    /// Open polyline through the listed points.
    Line(&'static [[f32; 2]]),
    /// Closed polygon through the listed points.
    Poly(&'static [[f32; 2]]),
    /// Filled convex polygon through the listed points.
    Fill(&'static [[f32; 2]]),
    /// Circle outline: center, radius.
    Circle([f32; 2], f32),
    /// Filled dot: center, radius.
    Dot([f32; 2], f32),
    /// Circular arc: center, radius, start angle (deg), sweep (deg).
    Arc([f32; 2], f32, f32, f32),
}

/// The application icon vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Selection tool (cursor arrow).
    Select,
    /// Wire drawing tool.
    Wire,
    /// Bus drawing tool.
    Bus,
    /// Net label tool.
    NetLabel,
    /// Pin / port placement tool.
    Pin,
    /// Net probe tool.
    Probe,
    /// Zoom in.
    ZoomIn,
    /// Zoom out.
    ZoomOut,
    /// Zoom to fit: the zoom magnifier around a small frame.
    ZoomFit,
    /// Maximize: two arrows pointing out to opposite corners.
    Maximize,
    /// Restore from maximized: two arrows pointing in from opposite corners.
    Restore,
    /// Move a pane out into a window of its own: an arrow leaving a frame
    /// through its open corner.
    PopOut,
    /// Put a pane back where it docks: an arrow entering a frame through its
    /// open corner.
    Dock,
    /// Box-zoom tool: drag a region to magnify it.
    BoxZoom,
    /// Pan tool: drag the viewport.
    Pan,
    /// Grid toggle (line grid / generic grid).
    Grid,
    /// Refresh or replace the current identity.
    Refresh,
    /// Design-check (ERC) checkmark.
    Check,
    /// Document / netlist file.
    File,
    /// Project or directory browser.
    Folder,
    /// Add or create.
    Add,
    /// Duplicate or clone an owned object.
    Copy,
    /// Stop (square).
    Stop,
    /// Run (play triangle).
    Run,
    /// Library workspace (shelf).
    Library,
    /// Schematic workspace (wire bend).
    Schematic,
    /// Simulate workspace (pulse).
    Simulate,
    /// Results workspace (bars).
    Results,
    /// Trash / clear.
    Trash,
    /// Rotate the selection 90° clockwise.
    Rotate,
    /// Mirror the selection about an axis.
    Mirror,
    /// Chevron up.
    ChevronUp,
    /// Chevron down.
    ChevronDown,
    /// Chevron left.
    ChevronLeft,
    /// Chevron right.
    ChevronRight,
    /// Close (×).
    Close,
    /// Read-only: a padlock.
    Lock,
    /// Put a device down on a schematic: an arrow coming down onto a bar,
    /// the workbench's Place glyph.
    Place,
    /// Keep what is shown: a pin, the workbench's Pin glyph.
    Pushpin,
    /// Application brand mark (the RSpice package: a DIP outline).
    Brand,
}

impl Icon {
    /// Whether the icon is one of the four chevrons: an arrow on a control
    /// of its own, decoration beside the words of a select or a menu.
    #[must_use]
    pub const fn is_chevron(self) -> bool {
        matches!(
            self,
            Self::ChevronUp | Self::ChevronDown | Self::ChevronLeft | Self::ChevronRight
        )
    }

    /// Stable text alternative used by icon-only controls when a more
    /// specific tooltip has not been supplied by the caller.
    pub const fn accessible_label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Wire => "Draw wire",
            Self::Bus => "Draw bus",
            Self::NetLabel => "Place net label",
            Self::Pin => "Place pin",
            Self::Probe => "Probe",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ZoomFit => "Zoom to fit",
            Self::Maximize => "Maximize",
            Self::Restore => "Restore",
            Self::PopOut => "Pop out",
            Self::Dock => "Dock",
            Self::BoxZoom => "Box zoom",
            Self::Pan => "Pan viewport",
            Self::Grid => "Grid",
            Self::Refresh => "Refresh",
            Self::Check => "Run checks",
            Self::File => "Document",
            Self::Folder => "Browse",
            Self::Add => "Add",
            Self::Copy => "Copy",
            Self::Rotate => "Rotate",
            Self::Mirror => "Mirror",
            Self::Stop => "Stop",
            Self::Run => "Run",
            Self::Library => "Library workspace",
            Self::Schematic => "Schematic workspace",
            Self::Simulate => "Simulate workspace",
            Self::Results => "Results workspace",
            Self::Trash => "Delete",
            Self::ChevronUp => "Move up",
            Self::ChevronDown => "Move down",
            Self::ChevronLeft => "Previous",
            Self::ChevronRight => "Next",
            Self::Close => "Close",
            Self::Lock => "Read-only",
            Self::Place => "Place",
            Self::Pushpin => "Pin",
            Self::Brand => "RSpice",
        }
    }

    fn segments(self) -> &'static [Seg] {
        use Seg::*;
        match self {
            Icon::Select => &[Poly(&[[5.0, 3.0], [19.0, 11.0], [12.5, 12.5], [9.0, 19.0]])],
            Icon::Wire => &[
                Line(&[[4.0, 18.0], [11.0, 18.0], [11.0, 6.0], [20.0, 6.0]]),
                Dot([4.0, 18.0], 1.6),
                Dot([20.0, 6.0], 1.6),
            ],
            Icon::Bus => &[
                Line(&[[3.0, 17.0], [17.0, 3.0]]),
                Line(&[[7.0, 21.0], [21.0, 7.0]]),
                Line(&[[3.0, 9.0], [15.0, 21.0]]),
            ],
            Icon::NetLabel => &[
                Line(&[[5.0, 7.0], [5.0, 5.0], [19.0, 5.0], [19.0, 7.0]]),
                Line(&[[12.0, 5.0], [12.0, 19.0]]),
                Line(&[[9.0, 19.0], [15.0, 19.0]]),
            ],
            Icon::Pin => &[Poly(&[
                [4.0, 9.0],
                [14.0, 9.0],
                [18.0, 12.0],
                [14.0, 15.0],
                [4.0, 15.0],
            ])],
            Icon::Probe => &[
                Circle([10.0, 10.0], 5.5),
                Line(&[[14.5, 14.5], [20.0, 20.0]]),
            ],
            Icon::ZoomIn => &[
                Circle([11.0, 11.0], 7.0),
                Line(&[[11.0, 8.0], [11.0, 14.0]]),
                Line(&[[8.0, 11.0], [14.0, 11.0]]),
                Line(&[[16.5, 16.5], [21.0, 21.0]]),
            ],
            Icon::ZoomOut => &[
                Circle([11.0, 11.0], 7.0),
                Line(&[[8.0, 11.0], [14.0, 11.0]]),
                Line(&[[16.5, 16.5], [21.0, 21.0]]),
            ],
            // Zoom in's and zoom out's magnifier around a small frame, one
            // family with them.
            Icon::ZoomFit => &[
                Circle([11.0, 11.0], 7.0),
                Poly(&[[8.75, 8.75], [13.25, 8.75], [13.25, 13.25], [8.75, 13.25]]),
                Line(&[[16.5, 16.5], [21.0, 21.0]]),
            ],
            // Arrows out to the top-right and bottom-left corners.
            Icon::Maximize => &[
                Line(&[[14.0, 4.0], [20.0, 4.0], [20.0, 10.0]]),
                Line(&[[20.0, 4.0], [13.5, 10.5]]),
                Line(&[[10.0, 20.0], [4.0, 20.0], [4.0, 14.0]]),
                Line(&[[4.0, 20.0], [10.5, 13.5]]),
            ],
            // The same arrows turned in, their heads meeting near the middle.
            Icon::Restore => &[
                Line(&[[13.5, 4.5], [13.5, 10.5], [19.5, 10.5]]),
                Line(&[[13.5, 10.5], [20.0, 4.0]]),
                Line(&[[10.5, 19.5], [10.5, 13.5], [4.5, 13.5]]),
                Line(&[[10.5, 13.5], [4.0, 20.0]]),
            ],
            // A frame open at its top-right corner, the arrow leaving through
            // the opening: the pane goes out to a window of its own.
            Icon::PopOut => &[
                Line(&[
                    [11.0, 4.0],
                    [4.0, 4.0],
                    [4.0, 20.0],
                    [20.0, 20.0],
                    [20.0, 13.0],
                ]),
                Line(&[[11.5, 12.5], [20.0, 4.0]]),
                Line(&[[14.0, 4.0], [20.0, 4.0], [20.0, 10.0]]),
            ],
            // The same frame, the arrow coming in through the opening: the
            // pane goes back where it docks.
            Icon::Dock => &[
                Line(&[
                    [11.0, 4.0],
                    [4.0, 4.0],
                    [4.0, 20.0],
                    [20.0, 20.0],
                    [20.0, 13.0],
                ]),
                Line(&[[20.0, 4.0], [11.5, 12.5]]),
                Line(&[[11.5, 6.5], [11.5, 12.5], [17.5, 12.5]]),
            ],
            // A marquee holding the region it captured: the outline is the
            // rubber band, the solid block the span it magnifies to.
            Icon::BoxZoom => &[
                Poly(&[[4.0, 5.0], [20.0, 5.0], [20.0, 19.0], [4.0, 19.0]]),
                Fill(&[[8.5, 9.0], [15.5, 9.0], [15.5, 15.0], [8.5, 15.0]]),
            ],
            // The four-way move cross.
            Icon::Pan => &[
                Line(&[[12.0, 3.5], [12.0, 20.5]]),
                Line(&[[3.5, 12.0], [20.5, 12.0]]),
                Line(&[[9.0, 6.5], [12.0, 3.5], [15.0, 6.5]]),
                Line(&[[9.0, 17.5], [12.0, 20.5], [15.0, 17.5]]),
                Line(&[[6.5, 9.0], [3.5, 12.0], [6.5, 15.0]]),
                Line(&[[17.5, 9.0], [20.5, 12.0], [17.5, 15.0]]),
            ],
            Icon::Grid => &[
                Line(&[[4.0, 9.0], [20.0, 9.0]]),
                Line(&[[4.0, 15.0], [20.0, 15.0]]),
                Line(&[[9.0, 4.0], [9.0, 20.0]]),
                Line(&[[15.0, 4.0], [15.0, 20.0]]),
            ],
            Icon::Refresh => &[
                Arc([12.0, 12.0], 7.0, -50.0, 205.0),
                Line(&[[5.1, 12.8], [4.3, 17.1], [8.6, 16.5]]),
                Arc([12.0, 12.0], 7.0, 130.0, 205.0),
                Line(&[[18.9, 11.2], [19.7, 6.9], [15.4, 7.5]]),
            ],
            Icon::Check => &[Line(&[[20.0, 7.0], [10.0, 17.0], [6.0, 13.0]])],
            Icon::File => &[
                Poly(&[
                    [7.0, 4.0],
                    [14.0, 4.0],
                    [18.0, 8.0],
                    [18.0, 20.0],
                    [7.0, 20.0],
                ]),
                Line(&[[14.0, 4.0], [14.0, 8.0], [18.0, 8.0]]),
                Line(&[[10.0, 13.0], [15.0, 13.0]]),
                Line(&[[10.0, 16.0], [15.0, 16.0]]),
            ],
            Icon::Folder => &[
                Poly(&[
                    [3.0, 7.0],
                    [10.0, 7.0],
                    [12.0, 10.0],
                    [21.0, 10.0],
                    [19.0, 19.0],
                    [3.0, 19.0],
                ]),
                Line(&[[3.0, 7.0], [3.0, 19.0]]),
            ],
            Icon::Add => &[
                Line(&[[12.0, 5.0], [12.0, 19.0]]),
                Line(&[[5.0, 12.0], [19.0, 12.0]]),
            ],
            Icon::Copy => &[
                Poly(&[[8.0, 4.0], [20.0, 4.0], [20.0, 16.0], [8.0, 16.0]]),
                Poly(&[[4.0, 8.0], [16.0, 8.0], [16.0, 20.0], [4.0, 20.0]]),
            ],
            // Transport glyphs are filled — a stroked square reads as a
            // missing-glyph box, not a stop control.
            Icon::Stop => &[Fill(&[[7.0, 7.0], [17.0, 7.0], [17.0, 17.0], [7.0, 17.0]])],
            Icon::Run => &[Fill(&[[7.0, 4.0], [20.0, 12.0], [7.0, 20.0]])],
            Icon::Library => &[
                Poly(&[[4.0, 5.0], [20.0, 5.0], [20.0, 9.0], [4.0, 9.0]]),
                Poly(&[[4.0, 13.0], [20.0, 13.0], [20.0, 19.0], [4.0, 19.0]]),
                Line(&[[8.0, 5.0], [8.0, 9.0]]),
                Line(&[[8.0, 13.0], [8.0, 19.0]]),
            ],
            Icon::Schematic => &[
                Line(&[
                    [4.0, 18.0],
                    [9.0, 18.0],
                    [9.0, 12.0],
                    [15.0, 12.0],
                    [15.0, 6.0],
                    [20.0, 6.0],
                ]),
                Dot([4.0, 18.0], 1.5),
                Dot([20.0, 6.0], 1.5),
            ],
            Icon::Simulate => &[Line(&[
                [4.0, 12.0],
                [8.0, 12.0],
                [10.0, 6.0],
                [14.0, 18.0],
                [16.0, 12.0],
                [20.0, 12.0],
            ])],
            Icon::Results => &[
                Line(&[[4.0, 20.0], [4.0, 8.0]]),
                Line(&[[10.0, 20.0], [10.0, 4.0]]),
                Line(&[[16.0, 20.0], [16.0, 11.0]]),
                Line(&[[21.0, 20.0], [3.0, 20.0]]),
            ],
            Icon::Trash => &[
                Line(&[[5.0, 7.0], [19.0, 7.0]]),
                Line(&[[9.0, 7.0], [9.0, 5.0], [15.0, 5.0], [15.0, 7.0]]),
                Line(&[[7.0, 7.0], [8.0, 20.0], [16.0, 20.0], [17.0, 7.0]]),
            ],
            Icon::Rotate => &[
                Circle([12.0, 12.0], 7.0),
                Line(&[[17.0, 5.0], [21.0, 5.0], [21.0, 9.0]]),
            ],
            Icon::Mirror => &[
                Line(&[[12.0, 3.0], [12.0, 21.0]]),
                Poly(&[[4.0, 7.0], [10.0, 12.0], [4.0, 17.0]]),
                Poly(&[[20.0, 7.0], [14.0, 12.0], [20.0, 17.0]]),
            ],
            Icon::ChevronUp => &[Line(&[[6.0, 14.0], [12.0, 8.0], [18.0, 14.0]])],
            Icon::ChevronDown => &[Line(&[[6.0, 10.0], [12.0, 16.0], [18.0, 10.0]])],
            Icon::ChevronLeft => &[Line(&[[14.0, 6.0], [8.0, 12.0], [14.0, 18.0]])],
            Icon::ChevronRight => &[Line(&[[10.0, 6.0], [16.0, 12.0], [10.0, 18.0]])],
            Icon::Close => &[
                Line(&[[6.0, 6.0], [18.0, 18.0]]),
                Line(&[[18.0, 6.0], [6.0, 18.0]]),
            ],
            // A body under a shackle that closes over its top.
            Icon::Lock => &[
                Poly(&[[6.0, 11.0], [18.0, 11.0], [18.0, 20.0], [6.0, 20.0]]),
                Line(&[[8.5, 11.0], [8.5, 8.0]]),
                Arc([12.0, 8.0], 3.5, 180.0, 180.0),
                Line(&[[15.5, 8.0], [15.5, 11.0]]),
            ],
            Icon::Place => &[
                Line(&[[12.0, 4.0], [12.0, 15.0]]),
                Line(&[[7.5, 10.5], [12.0, 15.0], [16.5, 10.5]]),
                Line(&[[5.0, 20.0], [19.0, 20.0]]),
            ],
            Icon::Pushpin => &[
                Poly(&[[9.0, 4.0], [15.0, 4.0], [15.0, 10.0], [9.0, 10.0]]),
                Line(&[[12.0, 10.0], [12.0, 20.0]]),
                Line(&[[8.0, 20.0], [16.0, 20.0]]),
            ],
            Icon::Brand => &[
                Line(&[
                    [10.5, 5.0],
                    [7.0, 5.0],
                    [7.0, 19.0],
                    [17.0, 19.0],
                    [17.0, 5.0],
                    [13.5, 5.0],
                ]),
                Arc([12.0, 5.0], 1.5, 0.0, 180.0),
                Line(&[[3.5, 8.0], [7.0, 8.0]]),
                Line(&[[3.5, 12.0], [7.0, 12.0]]),
                Line(&[[3.5, 16.0], [7.0, 16.0]]),
                Line(&[[17.0, 8.0], [20.5, 8.0]]),
                Line(&[[17.0, 12.0], [20.5, 12.0]]),
                Line(&[[17.0, 16.0], [20.5, 16.0]]),
            ],
        }
    }

    /// Paint the icon inside `rect`, preserving aspect, with stroke width
    /// scaled relative to the design's 1.7 pt at 16 px.
    pub fn paint(self, painter: &Painter, rect: Rect, color: egui::Color32) {
        let side = rect.width().min(rect.height());
        let scale = side / GRID;
        let origin = rect.center() - vec2(side, side) * 0.5;
        let map = |p: [f32; 2]| -> Pos2 { origin + Vec2::new(p[0], p[1]) * scale };

        // 1.7 pt at the 16 px reference size → scale proportionally, but keep
        // a crisp minimum of 1 pt.
        let width = (1.7 * side / 16.0).max(1.0);
        let stroke = Stroke::new(width, color);

        for seg in self.segments() {
            match seg {
                Seg::Line(pts) => {
                    painter.add(Shape::line(pts.iter().map(|&p| map(p)).collect(), stroke));
                }
                Seg::Poly(pts) => {
                    painter.add(Shape::closed_line(
                        pts.iter().map(|&p| map(p)).collect(),
                        stroke,
                    ));
                }
                Seg::Fill(pts) => {
                    painter.add(Shape::convex_polygon(
                        pts.iter().map(|&p| map(p)).collect(),
                        color,
                        Stroke::NONE,
                    ));
                }
                Seg::Circle(center, r) => {
                    painter.circle_stroke(map(*center), r * scale, stroke);
                }
                Seg::Dot(center, r) => {
                    painter.circle_filled(map(*center), r * scale, color);
                }
                Seg::Arc(center, r, start_deg, sweep_deg) => {
                    let c = map(*center);
                    let r = r * scale;
                    let n = 16;
                    let points: Vec<Pos2> = (0..=n)
                        .map(|i| {
                            let a = (start_deg + sweep_deg * i as f32 / n as f32).to_radians();
                            pos2(c.x + r * a.cos(), c.y + r * a.sin())
                        })
                        .collect();
                    painter.add(Shape::line(points, stroke));
                }
            }
        }
    }
}
