//! The netlist line this stimulus writes.
//!
//! One line, and the verb that copies it. It is the only thing in the
//! instrument that is neither a field nor a picture: the exact text the
//! netlister wrote, with the value a field left blank stands for, or with the
//! field left off where SPICE's own omission is what a blank means. It is the
//! one place "what I typed" meets "what gets simulated".
//!
//! The waveform rather than a whole card. A stimulus has no nets and no
//! reference of its own: those belong to each placed source that follows it,
//! so a card head here would hold placeholders and would not parse as a card.
//! The waveform is true, exact, and what every following source's line carries
//! verbatim. The sources themselves, each between its own nets, are what the
//! inspector lists under Used by.
//!
//! Nothing is said here about whether the definition is sound. A refusal of
//! the whole line is shown in the specification's place, because a generator
//! that refused wrote no text to show; where a field is at fault the place
//! stays empty, for the reason is shown at the field, which is where the
//! reader who can act on it is looking.
//! The identity band's error chip states how many findings the deck would
//! refuse.
//!
//! The line is the one a run writes, in the project's own words. Text typed
//! into a field that refuses it stays in that field and is not written, so
//! the line keeps the value the stimulus holds, as the plot does. A data file
//! is named as the stimulus names it, relative to the project: where a run
//! reads the stored copy instead, the run log says so, and the copy's place
//! on this machine is not the stimulus's to state.

use egui::{Sense, Ui, UiBuilder, Vec2};

use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;

use super::super::super::design_system::{WorkbenchIcon, card_well, icon_button};
use super::{Stage, StageAction};

/// The band's one line.
///
/// Fixed, and small enough that the plot keeps the room: a band that measured
/// itself against the record would move the waveform every time a field was
/// typed.
pub(super) const HEIGHT: f32 = 28.0;
const INSET: f32 = 10.0;
const BUTTON: Vec2 = Vec2::new(24.0, 20.0);
/// Air between the specification and the verb that copies it.
const GAP: f32 = 6.0;

pub(super) fn show(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let band = ui.available_rect_before_wrap();
    ui.spacing_mut().item_spacing.y = 0.0;

    let (row, _) = ui.allocate_exact_size(Vec2::new(band.width(), HEIGHT), Sense::hover());
    let mut row = ui.new_child(
        UiBuilder::new()
            .id_salt("workbench.stimulus.footer")
            .max_rect(row)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.set_clip_rect(ui.clip_rect().intersect(band));
    row.add_space(INSET);

    let refusals;
    let spec = match stage.spec.as_ref() {
        Ok(text) => Ok(text.as_str()),
        // The field at fault says why there is no line.
        Err(_) if stage.findings.iter().all(|finding| finding.field.is_some()) => return,
        Err(errors) => {
            refusals = errors.join("; ");
            Err(refusals.as_str())
        }
    };
    // The room kept at the row's right edge, so a long specification is elided
    // against the track it really has rather than running under the verb.
    let trailing = GAP + BUTTON.x + INSET;
    card_well(&mut row, spec, trailing);
    if let Ok(text) = spec {
        row.add_space(GAP);
        // The line's own glyph, not the two sheets: those are Duplicate's on
        // every toolbar and menu, and both verbs stand on this surface.
        if icon_button(
            &mut row,
            WorkbenchIcon::Code,
            &messages.text(MessageId::StimulusCopySpec),
            false,
            BUTTON,
        )
        .clicked()
        {
            actions.push(StageAction::Copy(text.to_owned()));
        }
    }
}
