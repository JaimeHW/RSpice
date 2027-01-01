//! Clipboard Support
//!
//! Copy/paste functionality for schematic elements.

use super::bus::{Bus, BusTap};
use super::component::Component;
use super::design_note::DesignNote;
use super::documentation_shape::DocumentationShape;
use super::net_label::NetLabel;
use super::probe::SchematicProbe;
use super::removed_parts::{removed_parts_in_a_copy, removed_placements_among};
use super::wire::Wire;
use crate::copied_text;
use rspice_design_model::Point;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// =============================================================================
// ClipboardData
// =============================================================================

/// Clipboard data for copy/paste operations
///
/// Stores copied components, wires, explicit junction intent, net labels,
/// buses, and bus taps with their relative positions.
/// When pasting, elements are offset from the paste location based on
/// the original selection's center.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClipboardData {
    /// Copied components (stored with original positions)
    pub components: Vec<Component>,

    /// Copied wires (stored with original positions)
    pub wires: Vec<Wire>,

    /// Junction-dot positions sitting on the copied wires (stored with
    /// original positions) — without them a pasted multi-way joint loses
    /// its explicit connection dots.
    #[serde(default)]
    pub junctions: Vec<Point>,

    /// Copied bus polylines.
    #[serde(default)]
    pub buses: Vec<Bus>,

    /// Copied taps whose source buses are included above.
    #[serde(default)]
    pub bus_taps: Vec<BusTap>,

    /// Copied net labels, retaining their source stable IDs until paste remaps
    /// them into the destination document namespace.
    #[serde(default)]
    pub net_labels: Vec<NetLabel>,

    /// Copied non-electrical design notes.
    #[serde(default)]
    pub design_notes: Vec<DesignNote>,

    /// Copied non-electrical presentation geometry.
    #[serde(default)]
    pub documentation_shapes: Vec<DocumentationShape>,

    /// Copied non-electrical probe markers.
    #[serde(default)]
    pub probes: Vec<SchematicProbe>,

    /// The stimuli the copied sources follow, as the project they were
    /// copied from holds them, so a paste into another project can bring
    /// them. Not content: a copy of no source carries none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stimuli: Vec<crate::stimulus_library::definition::StimulusDefinition>,

    /// The project the copy was made in, when it carries stimuli: a paste
    /// there keeps its sources following what they followed, and a paste
    /// anywhere else, a Save As copy too, brings what they follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_in: Option<CopiedIn>,

    /// Origin point (center of copied selection)
    ///
    /// Used to calculate offsets when pasting at a new location.
    pub origin: Point,
}

/// Which project a copy was made in: its id, and the file it was saved as
/// then. Save As keeps a project's id, so the file tells the copy it makes
/// from the project it was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedIn {
    pub project: rspice_vocabulary::product::ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<std::path::PathBuf>,
}

/// What the text of a copy says it is.
const TEXT_FORMAT: &str = "rspice-schematic-objects";

impl ClipboardData {
    /// The copy as text another RSpice window can paste. It leaves out which
    /// project it was made in, so where that is saved goes to no other
    /// program: a paste of the text meets each stimulus by what it says.
    pub fn to_text(&self) -> Result<String, String> {
        if self.copied_in.is_none() {
            return copied_text::write(TEXT_FORMAT, self);
        }
        let mut told = self.clone();
        told.copied_in = None;
        copied_text::write(TEXT_FORMAT, &told)
    }

    /// The copy `text` holds, checked as a drawing file is, or why it cannot
    /// be pasted. `None` when it is not the text of a copied drawing.
    pub fn from_text(text: &str) -> Option<Result<Self, String>> {
        copied_text::read::<Self>(TEXT_FORMAT, text).map(|read| {
            read.and_then(|copy| {
                copy.check()?;
                Ok(copy)
            })
        })
    }

    fn check(&self) -> Result<(), String> {
        let removed = removed_placements_among(&self.components);
        if !removed.is_empty() {
            return Err(removed_parts_in_a_copy(&removed));
        }
        let damaged = |what: &str, id: u64| format!("What was copied is damaged: {what} {id}.");
        if let Some(wire) = self.wires.iter().find(|wire| wire.points.len() < 2) {
            return Err(damaged("the wire", wire.id));
        }
        if let Some(bus) = self.buses.iter().find(|bus| bus.points.len() < 2) {
            return Err(damaged("the bus", bus.id));
        }
        if let Some(note) = self
            .design_notes
            .iter()
            .find(|note| note.text.trim().is_empty())
        {
            return Err(damaged("the note", note.id));
        }
        if let Some(shape) = self
            .documentation_shapes
            .iter()
            .find(|shape| shape.validate().is_err())
        {
            return Err(damaged("the drawn shape", shape.id));
        }
        if let Some(probe) = self.probes.iter().find(|probe| probe.validate().is_err()) {
            return Err(damaged("the probe", probe.id));
        }
        Ok(())
    }

    /// Create an empty clipboard
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if clipboard has any content
    pub fn has_content(&self) -> bool {
        !self.components.is_empty()
            || !self.wires.is_empty()
            || !self.junctions.is_empty()
            || !self.buses.is_empty()
            || !self.bus_taps.is_empty()
            || !self.net_labels.is_empty()
            || !self.design_notes.is_empty()
            || !self.documentation_shapes.is_empty()
            || !self.probes.is_empty()
    }

    /// Check if clipboard is empty
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
            && self.wires.is_empty()
            && self.junctions.is_empty()
            && self.buses.is_empty()
            && self.bus_taps.is_empty()
            && self.net_labels.is_empty()
            && self.design_notes.is_empty()
            && self.documentation_shapes.is_empty()
            && self.probes.is_empty()
    }

    /// Get total number of items in clipboard
    pub fn count(&self) -> usize {
        self.components.len()
            + self.wires.len()
            + self.junctions.len()
            + self.buses.len()
            + self.bus_taps.len()
            + self.net_labels.len()
            + self.design_notes.len()
            + self.documentation_shapes.len()
            + self.probes.len()
    }

    /// Clear all clipboard content
    pub fn clear(&mut self) {
        self.components.clear();
        self.wires.clear();
        self.junctions.clear();
        self.buses.clear();
        self.bus_taps.clear();
        self.net_labels.clear();
        self.design_notes.clear();
        self.documentation_shapes.clear();
        self.probes.clear();
        self.origin = Point::origin();
    }

    /// Create clipboard data from components, wires, and the junction dots
    /// that sit on those wires.
    ///
    /// Calculates the center of the selection as the origin for paste offsets.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_selection(
        components: Vec<Component>,
        wires: Vec<Wire>,
        junctions: Vec<Point>,
    ) -> Self {
        Self::from_selection_with_buses(components, wires, junctions, Vec::new(), Vec::new())
    }

    /// Create clipboard data including typed buses and their taps.
    pub fn from_selection_with_buses(
        components: Vec<Component>,
        wires: Vec<Wire>,
        junctions: Vec<Point>,
        buses: Vec<Bus>,
        bus_taps: Vec<BusTap>,
    ) -> Self {
        Self::from_selection_with_labels_and_buses(
            components,
            wires,
            junctions,
            Vec::new(),
            buses,
            bus_taps,
        )
    }

    /// Create clipboard data for every complete selectable schematic object.
    pub fn from_selection_with_labels_and_buses(
        components: Vec<Component>,
        wires: Vec<Wire>,
        junctions: Vec<Point>,
        net_labels: Vec<NetLabel>,
        buses: Vec<Bus>,
        bus_taps: Vec<BusTap>,
    ) -> Self {
        Self::from_complete_selection(Self {
            components,
            wires,
            junctions,
            buses,
            bus_taps,
            net_labels,
            design_notes: Vec::new(),
            documentation_shapes: Vec::new(),
            probes: Vec::new(),
            stimuli: Vec::new(),
            copied_in: None,
            origin: Point::origin(),
        })
    }

    /// Create clipboard data for all selectable electrical and documentation
    /// object kinds.
    pub(crate) fn from_complete_selection(mut selection: Self) -> Self {
        selection.origin = Self::calculate_center(&selection);
        selection
    }

    /// Retain explicit named-net attachments for a duplicated selection.
    ///
    /// These labels are typed clipboard objects, not UI annotations. Paste
    /// remaps their temporary IDs into the destination document namespace and
    /// translates their anchors with the rest of the duplicated geometry.
    /// The source selection origin is intentionally preserved so choosing the
    /// attachment policy cannot move the duplicate.
    pub fn preserve_named_net_attachments(
        &mut self,
        attachments: impl IntoIterator<Item = (Point, String)>,
    ) -> usize {
        let mut occupied = self
            .net_labels
            .iter()
            .map(|label| (label.pos, label.name.clone()))
            .collect::<HashSet<_>>();
        let mut occupied_ids = self
            .net_labels
            .iter()
            .map(|label| label.id)
            .collect::<HashSet<_>>();
        let mut next_id = self
            .net_labels
            .iter()
            .map(|label| label.id)
            .max()
            .unwrap_or(0)
            .wrapping_add(1);
        let before = self.net_labels.len();

        for (pos, name) in attachments {
            if name.is_empty() || !occupied.insert((pos, name.clone())) {
                continue;
            }
            while occupied_ids.contains(&next_id) {
                next_id = next_id.wrapping_add(1);
            }
            self.net_labels.push(NetLabel::new(next_id, pos, name));
            occupied_ids.insert(next_id);
            next_id = next_id.wrapping_add(1);
        }

        self.net_labels.len().saturating_sub(before)
    }

    /// Calculate the center point of every copied schematic object.
    fn calculate_center(selection: &Self) -> Point {
        let mut cx = 0i64;
        let mut cy = 0i64;
        let mut count = 0i64;

        for comp in &selection.components {
            cx = cx.saturating_add(i64::from(comp.pos.x));
            cy = cy.saturating_add(i64::from(comp.pos.y));
            count = count.saturating_add(1);
        }

        for wire in &selection.wires {
            if let Some(first) = wire.points.first() {
                cx = cx.saturating_add(i64::from(first.x));
                cy = cy.saturating_add(i64::from(first.y));
                count = count.saturating_add(1);
            }
        }

        for junction in &selection.junctions {
            cx = cx.saturating_add(i64::from(junction.x));
            cy = cy.saturating_add(i64::from(junction.y));
            count = count.saturating_add(1);
        }

        for label in &selection.net_labels {
            cx = cx.saturating_add(i64::from(label.pos.x));
            cy = cy.saturating_add(i64::from(label.pos.y));
            count = count.saturating_add(1);
        }

        for bus in &selection.buses {
            if let Some(first) = bus.points.first() {
                cx = cx.saturating_add(i64::from(first.x));
                cy = cy.saturating_add(i64::from(first.y));
                count = count.saturating_add(1);
            }
        }

        for tap in &selection.bus_taps {
            cx = cx.saturating_add(i64::from(tap.connection_point.x));
            cy = cy.saturating_add(i64::from(tap.connection_point.y));
            count = count.saturating_add(1);
        }

        for note in &selection.design_notes {
            cx = cx.saturating_add(i64::from(note.pos.x));
            cy = cy.saturating_add(i64::from(note.pos.y));
            count = count.saturating_add(1);
        }

        for shape in &selection.documentation_shapes {
            let points = shape.geometry.points();
            if points.is_empty() {
                continue;
            }
            let sx: i64 = points.iter().map(|point| i64::from(point.x)).sum();
            let sy: i64 = points.iter().map(|point| i64::from(point.y)).sum();
            let point_count = i64::try_from(points.len()).unwrap_or(i64::MAX).max(1);
            cx = cx.saturating_add(sx / point_count);
            cy = cy.saturating_add(sy / point_count);
            count = count.saturating_add(1);
        }

        for probe in &selection.probes {
            cx = cx.saturating_add(i64::from(probe.position.x));
            cy = cy.saturating_add(i64::from(probe.position.y));
            count = count.saturating_add(1);
        }

        if count > 0 {
            Point::new(
                i32::try_from(cx / count).unwrap_or(if cx.is_negative() {
                    i32::MIN
                } else {
                    i32::MAX
                }),
                i32::try_from(cy / count).unwrap_or(if cy.is_negative() {
                    i32::MIN
                } else {
                    i32::MAX
                }),
            )
        } else {
            Point::origin()
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;

    /// The text of a copy holds the whole copy and not where its project is
    /// saved, and reads back the same. Text of another program is no copy.
    #[test]
    fn a_copy_reads_back_from_its_text() {
        let mut part = Component::new(3, ComponentType::Resistor, Point::new(100, -10));
        part.value = "4k7".to_owned();
        let mut copy = ClipboardData::from_selection(
            vec![part],
            vec![Wire::segment(4, Point::new(120, -10), Point::new(200, -10))],
            vec![Point::new(200, -10)],
        );
        copy.copied_in = Some(CopiedIn {
            project: rspice_vocabulary::product::ProjectId::new(),
            file: Some("C:/Users/someone/amp.rspiceproj".into()),
        });

        let text = copy.to_text().unwrap();
        let read = ClipboardData::from_text(&text).expect("a copy").unwrap();

        assert!(!text.contains("someone"), "{text}");
        assert_eq!(read.to_text().unwrap(), text);
        assert_eq!(read.components[0].value, "4k7");
        assert_eq!((read.count(), read.origin), (3, copy.origin));
        for other in [
            "",
            "R1 out 0 1k",
            "{\"format\":\"else\",\"version\":1}",
            "{",
        ] {
            assert!(ClipboardData::from_text(other).is_none(), "{other:?}");
        }
    }

    /// A copy that cannot be used says why, before anything of it is.
    #[test]
    fn a_damaged_or_newer_copy_says_why_it_cannot_be_pasted() {
        let text = |copy: &ClipboardData| copy.to_text().unwrap();
        let mut one_point = ClipboardData {
            wires: vec![Wire::segment(4, Point::new(0, 0), Point::new(20, 0))],
            ..Default::default()
        };
        one_point.wires[0].points.truncate(1);
        let newer = text(&ClipboardData::default()).replace("\"version\":1", "\"version\":2");
        let cut_short =
            text(&ClipboardData::default()).replace("\"components\":[]", "\"parts\":[]");
        for (text, reason) in [
            (text(&one_point), "What was copied is damaged: the wire 4."),
            (
                newer,
                "It was copied in a newer RSpice, whose copies this one cannot read.",
            ),
            (cut_short, "What was copied is damaged: missing field"),
        ] {
            let refusal = ClipboardData::from_text(&text)
                .expect("a copy")
                .unwrap_err();
            assert!(refusal.starts_with(reason), "{refusal}");
        }
    }

    #[test]
    fn junction_only_clipboard_is_real_content_with_its_own_origin() {
        let point = Point::new(30, -10);
        let clipboard = ClipboardData::from_selection(Vec::new(), Vec::new(), vec![point]);

        assert!(clipboard.has_content());
        assert!(!clipboard.is_empty());
        assert_eq!(clipboard.count(), 1);
        assert_eq!(clipboard.origin, point);
    }

    #[test]
    fn center_accumulation_does_not_overflow_i32_coordinates() {
        let clipboard = ClipboardData::from_selection(
            Vec::new(),
            Vec::new(),
            vec![
                Point::new(i32::MAX, i32::MIN),
                Point::new(i32::MAX, i32::MIN),
            ],
        );
        assert_eq!(clipboard.origin, Point::new(i32::MAX, i32::MIN));
    }

    #[test]
    fn label_only_clipboard_is_content_centered_on_the_label_anchor() {
        let label = NetLabel::new(17, Point::new(-30, 40), "sense_out");
        let clipboard = ClipboardData::from_selection_with_labels_and_buses(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![label.clone()],
            Vec::new(),
            Vec::new(),
        );

        assert!(clipboard.has_content());
        assert_eq!(clipboard.count(), 1);
        assert_eq!(clipboard.origin, label.pos);
        assert_eq!(clipboard.net_labels, vec![label]);
    }

    #[test]
    fn named_net_attachments_are_deduplicated_without_changing_origin() {
        let origin = Point::new(40, 20);
        let mut clipboard = ClipboardData::from_selection(Vec::new(), Vec::new(), vec![origin]);

        assert_eq!(
            clipboard.preserve_named_net_attachments([
                (origin, "sense".to_owned()),
                (origin, "sense".to_owned()),
                (Point::new(60, 20), "out".to_owned()),
            ]),
            2
        );
        assert_eq!(clipboard.origin, origin);
        assert_eq!(clipboard.net_labels.len(), 2);
        assert_ne!(clipboard.net_labels[0].id, clipboard.net_labels[1].id);
    }
}
