//! Durable schematic documentation objects, and SPICE directive notes.
//!
//! Design notes live outside electrical components and the conductor
//! collections, so no note ever changes connectivity. Every kind but one is
//! documentation and never reaches generated SPICE: a SPICE directive note
//! holds cards (`.param`, `.model`, `.ic`, ...) that join every deck
//! generated for the design it is drawn in.

use serde::{Deserialize, Serialize};

use super::label_layout::{
    IMPORTED_TEXT_WORLD, LINE_BOX_EM, LayoutPoint, LayoutRect, PlacedText, TextEdge, text_box,
};

use rspice_design_model::Point;
use rspice_design_model::design_management::{
    SheetTextVariable, SheetTextVariables, expand_text_variables, text_variable_names,
};
pub use rspice_design_model::symbol_geometry::SymbolTextAlign;
use std::borrow::Cow;

/// Maximum authored note source retained in a schematic document.
pub const MAX_DESIGN_NOTE_TEXT_LEN: usize = 4096;

/// A note's type size at the standard size, in world units. Every surface
/// letters a note at these measures times the note's scale.
pub const DESIGN_NOTE_FONT_WORLD: f32 = 12.0;
/// The distance from one line of a note to the next at the standard size.
pub const DESIGN_NOTE_LINE_ADVANCE_WORLD: f32 = 15.0;
/// One glyph's advance at the standard size: Plex Mono's 0.6 em.
pub const DESIGN_NOTE_GLYPH_WIDTH_WORLD: f32 = 7.2;
/// The top-left corner of a note's first line, from its anchor. It does not
/// scale, so the anchor mark keeps one distance from any note's text.
pub const DESIGN_NOTE_TEXT_OFFSET_WORLD: (f32, f32) = (6.0, 3.0);
/// The sizes a note may be lettered at, in percent of the standard size.
pub const DESIGN_NOTE_TEXT_SIZE_PERCENT: std::ops::RangeInclusive<u16> = 25..=800;
const STANDARD_TEXT_SIZE_PERCENT: u16 = 100;

fn standard_text_size() -> u16 {
    STANDARD_TEXT_SIZE_PERCENT
}

fn is_standard_text_size(percent: &u16) -> bool {
    *percent == STANDARD_TEXT_SIZE_PERCENT
}

fn is_left(align: &SymbolTextAlign) -> bool {
    *align == SymbolTextAlign::Left
}

/// The sizes a note is offered at, in percent of the standard size: smaller
/// print for a side remark, larger for a heading on the sheet.
pub const DESIGN_NOTE_SIZE_CHOICES: [u16; 8] = [50, 75, 100, 125, 150, 200, 300, 400];

/// A note size as the reader is shown it.
pub fn design_note_size_label(percent: u16) -> String {
    format!("{percent}%")
}

/// What a note is: documentation of three kinds, or SPICE directives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignNoteKind {
    #[default]
    PlainText,
    /// SPICE cards that join the netlist of the design the note is drawn in,
    /// line for line, as KiCad's and ADS's directive text on the sheet does.
    SpiceDirective,
    PropertyDisplay,
    RequirementLink,
}

impl DesignNoteKind {
    pub const ALL: [Self; 4] = [
        Self::PlainText,
        Self::SpiceDirective,
        Self::PropertyDisplay,
        Self::RequirementLink,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::PlainText => "Plain text",
            Self::SpiceDirective => "SPICE directive",
            Self::PropertyDisplay => "Property display",
            Self::RequirementLink => "Requirement link",
        }
    }
}

/// Non-electrical drawing layer used by design notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignNoteLayer {
    #[default]
    DrawingAnnotation,
}

impl DesignNoteLayer {
    pub const fn label(self) -> &'static str {
        match self {
            Self::DrawingAnnotation => "drawing / annotation",
        }
    }
}

/// Activation target carried by a requirement-link note. Web links are
/// deliberately restricted to HTTP(S); every other accepted value is an
/// internal project specification reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementTarget<'a> {
    ExternalUri(&'a str),
    ProjectSpecification(&'a str),
}

/// The distance from one line of a lettered note to the next at the standard
/// size, as LTspice spaces its lines.
const LETTERED_NOTE_LINE_ADVANCE_WORLD: f32 = 17.5;

/// The distance from one line of a note lettered at `size_percent` to the
/// next, in world units.
#[must_use]
pub fn lettered_note_line_advance(size_percent: u16) -> f32 {
    LETTERED_NOTE_LINE_ADVANCE_WORLD * f32::from(size_percent) / 100.0
}

/// How a note brought from another tool's drawing is lettered: in RSpice's
/// proportional face at the source's size, every line justified about the
/// note's point as the source justified it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteLettering {
    /// Which edge of each line stands on the point, along the line.
    pub along: TextEdge,
    /// Which edge of the lines together stands on the point, across them.
    pub across: TextEdge,
    /// Lines centred across stand on the point by the first, the rest
    /// running on past it, rather than by the middle of them all.
    pub by_first_line: bool,
    /// The lines read upward, each to the right of the one before.
    pub upward: bool,
}

/// A durable authored documentation object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignNote {
    pub id: u64,
    pub pos: Point,
    pub kind: DesignNoteKind,
    pub text: String,
    pub layer: DesignNoteLayer,
    /// The note's lettering in percent of the standard size. A comment
    /// imported from another tool keeps the size its drawing gave it.
    #[serde(
        default = "standard_text_size",
        skip_serializing_if = "is_standard_text_size"
    )]
    pub text_size_percent: u16,
    /// The note draws no anchor mark: lettering brought in from a drawing
    /// that marks none reads as it did there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anchor_mark_hidden: bool,
    /// Set when the note came from another tool's drawing and letters as it
    /// did there; `pos` is then the point the drawing stood it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lettering: Option<NoteLettering>,
    /// Which edge of each line stands on the note's point: the lines read on
    /// from it, are centred on it, or end at it. A note lettered as a drawing
    /// lettered it keeps its alignment in `lettering`.
    #[serde(default, skip_serializing_if = "is_left")]
    pub align: SymbolTextAlign,
}

impl DesignNote {
    pub fn new(
        id: u64,
        pos: Point,
        kind: DesignNoteKind,
        text: impl Into<String>,
    ) -> Result<Self, DesignNoteError> {
        let text = normalize_design_note_text(&text.into())?;
        validate_kind_text(kind, &text)?;
        Ok(Self {
            id,
            pos,
            kind,
            text,
            layer: DesignNoteLayer::DrawingAnnotation,
            text_size_percent: STANDARD_TEXT_SIZE_PERCENT,
            anchor_mark_hidden: false,
            lettering: None,
            align: SymbolTextAlign::Left,
        })
    }

    /// Which edge of each line stands on the note's point.
    pub fn alignment(&self) -> SymbolTextAlign {
        match self.lettering.map(|lettering| lettering.along) {
            None => self.align,
            Some(TextEdge::Start) => SymbolTextAlign::Left,
            Some(TextEdge::Center) => SymbolTextAlign::Center,
            Some(TextEdge::End) => SymbolTextAlign::Right,
        }
    }

    /// The same note with each line aligned `align` on its point.
    #[must_use]
    pub fn with_alignment(mut self, align: SymbolTextAlign) -> Self {
        if let Some(lettering) = self.lettering.as_mut() {
            lettering.along = match align {
                SymbolTextAlign::Left => TextEdge::Start,
                SymbolTextAlign::Center => TextEdge::Center,
                SymbolTextAlign::Right => TextEdge::End,
            };
        } else {
            self.align = align;
        }
        self
    }

    /// Where a line `width` world units long starts, from the note's point
    /// along x: past the anchor mark, centred on the point, or ending short
    /// of the mark.
    pub fn line_start_world(&self, width: f32) -> f32 {
        match self.align {
            SymbolTextAlign::Left => DESIGN_NOTE_TEXT_OFFSET_WORLD.0,
            SymbolTextAlign::Center => -width * 0.5,
            SymbolTextAlign::Right => -DESIGN_NOTE_TEXT_OFFSET_WORLD.0 - width,
        }
    }

    /// The same note lettered as a drawing lettered it.
    pub fn with_lettering(mut self, lettering: NoteLettering) -> Self {
        self.lettering = Some(lettering);
        self
    }

    /// A lettered note's type size, in world units.
    pub fn lettered_size_world(&self) -> f32 {
        f32::from(IMPORTED_TEXT_WORLD) * self.text_scale()
    }

    /// Each line of a lettered note reading `rendered_text`, where it stands
    /// in world units.
    pub fn lettered_lines<'a>(
        &self,
        lettering: NoteLettering,
        rendered_text: &'a str,
    ) -> Vec<(PlacedText, &'a str)> {
        let lines = rendered_text.split('\n').collect::<Vec<_>>();
        let advance = lettered_note_line_advance(self.text_size_percent);
        let reach = self.lettered_size_world() * LINE_BOX_EM * 0.5;
        let beyond_first = (lines.len() - 1) as f32 * advance;
        // The middle of the first line, from the point, across the lines.
        let first = match lettering.across {
            TextEdge::Start => reach,
            TextEdge::Center if lettering.by_first_line => 0.0,
            TextEdge::Center => -beyond_first * 0.5,
            TextEdge::End => -reach - beyond_first,
        };
        let (x, y) = (self.pos.x as f32, self.pos.y as f32);
        lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let across = first + index as f32 * advance;
                let anchor = if lettering.upward {
                    LayoutPoint::new(x + across, y)
                } else {
                    LayoutPoint::new(x, y + across)
                };
                let placed = PlacedText {
                    anchor,
                    horizontal: lettering.along,
                    vertical: TextEdge::Center,
                    upward: lettering.upward,
                };
                (placed, line)
            })
            .collect()
    }

    /// The box the lines of a lettered note take, in world units.
    pub fn lettered_box(&self, lettering: NoteLettering, rendered_text: &str) -> LayoutRect {
        let size = self.lettered_size_world();
        self.lettered_lines(lettering, rendered_text)
            .into_iter()
            .map(|(placed, line)| text_box(placed, line, size))
            .reduce(|all, line| LayoutRect {
                min: LayoutPoint::new(all.min.x.min(line.min.x), all.min.y.min(line.min.y)),
                max: LayoutPoint::new(all.max.x.max(line.max.x), all.max.y.max(line.max.y)),
            })
            .unwrap_or(LayoutRect {
                min: LayoutPoint::new(self.pos.x as f32, self.pos.y as f32),
                max: LayoutPoint::new(self.pos.x as f32, self.pos.y as f32),
            })
    }

    /// The same note without its anchor mark, or with it.
    pub fn with_anchor_mark_hidden(mut self, hidden: bool) -> Self {
        self.anchor_mark_hidden = hidden;
        self
    }

    /// The same note lettered at `percent` of the standard size, held to
    /// the sizes a note may take.
    pub fn with_text_size_percent(mut self, percent: u16) -> Self {
        self.text_size_percent = percent.clamp(
            *DESIGN_NOTE_TEXT_SIZE_PERCENT.start(),
            *DESIGN_NOTE_TEXT_SIZE_PERCENT.end(),
        );
        self
    }

    /// Whether the note is lettered at the standard size.
    pub fn has_standard_text_size(&self) -> bool {
        is_standard_text_size(&self.text_size_percent)
    }

    /// What a surface multiplies the standard lettering by.
    pub fn text_scale(&self) -> f32 {
        f32::from(self.text_size_percent.clamp(
            *DESIGN_NOTE_TEXT_SIZE_PERCENT.start(),
            *DESIGN_NOTE_TEXT_SIZE_PERCENT.end(),
        )) / f32::from(STANDARD_TEXT_SIZE_PERCENT)
    }

    /// The width and height of the box `rendered_text` stands in, in world
    /// units, from the top-left corner of its first line.
    pub fn text_extent_world(&self, rendered_text: &str) -> (f32, f32) {
        let (lines, longest) = rendered_text
            .split('\n')
            .fold((0_usize, 0_usize), |(lines, longest), line| {
                (lines + 1, longest.max(line.chars().count()))
            });
        let scale = self.text_scale();
        (
            longest.max(1) as f32 * DESIGN_NOTE_GLYPH_WIDTH_WORLD * scale,
            lines.max(1) as f32 * DESIGN_NOTE_LINE_ADVANCE_WORLD * scale,
        )
    }

    pub fn validate(&self) -> Result<(), DesignNoteError> {
        let normalized = normalize_design_note_text(&self.text)?;
        if normalized != self.text {
            return Err(DesignNoteError::NonCanonicalText);
        }
        validate_kind_text(self.kind, &self.text)
    }

    /// Apply a validated property edit while preserving stable identity.
    pub fn update(
        &mut self,
        kind: DesignNoteKind,
        text: impl Into<String>,
    ) -> Result<(), DesignNoteError> {
        let text = normalize_design_note_text(&text.into())?;
        validate_kind_text(kind, &text)?;
        self.kind = kind;
        self.text = text;
        self.validate()
    }

    pub fn translate(&mut self, delta: Point) {
        self.pos.x = self.pos.x.saturating_add(delta.x);
        self.pos.y = self.pos.y.saturating_add(delta.y);
    }

    pub fn requirement_target(&self) -> Option<RequirementTarget<'_>> {
        (self.kind == DesignNoteKind::RequirementLink)
            .then(|| requirement_target(&self.text))
            .flatten()
    }
}

/// One value a Property display note letters: one of its sheet's, or a count
/// of what the schematic holds. The note writes it as `${NAME}`; the note's
/// form picks it from a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignNoteField {
    Sheet(SheetTextVariable),
    PartCount,
    ConductorCount,
}

impl DesignNoteField {
    /// Every field, in the order the form lists them.
    pub fn all() -> impl Iterator<Item = Self> {
        SheetTextVariable::ALL
            .into_iter()
            .map(Self::Sheet)
            .chain([Self::PartCount, Self::ConductorCount])
    }

    /// The name the note writes the field by, inside `${` and `}`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sheet(variable) => variable.name(),
            Self::PartCount => "PART_COUNT",
            Self::ConductorCount => "CONDUCTOR_COUNT",
        }
    }

    /// What the form's list calls the field.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sheet(variable) => variable.label(),
            Self::PartCount => "Part count",
            Self::ConductorCount => "Conductor count",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::all().find(|field| field.name() == name)
    }

    /// The field as the note's text writes it.
    pub fn token(self) -> String {
        format!("${{{}}}", self.name())
    }
}

/// The first field a Property display note's `text` names.
pub fn named_property_field(text: &str) -> Option<DesignNoteField> {
    text_variable_names(text)
        .ok()?
        .into_iter()
        .find_map(DesignNoteField::from_name)
}

/// `text` naming `field`, as the form's Field list picks it: in place of the
/// first field the text names, keeping the words around it, or after the
/// text when it names none.
pub fn name_property_field(text: &str, field: DesignNoteField) -> String {
    if let Some(current) = named_property_field(text) {
        return text.replacen(&current.token(), &field.token(), 1);
    }
    let separator = if text.is_empty() || text.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    format!("{text}{separator}{}", field.token())
}

/// What a Property display note's fields read: its sheet's values and the
/// schematic's counts. Only these named, read-only values are lettered;
/// nothing a note says is evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignNoteRenderContext<'a> {
    pub variables: &'a SheetTextVariables,
    pub component_count: usize,
    pub conductor_count: usize,
}

impl<'a> DesignNoteRenderContext<'a> {
    pub fn for_document(
        document: &super::document::SchematicDocument,
        variables: &'a SheetTextVariables,
    ) -> Self {
        Self {
            variables,
            component_count: document.components.len(),
            conductor_count: document.wires.len() + document.buses.len(),
        }
    }
}

impl DesignNote {
    pub fn rendered_text(&self, context: &DesignNoteRenderContext<'_>) -> String {
        match self.kind {
            DesignNoteKind::PlainText | DesignNoteKind::SpiceDirective => self.text.clone(),
            DesignNoteKind::RequirementLink => format!("REQ · {}", self.text),
            DesignNoteKind::PropertyDisplay => render_property_template(&self.text, context),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesignNoteError {
    EmptyText,
    TextTooLong,
    InvalidControlCharacter,
    NonCanonicalText,
    NoProperty,
    UnknownProperty(String),
    UnterminatedProperty,
    InvalidRequirementReference,
    InvalidLayer,
    ReadOnly,
    StaleDocument,
    /// A line of a SPICE directive note the netlist cannot take.
    RefusedDirective(super::spice_directive::RefusedDirectiveLine),
}

impl std::fmt::Display for DesignNoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyText => formatter.write_str("Text is required."),
            Self::TextTooLong => write!(
                formatter,
                "Text must be {MAX_DESIGN_NOTE_TEXT_LEN} characters or fewer."
            ),
            Self::InvalidControlCharacter => {
                formatter.write_str("Text contains an unsupported control character.")
            }
            Self::NonCanonicalText => {
                formatter.write_str("Text has uncommitted leading or trailing whitespace.")
            }
            Self::NoProperty => formatter.write_str("Pick a field for the note to show."),
            Self::UnknownProperty(name) => write!(
                formatter,
                "No field is called \"{name}\". Pick one from the Field list."
            ),
            Self::UnterminatedProperty => {
                formatter.write_str("A field name is not closed: end it with }.")
            }
            Self::InvalidRequirementReference => formatter.write_str(
                "Requirement links must be a stable identifier or URI without whitespace.",
            ),
            Self::InvalidLayer => {
                formatter.write_str("Design notes must remain on drawing / annotation.")
            }
            Self::ReadOnly => formatter.write_str("The active schematic is read-only."),
            Self::StaleDocument => formatter
                .write_str("The schematic changed after the design-note contract was prepared."),
            Self::RefusedDirective(refused) => write!(formatter, "{refused}."),
        }
    }
}

impl std::error::Error for DesignNoteError {}

/// Normalize bounded authored text before preparing a note or a placement.
pub fn normalize_design_note_text(source: &str) -> Result<String, DesignNoteError> {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = normalized.trim().to_owned();
    if normalized.is_empty() {
        return Err(DesignNoteError::EmptyText);
    }
    if normalized.chars().count() > MAX_DESIGN_NOTE_TEXT_LEN {
        return Err(DesignNoteError::TextTooLong);
    }
    if normalized
        .chars()
        .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        return Err(DesignNoteError::InvalidControlCharacter);
    }
    Ok(normalized)
}

/// Validate the authored text against its note semantics.
pub fn validate_kind_text(kind: DesignNoteKind, text: &str) -> Result<(), DesignNoteError> {
    match kind {
        DesignNoteKind::PropertyDisplay => validate_property_template(text),
        DesignNoteKind::RequirementLink => {
            if requirement_target(text).is_some() {
                Ok(())
            } else {
                Err(DesignNoteError::InvalidRequirementReference)
            }
        }
        DesignNoteKind::SpiceDirective => {
            match super::spice_directive::refused_directive_lines(text)
                .into_iter()
                .next()
            {
                Some(refused) => Err(DesignNoteError::RefusedDirective(refused)),
                None => Ok(()),
            }
        }
        DesignNoteKind::PlainText => Ok(()),
    }
}

fn requirement_target(source: &str) -> Option<RequirementTarget<'_>> {
    if source.starts_with("https://") || source.starts_with("http://") {
        let authority_and_path = source.split_once("://")?.1;
        let authority = authority_and_path
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        let valid = !authority.is_empty()
            && !authority.starts_with('.')
            && !authority.ends_with('.')
            && source
                .chars()
                .all(|character| !character.is_whitespace() && !character.is_control());
        return valid.then_some(RequirementTarget::ExternalUri(source));
    }
    let valid = source.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':' | '/' | '#')
    });
    valid.then_some(RequirementTarget::ProjectSpecification(source))
}

/// A Property display note names at least one field, and only fields.
fn validate_property_template(source: &str) -> Result<(), DesignNoteError> {
    let names = text_variable_names(source).map_err(|_| DesignNoteError::UnterminatedProperty)?;
    if names.is_empty() {
        return Err(DesignNoteError::NoProperty);
    }
    match names
        .into_iter()
        .find(|name| DesignNoteField::from_name(name).is_none())
    {
        Some(unknown) => Err(DesignNoteError::UnknownProperty(unknown.to_owned())),
        None => Ok(()),
    }
}

fn render_property_template(source: &str, context: &DesignNoteRenderContext<'_>) -> String {
    expand_text_variables(source, |name| match DesignNoteField::from_name(name)? {
        DesignNoteField::Sheet(variable) => context.variables.value(variable).map(Cow::Borrowed),
        DesignNoteField::PartCount => Some(Cow::Owned(context.component_count.to_string())),
        DesignNoteField::ConductorCount => Some(Cow::Owned(context.conductor_count.to_string())),
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_display_resolves_only_its_named_fields() {
        use rspice_design_model::design_management::{
            DrawingSheetTitleFieldId, SchematicSheetFormat,
        };
        let note = DesignNote::new(
            7,
            Point::origin(),
            DesignNoteKind::PropertyDisplay,
            "${TITLE} / ${PART_COUNT} parts",
        )
        .unwrap();
        let variables = SheetTextVariables::new(
            &SchematicSheetFormat::default(),
            &std::collections::BTreeMap::from([(
                DrawingSheetTitleFieldId::SheetTitle,
                "top".to_owned(),
            )]),
        );
        assert_eq!(
            note.rendered_text(&DesignNoteRenderContext {
                variables: &variables,
                component_count: 12,
                conductor_count: 8,
            }),
            "top / 12 parts"
        );
        assert!(matches!(
            DesignNote::new(
                8,
                Point::origin(),
                DesignNoteKind::PropertyDisplay,
                "${shell}"
            ),
            Err(DesignNoteError::UnknownProperty(_))
        ));
        assert_eq!(
            validate_kind_text(DesignNoteKind::PropertyDisplay, "Revision"),
            Err(DesignNoteError::NoProperty)
        );
    }

    /// The form's Field list writes the field into the text: after it when
    /// the text names none, in place of the field it names otherwise, keeping
    /// the words around it.
    #[test]
    fn picking_a_field_names_it_in_the_text() {
        let title = DesignNoteField::from_name("TITLE").unwrap();
        let revision = DesignNoteField::from_name("REVISION").unwrap();
        assert_eq!(name_property_field("", title), "${TITLE}");
        assert_eq!(name_property_field("Rev", revision), "Rev ${REVISION}");
        assert_eq!(
            name_property_field("Rev ${TITLE} issued", revision),
            "Rev ${REVISION} issued"
        );
        assert_eq!(named_property_field("Rev ${REVISION}"), Some(revision));
        assert_eq!(named_property_field("${NOPE}"), None);
    }

    #[test]
    fn requirement_links_reject_ambiguous_whitespace() {
        assert!(
            DesignNote::new(
                1,
                Point::origin(),
                DesignNoteKind::RequirementLink,
                "REQ-19"
            )
            .is_ok()
        );
        assert!(matches!(
            DesignNote::new(
                1,
                Point::origin(),
                DesignNoteKind::RequirementLink,
                "REQ 19"
            ),
            Err(DesignNoteError::InvalidRequirementReference)
        ));
    }

    #[test]
    fn requirement_targets_accept_project_ids_and_safe_http_uris() {
        let project = DesignNote::new(
            1,
            Point::origin(),
            DesignNoteKind::RequirementLink,
            "REQ-19",
        )
        .unwrap();
        assert_eq!(
            project.requirement_target(),
            Some(RequirementTarget::ProjectSpecification("REQ-19"))
        );
        let uri = DesignNote::new(
            2,
            Point::origin(),
            DesignNoteKind::RequirementLink,
            "https://tracker.example/item?id=19&from=schematic%20note",
        )
        .unwrap();
        assert!(matches!(
            uri.requirement_target(),
            Some(RequirementTarget::ExternalUri(_))
        ));
        assert!(
            DesignNote::new(
                3,
                Point::origin(),
                DesignNoteKind::RequirementLink,
                "javascript:alert(1)",
            )
            .is_err()
        );
    }
}
