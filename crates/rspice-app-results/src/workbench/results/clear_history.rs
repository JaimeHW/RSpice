//! Clear result history…: what it deletes and what it keeps, asked before
//! anything goes.
//!
//! The command used to delete every retained run on one click, with nothing
//! to undo it. It now counts the runs first. Pinned runs, the tests'
//! reference runs and the runs a saved result document reads stay unless the
//! reader turns on deleting them as well. What it deletes waits in a holding
//! area until the project closes, and the dialog offers to restore it.
//!
//! One run deleted from its row is asked about here too when a saved result
//! document reads it, with the documents named.

use std::collections::HashSet;

use egui::{Context, RichText, Ui};

use crate::product::DatasetId;
use crate::state::SimulationRun;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogChoice, DialogSize, kv_row, switch_row};
use crate::workbench::app_state::Model;
use crate::workbench::docks::navigator::results_runs::delete_run;
use crate::workbench::framework::feature::Cx;
use crate::workbench::results::ResultsFeature;

const TITLE: &str = "Clear result history";

/// The open question, and the reader's answer to whether the protected runs
/// go too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearHistoryDialog {
    /// Delete pinned runs, reference runs and the runs saved result documents
    /// read, as well as the rest of the history.
    pub delete_protected: bool,
    /// The one run to delete, which saved result documents read, in place of
    /// the history.
    pub run: Option<DatasetId>,
}

/// The retained runs, by what clearing does with each. A run that is both
/// pinned, or a test's reference, and read by a document counts once, as
/// pinned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearHistoryCounts {
    /// The rest of the history, which clearing always deletes.
    pub ordinary: usize,
    /// Runs the reader pinned, and the tests' reference runs.
    pub pinned: usize,
    /// Runs a saved result document reads.
    pub read_by_documents: usize,
    /// Runs of the project's file that could not be read, which clearing
    /// always deletes.
    pub unreadable: usize,
}

impl ClearHistoryCounts {
    /// Count the model's retained runs.
    #[must_use]
    pub fn of(model: &Model) -> Self {
        let read_by_documents = model.document_read_datasets();
        let mut counts = Self {
            unreadable: model.simulation.retained.left_out_runs.len(),
            ..Self::default()
        };
        for run in &model.simulation.retained.runs {
            if model.run_is_kept(run) {
                counts.pinned += 1;
            } else if read_by_documents.contains(&run.dataset_id) {
                counts.read_by_documents += 1;
            } else {
                counts.ordinary += 1;
            }
        }
        counts
    }

    /// How many runs clearing deletes.
    #[must_use]
    pub const fn deleted(self, delete_protected: bool) -> usize {
        let always = self.ordinary + self.unreadable;
        if delete_protected {
            always + self.protected()
        } else {
            always
        }
    }

    const fn protected(self) -> usize {
        self.pinned + self.read_by_documents
    }
}

/// Whether clearing keeps this run unless the reader asks otherwise: it is
/// pinned, or its dataset is one of those `in_use`.
pub(crate) fn is_protected(run: &SimulationRun, in_use: &HashSet<DatasetId>) -> bool {
    run.retention().is_pinned() || in_use.contains(&run.dataset_id)
}

/// Show the question while it is open, and clear as answered.
pub(super) fn show(cx: &mut Cx<'_, ResultsFeature>, ctx: &Context) {
    let Some(mut dialog) = cx.state.clear_history else {
        return;
    };
    if let Some(run) = dialog.run {
        return ask_for_one_run(cx, ctx, run);
    }
    let counts = ClearHistoryCounts::of(cx.model);
    let executing = cx.model.simulation.execution.has_active_execution();
    let deleted = counts.deleted(dialog.delete_protected);
    let retained = &cx.model.simulation.retained;
    let held = retained.deleted_runs.len() + retained.deleted_left_out_runs.len();
    let mut question = Dialog::new(TITLE, delete_label(deleted))
        .description(
            "Delete the runs in this project's result history. Pinned runs, the tests' \
             reference runs and the runs a saved result document reads are kept unless you \
             delete them too.",
        )
        .size(DialogSize::Confirmation);
    if held > 0 {
        question = question
            .secondary(restore_label(held))
            .secondary_enabled(!executing);
    }
    let choice = question
        .ghost("Cancel")
        .destructive()
        .primary_enabled(deleted > 0 && !executing)
        .show(ctx, |ui| body(ui, counts, executing, &mut dialog));
    match choice {
        DialogChoice::Primary => {
            cx.state.clear_history = None;
            let deleted =
                super::results_parts(cx).clear_simulation_results(dialog.delete_protected);
            let kept = cx.model.simulation.retained.runs.len();
            cx.wb
                .prompt(format!("Deleted {deleted} {}; kept {kept}.", runs(deleted)));
        }
        DialogChoice::Secondary if held > 0 => {
            cx.state.clear_history = None;
            let restored = cx.model.simulation.restore_deleted_runs();
            cx.wb
                .prompt(format!("Restored {restored} {}.", runs(restored)));
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => cx.state.clear_history = None,
        DialogChoice::Secondary | DialogChoice::None => cx.state.clear_history = Some(dialog),
    }
}

/// Ask before the run `dataset` goes, naming the documents that read it.
fn ask_for_one_run(cx: &mut Cx<'_, ResultsFeature>, ctx: &Context, dataset: DatasetId) {
    let runs = &cx.model.simulation.retained.runs;
    let Some(run) = runs.iter().find(|run| run.dataset_id == dataset) else {
        cx.state.clear_history = None;
        return;
    };
    let executing = cx.model.simulation.execution.has_active_execution();
    let documents = cx.model.documents_reading(dataset);
    let loss = if documents.len() == 1 {
        "This result document shows the run and will lose it:"
    } else {
        "These result documents show the run and will lose it:"
    };
    let choice = Dialog::new(format!("Delete {}", run.name()), "Delete run")
        .description(
            "Delete one run of this project's result history, and with it what the documents \
             listed show of it.",
        )
        .size(DialogSize::Confirmation)
        .ghost("Cancel")
        .destructive()
        .primary_enabled(!executing)
        .show(ctx, |ui| {
            let t = Tokens::get(ui.ctx());
            ui.label(
                RichText::new(loss)
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.text),
            );
            ui.add_space(4.0);
            for title in &documents {
                ui.label(
                    RichText::new(*title)
                        .font(theme::sans(tokens::FS_1, FontWeight::Medium))
                        .color(t.color.text),
                );
            }
            ui.add_space(8.0);
            fate_note(ui, executing);
        });
    match choice {
        DialogChoice::Primary => {
            cx.state.clear_history = None;
            let mut parts = super::results_parts(cx);
            let deleted = delete_run(&mut parts, dataset);
            let _ = parts.workbench.report(deleted);
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => cx.state.clear_history = None,
        DialogChoice::Secondary | DialogChoice::None => {}
    }
}

fn body(ui: &mut Ui, counts: ClearHistoryCounts, executing: bool, dialog: &mut ClearHistoryDialog) {
    let delete_protected = dialog.delete_protected;
    let fate = |count: usize| {
        if delete_protected {
            format!("{count} deleted")
        } else {
            format!("{count} kept")
        }
    };
    kv_row(ui, "Other runs", &format!("{} deleted", counts.ordinary));
    kv_row(ui, "Pinned or a test's reference", &fate(counts.pinned));
    kv_row(
        ui,
        "Read by saved result documents",
        &fate(counts.read_by_documents),
    );
    if counts.unreadable > 0 {
        kv_row(
            ui,
            "Runs that could not be read",
            &format!("{} deleted", counts.unreadable),
        );
    }
    if counts.protected() > 0 {
        ui.add_space(6.0);
        switch_row(
            ui,
            "Also delete pinned and reference runs and the runs saved documents read",
            &mut dialog.delete_protected,
        );
    }
    ui.add_space(8.0);
    fate_note(ui, executing);
}

/// Whether a deleted run comes back, or why none can be deleted now.
fn fate_note(ui: &mut Ui, executing: bool) {
    let t = Tokens::get(ui.ctx());
    let note = if executing {
        "A run is in progress; the history can be cleared when it ends."
    } else {
        "Deleted runs can be restored until the project closes."
    };
    ui.label(
        RichText::new(note)
            .font(theme::sans(tokens::FS_0, FontWeight::Medium))
            .color(if executing {
                t.color.warn
            } else {
                t.color.text_dim
            }),
    );
}

fn restore_label(held: usize) -> String {
    format!("Restore {held} deleted {}", runs(held))
}

fn delete_label(deleted: usize) -> String {
    if deleted == 0 {
        "Delete runs".to_owned()
    } else {
        format!("Delete {deleted} {}", runs(deleted))
    }
}

const fn runs(count: usize) -> &'static str {
    if count == 1 { "run" } else { "runs" }
}

#[cfg(test)]
mod tests {
    use super::ClearHistoryCounts;
    use crate::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
    use crate::workbench::documents::result_document::test_host::ResultsTestHost;

    /// A plan's or an imported run's working view follows the reader's runs;
    /// it is no saved document, so the run it reads is cleared like any
    /// other. Once each run had a view, every newest run counted as one a
    /// saved document reads and clearing a one-run history deleted nothing.
    #[test]
    fn a_run_its_working_view_reads_is_cleared_like_any_other() {
        let mut state = ResultsTestHost::default();
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#ffbd2e"),
            ]),
        );
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        assert!(
            state.working_view().is_some(),
            "the run has its working view"
        );

        let counts = ClearHistoryCounts::of(&state.model);
        assert_eq!((counts.ordinary, counts.read_by_documents), (1, 0));
        assert_eq!(counts.deleted(false), 1);
        assert!(state.model.document_read_datasets().is_empty());
    }

    /// The runs of a file that could not be read are counted and deleted with
    /// the history, and come back with it.
    #[test]
    fn runs_that_could_not_be_read_are_cleared_and_restored_with_the_history() {
        use rspice_formats::project_results::{LeftOutRun, ProjectSimulationRun};

        let mut state = ResultsTestHost::default();
        let run = SimulationRun::new(1);
        let record = LeftOutRun::refused(&ProjectSimulationRun::from(&run), "damaged".into())
            .expect("a run without samples has a record");
        let simulation = &mut state.model.simulation;
        simulation.retained.runs = vec![SimulationRun::new(2)].into();
        simulation.retained.left_out_runs = vec![record];

        let counts = ClearHistoryCounts::of(&state.model);
        assert_eq!((counts.unreadable, counts.deleted(false)), (1, 2));
        assert_eq!(state.results_parts().clear_simulation_results(false), 2);
        assert_eq!(ClearHistoryCounts::of(&state.model).deleted(true), 0);
        assert_eq!(state.model.simulation.restore_deleted_runs(), 2);
        assert_eq!(ClearHistoryCounts::of(&state.model), counts);
    }
}
