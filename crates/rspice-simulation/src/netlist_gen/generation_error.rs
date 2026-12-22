//! Why a deck cannot be written, each reason with the drawn object it was
//! raised about.

use super::*;

/// A part as its schematic draws it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DrawnPart {
    /// The cell view whose schematic draws it, when the generator was told
    /// which one it is writing.
    pub cell_view: Option<CellViewRef>,
    pub component: u64,
    /// The name the schematic shows for it.
    pub name: String,
}

impl DrawnPart {
    pub(super) fn new(cell_view: Option<CellViewRef>, component: &Component) -> Self {
        Self {
            cell_view,
            component: component.id,
            name: component
                .port_spec()
                .map_or_else(|| component.spice_instance_name(), |port| port.name),
        }
    }
}

/// The drawn object an error is raised about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ErrorPlace {
    Part(DrawnPart),
    /// A line of a SPICE directive note.
    Directive(DirectiveNoteLine),
}

/// One reason a deck cannot be written. Reads as its whole message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationError {
    message: String,
    /// Where in `message` the cause begins, after the `.subckt` body it was
    /// met in: a place says which cell view draws the cause, so what names
    /// the place needs no other.
    cause_from: usize,
    place: Option<ErrorPlace>,
}

impl GenerationError {
    /// The same reason, raised about `place`.
    #[must_use]
    pub(super) fn at(mut self, place: ErrorPlace) -> Self {
        self.place = Some(place);
        self
    }

    /// The same reason, met while writing the body of the master `name`, a
    /// cell view of the design.
    #[must_use]
    pub(super) fn in_master(self, name: &str, cell_view: &CellViewRef) -> Self {
        let met_in = format!("in master {name} ({}): ", cell_view.display_path());
        Self {
            message: format!("{met_in}{}", self.message),
            cause_from: self.place.as_ref().map_or(0, |_| met_in.len()),
            place: self.place,
        }
    }

    /// The drawn object the reason was raised about, when it was raised about
    /// one.
    pub const fn place(&self) -> Option<&ErrorPlace> {
        self.place.as_ref()
    }

    /// What is wrong, for a reader who is shown its [`place`](Self::place):
    /// without the `.subckt` body it was met in.
    pub fn cause(&self) -> &str {
        &self.message[self.cause_from..]
    }
}

impl From<String> for GenerationError {
    fn from(message: String) -> Self {
        Self {
            message,
            cause_from: 0,
            place: None,
        }
    }
}

impl From<&NetlistDefect> for GenerationError {
    /// A defect's rendering, on the directive line of one that a line of a
    /// note raised.
    fn from(defect: &NetlistDefect) -> Self {
        let error = Self::from(defect.to_string());
        match defect {
            NetlistDefect::DirectiveLine { place, .. } => {
                error.at(ErrorPlace::Directive(place.clone()))
            }
            _ => error,
        }
    }
}

impl std::ops::Deref for GenerationError {
    type Target = str;

    fn deref(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for GenerationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl NetlistGenerator<'_> {
    /// Raise `message` as an error about `component`.
    pub(super) fn refuse(&mut self, component: &Component, message: impl Into<String>) {
        let place = ErrorPlace::Part(DrawnPart::new(self.cell_view.clone(), component));
        self.errors
            .push(GenerationError::from(message.into()).at(place));
    }

    /// Raise `message` as an error about the component `id` of the schematic
    /// being written.
    pub(super) fn refuse_by_id(&mut self, id: u64, message: String) {
        let schematic = self.schematic;
        match schematic.components.iter().find(|part| part.id == id) {
            Some(component) => self.refuse(component, message),
            None => self.errors.push(message.into()),
        }
    }

    /// Retain a typed defect and its rendering, raised about `part` when it
    /// is about one. The rendering is what most readers show; the typed half
    /// is what a repair action can be attached to.
    pub(super) fn record_defect(&mut self, part: Option<DrawnPart>, defect: NetlistDefect) {
        let error = GenerationError::from(&defect);
        self.errors.push(match part {
            Some(part) => error.at(ErrorPlace::Part(part)),
            None => error,
        });
        self.defects.push(defect);
    }
}
