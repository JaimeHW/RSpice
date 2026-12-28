//! What an import asks, in one form, before anything of the drawing joins the
//! project: which of two definitions of a name the drawing's parts use, and
//! which test the project runs.

use std::path::PathBuf;

use egui::Context;
use rspice_design::foreign_schematic::ForeignTool;
use rspice_ui_kit::widgets::{CommandForm, DialogChoice};

use super::import_foreign_schematic_file;
use crate::workbench::RSpiceApp;

/// What a question of the form is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportTopic {
    /// A name a model file of the drawing's and one of the project's define,
    /// each with its own text.
    Definitions,
    /// The test the project runs, when it goes on simulating another design.
    ActiveTest,
}

/// The two answers of every question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportAnswer {
    /// What the drawing brings.
    Schematic,
    /// What the project has.
    Project,
}

/// A row of the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportQuestion {
    pub(crate) topic: ImportTopic,
    pub(crate) label: &'static str,
    /// The words of [`ImportAnswer::Schematic`] and [`ImportAnswer::Project`].
    pub(crate) answers: [String; 2],
    /// What the two are, under them.
    pub(crate) facts: String,
}

/// The form while it is open. The file is read again once it is answered, so
/// the project holds nothing of the drawing until then.
#[derive(Debug, Clone)]
pub(crate) struct ImportForm {
    pub(super) path: PathBuf,
    pub(super) tool: ForeignTool,
    /// Each question with the place of its chosen answer.
    questions: Vec<(ImportQuestion, usize)>,
}

impl ImportForm {
    /// The form for `questions`, each at the drawing's own answer: the drawing
    /// runs as its file says.
    pub(super) fn new(path: PathBuf, tool: ForeignTool, questions: Vec<ImportQuestion>) -> Self {
        Self {
            path,
            tool,
            questions: questions.into_iter().map(|asked| (asked, 0)).collect(),
        }
    }

    /// The answer the form holds to `asked`; to a question the file did not
    /// raise when the form opened, the one the form opens with.
    fn answer(&self, asked: &ImportQuestion) -> ImportAnswer {
        let projects = self
            .questions
            .iter()
            .any(|(question, chosen)| question.topic == asked.topic && *chosen == 1);
        if projects {
            ImportAnswer::Project
        } else {
            ImportAnswer::Schematic
        }
    }
}

/// Draws the form while it is open, and imports the drawing once it is
/// answered.
pub(in crate::workbench) fn render(app: &mut RSpiceApp, ctx: &Context) {
    let Some(form) = app.state.shell.import_form.as_mut() else {
        return;
    };
    let title = format!("Import {} schematic", form.tool.label());
    let labels = form
        .questions
        .iter()
        .map(|(question, _)| question.label)
        .collect::<Vec<_>>();
    let choice = CommandForm::new(&title, "Import")
        .wide()
        .fit_labels(ctx, &labels)
        .show(ctx, |rows| {
            for (question, chosen) in &mut form.questions {
                let answers = question.answers.each_ref().map(String::as_str);
                rows.stacked_choice(question.label, &answers, chosen);
                rows.derived(&question.facts);
            }
            None
        });
    if choice == DialogChoice::None {
        return;
    }
    let Some(form) = app.state.shell.import_form.take() else {
        return;
    };
    if choice == DialogChoice::Primary
        && let Err(error) =
            import_foreign_schematic_file(app, &form.path, form.tool, &mut |asked| {
                form.answer(asked)
            })
    {
        app.state.report_failure("Schematic not imported", error);
    }
}
