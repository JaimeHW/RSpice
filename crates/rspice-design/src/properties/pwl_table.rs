//! An inline PWL table as it is authored: its points, and what is wrong with
//! each of them.
//!
//! `PWL(t1 v1 t2 v2 ...)` is a list of breakpoints the engine reads in the
//! order written. Two points at one time are a vertical step, which the
//! engine plays. A time that goes back is refused: the default dialect's
//! build refuses the deck, as LTspice does, but only after a run has started
//! and without naming the point. So the netlister refuses the line here, and
//! the PWL table marks the same point, from this one reading.
//!
//! The tokens are split as the engine's reader splits them: on white space,
//! commas and the parentheses of a grouped pair, never inside a braced
//! expression or a quoted string. A number is read by the engine's own
//! lexer, so `1ms` and `5V` read as the deck reads them.

use rspice_core_netlist::netlist::lexer::parse_spice_value;

/// Which of a point's two cells a problem is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointCell {
    Time,
    Level,
}

/// Whether a problem stops the line from being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The netlister refuses the line.
    Error,
    /// The line runs, but probably not as meant.
    Warning,
}

/// One thing wrong with one point of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointProblem {
    /// The point, counted from 0.
    pub point: usize,
    /// The cell of that point the problem is about.
    pub cell: PointCell,
    pub severity: Severity,
    /// What is wrong, naming the point counted from 1, and what to change.
    pub message: String,
}

/// What one cell of a table reads as.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    /// A number the engine reads.
    Number(f64),
    /// A design variable or an expression of them, which only a run
    /// resolves.
    Expression,
    /// Text the engine cannot read as a number or a name.
    Unreadable,
}

/// The tokens of an authored table, split as the engine's reader splits a
/// `PWL(...)` list.
#[must_use]
pub fn tokens(text: &str) -> Vec<String> {
    #[cfg(feature = "work-observation")]
    rspice_design_model::work_tally::record(|work| work.pwl_bytes_read += text.len());
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut braces = 0usize;
    let mut quote: Option<char> = None;
    for character in text.chars() {
        if let Some(open) = quote {
            current.push(character);
            if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '{' => {
                braces += 1;
                current.push(character);
            }
            '}' => {
                braces = braces.saturating_sub(1);
                current.push(character);
            }
            '\'' | '"' if braces == 0 => {
                quote = Some(character);
                current.push(character);
            }
            separator
                if braces == 0
                    && (separator.is_whitespace() || matches!(separator, ',' | '(' | ')')) =>
            {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// What one token reads as.
///
/// A number may carry a scale and a unit after it (`1ms`, `5V`), as a deck
/// writes one; anything else after the digits (`1.2.3`, `1,5`) is a typing
/// slip, which the deck would read as two numbers and pair wrongly.
#[must_use]
pub fn reading(token: &str) -> Reading {
    let token = token.trim();
    if let Ok(value) = parse_spice_value(token) {
        return if trailing_letters_only(token) {
            Reading::Number(value)
        } else {
            Reading::Unreadable
        };
    }
    let named = token
        .chars()
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_');
    if token.starts_with('{') || token.starts_with('\'') || named {
        Reading::Expression
    } else {
        Reading::Unreadable
    }
}

/// Whether everything after a number's digits and exponent is letters: its
/// scale and unit.
fn trailing_letters_only(token: &str) -> bool {
    let bytes = token.as_bytes();
    let mut end = usize::from(token.starts_with(['-', '+']));
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
        end += 1;
    }
    if end < bytes.len() && matches!(bytes[end], b'e' | b'E' | b'd' | b'D') {
        let mut exponent = end + 1;
        if exponent < bytes.len() && matches!(bytes[exponent], b'-' | b'+') {
            exponent += 1;
        }
        let digits = exponent;
        while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            exponent += 1;
        }
        if exponent > digits {
            end = exponent;
        }
    }
    token[end..].chars().all(char::is_alphabetic) && token[..end].matches('.').count() <= 1
}

/// Everything wrong with a table, point by point, errors and warnings in
/// the order of the points.
///
/// A time that goes back is compared with the nearest point before it whose
/// time is a number: a time written as a variable is the run's to resolve.
#[must_use]
pub fn problems(tokens: &[String]) -> Vec<PointProblem> {
    let mut problems = Vec::new();
    if tokens.is_empty() {
        return problems;
    }
    let points = tokens.len().div_ceil(2);
    let mut previous: Option<(usize, f64, &str)> = None;
    for point in 0..points {
        let time = tokens[point * 2].as_str();
        match reading(time) {
            Reading::Number(at) => {
                if let Some((before, earlier, written)) = previous
                    && at < earlier
                {
                    problems.push(PointProblem {
                        point,
                        cell: PointCell::Time,
                        severity: Severity::Error,
                        message: format!(
                            "Point {}'s time, {time}, is before point {}'s, {written}. \
                             Make it {written} or later.",
                            point + 1,
                            before + 1
                        ),
                    });
                }
                previous = Some((point, at, time));
            }
            Reading::Expression => {}
            Reading::Unreadable => problems.push(unreadable(point, PointCell::Time, time)),
        }
        match tokens.get(point * 2 + 1) {
            Some(level) => {
                if reading(level) == Reading::Unreadable {
                    problems.push(unreadable(point, PointCell::Level, level));
                }
            }
            None => problems.push(PointProblem {
                point,
                cell: PointCell::Level,
                severity: Severity::Error,
                message: format!(
                    "Point {} has a time and no level. Give it a level or delete it.",
                    point + 1
                ),
            }),
        }
    }
    if points == 1 {
        problems.push(PointProblem {
            point: 0,
            cell: PointCell::Time,
            severity: Severity::Warning,
            message: "One point holds its level for the whole run. Add a second point for a \
                      ramp or a step."
                .to_owned(),
        });
    }
    problems
}

fn unreadable(point: usize, cell: PointCell, text: &str) -> PointProblem {
    let what = match cell {
        PointCell::Time => "time",
        PointCell::Level => "level",
    };
    PointProblem {
        point,
        cell,
        severity: Severity::Error,
        message: format!(
            "Point {}'s {what}, '{text}', is not a number or a variable.",
            point + 1
        ),
    }
}

/// Why text typed into one cell cannot be that cell's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRefusal {
    /// Nothing but blanks: a point list has no spelling for an empty cell.
    Empty,
    /// More than one value.
    Several,
    /// A brace or a quote opened and never closed, which would take every
    /// point after the cell into it.
    Unclosed(char),
    /// A closing brace with nothing open before it.
    Stray(char),
    /// A parenthesis outside braces, which the list reads as grouping.
    Parenthesis,
}

/// Why `text` cannot be one cell's value, if it cannot.
#[must_use]
pub fn cell_refusal(text: &str) -> Option<CellRefusal> {
    let mut braces = 0usize;
    let mut quote: Option<char> = None;
    for character in text.chars() {
        if let Some(open) = quote {
            if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '{' => braces += 1,
            '}' if braces == 0 => return Some(CellRefusal::Stray('}')),
            '}' => braces -= 1,
            '\'' | '"' if braces == 0 => quote = Some(character),
            '(' | ')' if braces == 0 => return Some(CellRefusal::Parenthesis),
            _ => {}
        }
    }
    if let Some(open) = quote {
        return Some(CellRefusal::Unclosed(open));
    }
    if braces > 0 {
        return Some(CellRefusal::Unclosed('{'));
    }
    match tokens(text).len() {
        0 => Some(CellRefusal::Empty),
        1 => None,
        _ => Some(CellRefusal::Several),
    }
}

/// The first problem the netlister refuses the table for.
#[must_use]
pub fn refusal(text: &str) -> Option<PointProblem> {
    problems(&tokens(text))
        .into_iter()
        .find(|problem| problem.severity == Severity::Error)
}

/// An authored table, as the editor and the plot change it.
///
/// Each cell keeps the text it was written as: a time typed as `1m` stays
/// `1m`. Every change returns the table as a whole, which the caller writes
/// back as one edit, so each change is one undo step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PwlTable {
    /// Times and levels in turn; a last point may have no level yet.
    cells: Vec<String>,
}

/// Which way a row moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
}

/// A change applied to every time or every level: `x * scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub scale: f64,
    pub offset: f64,
}

impl Affine {
    /// The change that changes nothing.
    pub const IDENTITY: Self = Self {
        scale: 1.0,
        offset: 0.0,
    };

    const fn is_identity(self) -> bool {
        self.scale == 1.0 && self.offset == 0.0
    }
}

impl PwlTable {
    /// The table an authored point list holds.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self {
            cells: tokens(text),
        }
    }

    /// A table of these points.
    #[must_use]
    pub fn of(points: Vec<[String; 2]>) -> Self {
        Self {
            cells: points.into_iter().flatten().collect(),
        }
    }

    /// The point list as the line writes it.
    #[must_use]
    pub fn text(&self) -> String {
        self.cells.join(" ")
    }

    /// How many points, a last one without its level included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len().div_ceil(2)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// One cell's text, or `None` past the end or for a level not written.
    #[must_use]
    pub fn cell(&self, point: usize, cell: PointCell) -> Option<&str> {
        self.cells.get(slot(point, cell)).map(String::as_str)
    }

    /// Everything wrong with the table, point by point.
    #[must_use]
    pub fn problems(&self) -> Vec<PointProblem> {
        problems(&self.cells)
    }

    /// The time of each point as a number, where it is one.
    #[must_use]
    pub fn times(&self) -> Vec<Option<f64>> {
        (0..self.len())
            .map(|point| self.number(point, PointCell::Time))
            .collect()
    }

    /// One cell as a number, where it is one.
    #[must_use]
    pub fn number(&self, point: usize, cell: PointCell) -> Option<f64> {
        match reading(self.cell(point, cell)?) {
            Reading::Number(value) => Some(value),
            _ => None,
        }
    }

    /// Write one cell. Text that is not one value leaves the cell as it was
    /// ([`cell_refusal`] says why): a point list has no spelling for an empty
    /// cell, writing `0` in its place would be a value nobody typed, and a
    /// brace left open would take the points after it into the cell.
    pub fn set(&mut self, point: usize, cell: PointCell, text: &str) {
        let text = text.trim();
        if cell_refusal(text).is_some() {
            return;
        }
        let at = slot(point, cell);
        if at < self.cells.len() {
            self.cells[at] = text.to_owned();
        } else if at == self.cells.len() {
            self.cells.push(text.to_owned());
        }
    }

    /// Add a point after `after`, or after the last point, and return where
    /// it went.
    ///
    /// Its time is halfway to the next point, or one step on past the last
    /// (the step before it, or 1 µs from a single point at 0), written in
    /// engineering notation. Its level is the one before it, so the new point
    /// changes nothing until it is given one.
    pub fn insert_after(&mut self, after: Option<usize>) -> usize {
        if self.is_empty() {
            self.cells = vec!["0".to_owned(), "0".to_owned()];
            return 0;
        }
        self.complete();
        let after = after.unwrap_or(self.len() - 1).min(self.len() - 1);
        let at = self.number(after, PointCell::Time);
        let next = self.number(after + 1, PointCell::Time);
        let time = match (at, next) {
            (Some(at), Some(next)) if next > at => between(at, next),
            (Some(at), None) if after + 1 == self.len() => {
                let step = after
                    .checked_sub(1)
                    .and_then(|before| self.number(before, PointCell::Time))
                    .map(|before| at - before)
                    .filter(|step| *step > 0.0)
                    .unwrap_or(if at > 0.0 { at } else { 1e-6 });
                engineering(at + step)
            }
            _ => self.cell(after, PointCell::Time).unwrap_or("0").to_owned(),
        };
        let level = self.cell(after, PointCell::Level).unwrap_or("0").to_owned();
        let at = slot(after + 1, PointCell::Time);
        self.cells.splice(at..at, [time, level]);
        after + 1
    }

    /// Remove these points.
    pub fn remove(&mut self, points: &[usize]) {
        self.complete();
        let mut points = points.to_vec();
        points.sort_unstable();
        points.dedup();
        let len = self.len();
        for point in points.into_iter().rev().filter(|point| *point < len) {
            let at = slot(point, PointCell::Time);
            self.cells.drain(at..at + 2);
        }
    }

    /// Move these points one row up or down, keeping their order, and return
    /// where they went. Nothing moves when one of them is already at the end
    /// it is moving to.
    pub fn move_points(&mut self, points: &[usize], to: Move) -> Vec<usize> {
        self.complete();
        let mut points = points.to_vec();
        points.sort_unstable();
        points.dedup();
        points.retain(|point| *point < self.len());
        let blocked = match to {
            Move::Up => points.first() == Some(&0),
            Move::Down => points.last() == Some(&(self.len().saturating_sub(1))),
        };
        if points.is_empty() || blocked {
            return points;
        }
        let mut rows = self.rows();
        let order: Vec<usize> = match to {
            Move::Up => points.clone(),
            Move::Down => points.iter().rev().copied().collect(),
        };
        for point in order {
            match to {
                Move::Up => rows.swap(point, point - 1),
                Move::Down => rows.swap(point, point + 1),
            }
        }
        self.cells = rows.into_iter().flatten().collect();
        points
            .into_iter()
            .map(|point| match to {
                Move::Up => point - 1,
                Move::Down => point + 1,
            })
            .collect()
    }

    /// Put the points in order of time, points at one time keeping the
    /// order they had. Refused while a time is not a number, which only a
    /// run can order.
    pub fn sort_by_time(&mut self) -> Result<(), String> {
        self.complete();
        let times = self.times();
        if let Some(point) = times.iter().position(Option::is_none) {
            return Err(format!(
                "Point {}'s time is not a number, so the table cannot be sorted",
                point + 1
            ));
        }
        let mut rows = self.rows().into_iter().zip(times).collect::<Vec<_>>();
        rows.sort_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.cells = rows.into_iter().flat_map(|(row, _)| row).collect();
        Ok(())
    }

    /// Scale and shift every time and every level. A number is written as
    /// the number it becomes; a variable is written as the expression it
    /// becomes, `{(tr)*2+1u}`. A time scale [`time_scale_refusal`] refuses
    /// changes nothing.
    pub fn transform(&mut self, time: Affine, level: Affine) -> Result<(), String> {
        if let Some(refusal) = time_scale_refusal(time.scale) {
            return Err(refusal);
        }
        for (index, cell) in self.cells.iter_mut().enumerate() {
            let change = if index.is_multiple_of(2) { time } else { level };
            if change.is_identity() {
                continue;
            }
            *cell = match reading(cell) {
                Reading::Number(value) => engineering(value * change.scale + change.offset),
                Reading::Expression => {
                    let inner = cell
                        .strip_prefix('{')
                        .and_then(|rest| rest.strip_suffix('}'))
                        .unwrap_or(cell);
                    let mut expression = format!("({inner})");
                    if change.scale != 1.0 {
                        expression.push_str(&format!("*{}", engineering(change.scale)));
                    }
                    if change.offset > 0.0 {
                        expression.push_str(&format!("+{}", engineering(change.offset)));
                    } else if change.offset < 0.0 {
                        expression.push_str(&format!("-{}", engineering(-change.offset)));
                    }
                    format!("{{{expression}}}")
                }
                Reading::Unreadable => continue,
            };
        }
        Ok(())
    }

    /// Write `points` over the rows from `from` down, adding rows past the
    /// end, and return the rows they now fill.
    pub fn paste(&mut self, from: usize, points: Vec<[String; 2]>) -> std::ops::Range<usize> {
        self.complete();
        let mut rows = self.rows();
        let from = from.min(rows.len());
        let count = points.len();
        for (offset, point) in points.into_iter().enumerate() {
            match rows.get_mut(from + offset) {
                Some(row) => *row = point,
                None => rows.push(point),
            }
        }
        self.cells = rows.into_iter().flatten().collect();
        from..from + count
    }

    /// These points as a spreadsheet takes them: a time and a level a line,
    /// separated by a tab.
    #[must_use]
    pub fn copied(&self, points: &[usize]) -> String {
        let mut points = points.to_vec();
        points.sort_unstable();
        points.dedup();
        points
            .into_iter()
            .filter(|point| *point < self.len())
            .map(|point| {
                format!(
                    "{}\t{}",
                    self.cell(point, PointCell::Time).unwrap_or_default(),
                    self.cell(point, PointCell::Level).unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The points as pairs, a missing last level as empty text.
    fn rows(&self) -> Vec<[String; 2]> {
        self.cells
            .chunks(2)
            .map(|pair| [pair[0].clone(), pair.get(1).cloned().unwrap_or_default()])
            .collect()
    }

    /// Give a last point without a level the level before it, so a row
    /// operation moves whole points.
    fn complete(&mut self) {
        if !self.cells.len().is_multiple_of(2) {
            let level = self
                .cells
                .len()
                .checked_sub(2)
                .and_then(|before| self.cells.get(before))
                .cloned()
                .unwrap_or_else(|| "0".to_owned());
            self.cells.push(level);
        }
    }
}

/// Why `scale` cannot scale a table's times, if it cannot: zero puts every
/// point at one time, and less than zero turns the table backwards.
#[must_use]
pub fn time_scale_refusal(scale: f64) -> Option<String> {
    (scale.is_nan() || scale <= 0.0).then(|| "Time scale must be greater than 0.".to_owned())
}

/// Where one cell sits in the list of times and levels.
const fn slot(point: usize, cell: PointCell) -> usize {
    match cell {
        PointCell::Time => point * 2,
        PointCell::Level => point * 2 + 1,
    }
}

/// The points in text a reader pasted or a file holds: two columns from a
/// spreadsheet (tab, comma or space between them, a header line allowed), or
/// one line of times and levels in turn, grouped in parentheses or not.
///
/// Lines are never run together: a line short of its level, or a column of
/// times alone, would otherwise pair one line's level with the next line's
/// time. Such a paste is refused, naming the first line that is not a time
/// and a level.
///
/// A spreadsheet's "CSV UTF-8" starts with a byte-order mark; it is no part
/// of the first value.
pub fn pasted_points(text: &str) -> Result<Vec<[String; 2]>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, tokens(line)))
        .filter(|(_, line)| !line.is_empty())
        .collect::<Vec<_>>();
    let header = lines.first().is_some_and(|(_, first)| {
        first
            .iter()
            .all(|token| !matches!(reading(token), Reading::Number(_)) && !token.starts_with('{'))
    });
    if header {
        lines.remove(0);
    }
    if lines.is_empty() {
        return Err("there are no points in it".to_owned());
    }
    for (number, line) in &lines {
        if let Some(token) = line
            .iter()
            .find(|token| reading(token) == Reading::Unreadable)
        {
            return Err(format!(
                "'{token}' on line {number} is not a number or a variable"
            ));
        }
    }
    if lines.len() > 1 {
        if let Some((number, line)) = lines.iter().find(|(_, line)| line.len() != 2) {
            return Err(format!(
                "line {number} has {}; every line needs a time and a level",
                values(line.len())
            ));
        }
        return Ok(lines
            .into_iter()
            .map(|(_, line)| [line[0].clone(), line[1].clone()])
            .collect());
    }
    let (_, line) = lines.remove(0);
    if !line.len().is_multiple_of(2) {
        return Err(format!(
            "it holds {}, and a point is a time and a level",
            values(line.len())
        ));
    }
    Ok(line
        .chunks(2)
        .map(|pair| [pair[0].clone(), pair[1].clone()])
        .collect())
}

/// A count of values in words: "one value", "3 values".
fn values(count: usize) -> String {
    if count == 1 {
        "one value".to_owned()
    } else {
        format!("{count} values")
    }
}

/// `value` in engineering notation, with as few digits as read back as the
/// same number to twelve significant figures: `1.5u`, not `0.0000015`, and
/// `3m` for a sum that landed an ulp off it.
#[must_use]
pub fn engineering(value: f64) -> String {
    use rspice_vocabulary::quantity::{EngineeringPrecision, format_engineering_value_with};

    if !value.is_finite() {
        return value.to_string();
    }
    for decimals in 0..=12 {
        let written = format_engineering_value_with(value, EngineeringPrecision::UpTo(decimals));
        if parse_spice_value(&written).is_ok_and(|read| (read - value).abs() <= value.abs() * 1e-12)
        {
            return written;
        }
    }
    value.to_string()
}

/// A time strictly between two others, in as few digits as will do.
fn between(at: f64, next: f64) -> String {
    use rspice_vocabulary::quantity::{EngineeringPrecision, format_engineering_value_with};

    let half = at + (next - at) * 0.5;
    for decimals in 0..=12 {
        let written = format_engineering_value_with(half, EngineeringPrecision::UpTo(decimals));
        if parse_spice_value(&written).is_ok_and(|read| read > at && read < next) {
            return written;
        }
    }
    engineering(half)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> Vec<PointProblem> {
        problems(&tokens(text))
    }

    #[test]
    fn a_time_that_goes_back_is_refused_on_its_own_point() {
        let found = of("0 0 2m 1 1m 0");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].point, 2);
        assert_eq!(found[0].cell, PointCell::Time);
        assert_eq!(found[0].severity, Severity::Error);
        assert_eq!(
            found[0].message,
            "Point 3's time, 1m, is before point 2's, 2m. Make it 2m or later."
        );
    }

    #[test]
    fn two_points_at_one_time_are_a_step_and_nothing_is_said() {
        assert_eq!(of("0 0 1m 0 1m 1 2m 1"), Vec::new());
    }

    #[test]
    fn a_single_point_is_flagged_but_runs() {
        let found = of("0 1");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity, Severity::Warning);
        assert_eq!(refusal("0 1"), None);
    }

    #[test]
    fn a_time_without_a_level_and_an_unreadable_cell_are_refused() {
        let found = of("0 0 1u 1 2u");
        assert_eq!(found[0].point, 2);
        assert_eq!(found[0].cell, PointCell::Level);
        let found = of("0 0 1u 1.2.3");
        assert_eq!(found[0].cell, PointCell::Level);
        assert_eq!(
            found[0].message,
            "Point 2's level, '1.2.3', is not a number or a variable."
        );
    }

    /// A time the run resolves is not compared: only the run knows it.
    #[test]
    fn a_variable_time_is_left_to_the_run() {
        assert_eq!(of("0 0 {tr} 1 1u 0"), Vec::new());
        assert_eq!(refusal("0 0 tr 1 2u 0"), None);
    }

    /// Two columns copied from a spreadsheet arrive as lines of a time, a
    /// tab and a level, under a header line.
    #[test]
    fn two_spreadsheet_columns_paste_as_points() {
        let points = pasted_points("time\tvoltage\r\n0\t0\r\n1m\t3.3\r\n2.5m\t0\r\n")
            .expect("two columns paste");
        assert_eq!(
            points,
            [
                ["0".to_owned(), "0".to_owned()],
                ["1m".to_owned(), "3.3".to_owned()],
                ["2.5m".to_owned(), "0".to_owned()],
            ]
        );
        for text in [
            "0,0\n1m,3.3\n2.5m,0",
            "0 0 1m 3.3 2.5m 0",
            "(0 0) (1m 3.3) (2.5m 0)",
        ] {
            assert_eq!(pasted_points(text).as_ref(), Ok(&points), "{text:?}");
        }
        assert_eq!(
            pasted_points("0\t0\t1\n1m\t3.3\t2"),
            Err("line 1 has 3 values; every line needs a time and a level".to_owned())
        );
        assert_eq!(
            pasted_points("0 0 1m"),
            Err("it holds 3 values, and a point is a time and a level".to_owned())
        );
    }

    /// Add writes the time halfway to the next point in engineering
    /// notation, and past the last point one step on.
    #[test]
    fn add_writes_a_time_halfway_in_engineering_notation() {
        let mut table = PwlTable::parse("0 0 1u 1 2u 0");
        assert_eq!(table.insert_after(Some(1)), 2);
        assert_eq!(table.text(), "0 0 1u 1 1.5u 1 2u 0");
        assert_eq!(table.insert_after(None), 4);
        assert_eq!(table.text(), "0 0 1u 1 1.5u 1 2u 0 2.5u 0");
        let mut single = PwlTable::parse("0 1");
        single.insert_after(None);
        assert_eq!(single.text(), "0 1 1u 1");
    }

    #[test]
    fn rows_move_sort_and_transform_as_whole_points() {
        let mut table = PwlTable::parse("0 0 2m 2 1m 1 3m 3");
        assert_eq!(table.move_points(&[2], Move::Up), [1]);
        assert_eq!(table.text(), "0 0 1m 1 2m 2 3m 3");
        assert_eq!(table.move_points(&[0], Move::Up), [0], "the top row stays");
        let mut table = PwlTable::parse("0 0 2m 2 1m 1 1m 5");
        table.sort_by_time().expect("every time is a number");
        assert_eq!(table.text(), "0 0 1m 1 1m 5 2m 2");
        table
            .transform(
                Affine {
                    scale: 2.0,
                    offset: 1e-3,
                },
                Affine {
                    scale: 1.0,
                    offset: 0.5,
                },
            )
            .expect("a time scale above zero");
        assert_eq!(table.text(), "1m 500m 3m 1.5 3m 5.5 5m 2.5");
        let mut table = PwlTable::parse("0 0 {tr} 1");
        table
            .transform(
                Affine {
                    scale: 2.0,
                    offset: 0.0,
                },
                Affine::IDENTITY,
            )
            .expect("a time scale above zero");
        assert_eq!(table.text(), "0 0 {(tr)*2} 1");
        assert!(table.sort_by_time().is_err());
        assert_eq!(table.copied(&[1, 0]), "0\t0\n{(tr)*2}\t1");
    }

    #[test]
    fn a_paste_writes_over_the_rows_from_the_first_selected_down() {
        let mut table = PwlTable::parse("0 0 1u 1 2u 0");
        let points = pasted_points("5u 5\n6u 6\n7u 7").expect("points");
        assert_eq!(table.paste(1, points), 1..4);
        assert_eq!(table.text(), "0 0 5u 5 6u 6 7u 7");
    }

    /// An emptied cell is not a zero: the table keeps what the cell held.
    #[test]
    fn an_empty_cell_leaves_the_point_as_it_was() {
        let mut table = PwlTable::parse("0 0 1u 1");
        table.set(1, PointCell::Level, "  ");
        assert_eq!(table.text(), "0 0 1u 1");
        table.set(1, PointCell::Level, "2.5");
        assert_eq!(table.text(), "0 0 1u 2.5");
    }

    #[test]
    fn tokens_split_as_the_engine_reads_a_list() {
        assert_eq!(tokens("(0 0) (1u, 1)"), ["0", "0", "1u", "1"]);
        assert_eq!(
            tokens("0,0 1u,{max(a, b)}"),
            ["0", "0", "1u", "{max(a, b)}"]
        );
        assert_eq!(tokens("0 0\n1ms\t5V"), ["0", "0", "1ms", "5V"]);
    }

    /// Lines that are not each a time and a level are not run together and
    /// paired across: a line short of its level, a line of three values and a
    /// paste of one column are refused, naming the first line that is wrong.
    #[test]
    fn a_paste_whose_lines_are_not_each_a_point_is_refused_naming_the_line() {
        let refused = |text: &str| pasted_points(text).expect_err(text);
        assert_eq!(
            refused("0,0\n1m,\n2m,1\n3m,"),
            "line 2 has one value; every line needs a time and a level"
        );
        assert_eq!(
            refused("0\n1m\n2m\n3m"),
            "line 1 has one value; every line needs a time and a level"
        );
        assert_eq!(
            refused("0 0\n1 ms 5"),
            "line 2 has 3 values; every line needs a time and a level"
        );
        assert_eq!(
            refused("time\tvoltage\n0\t0\n\n1m\n"),
            "line 4 has one value; every line needs a time and a level"
        );
        assert_eq!(pasted_points("0 0 1m 5").map(|points| points.len()), Ok(2));
    }

    /// A spreadsheet's "CSV UTF-8" starts with a byte-order mark, which is
    /// no part of the first value.
    #[test]
    fn a_byte_order_mark_is_no_part_of_the_first_value() {
        assert_eq!(
            pasted_points("\u{feff}0,0\r\n1m,5\r\n"),
            pasted_points("0,0\r\n1m,5\r\n")
        );
        assert_eq!(
            pasted_points("\u{feff}0,0\r\n1m,5\r\n").map(|points| points.len()),
            Ok(2)
        );
    }

    /// A cell holds one value as the point list reads it. A brace or a quote
    /// left open would take every point after it into the cell, and a
    /// parenthesis outside braces would regroup the list; the table keeps
    /// what the cell held.
    #[test]
    fn a_cell_left_open_or_with_a_bare_parenthesis_leaves_the_point_as_it_was() {
        let mut table = PwlTable::parse("0 0 1m 5 2m 5");
        for typed in ["{tr*2", "1m)", "(1m", "'tr", "\"tr", "tr}"] {
            table.set(1, PointCell::Time, typed);
            assert_eq!(table.text(), "0 0 1m 5 2m 5", "{typed:?}");
        }
        table.set(1, PointCell::Time, "{(tr)*2}");
        assert_eq!(table.text(), "0 0 {(tr)*2} 5 2m 5");
        assert_eq!(cell_refusal("{tr*2"), Some(CellRefusal::Unclosed('{')));
        assert_eq!(cell_refusal("'tr"), Some(CellRefusal::Unclosed('\'')));
        assert_eq!(cell_refusal("tr}"), Some(CellRefusal::Stray('}')));
        assert_eq!(cell_refusal("1m)"), Some(CellRefusal::Parenthesis));
        assert_eq!(cell_refusal("  "), Some(CellRefusal::Empty));
        assert_eq!(cell_refusal("1m 2m"), Some(CellRefusal::Several));
        assert_eq!(cell_refusal("{(tr)*2}"), None);
    }

    /// A time scale of zero would put every point at one time, and a
    /// negative one would turn the table backwards; neither changes it.
    #[test]
    fn a_time_scale_of_zero_or_less_leaves_the_table_as_it_was() {
        for scale in [0.0, -2.0] {
            let mut table = PwlTable::parse("0 0 1m 5");
            assert_eq!(
                table.transform(Affine { scale, offset: 0.0 }, Affine::IDENTITY),
                Err("Time scale must be greater than 0.".to_owned()),
                "{scale}"
            );
            assert_eq!(table.text(), "0 0 1m 5", "{scale}");
        }
    }
}
