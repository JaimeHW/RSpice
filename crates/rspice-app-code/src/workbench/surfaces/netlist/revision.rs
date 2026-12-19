//! Generated-revision comparison.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize};
use crate::workbench::MessageId;
use crate::workbench::code::SourceFeature;
use crate::workbench::framework::feature::Cx;

pub(super) fn comparison_dialog_window(ctx: &egui::Context, cx: &mut Cx<'_, SourceFeature>) {
    if !cx.state.netlist.comparison_dialog.open {
        return;
    }
    let history_len = cx.state.netlist.generated_history.len();
    if history_len == 0 || cx.model.netlist_artifacts.generated_document.is_none() {
        cx.state.netlist.comparison_dialog.open = false;
        return;
    }
    let mut dialog = cx.state.netlist.comparison_dialog.clone();
    let messages = cx.wb.messages();
    dialog.selected_history_index = dialog.selected_history_index.min(history_len - 1);
    // Each earlier build by when it was shown and what the build after it
    // changed, so two builds read apart.
    let builds = &cx.state.generated;
    let revision_label = |artifact: &crate::state::GeneratedArtifact| {
        let earlier = builds.earlier_build(artifact);
        let time = earlier
            .filter(|earlier| earlier.built_at != 0)
            .and_then(|earlier| rspice_app_state::time_compat::local_date_time(earlier.built_at))
            .map_or_else(
                || messages.text(MessageId::NetlistEarlierBuildUnknownTime),
                |at| format!("{:02}:{:02}:{:02}", at.hour(), at.minute(), at.second()),
            );
        match earlier.and_then(|earlier| earlier.lines_changed) {
            Some(count) => messages.format(
                if count == 1 {
                    MessageId::NetlistEarlierBuildChangedSingular
                } else {
                    MessageId::NetlistEarlierBuildChanged
                },
                &[("time", &time), ("count", &count.to_string())],
            ),
            None => time,
        }
    };
    let selected_label =
        revision_label(&cx.state.netlist.generated_history[dialog.selected_history_index]);
    let transaction = Dialog::new(
        messages.text(MessageId::NetlistComparisonGeneratedTitle),
        messages.text(MessageId::NetlistCompareRevisions),
    )
    .description(messages.text(MessageId::NetlistComparisonGeneratedDescription))
    .size(DialogSize::Transaction)
    .initial_focus(DialogInitialFocus::BodyControl)
    .ghost(messages.text(MessageId::CommonCancel));
    // Why the last Compare refused, beside the choice it refused, while the
    // dialog stays open.
    let transaction = match dialog.error.clone() {
        Some(error) => transaction.hint(error).hint_tone(DialogHintTone::Error),
        None => transaction,
    };
    let choice = transaction.show_with_initial_body_focus(ctx, |ui| {
        ui.label(messages.text(MessageId::NetlistPriorRevision));
        let revision =
            crate::ui::widgets::Combo::from_id_salt("rspice.code.compare-revision-select")
                .selected_text(selected_label)
                .width(ui.available_width().max(1.0))
                .show_ui(ui, |ui| {
                    for (index, artifact) in
                        cx.state.netlist.generated_history.iter().enumerate().rev()
                    {
                        ui.selectable_value(
                            &mut dialog.selected_history_index,
                            index,
                            revision_label(artifact),
                        );
                    }
                });
        Some(revision.response.id)
    });
    match choice {
        DialogChoice::Primary => {
            match crate::workbench::documents::netlist_document::compare_generated_revision(
                cx.model,
                &mut cx.state.netlist,
                cx.runs,
                dialog.selected_history_index,
                cx.wb.messages(),
            ) {
                Ok(()) => {
                    dialog.open = false;
                    dialog.error = None;
                }
                Err(error) => dialog.error = Some(error),
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            dialog.open = false;
            dialog.error = None;
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
    cx.state.netlist.comparison_dialog = dialog;
}
