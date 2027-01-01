//! Quitting while a project is on its way to the cloud. People save and close:
//! most Saves are there within a few seconds, so RSpice waits for them without
//! a question, and asks only when one takes longer.

use std::time::Duration;

use egui::Context;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{self, WorkingStamp};
use rspice_app_state::time_compat::Instant;

use crate::workbench::app::RSpiceApp;
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_workbench::ui::theme::{self, FontWeight};
use rspice_app_workbench::ui::tokens::{self, Tokens};
use rspice_app_workbench::ui::widgets::{Dialog, DialogChoice, DialogSize};

/// How long RSpice waits before it asks.
const WITHOUT_A_QUESTION: Duration = Duration::from_secs(3);

/// Where quitting is while a project is on its way to the cloud.
#[derive(Debug, Clone, Default)]
pub(crate) struct QuitWhileSending {
    /// RSpice asks whether to wait.
    pub(crate) asks: bool,
    /// Since when RSpice waits, and what the open project was then.
    waits: Option<(Instant, WorkingStamp)>,
    /// The person does not wait.
    goes: bool,
}

impl RSpiceApp {
    /// Whether quitting, which was asked for, has to wait for a project on its
    /// way to the cloud.
    pub(in crate::workbench) fn quitting_waits_for_sending(&mut self, ctx: &Context) -> bool {
        let quits = &mut self.state.shell.quit_while_sending;
        let (goes, waits) = (std::mem::take(&mut quits.goes), quits.waits.take());
        // What was saved in this frame is not on its way yet.
        let begins = self.state.platform.project_lifecycle.has_saves_for_cloud();
        let sends = !goes && (begins || self.cloud.saves.is_sending().is_some());
        let stamp = project_lifecycle::working_stamp(&self.state);
        if !sends {
            // Something was changed while RSpice waited, and is asked about.
            let changed = waits.is_some_and(|(_, then)| then != stamp);
            if changed {
                self.state.shell.exit_requested = false;
                self.execute_command_key(ShellCommand::Exit.key());
            }
            return changed;
        }
        let (since, then) = waits.unwrap_or_else(|| (Instant::now(), stamp));
        let left = WITHOUT_A_QUESTION.saturating_sub(since.elapsed());
        let shell = &mut self.state.shell;
        shell.quit_while_sending.waits = Some((since, then));
        if left.is_zero() {
            shell.exit_requested = false;
            shell.quit_while_sending.asks = true;
            self.cloud.saves.quit_when_sent(true);
        } else {
            ctx.request_repaint_after(left);
        }
        true
    }

    /// Go on with quitting once everything that it waited for is sent.
    pub(in crate::workbench) fn quit_once_sent(&mut self) {
        if self.cloud.saves.quits_now() {
            self.state.shell.quit_while_sending.asks = false;
            self.state.shell.exit_requested = true;
        }
    }

    /// Ask whether quitting waits for the project on its way.
    pub(in crate::workbench) fn render_quit_while_sending_dialog(&mut self, ctx: &Context) {
        if !self.state.shell.quit_while_sending.asks {
            return;
        }
        // It did not get there, and RSpice stays open to say so.
        let Some(name) = self.cloud.saves.on_its_way() else {
            self.state.shell.quit_while_sending = QuitWhileSending::default();
            return;
        };
        let title = format!("RSpice is still sending “{name}” to the cloud");
        let sentence = "If you quit now, RSpice sends it when you open the project again.";
        let choice = Dialog::new(title, "Quit when it is sent")
            .description(sentence)
            .size(DialogSize::Confirmation)
            .secondary("Quit now")
            .secondary_leading()
            .show(ctx, |ui| {
                let t = Tokens::get(ui.ctx());
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(sentence)
                            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                            .color(t.color.text),
                    )
                    .wrap(),
                );
            });
        let quits = &mut self.state.shell.quit_while_sending;
        match choice {
            DialogChoice::None => {}
            DialogChoice::Primary => quits.asks = false,
            DialogChoice::Secondary => {
                quits.asks = false;
                quits.goes = true;
                self.cloud.saves.quit_when_sent(false);
                self.state.shell.exit_requested = true;
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                *quits = QuitWhileSending::default();
                self.cloud.saves.quit_when_sent(false);
            }
        }
    }
}
