//! Signal sets: named sets of signals the reader saves with the project and
//! puts back on the plot in one step, from the browser's Sets menu.

use egui::Ui;

use crate::ui::accessibility::{counted, plural_suffix};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::documents::result_document::{AnalysisPresentationKey, ResultsParts};
use rspice_results::result_presentation::{
    ResultArtifactPresentationKey, SignalSet, SignalSetMember, SourceWaveformPresentationKey,
};
use rspice_results_ui::selection::ResultBrowserSelectionKey;

use crate::workbench::documents::result_document::signal_sets::{
    MAX_SIGNAL_SET_MEMBERS, MAX_SIGNAL_SETS, signal_set_index, signal_set_name,
};

use super::results_actions::set_result_quantities_ticked;
use super::results_rows::retained_result_artifacts;

/// The member a browser row names: the kind of analysis that retained it and
/// the name it is listed under.
fn member_of(state: &ResultsParts<'_>, key: &ResultBrowserSelectionKey) -> Option<SignalSetMember> {
    let runs = &state.model.simulation.retained.runs;
    match key {
        ResultBrowserSelectionKey::Waveform(key) => {
            let (run, analysis, _, waveform) = key.resolve(runs)?;
            Some(SignalSetMember {
                analysis: runs[run].analyses[analysis].analysis_type,
                name: waveform.name.clone(),
                artifact: false,
            })
        }
        ResultBrowserSelectionKey::Artifact(key) => {
            let (_, _, analysis) = key.resolve(runs)?;
            Some(SignalSetMember {
                analysis: analysis.analysis_type,
                name: key.canonical_name().to_owned(),
                artifact: true,
            })
        }
    }
}

/// Save `keys` as the set `name`. Saving under a name already in use
/// replaces that set's signals, as saving a file over one does.
pub(super) fn save_signal_set(
    state: &mut ResultsParts<'_>,
    name: &str,
    keys: &[ResultBrowserSelectionKey],
) -> Result<String, String> {
    let name = signal_set_name(name)?;
    let mut members = Vec::new();
    for member in keys.iter().filter_map(|key| member_of(state, key)) {
        if !members.contains(&member) {
            members.push(member);
        }
    }
    if members.is_empty() {
        return Err("Tick the signals the set should hold first.".to_owned());
    }
    members.truncate(MAX_SIGNAL_SET_MEMBERS);
    let count = counted(members.len(), "signal", "signals");
    let sets = &mut state.results.signal_sets;
    match signal_set_index(sets, &name) {
        Some(index) => {
            sets[index].members = members;
            Ok(format!("Saved {count} over the set {name}."))
        }
        None if sets.len() >= MAX_SIGNAL_SETS => Err(format!(
            "A project keeps at most {MAX_SIGNAL_SETS} signal sets. Delete one first."
        )),
        None => {
            sets.push(SignalSet {
                name: name.clone(),
                members,
            });
            Ok(format!("Saved {count} as the set {name}."))
        }
    }
}

/// Add `keys` to the set at `index`, keeping the signals it already holds.
pub(super) fn add_to_signal_set(
    state: &mut ResultsParts<'_>,
    index: usize,
    keys: &[ResultBrowserSelectionKey],
) -> Result<String, String> {
    let added = keys
        .iter()
        .filter_map(|key| member_of(state, key))
        .collect::<Vec<_>>();
    let set = state
        .results
        .signal_sets
        .get_mut(index)
        .ok_or_else(|| "That set no longer exists.".to_owned())?;
    let before = set.members.len();
    for member in added {
        if set.members.len() < MAX_SIGNAL_SET_MEMBERS && !set.members.contains(&member) {
            set.members.push(member);
        }
    }
    Ok(format!(
        "Added {} signals to the set {}.",
        set.members.len() - before,
        set.name
    ))
}

pub(super) fn rename_signal_set(
    state: &mut ResultsParts<'_>,
    index: usize,
    name: &str,
) -> Result<(), String> {
    let name = signal_set_name(name)?;
    let sets = &mut state.results.signal_sets;
    if signal_set_index(sets, &name).is_some_and(|existing| existing != index) {
        return Err(format!("A set named {name} already exists."));
    }
    let set = sets
        .get_mut(index)
        .ok_or_else(|| "That set no longer exists.".to_owned())?;
    set.name = name;
    Ok(())
}

pub(super) fn delete_signal_set(state: &mut ResultsParts<'_>, index: usize) {
    if index < state.results.signal_sets.len() {
        state.results.signal_sets.remove(index);
    }
}

/// Put the set at `index` on the plot of the active run, as its plot.
///
/// In every analysis of the active run whose kind the set names, the set's
/// signals go on and every other signal comes off; analyses the set does not
/// name are left as they are. A member the run did not retain is counted and
/// named, never matched by a near name.
pub(super) fn apply_signal_set(
    state: &mut ResultsParts<'_>,
    index: usize,
) -> Result<String, String> {
    let set = state
        .results
        .signal_sets
        .get(index)
        .cloned()
        .ok_or_else(|| "That set no longer exists.".to_owned())?;
    let simulation = &state.model.simulation;
    let run_index = simulation
        .active_run_index()
        .or_else(|| simulation.retained.runs.len().checked_sub(1))
        .ok_or_else(|| "There is no run to apply the set to.".to_owned())?;
    let run = &simulation.retained.runs[run_index];
    let mut plot = Vec::new();
    let mut found = std::collections::HashSet::new();
    for analysis in &run.analyses {
        if !set
            .members
            .iter()
            .any(|member| member.analysis == analysis.analysis_type)
        {
            continue;
        }
        let analysis_key = AnalysisPresentationKey::new(run.dataset_id, analysis);
        for waveform in &analysis.waveforms {
            let member = SignalSetMember {
                analysis: analysis.analysis_type,
                name: waveform.name.clone(),
                artifact: false,
            };
            let wanted = set.members.contains(&member);
            if wanted {
                found.insert(member);
            }
            plot.push((
                ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(
                    analysis_key,
                    waveform.name.clone(),
                )),
                wanted,
            ));
        }
        // Event nets and buses are the artifacts a set can hold; the
        // browser plots them as lanes.
        for artifact in retained_result_artifacts(analysis, analysis_key) {
            let canonical = artifact.identity.canonical_name().to_owned();
            if !super::results_rows::is_plottable_artifact(&canonical) {
                continue;
            }
            let member = SignalSetMember {
                analysis: analysis.analysis_type,
                name: canonical.clone(),
                artifact: true,
            };
            let wanted = set.members.contains(&member);
            if wanted {
                found.insert(member);
            }
            plot.push((
                ResultBrowserSelectionKey::Artifact(ResultArtifactPresentationKey::new(
                    analysis_key,
                    &canonical,
                )),
                wanted,
            ));
        }
    }
    // Off first, then on, so a net a bus shares comes out plotted.
    set_result_quantities_ticked(
        state,
        plot.iter()
            .filter(|(_, wanted)| !wanted)
            .map(|(key, _)| key),
        false,
    );
    set_result_quantities_ticked(
        state,
        plot.iter()
            .filter(|(_, wanted)| *wanted)
            .map(|(key, _)| key),
        true,
    );
    let plotted = counted(found.len(), "signal", "signals");
    let missing = set
        .members
        .iter()
        .filter(|member| !found.contains(*member))
        .map(|member| member_label(&member.name))
        .collect::<Vec<_>>();
    Ok(match missing.as_slice() {
        [] => format!("Plotted the set {}: {plotted}.", set.name),
        [one] => format!(
            "Plotted the set {}: {plotted}; this run did not keep {one}.",
            set.name
        ),
        [first, rest @ ..] => format!(
            "Plotted the set {}: {plotted}; this run did not keep {first} and {} more.",
            set.name,
            rest.len()
        ),
    })
}

/// The name a member is read under: an event net's or a bus's own name
/// rather than the canonical row name it is stored by.
fn member_label(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Why no new set can be saved while a project keeps as many as it can.
fn sets_full() -> String {
    format!("A project keeps at most {MAX_SIGNAL_SETS} signal sets. Delete one first.")
}

fn draft_id(salt: impl std::hash::Hash + std::fmt::Debug) -> egui::Id {
    egui::Id::new(("workbench.results.signal-set-draft", salt))
}

fn take_draft(ui: &Ui, id: egui::Id, initial: &str) -> String {
    ui.ctx()
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| initial.to_owned())
}

fn store_draft(ui: &Ui, id: egui::Id, draft: String) {
    ui.ctx().data_mut(|data| data.insert_temp(id, draft));
}

fn forget_draft(ui: &Ui, id: egui::Id) {
    ui.ctx().data_mut(|data| data.remove::<String>(id));
}

/// The Sets menu on the browser's scope band: save the ticked signals under
/// a name, and apply, extend, rename or delete each saved set.
pub(super) fn signal_sets_menu(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    ticked: &super::results::TickedQuantities,
    width: f32,
) {
    let count = state.results.signal_sets.len();
    let label = if count == 0 {
        "Sets".to_owned()
    } else {
        format!("Sets {count}")
    };
    let button = rspice_ui_kit::widgets::Button::new(&label)
        .menu()
        .min_width(width)
        .max_width(width)
        .show(ui)
        .on_hover_text("Named sets of signals, saved with the project");
    // A click into a name field must not close the menu it sits in, so the
    // menu closes on a click outside it and each action closes it itself.
    super::results::button_menu(
        &button,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| signal_sets_menu_body(ui, state, ticked),
    );
}

/// A name for a new set and the button that saves the ticked signals under
/// it. Whether it saved them, closing the menu it stands in.
pub(super) fn save_ticked_as_set(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    ticked: &super::results::TickedQuantities,
) -> bool {
    let new_id = draft_id("new");
    let mut draft = take_draft(ui, new_id, "");
    let mut save = false;
    // A new name past the number of sets a project keeps is refused before
    // it is pressed: a name already in use saves over its set.
    let full = state.results.signal_sets.len() >= MAX_SIGNAL_SETS
        && signal_set_name(&draft)
            .ok()
            .is_none_or(|name| signal_set_index(&state.results.signal_sets, &name).is_none());
    ui.add_space(rspice_ui_kit::widgets::MENU_FIELD_GAP);
    ui.horizontal(|ui| {
        let field = super::results_runs::refusable_menu_field(ui, new_id, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut draft)
                    .hint_text("New set name")
                    .font(theme::field_sans())
                    .desired_width(150.0),
            )
        });
        save |= field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let can_save = !ticked.is_empty() && !draft.trim().is_empty() && !full;
        let button = ui.add_enabled(can_save, egui::Button::new("Save"));
        let button = if ticked.is_empty() {
            button.on_disabled_hover_text("Tick the signals the set should hold first")
        } else if full {
            button.on_disabled_hover_text(sets_full())
        } else {
            button.on_hover_text(format!(
                "Save the {} ticked signal{}",
                ticked.len(),
                plural_suffix(ticked.len())
            ))
        };
        save |= button.clicked();
    });
    ui.add_space(rspice_ui_kit::widgets::MENU_FIELD_GAP);
    if save {
        let ordered = ticked.ordered(state);
        match save_signal_set(state, &draft, ordered) {
            Ok(message) => {
                state.workbench.prompt(message);
                forget_draft(ui, new_id);
                super::results_runs::forget_refusal(ui, new_id);
                ui.close();
                return true;
            }
            // The name stays in the field, with why under it.
            Err(error) => super::results_runs::refuse_field(ui, new_id, draft.clone(), error),
        }
    }
    store_draft(ui, new_id, draft);
    false
}

fn signal_sets_menu_body(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    ticked: &super::results::TickedQuantities,
) {
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(220.0);
    if save_ticked_as_set(ui, state, ticked) {
        return;
    }
    ui.separator();
    if state.results.signal_sets.is_empty() {
        ui.label(
            egui::RichText::new("No saved sets. Tick signals, name them, and save.")
                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                .color(t.color.text_dim),
        );
        return;
    }
    let sets = state
        .results
        .signal_sets
        .iter()
        .map(|set| (set.name.clone(), set.members.len()))
        .collect::<Vec<_>>();
    for (index, (name, members)) in sets.into_iter().enumerate() {
        rspice_ui_kit::widgets::menu_button(ui, format!("{name} · {members}"), |ui| {
            signal_set_submenu(ui, state, ticked, index, &name);
        });
    }
}

fn signal_set_submenu(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    ticked: &super::results::TickedQuantities,
    index: usize,
    name: &str,
) {
    let apply = ui.add_enabled(
        !state.model.simulation.retained.runs.is_empty(),
        egui::Button::new("Apply"),
    );
    let apply = if state.model.simulation.retained.runs.is_empty() {
        use rspice_ui_kit::widgets::MenuRowReason;
        apply.menu_row_reason("There is no run to apply the set to.")
    } else {
        apply.on_hover_text("Plot exactly this set in the active run")
    };
    if apply.clicked() {
        let applied = apply_signal_set(state, index);
        let _ = state.workbench.report(applied);
        ui.close();
        return;
    }
    let add = ui.add_enabled(
        !ticked.is_empty(),
        egui::Button::new(format!("Add the {} ticked", ticked.len())),
    );
    if add.clicked() {
        let ordered = ticked.ordered(state);
        let added = add_to_signal_set(state, index, ordered);
        let _ = state.workbench.report(added);
        ui.close();
        return;
    }
    ui.separator();
    let rename_id = draft_id(("rename", index));
    let mut draft = take_draft(ui, rename_id, name);
    ui.add_space(rspice_ui_kit::widgets::MENU_FIELD_GAP);
    let field = super::results_runs::refusable_menu_field(ui, rename_id, |ui| {
        ui.add(
            egui::TextEdit::singleline(&mut draft)
                .font(theme::field_sans())
                .desired_width(160.0),
        )
    });
    let field = field.on_hover_text("Rename: type a name and press Enter");
    ui.add_space(rspice_ui_kit::widgets::MENU_FIELD_GAP);
    if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        match rename_signal_set(state, index, &draft) {
            Ok(()) => {
                forget_draft(ui, rename_id);
                super::results_runs::forget_refusal(ui, rename_id);
                ui.close();
                return;
            }
            // The name stays in the field, with why under it.
            Err(error) => super::results_runs::refuse_field(ui, rename_id, draft.clone(), error),
        }
    }
    store_draft(ui, rename_id, draft);
    ui.separator();
    if ui.button("Delete").clicked() {
        delete_signal_set(state, index);
        forget_draft(ui, rename_id);
        state.workbench.prompt(format!("Deleted the set {name}."));
        ui.close();
    }
}

/// "Add to set" on a row's menu: every saved set, and a new one named after
/// the row.
pub(super) fn add_to_set_menu(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    key: &ResultBrowserSelectionKey,
) {
    rspice_ui_kit::widgets::menu_button(ui, "Add to set", |ui| {
        let sets = state
            .results
            .signal_sets
            .iter()
            .map(|set| set.name.clone())
            .collect::<Vec<_>>();
        for (index, name) in sets.iter().enumerate() {
            if ui.button(name).clicked() {
                let added = add_to_signal_set(state, index, std::slice::from_ref(key));
                let _ = state.workbench.report(added);
                ui.close();
            }
        }
        if !sets.is_empty() {
            ui.separator();
        }
        let full = sets.len() >= MAX_SIGNAL_SETS;
        let new_set = ui.add_enabled(!full, egui::Button::new("New set"));
        if full {
            use rspice_ui_kit::widgets::MenuRowReason;
            let _ = new_set.clone().menu_row_reason(sets_full());
        }
        if new_set.clicked() {
            let base = member_of(state, key).map_or_else(
                || "Signals".to_owned(),
                |member| member_label(&member.name).to_owned(),
            );
            let mut name = base.clone();
            let mut suffix = 2;
            while signal_set_index(&state.results.signal_sets, &name).is_some() {
                name = format!("{base} {suffix}");
                suffix += 1;
            }
            let saved = save_signal_set(state, &name, std::slice::from_ref(key));
            let _ = state.workbench.report(saved);
            ui.close();
        }
    });
}
