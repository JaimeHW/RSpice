//! The parts of one kind that have no model, found in the drawing as it
//! stands when a finding's Select all is followed.
//!
//! A Missing model finding is one per kind of part, however many parts it
//! counts. Its Select all selects every part of the kind on the sheet of the
//! first of them, so that one choice of model in the inspector goes to them
//! all, and says how many more stand elsewhere. The parts are found again
//! here rather than read off the finding, so a part given a model since is
//! never selected.

use rspice_design::schematic::component::{Component, ModelRequirement, UnchosenModel};
use rspice_schematic_editor::view::navigation::ZoomRequest;
use rspice_vocabulary::natural_order::natural_cmp;

use super::reached_cellviews;
use crate::state::{CellViewRef, SheetId};
use crate::workbench::app_state::model::Model;

/// What Select all selected, and how many parts of the kind it left
/// elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedParts {
    pub requirement: ModelRequirement,
    /// How many it selected, on the sheet named `sheet`.
    pub selected: usize,
    pub sheet: String,
    /// How many stand on the drawing's other sheets.
    pub other_sheets: usize,
    /// How many are drawn in the other views the design reaches.
    pub other_views: usize,
}

impl SelectedParts {
    /// What the reader is told: "Selected 12 zener diodes on Sheet 1. 5 more
    /// are on other sheets."
    pub fn sentence(&self) -> String {
        let mut sentence = format!(
            "Selected {} on {}.",
            self.requirement.counted(self.selected),
            self.sheet
        );
        let sheets = match self.other_sheets {
            0 => None,
            1 => Some("1 more is on another sheet".to_owned()),
            more => Some(format!("{more} more are on other sheets")),
        };
        let views = match (self.other_views, sheets.is_some()) {
            (0, _) => None,
            (1, false) => Some("1 more is in another view".to_owned()),
            (more, false) => Some(format!("{more} more are in other views")),
            (1, true) => Some("1 is in another view".to_owned()),
            (more, true) => Some(format!("{more} are in other views")),
        };
        match (sheets, views) {
            (Some(sheets), Some(views)) => sentence.push_str(&format!(" {sheets}, and {views}.")),
            (Some(elsewhere), None) | (None, Some(elsewhere)) => {
                sentence.push_str(&format!(" {elsewhere}."));
            }
            (None, None) => {}
        }
        sentence
    }
}

/// Whether `component` is a part of `requirement`'s kind that has no model.
fn needs(component: &Component, requirement: ModelRequirement) -> bool {
    component.unchosen_model() == Some(UnchosenModel::MustBeChosen(requirement))
}

impl Model {
    /// The parts of `requirement`'s kind that have no model in the drawing in
    /// front of the reader, in designator order, each with the sheet that
    /// claims it, `None` where no sheet does and it is drawn on the sheet in
    /// view.
    fn drawn_parts_needing_model(
        &self,
        requirement: ModelRequirement,
    ) -> Vec<(u64, Option<SheetId>)> {
        let catalog = self.active_sheet_catalog();
        let mut parts = self
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| needs(component, requirement))
            .collect::<Vec<_>>();
        parts.sort_by(|left, right| {
            natural_cmp(&left.name, &right.name).then(left.id.cmp(&right.id))
        });
        parts
            .into_iter()
            .map(|component| {
                let sheet = catalog.and_then(|catalog| catalog.sheet_for_object(component.id));
                (component.id, sheet)
            })
            .collect()
    }

    /// The sheet of the drawing in front of the reader that claims the first
    /// part of `requirement`'s kind with no model, in designator order:
    /// where Select all selects them. `None` where no part of the kind is
    /// left, or no sheet claims the first.
    pub fn first_part_needing_model_sheet(&self, requirement: ModelRequirement) -> Option<SheetId> {
        self.drawn_parts_needing_model(requirement)
            .first()
            .and_then(|(_, sheet)| *sheet)
    }

    /// Select every part of `requirement`'s kind with no model that the
    /// sheet in view shows, and frame them. `None`, selecting nothing, where
    /// no part of the kind is left in the drawing.
    ///
    /// `subject` is the design the finding was found in: the parts drawn in
    /// the other views it reaches are counted, not selected, since the canvas
    /// keeps no selection off the drawing in view.
    pub fn select_parts_needing_model(
        &mut self,
        subject: &CellViewRef,
        requirement: ModelRequirement,
    ) -> Option<SelectedParts> {
        let parts = self.drawn_parts_needing_model(requirement);
        if parts.is_empty() {
            return None;
        }
        let in_view = self.active_sheet_id();
        let (shown, elsewhere): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|(_, sheet)| sheet.is_none() || *sheet == in_view);
        let editor = &mut self.schematic.session.editor;
        editor.selection.clear();
        editor.net_highlight.clear();
        for (id, _) in &shown {
            editor.selection.select_component(*id);
        }
        let bounds = self.schematic_symbol_context().selection_bounds(
            self.schematic.document(),
            &self.schematic.session.editor.selection,
        );
        if let Some((min_x, min_y, max_x, max_y)) = bounds {
            self.schematic.session.editor.zoom_request = Some(ZoomRequest::Frame((
                f64::from(min_x),
                f64::from(min_y),
                f64::from(max_x),
                f64::from(max_y),
            )));
        }
        let drawn = self.workspace.content.active_schematic_reference();
        Some(SelectedParts {
            requirement,
            selected: shown.len(),
            // A drawing without a catalog is the one sheet it would be named
            // as.
            sheet: in_view.map_or_else(|| "Sheet 1".to_owned(), |id| self.sheet_name(id)),
            other_sheets: elsewhere.len(),
            other_views: self.parts_needing_model_in_other_views(subject, &drawn, requirement),
        })
    }

    /// How many parts of `requirement`'s kind with no model are drawn in the
    /// views `subject`'s design reaches other than `drawn`: each part once,
    /// however many times its view is placed, since one choice of model
    /// serves every placement.
    fn parts_needing_model_in_other_views(
        &self,
        subject: &CellViewRef,
        drawn: &CellViewRef,
        requirement: ModelRequirement,
    ) -> usize {
        let reached = reached_cellviews(self, subject).unwrap_or_default();
        let active = self.workspace.content.active_schematic_reference().key();
        std::iter::once(subject.clone())
            .chain(reached)
            .filter(|view| !view.key().eq_ignore_ascii_case(&drawn.key()))
            .map(|view| view.key().to_ascii_lowercase())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|key| {
                let document = if key.eq_ignore_ascii_case(&active) {
                    Some(self.schematic.document())
                } else {
                    self.workspace
                        .content
                        .schematic_buffers
                        .iter()
                        .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))
                        .map(|(_, schematic)| schematic.document())
                };
                document.map_or(0, |document| {
                    document
                        .components
                        .iter()
                        .filter(|component| needs(component, requirement))
                        .count()
                })
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(selected: usize, other_sheets: usize, other_views: usize) -> String {
        SelectedParts {
            requirement: ModelRequirement::Zener,
            selected,
            sheet: "Sheet 1".to_owned(),
            other_sheets,
            other_views,
        }
        .sentence()
    }

    /// The prompt names what was selected and where, then how many more
    /// stand elsewhere, counted as a reader counts.
    #[test]
    fn the_prompt_names_the_parts_left_elsewhere() {
        assert_eq!(selected(12, 0, 0), "Selected 12 zener diodes on Sheet 1.");
        assert_eq!(
            selected(12, 5, 0),
            "Selected 12 zener diodes on Sheet 1. 5 more are on other sheets."
        );
        assert_eq!(
            selected(1, 1, 0),
            "Selected 1 zener diode on Sheet 1. 1 more is on another sheet."
        );
        assert_eq!(
            selected(3, 0, 2),
            "Selected 3 zener diodes on Sheet 1. 2 more are in other views."
        );
        assert_eq!(
            selected(3, 4, 1),
            "Selected 3 zener diodes on Sheet 1. 4 more are on other sheets, and 1 is in another \
             view."
        );
    }
}
