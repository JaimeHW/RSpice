//! A symbol's artwork as one placed instance draws it.

use super::types::{PathCommand, Symbol, SymbolPath, Turning, middle_of};

/// Straight pieces a cubic curve is drawn with.
const CURVE_SEGMENTS: u16 = 16;

/// One stroked run or filled outline of a symbol's artwork, in schematic
/// units about the instance's position.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedRun {
    /// The run's points in drawing order; a closed path repeats its first.
    pub points: Vec<(f32, f32)>,
    /// Whether the run is a filled outline rather than a stroke.
    pub filled: bool,
}

/// Where one instance puts a point of its symbol's artwork: scaled to fill
/// the instance's box, mirrored, then turned about the symbol's centre.
/// Scaled before mirroring, mirrored before turning, so the symbol fills its
/// box exactly and its terminals land on the grid.
pub(super) struct Placement {
    centre: (f32, f32),
    scale: (f32, f32),
    mirror: (bool, bool),
    sine: f32,
    cosine: f32,
}

impl Placement {
    pub(super) fn new(
        symbol: &Symbol,
        target_width: f32,
        target_height: f32,
        rotation_degrees: i32,
        mirror_h: bool,
        mirror_v: bool,
    ) -> Self {
        // A quarter turn is exact: the sine of a half turn in floating point
        // is not zero, and would tilt a level line.
        let (sine, cosine) = match rotation_degrees.rem_euclid(360) {
            0 => (0.0, 1.0),
            90 => (1.0, 0.0),
            180 => (0.0, -1.0),
            270 => (-1.0, 0.0),
            degrees => (degrees as f32).to_radians().sin_cos(),
        };
        Self {
            centre: symbol.center(),
            scale: (
                target_width / symbol.width().max(0.001),
                target_height / symbol.height().max(0.001),
            ),
            mirror: (mirror_h, mirror_v),
            sine,
            cosine,
        }
    }

    pub(super) fn point(&self, x: f32, y: f32) -> (f32, f32) {
        self.direction(self.still(x, y))
    }

    /// Where an instance that is neither turned nor mirrored puts a point.
    pub(super) fn still(&self, x: f32, y: f32) -> (f32, f32) {
        (
            (x - self.centre.0) * self.scale.0,
            (y - self.centre.1) * self.scale.1,
        )
    }

    /// Where the instance puts the point `(x, y)` of a path that turns as
    /// `turning` says, about `middle` where it has a middle of its own.
    fn on_path(&self, turning: Turning, middle: (f32, f32), (x, y): (f32, f32)) -> (f32, f32) {
        let from_middle = ((x - middle.0) * self.scale.0, (y - middle.1) * self.scale.1);
        let (at, step) = match turning {
            Turning::WithPart => return self.point(x, y),
            Turning::Still => return self.still(x, y),
            Turning::Upright => (self.point(middle.0, middle.1), from_middle),
            Turning::InPlace => (self.still(middle.0, middle.1), self.direction(from_middle)),
        };
        (at.0 + step.0, at.1 + step.1)
    }

    /// Which way the instance points what points along `direction` in the
    /// artwork.
    pub(super) fn direction(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let x = if self.mirror.0 { -x } else { x };
        let y = if self.mirror.1 { -y } else { y };
        (
            x * self.cosine - y * self.sine,
            x * self.sine + y * self.cosine,
        )
    }

    /// Whether the instance is turned a quarter, either way.
    pub(super) fn is_quarter_turn(&self) -> bool {
        self.sine.abs() > 0.5
    }

    /// What the artwork's lettering is scaled by.
    pub(super) fn scale(&self) -> f32 {
        self.scale.0.min(self.scale.1)
    }
}

impl Symbol {
    /// The artwork as an instance draws it at `target_width` x
    /// `target_height`: scaled to fill that box, mirrored, then turned by
    /// `rotation_degrees` about the symbol's centre, with every curve drawn
    /// as straight pieces and every path turned as its [`Turning`] says. The
    /// canvas and the printed page paint this geometry, and whatever judges
    /// where a native part's ink lies reads the same.
    pub fn placed_runs(
        &self,
        target_width: f32,
        target_height: f32,
        rotation_degrees: i32,
        mirror_h: bool,
        mirror_v: bool,
    ) -> Vec<PlacedRun> {
        let placement = Placement::new(
            self,
            target_width,
            target_height,
            rotation_degrees,
            mirror_h,
            mirror_v,
        );
        let in_place = |path: &&SymbolPath| path.turning == Turning::InPlace;
        let turned_in_place = middle_of(self.paths.iter().filter(in_place));
        let mut runs = Vec::new();
        for path in &self.paths {
            let middle = if in_place(&path) {
                turned_in_place
            } else {
                middle_of([path])
            };
            let place = |x: f32, y: f32| placement.on_path(path.turning, middle, (x, y));
            let mut points: Vec<(f32, f32)> = Vec::new();
            let mut pen = (0.0_f32, 0.0_f32);
            let mut finish = |points: &mut Vec<(f32, f32)>| {
                if points.len() >= 2 {
                    runs.push(PlacedRun {
                        points: std::mem::take(points),
                        filled: path.filled,
                    });
                } else {
                    points.clear();
                }
            };
            for command in &path.commands {
                match *command {
                    PathCommand::MoveTo(x, y) => {
                        finish(&mut points);
                        points.push(place(x, y));
                        pen = (x, y);
                    }
                    PathCommand::LineTo(x, y) => {
                        points.push(place(x, y));
                        pen = (x, y);
                    }
                    PathCommand::CurveTo { ctrl1, ctrl2, end } => {
                        for step in 0..=CURVE_SEGMENTS {
                            let t = f32::from(step) / f32::from(CURVE_SEGMENTS);
                            let (x, y) = cubic_point(pen, ctrl1, ctrl2, end, t);
                            let point = place(x, y);
                            // The curve's start repeats the point it leaves.
                            if step == 0
                                && points.last().is_some_and(|last| {
                                    (last.0 - point.0).abs() < 0.1 && (last.1 - point.1).abs() < 0.1
                                })
                            {
                                continue;
                            }
                            points.push(point);
                        }
                        pen = end;
                    }
                    PathCommand::Close => {
                        if let Some(first) = points.first().copied() {
                            points.push(first);
                        }
                    }
                }
            }
            finish(&mut points);
        }
        runs
    }
}

/// The point at `t` along the cubic curve from `start` to `end`.
fn cubic_point(
    start: (f32, f32),
    ctrl1: (f32, f32),
    ctrl2: (f32, f32),
    end: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let t2 = t * t;
    let t3 = t2 * t;
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let mt3 = mt2 * mt;
    (
        mt3 * start.0 + 3.0 * mt2 * t * ctrl1.0 + 3.0 * mt * t2 * ctrl2.0 + t3 * end.0,
        mt3 * start.1 + 3.0 * mt2 * t * ctrl1.1 + 3.0 * mt * t2 * ctrl2.1 + t3 * end.1,
    )
}

#[cfg(test)]
mod tests {
    use super::super::parser::parse_svg;

    /// A sign's middle turns and mirrors with the part, and the sign reads
    /// as it was drawn: a pulse stands on its feet and a minus stays level.
    #[test]
    fn a_sign_stays_upright_where_its_middle_turns_to() {
        let symbol = parse_svg(
            r#"<svg viewBox="0 0 60 40" xmlns="http://www.w3.org/2000/svg">
                <path d="M 0,20 H 60" stroke="black"/>
                <path id="upright-pulse" d="M 10,13 H 13 V 7 H 17 V 13 H 20" stroke="black" fill="none"/>
            </svg>"#,
        )
        .expect("a symbol with a sign");
        for ((degrees, mirror_h, mirror_v), (x, y)) in [
            ((0, false, false), (-15.0, -10.0)),
            ((90, false, false), (10.0, -15.0)),
            ((180, false, false), (15.0, 10.0)),
            ((270, false, false), (-10.0, 15.0)),
            ((0, true, false), (15.0, -10.0)),
            ((0, false, true), (-15.0, 10.0)),
            ((90, true, false), (10.0, 15.0)),
        ] {
            let runs = symbol.placed_runs(60.0, 40.0, degrees, mirror_h, mirror_v);
            let pulse = [
                (-5.0, 3.0),
                (-2.0, 3.0),
                (-2.0, -3.0),
                (2.0, -3.0),
                (2.0, 3.0),
                (5.0, 3.0),
            ]
            .map(|(across, down)| (x + across, y + down));
            assert_eq!(runs[1].points, pulse, "turned {degrees}");
        }
    }

    /// Paths that turn in place turn together about the middle of the box
    /// they share, and a still path does not move.
    #[test]
    fn an_arrow_turns_where_it_is_drawn_under_a_still_sign() {
        let symbol = parse_svg(
            r#"<svg viewBox="0 0 40 60" xmlns="http://www.w3.org/2000/svg">
                <path d="M 20,0 V 60" stroke="black"/>
                <path id="still-sign" d="M 15,20 H 25" stroke="black"/>
                <path id="in-place-shaft" d="M 20,36 V 40" stroke="black"/>
                <path id="in-place-head" d="M 20,44 L 18,40 H 22 Z" fill="black" stroke="none"/>
            </svg>"#,
        )
        .expect("a symbol with an arrow");
        for ((degrees, mirror_h, mirror_v), tail, tip) in [
            ((0, false, false), (0.0, 6.0), (0.0, 14.0)),
            ((90, false, false), (4.0, 10.0), (-4.0, 10.0)),
            ((180, false, false), (0.0, 14.0), (0.0, 6.0)),
            ((270, false, false), (-4.0, 10.0), (4.0, 10.0)),
            ((0, true, false), (0.0, 6.0), (0.0, 14.0)),
            ((0, false, true), (0.0, 14.0), (0.0, 6.0)),
        ] {
            let runs = symbol.placed_runs(40.0, 60.0, degrees, mirror_h, mirror_v);
            assert_eq!(runs[1].points, [(-5.0, -10.0), (5.0, -10.0)]);
            assert_eq!(
                (runs[2].points[0], runs[3].points[0]),
                (tail, tip),
                "turned {degrees}, mirrored {mirror_h} {mirror_v}"
            );
        }
    }
}
