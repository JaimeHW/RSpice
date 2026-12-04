//! The rows an analysis form draws for the analyses it builds on: the
//! prerequisite bindings its Uses rows show and the operating point a
//! periodic solve starts from.

use egui::Ui;

pub(in crate::workbench::surfaces::simulate) fn prerequisite_rows(
    ui: &mut Ui,
    selected: &super::super::SelectedAnalysis,
) -> Option<super::super::AnalysisAction> {
    let mut requested = None;
    let optional = selected.kind.optional_prerequisites();
    for prerequisite in selected
        .prerequisite_roles
        .iter()
        .filter(|prerequisite| !optional.contains(prerequisite))
    {
        let field = uses_field(selected, *prerequisite);
        if field.options.is_empty() {
            // A switched-off analysis blocks nothing yet, so its empty field
            // is stated, not warned about.
            let row = if field.bound || !selected.enabled {
                super::super::property_row(ui, "Uses", &field.current)
            } else {
                super::super::property_row_problem(
                    ui,
                    "Uses",
                    &field.current,
                    Some(super::super::Problem::Warning),
                )
            };
            super::refusal_under(ui, "Uses", &row);
            continue;
        }
        let labels = field
            .options
            .iter()
            .map(|(label, _)| label.clone())
            .collect::<Vec<_>>();
        let picked = select_row(ui, selected, *prerequisite, "Uses", &field.current, &labels);
        super::refusal_under(ui, "Uses", &picked.response);
        if let Some(index) = picked.picked
            && let Some((_, asked)) = field.options.get(index)
        {
            requested = Some(*asked);
        }
    }
    for prerequisite in optional {
        if let Some(asked) = start_from_row(ui, selected, *prerequisite) {
            requested = Some(asked);
        }
    }
    requested
}

/// The "Uses" field of one role an analysis reads: what it shows, and what
/// each of its options asks for.
pub(in crate::workbench::surfaces::simulate) struct UsesField {
    /// The analysis it uses, by name, or the reason it cannot run yet.
    pub(in crate::workbench::surfaces::simulate) current: String,
    pub(in crate::workbench::surfaces::simulate) bound: bool,
    pub(in crate::workbench::surfaces::simulate) options:
        Vec<(String, super::super::AnalysisAction)>,
}

/// The compatible analyses in this test by name, each rebinding the role,
/// and the one action that makes the analysis runnable where picking one of
/// them does not ("Add Periodic steady state", "Enable PSS 1"). A periodic
/// small-signal analysis lists the periodic solves of both families in one
/// field, and picking one picks its family.
pub(in crate::workbench::surfaces::simulate) fn uses_field(
    selected: &super::super::SelectedAnalysis,
    prerequisite: crate::simulation::plan::AnalysisKind,
) -> UsesField {
    let carriers = selected.draft.periodic_carrier_kinds();
    let kinds = if carriers.contains(&prerequisite) {
        carriers
    } else {
        std::slice::from_ref(&prerequisite)
    };
    // A binding whose analysis is gone reads as no binding: the field is empty
    // and says what the analysis needs.
    let bound = selected
        .dependencies
        .iter()
        .find(|dependency| kinds.contains(&dependency.prerequisite()))
        .and_then(|dependency| {
            selected
                .dependency_names
                .iter()
                .find(|(id, _)| *id == dependency.target())
        })
        .map(|(_, name)| name.clone());
    let current = bound
        .clone()
        .unwrap_or_else(|| format!("needs {}", super::super::prerequisite_need(prerequisite)));
    let mut options = selected
        .prerequisite_candidates
        .iter()
        .filter(|(kind, _)| kinds.contains(kind))
        .flat_map(|(kind, candidates)| {
            candidates.iter().map(|candidate| {
                (
                    candidate.label.clone(),
                    super::super::AnalysisAction::BindDependency {
                        prerequisite: *kind,
                        target: candidate.id,
                    },
                )
            })
        })
        .collect::<Vec<_>>();
    let candidates_empty = options.is_empty();
    // Picking a listed analysis is the fix while none is bound; otherwise the
    // repair is offered beside them: add, enable or move one, or switch on
    // what the one it uses needs itself.
    if (bound.is_some() || candidates_empty)
        && let Some(label) = &selected.repair_label
    {
        options.push((
            label.clone(),
            super::super::AnalysisAction::RepairDependencies,
        ));
    }
    UsesField {
        current,
        bound: bound.is_some(),
        options,
    }
}

/// The DC point a PSS, HB or QPSS starts from: its own solve, or the solution
/// of an operating point earlier in this test.
fn start_from_row(
    ui: &mut Ui,
    selected: &super::super::SelectedAnalysis,
    prerequisite: crate::simulation::plan::AnalysisKind,
) -> Option<super::super::AnalysisAction> {
    const OWN: &str = "Own DC solve";
    let candidates = selected
        .prerequisite_candidates
        .iter()
        .find_map(|(kind, candidates)| (*kind == prerequisite).then_some(candidates.as_slice()))
        .unwrap_or_default();
    let bound = selected
        .dependencies
        .iter()
        .find(|dependency| dependency.prerequisite() == prerequisite);
    if candidates.is_empty() && bound.is_none() {
        let row = super::super::property_row(ui, "Start from", OWN).on_hover_text(
            "It finds its own DC point. An operating point earlier in this test can seed it instead.",
        );
        super::refusal_under(ui, "Start from", &row);
        return None;
    }
    let current = bound.map_or(OWN, |dependency| {
        selected
            .dependency_names
            .iter()
            .find(|(id, _)| *id == dependency.target())
            .map_or("missing analysis", |(_, name)| name.as_str())
    });
    let options = std::iter::once(OWN.to_owned())
        .chain(candidates.iter().map(|candidate| candidate.label.clone()))
        .collect::<Vec<_>>();
    let picked = select_row(ui, selected, prerequisite, "Start from", current, &options);
    super::refusal_under(ui, "Start from", &picked.response);
    match picked.picked? {
        0 => bound.map(|_| super::super::AnalysisAction::StartFromOwnSolve { prerequisite }),
        index => candidates.get(index - 1).map(|candidate| {
            super::super::AnalysisAction::BindDependency {
                prerequisite,
                target: candidate.id,
            }
        }),
    }
}

/// One labelled select among the editor's rows, answering the option picked
/// and the control, which a followed finding about the row gives the
/// keyboard.
fn select_row(
    ui: &mut Ui,
    selected: &super::super::SelectedAnalysis,
    prerequisite: crate::simulation::plan::AnalysisKind,
    label: &str,
    current: &str,
    options: &[String],
) -> crate::ui::widgets::SelectOutput {
    let salt = format!(
        "analysis.{}.prerequisite.{}",
        selected.id,
        prerequisite.stable_id()
    );
    rspice_ui_kit::panels::property_row_control(ui, label, |ui| {
        let width = super::choice_width(ui);
        crate::ui::widgets::select_with_response(ui, &salt, label, current, options, width)
    })
}
