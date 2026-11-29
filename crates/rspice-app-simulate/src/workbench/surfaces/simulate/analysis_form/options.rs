//! One analysis's advanced options, drawn as fields of its own form.
//!
//! They used to be a table: twenty-five rows of option, effective value and
//! origin, with a press to open a row and three commands to close it. A table
//! is the wrong shape for a form. An analysis's stop time and its truncation
//! bound are the same kind of thing — a value this analysis states — and they
//! now read the same way, in the same two-column grid, with the same label over
//! the same well.
//!
//! A field shows the value the solve will use and nothing beside it. A well
//! the plan states nothing for is empty and reads `default`, faint, inside
//! itself; emptying a well is how an override returns to that value.
//!
//! Which options appear is [`super::super::advanced_options::form_rows`]: the
//! ones this analysis owns, never the plan's global policy. What a field edit
//! asks for is decided there too, so this file is presentation and nothing
//! else — it collects edits and returns them, and the frame that drew it
//! commits them after it has closed.

use egui::Ui;

use crate::product::AnalysisInstanceId;
use crate::simulation::plan::{
    AnalysisDraft, NumericOverrideOption, OverrideValueKind, SolverOwnership,
};
use crate::ui::widgets::select;
use crate::workbench::app_state::Model;

use super::super::advanced_options::{self, AdvancedOptionRow, AdvancedOptionSection, OptionEdit};

/// What the option fields asked for in one frame.
#[derive(Default)]
pub(in crate::workbench::surfaces::simulate) struct OptionFields {
    /// What a switch or a chooser asked for: these commit at once.
    pub(in crate::workbench::surfaces::simulate) edits: Vec<OptionEdit>,
    /// The option field that has the keyboard, and what it holds. It
    /// commits when it lets go, which the frame that drew it decides.
    pub(in crate::workbench::surfaces::simulate) open: Option<(NumericOverrideOption, String)>,
}

/// The options this analysis's form offers, in their catalogue sections.
pub(in crate::workbench::surfaces::simulate) fn offered(
    model: &Model,
    draft: &AnalysisDraft,
    instance: AnalysisInstanceId,
) -> Vec<AdvancedOptionSection> {
    ownership_and_rows(model, draft, instance).1
}

/// Who owns this analysis's solver settings, and the options its form offers.
///
/// The record is the committed one and the options are the plan's committed
/// block, not the drafts either is edited through: an option field reports what
/// a run would resolve to, and an uncommitted edit is not part of any run yet.
/// The draft is still what carries the instance's tier and homotopy, which is
/// what decides whether an option reaches the solve at all.
fn ownership_and_rows(
    model: &Model,
    draft: &AnalysisDraft,
    instance: AnalysisInstanceId,
) -> (SolverOwnership, Vec<AdvancedOptionSection>) {
    let plan = model.sim_setup.stable_analysis_plan().ok();
    let record = plan
        .and_then(|plan| plan.instance(instance))
        .and_then(|target| target.numeric_override());
    let ownership = plan.map_or_else(
        || draft.solver_ownership_with_options(record),
        |plan| plan.solver_ownership_for_draft(draft, record),
    );
    let rows = if ownership.study_inherited_options.is_some() {
        advanced_options::form_rows_with_ownership(
            draft.kind(),
            draft,
            record,
            &model.sim_setup.options,
            ownership,
        )
    } else {
        advanced_options::form_rows(draft.kind(), draft, record, &model.sim_setup.options)
    };
    (ownership, rows)
}

/// Draw every advanced option this analysis owns, and report what was edited.
///
/// Each group is a section that starts closed: its band says what it holds,
/// the setting its chooser holds and how many of its options this analysis
/// changes, and a press opens it. `open` holds the sections the reader
/// opened, by heading, for every analysis that has them.
///
/// `held` is the option field left holding typed text, and that text: the
/// field shows it rather than the value the plan resolves.
pub(in crate::workbench::surfaces::simulate) fn fields(
    ui: &mut Ui,
    model: &Model,
    draft: &AnalysisDraft,
    instance: AnalysisInstanceId,
    held: Option<(NumericOverrideOption, &str)>,
    open: &mut std::collections::BTreeSet<&'static str>,
) -> OptionFields {
    let (_, offered) = ownership_and_rows(model, draft, instance);
    let mut asked = OptionFields {
        edits: Vec::new(),
        open: None,
    };
    for (heading, rows) in grouped(&offered) {
        let shown = open.contains(heading);
        let summary = group_summary(&rows);
        if rspice_ui_kit::panels::section_header_folding(ui, heading, Some(&summary), shown)
            .clicked()
            && !open.remove(heading)
        {
            open.insert(heading);
        }
        if !shown {
            continue;
        }
        for row in rows {
            if let Some(edit) = advanced_options::draw_field(ui, row, |ui, row| {
                field(ui, row, held, &mut asked.open)
            }) {
                asked.edits.push(edit);
            }
        }
    }
    asked
}

/// What a group's band says: the setting its chooser holds, where it has
/// one, then "defaults" or how many of its options this analysis changes.
fn group_summary(rows: &[&AdvancedOptionRow]) -> String {
    let chosen = rows
        .iter()
        .find(|row| {
            matches!(
                row.option.value_kind(),
                OverrideValueKind::Method
                    | OverrideValueKind::Damping
                    | OverrideValueKind::Solver
                    | OverrideValueKind::TimeDomainMode
            )
        })
        .map(|row| row.effective.clone());
    let changed = rows.iter().filter(|row| row.authored.is_some()).count();
    let state = if changed == 0 {
        "defaults".to_owned()
    } else {
        format!("{changed} changed")
    };
    chosen
        .into_iter()
        .chain(std::iter::once(state))
        .collect::<Vec<_>>()
        .join(" \u{00b7} ")
}

/// The rows a form draws, under the headings it draws them under.
///
/// The catalogue's sections are what the table used, and most kinds land almost
/// all of their options in one of them: a transient's charge floor and per-step
/// iteration budget sit in Charge and Convergence while the other five sit in
/// Integration. A heading over a single field says less than the field's own
/// label does, so a lone section joins the next one that has more than one, and
/// the merged group takes that section's name. A kind with one group gets one
/// heading; a kind with none gets nothing at all.
fn grouped(sections: &[AdvancedOptionSection]) -> Vec<(&'static str, Vec<&AdvancedOptionRow>)> {
    let mut groups: Vec<(&'static str, Vec<&AdvancedOptionRow>)> = Vec::new();
    let mut pending: Vec<&AdvancedOptionRow> = Vec::new();
    for section in sections {
        let mut held: Vec<&AdvancedOptionRow> = section.rows.iter().collect();
        if held.len() < 2 {
            pending.append(&mut held);
            continue;
        }
        let mut merged = std::mem::take(&mut pending);
        merged.append(&mut held);
        groups.push((section.section.title(), merged));
    }
    if let Some(first) = pending.first() {
        let title = first.option.section().title();
        match groups.last_mut() {
            Some((_, last)) => last.append(&mut pending),
            None => groups.push((title, pending)),
        }
    }
    groups
}

/// One option as a field: its label and the control its value kind asks for.
/// A switch or a chooser returns its edit; a text field reports itself in
/// `open` while it has the keyboard.
fn field(
    ui: &mut Ui,
    row: &AdvancedOptionRow,
    held: Option<(NumericOverrideOption, &str)>,
    open: &mut Option<(NumericOverrideOption, String)>,
) -> Option<OptionEdit> {
    // The control is named by the whole label, its SPICE name included; the
    // row shows the words before it, and its hover the rest.
    let label = row.option.label();
    let tooltip = option_tooltip(row.option, &row.preset);
    let shown = label.split(" \u{00b7} ").next().unwrap_or(label);
    match row.option.value_kind() {
        OverrideValueKind::Flag => option_field(ui, shown, &tooltip, |ui| {
            let mut setting = row.effective.trim().eq_ignore_ascii_case("on");
            let row_size = egui::vec2(
                ui.available_width(),
                rspice_ui_kit::widgets::control_height(ui),
            );
            let changed = ui
                .allocate_ui_with_layout(
                    row_size,
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        // Bare, because the field has already painted the
                        // caption over it, and compact at the leading edge: the
                        // cell owns the whole grid column but a switch keeps its
                        // natural width, the way the form's own booleans do.
                        super::super::page_kit::switch_cell(ui, label, &mut setting).changed()
                    },
                )
                .inner;
            changed.then_some(if setting { "on" } else { "off" })
        })
        .and_then(|chosen| advanced_options::setting_edit(row, chosen)),
        OverrideValueKind::Method
        | OverrideValueKind::Damping
        | OverrideValueKind::Solver
        | OverrideValueKind::TimeDomainMode => {
            let choices = settings_of(row.option);
            // What the solve will use, shown verbatim. A value the chooser does
            // not offer can only be one the plan resolved and no analysis may
            // author — the automatic matrix backend is the one — and stating it
            // is more use than replacing it with a placeholder.
            let current = row.effective.clone();
            option_field(ui, shown, &tooltip, |ui| {
                let salt = format!("analysis-option-{}", row.option.key());
                let width = super::choice_width(ui, &choices);
                select(ui, &salt, label, &current, &choices, width)
                    .and_then(|index| choices.get(index).cloned())
            })
            .and_then(|chosen| advanced_options::setting_edit(row, &chosen))
        }
        _ => {
            let mut text = held
                .filter(|(option, _)| *option == row.option)
                .map_or_else(
                    || advanced_options::well_value(row).to_owned(),
                    |(_, text)| text.to_owned(),
                );
            let response = option_field(ui, shown, &tooltip, |ui| {
                super::defaulted_input(ui, label, &mut text, super::value_width(ui))
                    .on_hover_text(&tooltip)
            });
            if response.has_focus() {
                *open = Some((row.option, text));
            }
            None
        }
    }
}

/// One option's field: its label beside its control, and what the option
/// does, with its SPICE name, on hover.
fn option_field<R>(
    ui: &mut Ui,
    label: &str,
    tooltip: &str,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    super::field_cell(ui, label, Some(tooltip), add_control)
}

/// What hovering an option's well says: what the option does, in a designer's
/// words, its SPICE option name, and the value an empty well resolves to.
///
/// `preset` is the plan's own value for the option, or the engine-default
/// words where the plan states none.
fn option_tooltip(option: NumericOverrideOption, preset: &str) -> String {
    let default = if preset == advanced_options::ENGINE_ORIGIN || preset.trim().is_empty() {
        "Empty uses the engine's default.".to_owned()
    } else {
        format!("Default {preset}.")
    };
    format!("{} ({}). {default}", option_meaning(option), option.key())
}

/// One line on what an option does to the solve.
fn option_meaning(option: NumericOverrideOption) -> &'static str {
    use NumericOverrideOption as O;

    match option {
        O::Reltol => "Relative tolerance on the Newton update of voltages and currents",
        O::Abstol => "Absolute current tolerance for Newton convergence",
        O::Vntol => "Absolute voltage tolerance for Newton convergence",
        O::ResidualReltol => "Relative tolerance on the KCL residual for Newton convergence",
        O::Gmin => "Conductance added across every junction; 0 adds none",
        O::Rshunt => "Resistance from every node to ground, in ohms",
        O::Itl1 => "Maximum Newton iterations for the DC operating point",
        O::Itl4 => "Maximum Newton iterations per transient step",
        O::GminStepping => "Retry a failed operating point by stepping Gmin down",
        O::SourceStepping => "Retry a failed operating point by ramping the sources up",
        O::PseudoTransient => "Retry a failed operating point with a pseudo-transient ramp",
        O::ArcLength => "Retry a failed operating point with arc-length continuation",
        O::Damping => "How each Newton update is limited",
        O::Chgtol => "Charge floor in the truncation-error estimate",
        O::Trtol => "Truncation-error overestimate factor; larger allows longer steps",
        O::IntegrationMethod => "Integration method for time stepping",
        O::LteReltol => "Relative bound on the local truncation error per step",
        O::LteAbstol => "Absolute bound on the local truncation error per step",
        O::MinTimestep => "Smallest time step before the transient stops",
        O::MaximumTimestep => "Largest time step the transient may take",
        O::Pivrel => "Relative pivot threshold for the matrix factorization",
        O::Pivtol => "Smallest pivot the matrix factorization accepts",
        O::Solver => "Sparse matrix solver",
        O::Bypass => "Skip devices whose terminal voltages have not moved",
        O::BypassReltol => "Relative voltage change below which a device is skipped",
        O::BypassAbstol => "Voltage change below which a device is skipped",
        O::TransientNewtonReltol => "Relative tolerance on the Newton update within a step",
        O::TransientNewtonAbstol => "Absolute tolerance on the Newton update within a step",
        O::TransientNewtonUpdateBound => "Largest weighted Newton correction a step accepts",
        O::TransientNewtonResidualBound => "Largest residual norm a step accepts",
        O::TransientNewtonBudget => "Maximum Newton iterations per time step",
        O::TransientDeviceConvergence => {
            "Require every device to converge before a step is accepted"
        }
        O::TransientNoxSolver => "Solve each step's Newton iteration with NOX",
        O::StrobeInterval => "Interval between reported time points",
        O::OutputTimePoints => "Report at exactly these times, space or comma separated",
        O::RetainEverySignal => "Keep every node and branch signal, not only the saved outputs",
        O::HbInitialState => "How the first harmonic-balance iterate is built",
    }
}

/// The settings a chooser offers for one option, in the enum's own order.
///
/// Read out of the same enumerations the record parses against, so a chooser
/// cannot offer a setting the deck could not carry. The display name is what is
/// offered and what is committed: the record accepts either spelling and
/// renders the one a reader saw.
fn settings_of(option: NumericOverrideOption) -> Vec<String> {
    use crate::simulation::dialog::{
        DampingStrategy, HbTimeDomainMode, IntegrationMethod, MatrixSolver,
    };

    match option.value_kind() {
        OverrideValueKind::Method => IntegrationMethod::all()
            .iter()
            .map(|method| method.spice_name().to_owned())
            .collect(),
        OverrideValueKind::Damping => DampingStrategy::all()
            .iter()
            .map(|strategy| strategy.display_name().to_owned())
            .collect(),
        // The sentence, never the digit the deck carries: `TAHB=1` says
        // nothing a reader can choose between, and the record accepts either
        // spelling back. The engine's resting behaviour opens the list because
        // it is not one of the three modes — a chooser has no empty position,
        // so inheriting has to be a position.
        OverrideValueKind::TimeDomainMode => {
            std::iter::once(advanced_options::HB_DEFAULT_INITIAL_STATE.to_owned())
                .chain(
                    HbTimeDomainMode::all()
                        .iter()
                        .map(|mode| mode.display_name().to_owned()),
                )
                .collect()
        }
        // The automatic backend emits no key at all, so an analysis cannot
        // state it: removing the override is how one returns to automatic, and
        // a chooser that offered it would offer a departure from nothing.
        OverrideValueKind::Solver => MatrixSolver::all()
            .iter()
            .filter(|solver| solver.spice_name().is_some())
            .map(|solver| solver.display_name().to_owned())
            .collect(),
        _ => Vec::new(),
    }
}
