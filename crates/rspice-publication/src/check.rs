//! What a page must satisfy before the server accepts it.
//!
//! The check covers the description: every index points at something, every
//! file lies inside its part, every block of numbers lies inside its file, and
//! nothing is longer than the page can show. What is inside a drawing or a
//! table file is not read here. The page treats those as data.

use crate::format::*;

/// Bytes of a whole page, its description included.
pub const MAX_PAGE_BYTES: u64 = 250_000_000;
/// Bytes of the description, unpacked.
pub const MAX_DESCRIPTION_BYTES: usize = 16 * 1024 * 1024;
/// Bytes of one part. An upload passes through a proxy that refuses more than
/// 100 MB in one request.
pub const MAX_PART_BYTES: u32 = 95 * 1024 * 1024;
/// Bytes of a text the page shows, unpacked.
pub const MAX_TEXT_BYTES: u32 = 32 * 1024 * 1024;

pub const MAX_TITLE: usize = 200;
pub const MAX_AUTHOR: usize = 120;
pub const MAX_SUMMARY: usize = 600;
/// Characters of one name: a sheet, a trace, a net with its full path.
pub const MAX_NAME: usize = 1_000;
/// Characters of one paragraph of a note.
pub const MAX_PARAGRAPH: usize = 8_000;
pub const MAX_PARAGRAPHS: usize = 200;

const MAX_PARTS: usize = 64;
const MAX_FILES: usize = 100_000;
const MAX_SHEETS: usize = 5_000;
const MAX_COPIES: usize = 100_000;
const MAX_RESULTS: usize = 2_000;
const MAX_FIGURES: usize = 10_000;
const MAX_LIST: usize = 100_000;
const MAX_COLUMNS: usize = 1_000;

/// Why a page cannot be published.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PageError {
    #[error("the page is {size} bytes, more than {MAX_PAGE_BYTES}")]
    PageTooLarge { size: u64 },
    #[error("one file is {size} bytes, more than {MAX_PART_BYTES}")]
    FileTooLarge { size: u64 },
    #[error("the description of the page is too large")]
    DescriptionTooLarge,
    #[error("page format {0} is not known")]
    Format(u32),
    #[error("{at} is longer than {limit} characters")]
    TextTooLong { at: String, limit: usize },
    #[error("{at} is empty")]
    Empty { at: String },
    #[error("{at} has more than {limit} entries")]
    TooMany { at: String, limit: usize },
    #[error("{at} points at something that is not on the page")]
    Missing { at: String },
    #[error("{at} is not valid: {why}")]
    Invalid { at: String, why: &'static str },
    #[error("the page cannot be read: {0}")]
    Unreadable(String),
}

type Checked = Result<(), PageError>;

/// Checks a whole description.
pub fn check(page: &Page) -> Checked {
    if page.format != FORMAT {
        return Err(PageError::Format(page.format));
    }
    required("title", &page.title, MAX_TITLE)?;
    required("author", &page.author, MAX_AUTHOR)?;
    text("summary", &page.summary, MAX_SUMMARY)?;
    required("app version", &page.app_version, 64)?;
    paragraphs("notes", &page.notes)?;
    if let Some(from) = &page.based_on {
        required("based on, title", &from.title, MAX_TITLE)?;
        required("based on, author", &from.author, MAX_AUTHOR)?;
        if !valid_slug(&from.slug) {
            return invalid("based on, address", "it is not a page address");
        }
    }
    files(page)?;
    many("sheets", page.sheets.len(), MAX_SHEETS)?;
    let mut above = None;
    let mut copies = 0;
    for (i, sheet) in page.sheets.iter().enumerate() {
        let at = format!("sheet {}", i + 1);
        required(&at, &sheet.name, MAX_NAME)?;
        if u16::from(sheet.depth) > above.map_or(0, |depth: u8| u16::from(depth) + 1) {
            return invalid(&at, "the sheet above it is missing");
        }
        above = Some(sheet.depth);
        some(&at, sheet.copies.len())?;
        copies += sheet.copies.len();
        many("sheets, copies", copies, MAX_COPIES)?;
        for copy in &sheet.copies {
            required(&at, &copy.name, MAX_NAME)?;
            text(&at, &copy.path, MAX_NAME)?;
            many(&at, copy.nets.len(), MAX_LIST)?;
            for name in copy.nets.iter().flat_map(|(own, full)| [own, full]) {
                required(&at, name, MAX_NAME)?;
            }
        }
        file(page, &at, sheet.drawing, FileKind::Json)?;
    }
    many("texts", page.texts.len(), MAX_LIST)?;
    for (i, entry) in page.texts.iter().enumerate() {
        let at = format!("text {}", i + 1);
        required(&at, &entry.name, MAX_NAME)?;
        text(&at, &entry.about, MAX_PARAGRAPH)?;
        if let Some(index) = entry.file
            && file(page, &at, index, FileKind::Text)?.size > MAX_TEXT_BYTES
        {
            return invalid(&at, "it is too long to show");
        }
    }
    if let Some(index) = page.project {
        file(page, "project", index, FileKind::Project)?;
    }
    if let Some(index) = page.card {
        file(page, "picture for links", index, FileKind::Png)?;
    }
    many("results", page.results.len(), MAX_RESULTS)?;
    let mut figures = 0;
    for (i, set) in page.results.iter().enumerate() {
        figures += set.figures.len();
        many("figures", figures, MAX_FIGURES)?;
        result(page, &format!("result {}", i + 1), set)?;
    }
    if let Some(sheet) = page.opens.sheet {
        inside("first sheet", sheet, page.sheets.len())?;
    }
    if let Some(first) = page.opens.figure {
        inside("first figure", first.result, page.results.len())?;
        let set = &page.results[first.result as usize];
        inside("first figure", first.figure, set.figures.len())?;
    }
    Ok(())
}

/// Whether this can be the part of an address after `/c/`: twelve letters and
/// digits, without the ones that are easily taken for another.
pub fn valid_slug(slug: &str) -> bool {
    slug.len() == 12 && slug.bytes().all(|b| SLUG_LETTERS.contains(&b))
}

/// The letters of an address. The server picks from the same ones.
pub const SLUG_LETTERS: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";

fn files(page: &Page) -> Checked {
    many("parts", page.parts.len(), MAX_PARTS)?;
    many("files", page.store.len(), MAX_FILES)?;
    let mut size = 0;
    for part in &page.parts {
        if part.size == 0 || part.size > MAX_PART_BYTES {
            return Err(PageError::FileTooLarge {
                size: part.size.into(),
            });
        }
        if part.sha256.len() != 64
            || !part
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return invalid("part", "its digest is not a digest");
        }
        size += u64::from(part.size);
    }
    if size > MAX_PAGE_BYTES {
        return Err(PageError::PageTooLarge { size });
    }
    // The files follow each other, so a part holds nothing that is not named.
    let mut part = 0;
    let mut end = 0;
    for stored in &page.store {
        if stored.part != part {
            if page.parts.get(usize::from(part)).map(|p| p.size) != Some(end) {
                return invalid("part", "it holds something that is not named");
            }
            part += 1;
            end = 0;
        }
        if stored.part != part || stored.at != end || stored.length == 0 {
            return invalid("file", "it is not where it should be");
        }
        end = match end.checked_add(stored.length) {
            Some(end) => end,
            None => return invalid("file", "it is outside its part"),
        };
        if !stored.gzip && stored.size != stored.length {
            return invalid("file", "its two sizes differ");
        }
        if stored.gzip && matches!(stored.kind, FileKind::Numbers | FileKind::Png) {
            return invalid("file", "it must not be packed");
        }
    }
    let used = usize::from(part) + usize::from(!page.store.is_empty());
    if used != page.parts.len() || (used > 0 && page.parts[used - 1].size != end) {
        return invalid("part", "it holds something that is not named");
    }
    Ok(())
}

fn result(page: &Page, at: &str, set: &ResultSet) -> Checked {
    required(at, &set.name, MAX_NAME)?;
    text(at, &set.about, MAX_PARAGRAPH)?;
    paragraphs(at, &set.note)?;
    if !set.note.is_empty() {
        inside(at, set.note_figure, set.figures.len())?;
    }
    many(at, set.values.len(), MAX_LIST)?;
    for value in &set.values {
        required(at, &value.name, MAX_NAME)?;
        for entry in [&value.value, &value.limit, &value.why] {
            text(at, entry, MAX_PARAGRAPH)?;
        }
        if !set.figures.is_empty() {
            inside(at, value.figure, set.figures.len())?;
        }
    }
    for (i, figure) in set.figures.iter().enumerate() {
        let at = format!("{at}, figure {}", i + 1);
        required(&at, &figure.name, MAX_NAME)?;
        many(&at, figure.picture.len(), 64)?;
        for line in &figure.picture {
            many(&at, line.points.len(), 512)?;
        }
        lists(&at, &figure.lists)?;
        on_circuit(page, &at, &figure.on_circuit)?;
        match &figure.content {
            Content::Strips(content) => strips(page, &at, content, set.values.len())?,
            Content::Plane(content) => plane(page, &at, content, set.values.len())?,
            Content::Roots(content) => roots(&at, content)?,
            Content::Table(content) => table(page, &at, content)?,
            Content::Circuit {} => {}
        }
    }
    Ok(())
}

fn lists(at: &str, lists: &[InfoList]) -> Checked {
    many(at, lists.iter().map(|list| list.rows.len()).sum(), MAX_LIST)?;
    many(at, lists.len(), MAX_LIST)?;
    for list in lists {
        text(at, &list.name, MAX_NAME)?;
        text(at, &list.about, MAX_PARAGRAPH)?;
        for row in &list.rows {
            for entry in [&row.name, &row.value, &row.part, &row.net] {
                text(at, entry, MAX_NAME)?;
            }
            text(at, &row.about, MAX_PARAGRAPH)?;
        }
    }
    Ok(())
}

fn on_circuit(page: &Page, at: &str, shown: &OnCircuit) -> Checked {
    many(at, shown.notes.len(), MAX_LIST)?;
    many(at, shown.nets.len(), MAX_LIST)?;
    many(at, shown.lit_parts.len() + shown.lit_nets.len(), MAX_LIST)?;
    for note in &shown.notes {
        inside(at, note.sheet, page.sheets.len())?;
        text(at, &note.path, MAX_NAME)?;
        required(at, &note.text, MAX_NAME)?;
    }
    let names = shown.nets.iter().flat_map(|(net, value)| [net, value]);
    for name in names.chain(&shown.lit_parts).chain(&shown.lit_nets) {
        required(at, name, MAX_NAME)?;
    }
    Ok(())
}

fn strips(page: &Page, at: &str, content: &Strips, values: usize) -> Checked {
    axis(at, &content.x)?;
    some(at, content.strips.len())?;
    many(at, content.strips.len(), MAX_COLUMNS)?;
    all_data(page, at, &content.data)?;
    network(at, content.network.as_ref(), &content.data)?;
    if let Some(cursors) = content.cursors {
        finite(at, &cursors)?;
    }
    for strip in &content.strips {
        axis(at, &strip.y)?;
        if !(strip.height.is_finite() && strip.height > 0.0 && strip.height <= 100.0) {
            return invalid(at, "a height is not a height");
        }
        many(at, strip.traces.len(), MAX_LIST)?;
        for trace in &strip.traces {
            text(at, &trace.name, MAX_NAME)?;
            text(at, &trace.net, MAX_NAME)?;
            many(at, trace.dash.len(), 16)?;
            some(at, trace.runs.len())?;
            many(at, trace.runs.len(), MAX_LIST)?;
            for run in &trace.runs {
                text(at, &run.name, MAX_NAME)?;
                column(at, &content.data, run.data, run.y)?;
            }
        }
        many(at, strip.lanes.len(), MAX_LIST)?;
        for lane in &strip.lanes {
            required(at, &lane.name, MAX_NAME)?;
            text(at, &lane.net, MAX_NAME)?;
            if lane.bits == 0 || lane.bits > 65_536 {
                return invalid(at, "a signal has no valid number of bits");
            }
            file(page, at, lane.events, FileKind::Json)?;
        }
        if let Some(bars) = &strip.bars {
            many(at, bars.bars.len(), MAX_LIST)?;
            many(at, bars.limits.len(), 64)?;
            finite(at, bars.bars.iter().flatten().chain(&bars.limits))?;
        }
        many(at, strip.levels.len(), MAX_COLUMNS)?;
        for level in &strip.levels {
            finite(at, [&level.at])?;
            text(at, &level.text, MAX_NAME)?;
        }
        marks(at, &strip.marks, values)?;
    }
    Ok(())
}

fn plane(page: &Page, at: &str, content: &Plane, values: usize) -> Checked {
    axis(at, &content.x)?;
    axis(at, &content.y)?;
    text(at, &content.about, MAX_NAME)?;
    if content
        .reference
        .is_some_and(|ohms| !(ohms.is_finite() && ohms > 0.0))
    {
        return invalid(at, "a reference impedance is not an impedance");
    }
    all_data(page, at, &content.data)?;
    network(at, content.network.as_ref(), &content.data)?;
    many(at, content.curves.len(), MAX_LIST)?;
    for curve in &content.curves {
        text(at, &curve.name, MAX_NAME)?;
        text(at, &curve.net, MAX_NAME)?;
        if !(0.0..=1.0).contains(&curve.opacity) {
            return invalid(at, "an opacity is outside 0 to 1");
        }
        column(at, &content.data, curve.data, curve.x)?;
        column(at, &content.data, curve.data, curve.y)?;
        if let Some(point) = &curve.point {
            axis(at, point)?;
        }
    }
    many(at, content.boxes.len(), MAX_COLUMNS)?;
    for entry in &content.boxes {
        text(at, &entry.name, MAX_NAME)?;
        many(at, entry.outside.len(), MAX_LIST)?;
        finite(at, entry.at.iter().chain(&entry.outside))?;
        if entry.at.windows(2).any(|pair| pair[0] > pair[1]) {
            return invalid(at, "the values of a box are not in order");
        }
    }
    many(at, content.masks.len(), MAX_COLUMNS)?;
    for mask in &content.masks {
        many(at, mask.len(), MAX_LIST)?;
        finite(at, mask.iter().flatten())?;
    }
    marks(at, &content.marks, values)
}

fn roots(at: &str, content: &Roots) -> Checked {
    text(at, &content.unit, 40)?;
    many(at, content.groups.len(), 64)?;
    for group in &content.groups {
        required(at, &group.name, MAX_NAME)?;
        required(at, &group.one, MAX_NAME)?;
        many(at, group.at.len(), MAX_LIST)?;
        finite(at, group.at.iter().flatten())?;
    }
    Ok(())
}

fn table(page: &Page, at: &str, content: &Table) -> Checked {
    some(at, content.columns.len())?;
    many(at, content.columns.len(), MAX_COLUMNS)?;
    for heading in &content.columns {
        text(at, &heading.name, MAX_NAME)?;
        text(at, &heading.unit, 40)?;
        if heading.bars && !heading.numbers {
            return invalid(at, "a column of words cannot have bars");
        }
    }
    if content
        .columns
        .iter()
        .filter(|heading| heading.bars)
        .count()
        > 1
    {
        return invalid(at, "more than one column has bars");
    }
    if let Some(sort) = content.sort {
        inside(at, sort, content.columns.len())?;
    }
    match &content.rows {
        Rows::Here(rows) => {
            many(at, rows.len(), 10_000)?;
            for row in rows {
                text(at, &row.part, MAX_NAME)?;
                if row.cells.len() != content.columns.len() {
                    return invalid(at, "a row has too few or too many cells");
                }
                for cell in &row.cells {
                    if let Cell::Text(words) | Cell::Sorted(words, _) | Cell::WithUnit(_, words) =
                        cell
                    {
                        text(at, words, MAX_NAME)?;
                    }
                }
            }
        }
        Rows::File(index) => {
            file(page, at, *index, FileKind::Json)?;
        }
        Rows::Samples { data, columns } => {
            all_data(page, at, std::slice::from_ref(data))?;
            if columns.len() + 1 != content.columns.len() {
                return invalid(at, "it has too few or too many columns");
            }
            for index in columns {
                inside(at, *index, data.columns.len())?;
            }
        }
    }
    Ok(())
}

fn all_data(page: &Page, at: &str, data: &[Data]) -> Checked {
    many(at, data.len(), MAX_LIST)?;
    for data in data {
        many(at, data.columns.len(), MAX_LIST)?;
        blocks(page, at, &data.x, data.length)?;
        for column in &data.columns {
            blocks(page, at, column, data.length)?;
        }
        if data.order == Order::Free && !data.levels.is_empty() {
            return invalid(at, "a curve without a direction has coarser copies");
        }
        many(at, data.levels.len(), 16)?;
        let mut finer = 1;
        for level in &data.levels {
            if level.every <= finer || level.columns.len() != data.columns.len() {
                return invalid(at, "its coarser copies do not match it");
            }
            finer = level.every;
            let length = data.length.div_ceil(level.every);
            blocks(page, at, &level.x, length)?;
            for column in &level.columns {
                blocks(page, at, column, length)?;
            }
        }
    }
    Ok(())
}

fn blocks(page: &Page, at: &str, blocks: &[Block], length: u32) -> Checked {
    if blocks.len() != length.div_ceil(BLOCK) as usize {
        return invalid(at, "it has too few or too many numbers");
    }
    for (i, block) in (0u32..).zip(blocks) {
        // Both an f64 and a pair of f32 take eight bytes.
        let bytes = u64::from((length - i * BLOCK).min(BLOCK)) * 8;
        let size = file(page, at, block.file, FileKind::Numbers)?.size;
        if !block.at.is_multiple_of(8) || u64::from(block.at) + bytes > u64::from(size) {
            return invalid(at, "its numbers are outside their file");
        }
    }
    Ok(())
}

fn column(at: &str, data: &[Data], set: u32, column: u32) -> Checked {
    inside(at, set, data.len())?;
    inside(at, column, data[set as usize].columns.len())
}

fn network(at: &str, network: Option<&Network>, data: &[Data]) -> Checked {
    let Some(network) = network else {
        return Ok(());
    };
    many(at, network.parameters.len(), MAX_LIST)?;
    for parameter in &network.parameters {
        required(at, &parameter.name, MAX_NAME)?;
        column(at, data, network.data, parameter.real)?;
        column(at, data, network.data, parameter.imaginary)?;
    }
    Ok(())
}

fn marks(at: &str, marks: &[Mark], values: usize) -> Checked {
    many(at, marks.len(), MAX_COLUMNS)?;
    for mark in marks {
        finite(at, &mark.at)?;
        text(at, &mark.text, MAX_NAME)?;
        if let Some(value) = mark.value {
            inside(at, value, values)?;
        }
    }
    Ok(())
}

fn axis(at: &str, axis: &Axis) -> Checked {
    text(at, &axis.name, MAX_NAME)?;
    text(at, &axis.unit, 40)?;
    if let Some(range) = axis.range {
        finite(at, &range)?;
        if range[0] >= range[1] || (axis.log && range[0] <= 0.0) {
            return invalid(at, "a range is not a range");
        }
    }
    Ok(())
}

fn file<'a>(
    page: &'a Page,
    at: &str,
    index: FileRef,
    kind: FileKind,
) -> Result<&'a StoredFile, PageError> {
    match page.store.get(index as usize) {
        Some(stored) if stored.kind == kind => Ok(stored),
        _ => Err(PageError::Missing { at: at.into() }),
    }
}

fn paragraphs(at: &str, texts: &[String]) -> Checked {
    many(at, texts.len(), MAX_PARAGRAPHS)?;
    texts
        .iter()
        .try_for_each(|entry| required(at, entry, MAX_PARAGRAPH))
}

fn required(at: &str, value: &str, limit: usize) -> Checked {
    if value.trim().is_empty() {
        return Err(PageError::Empty { at: at.into() });
    }
    text(at, value, limit)
}

fn text(at: &str, value: &str, limit: usize) -> Checked {
    // A character takes at least one byte, so most texts need no counting.
    if value.len() > limit && value.chars().count() > limit {
        return Err(PageError::TextTooLong {
            at: at.into(),
            limit,
        });
    }
    if value.chars().any(|c| c.is_control() && c != '\n') {
        return invalid(at, "it holds a control character");
    }
    Ok(())
}

fn many(at: &str, count: usize, limit: usize) -> Checked {
    if count > limit {
        return Err(PageError::TooMany {
            at: at.into(),
            limit,
        });
    }
    Ok(())
}

fn some(at: &str, count: usize) -> Checked {
    if count == 0 {
        return Err(PageError::Empty { at: at.into() });
    }
    Ok(())
}

fn inside(at: &str, index: u32, count: usize) -> Checked {
    if index as usize >= count {
        return Err(PageError::Missing { at: at.into() });
    }
    Ok(())
}

fn finite<'a>(at: &str, values: impl IntoIterator<Item = &'a f64>) -> Checked {
    if values.into_iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        invalid(at, "a number is not finite")
    }
}

fn invalid(at: &str, why: &'static str) -> Checked {
    Err(PageError::Invalid { at: at.into(), why })
}
