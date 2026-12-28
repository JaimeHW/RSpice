//! Where the curves of a picture run, coarsely: what a marker's tag keeps
//! clear of.
//!
//! A tag beside a marker is moved off the curves it would hide. Asked of the
//! samples, that read a long stored curve from its file on every frame; asked
//! of the picture the plot already drew, it reads nothing, and its cost is
//! the tag's own size however many curves the plot has.

use egui::{Pos2, Rect, Shape};

/// The side of a cell, in points: a tag stands about a line's width clear of
/// a curve, so a finer map would place no tag better.
const CELL: f32 = 2.0;

/// The cells of a plot area its curves pass through, column by column from
/// the left, each column a run of bits from the top.
#[derive(Debug)]
pub(super) struct Outline {
    area: Rect,
    columns: usize,
    rows: usize,
    /// The words one column takes.
    words: usize,
    cells: Vec<u64>,
}

impl Outline {
    fn empty(area: Rect) -> Self {
        let count = |length: f32| {
            if length.is_finite() {
                (length / CELL).ceil().max(1.0) as usize
            } else {
                1
            }
        };
        let (columns, rows) = (count(area.width()), count(area.height()));
        let words = rows.div_ceil(64);
        Self {
            area,
            columns,
            rows,
            words,
            cells: vec![0; columns * words],
        }
    }

    /// Where the curves drawn as `shapes` run in `area`.
    pub fn of_shapes(area: Rect, shapes: &[Shape]) -> Self {
        let mut outline = Self::empty(area);
        for shape in shapes {
            outline.trace(shape);
        }
        outline
    }

    /// Where the curves drawn into `image`, which covers `rect`, run in
    /// `area`: every pixel that has ink.
    pub fn of_image(area: Rect, rect: Rect, image: &egui::ColorImage) -> Self {
        let mut outline = Self::empty(area);
        let [width, height] = image.size;
        if width == 0 || height == 0 {
            return outline;
        }
        let pixel = egui::vec2(rect.width() / width as f32, rect.height() / height as f32);
        let columns: Vec<Option<usize>> = (0..width)
            .map(|x| outline.column_at(rect.left() + (x as f32 + 0.5) * pixel.x))
            .collect();
        for (y, line) in image.pixels.chunks_exact(width).enumerate() {
            let Some(row) = outline.row_at(rect.top() + (y as f32 + 0.5) * pixel.y) else {
                continue;
            };
            let (word, bit) = (row / 64, 1_u64 << (row % 64));
            for (ink, column) in line.iter().zip(&columns) {
                if let Some(column) = column
                    && ink.a() > 0
                {
                    outline.cells[column * outline.words + word] |= bit;
                }
            }
        }
        outline
    }

    /// Whether a curve passes through a cell `rect` reaches.
    pub fn meets(&self, rect: Rect) -> bool {
        let reach = rect.intersect(self.area);
        if !(reach.width() >= 0.0 && reach.height() >= 0.0) {
            return false;
        }
        let (Some(first), Some(last)) =
            (self.column_at(reach.left()), self.column_at(reach.right()))
        else {
            return false;
        };
        let (Some(top), Some(bottom)) = (self.row_at(reach.top()), self.row_at(reach.bottom()))
        else {
            return false;
        };
        (first..=last).any(|column| {
            let cells = &self.cells[column * self.words..][..self.words];
            words_between(top, bottom).any(|(word, bits)| cells[word] & bits != 0)
        })
    }

    /// The column of cells screen `x` stands in; none for one off the area.
    fn column_at(&self, x: f32) -> Option<usize> {
        (x >= self.area.left() && x <= self.area.right())
            .then(|| (((x - self.area.left()) / CELL) as usize).min(self.columns - 1))
    }

    /// The row of cells screen `y` stands in; none for one off the area.
    fn row_at(&self, y: f32) -> Option<usize> {
        (y >= self.area.top() && y <= self.area.bottom())
            .then(|| (((y - self.area.top()) / CELL) as usize).min(self.rows - 1))
    }

    fn trace(&mut self, shape: &Shape) {
        match shape {
            Shape::Vec(shapes) => {
                for shape in shapes {
                    self.trace(shape);
                }
            }
            Shape::Path(path) => {
                for pair in path.points.windows(2) {
                    self.segment(pair[0], pair[1]);
                }
                if path.closed
                    && let (Some(&first), Some(&last)) = (path.points.first(), path.points.last())
                {
                    self.segment(last, first);
                }
            }
            Shape::LineSegment { points, .. } => self.segment(points[0], points[1]),
            Shape::Circle(circle) => self.fill(Rect::from_center_size(
                circle.center,
                egui::Vec2::splat(2.0 * circle.radius),
            )),
            Shape::Rect(rect) => self.fill(rect.rect),
            _ => {}
        }
    }

    /// The cells the line from `a` to `b` passes through.
    fn segment(&mut self, a: Pos2, b: Pos2) {
        if !(a.is_finite() && b.is_finite()) {
            return;
        }
        let (a, b) = if a.x <= b.x { (a, b) } else { (b, a) };
        let (from, to) = (a.x.max(self.area.left()), b.x.min(self.area.right()));
        let (Some(first), Some(last)) = (self.column_at(from), self.column_at(to)) else {
            return;
        };
        let slope = (b.y - a.y) / (b.x - a.x);
        if !slope.is_finite() || first == last && from == a.x && to == b.x {
            self.stretch(first, a.y.min(b.y), a.y.max(b.y));
            return;
        }
        for column in first..=last {
            let left = self.area.left() + column as f32 * CELL;
            let (x0, x1) = (left.max(from), (left + CELL).min(to));
            let (y0, y1) = (a.y + slope * (x0 - a.x), a.y + slope * (x1 - a.x));
            self.stretch(column, y0.min(y1), y0.max(y1));
        }
    }

    fn fill(&mut self, rect: Rect) {
        let reach = rect.intersect(self.area);
        if let (Some(first), Some(last)) =
            (self.column_at(reach.left()), self.column_at(reach.right()))
        {
            for column in first..=last {
                self.stretch(column, rect.top(), rect.bottom());
            }
        }
    }

    /// The cells of `column` between screen `top` and `bottom`.
    fn stretch(&mut self, column: usize, top: f32, bottom: f32) {
        let (top, bottom) = (top.max(self.area.top()), bottom.min(self.area.bottom()));
        if let (Some(top), Some(bottom)) = (self.row_at(top), self.row_at(bottom)) {
            let cells = &mut self.cells[column * self.words..][..self.words];
            for (word, bits) in words_between(top, bottom) {
                cells[word] |= bits;
            }
        }
    }
}

/// The words holding the bits `first ..= last`, each with those bits of it.
fn words_between(first: usize, last: usize) -> impl Iterator<Item = (usize, u64)> {
    (first / 64..=last / 64).map(move |word| {
        let from = first.saturating_sub(word * 64);
        let to = (last - word * 64).min(63);
        (word, (u64::MAX << from) & (u64::MAX >> (63 - to)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Stroke, pos2, vec2};

    fn area() -> Rect {
        Rect::from_min_size(pos2(50.0, 20.0), vec2(400.0, 300.0))
    }

    fn tag(x: f32, y: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(60.0, 16.0))
    }

    /// A tag meets the curve that passes through it and none beside it,
    /// however the curve runs, and a stretch of it off the plot is nothing.
    #[test]
    fn a_tag_meets_only_the_curve_that_passes_through_it() {
        let stroke = Stroke::new(1.0, Color32::WHITE);
        let slant = Outline::of_shapes(
            area(),
            &[Shape::line(
                vec![pos2(-1_000.0, -1_015.0), pos2(1_000.0, 985.0)],
                stroke,
            )],
        );
        // y = x - 15 across the plot.
        assert!(slant.meets(tag(200.0, 190.0)));
        assert!(!slant.meets(tag(200.0, 160.0)), "above it");
        assert!(!slant.meets(tag(200.0, 262.0)), "below it");
        assert!(!slant.meets(tag(600.0, 580.0)), "off the plot");

        let steep = Outline::of_shapes(
            area(),
            &[Shape::line_segment(
                [pos2(300.0, 0.0), pos2(300.0, 900.0)],
                stroke,
            )],
        );
        assert!(steep.meets(tag(270.0, 21.0)) && steep.meets(tag(270.0, 300.0)));
        assert!(!steep.meets(tag(236.0, 100.0)) && !steep.meets(tag(304.0, 100.0)));

        let gap = Outline::of_shapes(
            area(),
            &[Shape::line(
                vec![pos2(60.0, f32::NAN), pos2(400.0, 100.0)],
                stroke,
            )],
        );
        assert!(!gap.meets(area()));
    }

    /// A picture kept as pixels has the outline of the same picture kept as
    /// shapes.
    #[test]
    fn pixels_and_shapes_have_one_outline() {
        let mut image = egui::ColorImage::filled([800, 600], Color32::TRANSPARENT);
        for x in 0..800 {
            // Level at 100 points down the plot, two pixels to a point.
            image.pixels[200 * 800 + x] = Color32::RED;
        }
        let pixels = Outline::of_image(area(), area(), &image);
        let shapes = Outline::of_shapes(
            area(),
            &[Shape::line_segment(
                [pos2(50.0, 120.0), pos2(450.0, 120.0)],
                Stroke::new(1.0, Color32::RED),
            )],
        );
        for y in [90.0, 100.0, 106.0, 119.0, 123.0, 140.0] {
            let rect = tag(100.0, y);
            assert_eq!(pixels.meets(rect), shapes.meets(rect), "a tag at {y}");
        }
    }
}
