//! The recovery and safe-mode pages.
//!
//! A recovery candidate is presented with the exact contract it would restore
//! — the source it came from, when it was captured, and what it does not
//! include — because recovering is a decision the engineer has to make with
//! full knowledge, not a convenience. Safe mode states which features it
//! disables rather than starting silently degraded.

use super::*;

pub(super) fn recovery_page(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    action: &mut Option<LauncherAction>,
    layout: LauncherLayout,
) {
    let t = Tokens::get(ui.ctx());
    launcher_page_heading(
        ui,
        "Recovery",
        Some("Recovery opens a comparison copy and never overwrites the saved project."),
        layout,
        None,
    );
    // With nothing listed, the one action that applies is Safe mode: the
    // others act on a selection there cannot be.
    let empty = cx.platform.recovery_catalog.candidates.is_empty()
        && cx.platform.recovery_catalog.projects.is_empty();
    let footer_buttons: &[(&str, bool)] = if empty {
        &[("Safe mode\u{2026}", false)]
    } else {
        &[
            ("Discard selected autosave…", false),
            ("Safe mode\u{2026}", false),
            #[cfg(not(target_arch = "wasm32"))]
            ("Save as new project\u{2026}", false),
            ("Open recovery comparison", true),
        ]
    };
    let footer_height = launcher_footer_reserve(ui, layout, footer_buttons);
    let regions = launcher_page_regions(ui, footer_height);
    let mut body_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(regions.body)
            .layout(egui::Layout::top_down(Align::Min)),
    );
    egui::ScrollArea::vertical()
        .id_salt("workbench.project_launcher.recovery")
        .auto_shrink([false, false])
        .show(&mut body_ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    // The notice is neutral text in an untinted box. A
                    // warning is the one notice that earns a mark.
                    if let Some(notice) =
                        cx.platform.recovery_catalog.notice.clone()
                    {
                        Frame::new()
                            .stroke(Stroke::new(1.0, t.color.border))
                            .corner_radius(t.radius)
                            .inner_margin(Margin::symmetric(12, 9))
                            .outer_margin(Margin::symmetric(16, 10))
                            .show(ui, |ui| match notice.tone {
                                RecoveryNoticeTone::Warning => {
                                    problem_line(ui, Problem::Warning, &notice.message);
                                }
                                RecoveryNoticeTone::Info => {
                                    ui.label(
                                        egui::RichText::new(notice.message)
                                            .font(theme::sans(tokens::FS_1, FontWeight::Medium))
                                            .color(t.color.text),
                                    );
                                }
                            });
                    }

                    let candidates = cx.platform
                        .recovery_catalog
                        .candidates
                        .clone();
                    let projects = cx.platform.recovery_catalog.projects.clone();
                    let selected = cx.platform
                        .recovery_catalog
                        .selected_checkpoint
                        .clone();
                    // "No interrupted work found" while the search is still
                    // running would be a claim it has not yet made.
                    let searching = cx.platform.recovery_catalog.discovering();
                    Frame::new()
                        .inner_margin(Margin::symmetric(16, 0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            if candidates.is_empty() && projects.is_empty() {
                                Frame::new()
                                    .inner_margin(Margin::symmetric(18, 28))
                                    .show(ui, |ui| {
                                        ui.vertical_centered(|ui| {
                                            ui.label(
                                                egui::RichText::new(if searching {
                                                    "Looking for autosaves\u{2026}"
                                                } else {
                                                    "No interrupted work found"
                                                })
                                                    .font(theme::sans(
                                                        tokens::FS_2,
                                                        FontWeight::SemiBold,
                                                    ))
                                                    .color(t.color.text),
                                            );
                                            if searching {
                                                return;
                                            }
                                            ui.label(
                                                egui::RichText::new(
                                                    "No recent project has a checkpoint, and no recent drawing left an autosave.",
                                                )
                                                .font(theme::sans(
                                                    tokens::FS_1,
                                                    FontWeight::Regular,
                                                ))
                                                .color(t.color.text_dim),
                                            );
                                        });
                                    });
                            } else {
                                for candidate in candidates {
                                    let is_selected =
                                        selected.as_ref() == Some(&candidate.checkpoint);
                                    let row = recovery_row(ui, &candidate, is_selected, layout);
                                    if response_activated(ui, &row) {
                                        cx.platform
                                            .recovery_catalog
                                            .select(candidate.checkpoint.clone());
                                    }
                                    ui.painter().hline(
                                        ui.max_rect().x_range(),
                                        ui.cursor().top(),
                                        Stroke::new(1.0, t.color.border),
                                    );
                                }
                            }
                        });

                    #[cfg(not(target_arch = "wasm32"))]
                    if !projects.is_empty() {
                        project_checkpoints(ui, cx, &projects);
                    }

                    if let Some(candidate) = cx.platform
                        .recovery_catalog
                        .selected()
                        .cloned()
                    {
                        recovery_contract(ui, &candidate, layout);
                    }
        });

    const NO_MANIFEST_ADVISORY: &str = "RSpice cannot tell that it wrote this autosave, so it is not deleted from here. Open the comparison instead.";

    let selected = cx.platform.recovery_catalog.selected().cloned();
    launcher_page_footer(ui, layout, regions.footer, |ui| {
        if empty {
            if Button::new("Safe mode\u{2026}").show(ui).clicked() {
                *action = Some(LauncherAction::Page(ProjectLauncherPage::SafeMode));
            }
            return;
        }
        let can_discard = selected
            .as_ref()
            .is_some_and(RecoveryCandidate::can_discard);
        let discard = Button::new("Discard selected autosave…")
            .enabled(can_discard)
            .show(ui);
        let discard = if selected
            .as_ref()
            .is_some_and(RecoveryCandidate::has_no_ownership_manifest)
        {
            // The advisory has to read whether or not Discard is enabled; each
            // call is inert in the other state.
            discard
                .on_hover_text(NO_MANIFEST_ADVISORY)
                .on_disabled_hover_text(NO_MANIFEST_ADVISORY)
        } else {
            discard
        };
        if discard.clicked()
            && let Some(candidate) = selected.clone()
        {
            *action = Some(LauncherAction::RequestDiscard(candidate));
        }
        if Button::new("Safe mode\u{2026}").show(ui).clicked() {
            *action = Some(LauncherAction::Page(ProjectLauncherPage::SafeMode));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let project_checkpoint = cx
            .platform
            .recovery_catalog
            .selected_project_checkpoint()
            .cloned();
        #[cfg(not(target_arch = "wasm32"))]
        let save = Button::new("Save as new project\u{2026}")
            .enabled(project_checkpoint.is_some())
            .show(ui)
            .on_disabled_hover_text("Select a project checkpoint to save it as a new project");
        #[cfg(not(target_arch = "wasm32"))]
        let is_project_checkpoint = project_checkpoint.is_some();
        #[cfg(target_arch = "wasm32")]
        let is_project_checkpoint = false;
        #[cfg(not(target_arch = "wasm32"))]
        if save.clicked()
            && let Some(checkpoint) = project_checkpoint
        {
            cx.platform.recovery_catalog.save_as_new_project = Some(checkpoint);
            ui.ctx().request_repaint();
        }
        let recoverable = selected
            .as_ref()
            .is_some_and(|candidate| candidate.integrity.is_recoverable());
        // Kept from the last refresh or selection: working it out reads the
        // saved project. Opening the comparison works it out again first.
        let replacement_block_reason = recoverable
            .then(|| {
                cx.platform
                    .recovery_catalog
                    .replacement_block_reason(cx.model)
                    .map(str::to_owned)
            })
            .flatten();
        let response = Button::new("Open recovery comparison")
            .accent()
            .enabled(recoverable && replacement_block_reason.is_none())
            .show(ui);
        let response = if let Some(reason) = replacement_block_reason {
            response.on_disabled_hover_text(reason)
        } else if !recoverable && selected.is_some() {
            response.on_disabled_hover_text("The selected autosave could not be read intact")
        } else if is_project_checkpoint {
            response.on_disabled_hover_text(
                "A project checkpoint opens as a project of its own. Save it as a new project to open it.",
            )
        } else {
            response
        };
        if response.clicked()
            && let Some(candidate) = selected
        {
            // Whatever the open finds is what the next frame shows.
            cx.platform.recovery_catalog.forget_replacement_block();
            *action = Some(LauncherAction::Recover(candidate));
        }
    });
}

/// The checkpoints kept beside each recent project's file, a group per
/// project: what is left of a project whose file will not open. Selecting one
/// offers it as a new project; Enter or a double-click saves it as one.
#[cfg(not(target_arch = "wasm32"))]
fn project_checkpoints(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    projects: &[crate::workbench::lifecycle::recovery::RecentProjectCheckpoints],
) {
    use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, Group, RowKey, SortKey};

    let t = Tokens::get(ui.ctx());
    Frame::new()
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 16,
            bottom: 6,
        })
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new("Project checkpoints")
                    .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                    .color(t.color.text),
            );
        });
    let rows = projects
        .iter()
        .flat_map(|project| &project.checkpoints)
        .collect::<Vec<_>>();
    let keys = rows
        .iter()
        .map(|checkpoint| RowKey::Text(checkpoint.checkpoint_id().to_string()))
        .collect::<Vec<_>>();
    let mut first_row = 0;
    let groups = projects
        .iter()
        .map(|project| {
            let group = Group::new(
                format!("{} \u{b7} {}", project.name(), project.project.display()),
                first_row,
            );
            first_row += project.checkpoints.len();
            group
        })
        .collect::<Vec<_>>();
    let columns = [
        Column::name("Checkpoint", 180.0),
        Column::words("Taken", 260.0),
        Column::number("Size", 90.0).tooltip(
            "With the results it reads. Checkpoints that read the same results share them on disk.",
        ),
    ];
    let now_unix_ms = crate::time_compat::checked_unix_time_ms().ok();
    let catalog = &mut cx.platform.recovery_catalog;
    let response = Frame::new()
        .inner_margin(Margin::symmetric(16, 0))
        .show(ui, |ui| {
            DataTable::new(
                "workbench.project_launcher.recovery.projects",
                &columns,
                rows.len(),
            )
            .state(&mut catalog.project_table)
            .keys(&keys)
            .groups(&groups)
            .show(ui, |row| {
                let checkpoint = rows[row];
                let created = checkpoint.created_unix_ms();
                let taken = crate::time_compat::local_stamp(created);
                let taken = match now_unix_ms.and_then(|now| now.checked_sub(created)) {
                    Some(age) => format!(
                        "{taken} \u{b7} {}",
                        crate::time_compat::relative_age(std::time::Duration::from_millis(age))
                    ),
                    None => taken,
                };
                let size = checkpoint
                    .snapshot_byte_len()
                    .saturating_add(checkpoint.results_bytes());
                vec![
                    Cell::text(checkpoint.title()),
                    Cell::text(taken),
                    Cell::number(rspice_simulation_contract::run_set::format_bytes(size))
                        .sort_by(SortKey::Number(size as f64)),
                ]
            })
        })
        .inner;
    if response.selection_changed && catalog.project_table.selection.is_some() {
        catalog.project_checkpoint_selected();
    }
    if let Some(row) = response.activate {
        catalog.save_as_new_project = Some(rows[row].clone());
        ui.ctx().request_repaint();
    }
}

pub(super) fn recovery_row(
    ui: &mut Ui,
    candidate: &RecoveryCandidate,
    selected: bool,
    layout: LauncherLayout,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (row_height, lines) = super::two_line_row_height(ui);
    let response = Frame::new()
        .fill(if selected {
            t.color.bg_hover
        } else {
            egui::Color32::TRANSPARENT
        })
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_height(row_height);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 11.0;
                let (radio_rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                ui.painter().circle_stroke(
                    radio_rect.center(),
                    6.0,
                    Stroke::new(
                        1.0,
                        if selected {
                            t.color.accent
                        } else {
                            t.color.border_strong
                        },
                    ),
                );
                if selected {
                    ui.painter()
                        .circle_filled(radio_rect.center(), 3.0, t.color.accent);
                }

                let trailing_width = if layout.compact { 64.0 } else { 211.0 };
                let content_width = (ui.available_width() - trailing_width - 11.0).max(1.0);
                ui.allocate_ui_with_layout(
                    vec2(content_width, row_height),
                    egui::Layout::top_down(Align::Min).with_cross_align(Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = super::LINE_GAP;
                        ui.add_space((row_height - lines) * 0.5);
                        ui.label(
                            egui::RichText::new(format!(
                                "{} · interrupted session",
                                candidate.display_name
                            ))
                            .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                            .color(t.color.text),
                        );
                        ui.label(
                            egui::RichText::new(recovery_summary(candidate))
                                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                                .color(t.color.text_dim),
                        );
                    },
                );
                if !layout.compact {
                    ui.add_sized(
                        [130.0, row_height],
                        egui::Label::new(
                            egui::RichText::new(&candidate.age)
                                .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                                .color(t.color.text_faint),
                        ),
                    );
                }
                // An autosave that reads intact is the ordinary row and says
                // nothing; one that does not earns a failure mark.
                let (state, problem) = candidate_state(candidate.integrity.is_recoverable());
                let (cell, _) = ui.allocate_exact_size(
                    vec2(if layout.compact { 64.0 } else { 70.0 }, row_height),
                    Sense::hover(),
                );
                let galley = ui.painter().layout_no_wrap(
                    state.to_owned(),
                    theme::sans(tokens::FS_2, FontWeight::Regular),
                    t.color.text_dim,
                );
                use crate::ui::widgets::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE};
                let mark_advance = if problem.is_some() {
                    PROBLEM_MARK_ADVANCE
                } else {
                    0.0
                };
                let left = cell.center().x - (mark_advance + galley.size().x) * 0.5;
                if let Some(problem) = problem {
                    paint_problem_mark(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(left + PROBLEM_MARK_SIDE * 0.5, cell.center().y),
                            Vec2::splat(PROBLEM_MARK_SIDE),
                        ),
                        problem,
                    );
                }
                ui.painter().galley(
                    egui::pos2(left + mark_advance, cell.center().y - galley.size().y * 0.5),
                    galley,
                    t.color.text_dim,
                );
            });
        })
        .response
        .interact(Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::RadioButton,
            ui.is_enabled(),
            selected,
            format!("Select the autosave of {}", candidate.display_name),
        )
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_description(recovery_summary(candidate));
    });
    theme::paint_focus_ring(ui, &response, response.rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// An autosave's state word and the mark it earns: one that reads intact is
/// the ordinary case and says nothing, one that does not is a failure.
fn candidate_state(recoverable: bool) -> (&'static str, Option<Problem>) {
    if recoverable {
        ("", None)
    } else {
        ("unreadable", Some(Problem::Failure))
    }
}

pub(super) fn recovery_summary(candidate: &RecoveryCandidate) -> String {
    integrity_summary(&candidate.integrity)
}

/// What the autosave holds, plus the saved version only when it is not the
/// ordinary exact match. An autosave listed as recoverable read intact, so
/// saying "verified" would only report success.
pub(super) fn integrity_summary(integrity: &RecoveryIntegrity) -> String {
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    match integrity {
        RecoveryIntegrity::Verified {
            baseline_available,
            baseline_note,
            components,
            wires,
            changed_objects,
        } => {
            let delta = changed_objects.map_or_else(
                || "change count unavailable".to_owned(),
                |changed| count(changed, "structural change", "structural changes"),
            );
            let mut summary = format!(
                "{} · {} · {delta}",
                count(*components, "component", "components"),
                count(*wires, "wire", "wires"),
            );
            if !baseline_available {
                summary.push_str(" · saved version unavailable");
            } else if baseline_note.is_some() {
                summary.push_str(" · saved version changed since");
            }
            summary
        }
        RecoveryIntegrity::Invalid(error) => error.clone(),
    }
}

pub(super) fn recovery_contract(
    ui: &mut Ui,
    candidate: &RecoveryCandidate,
    layout: LauncherLayout,
) {
    let t = Tokens::get(ui.ctx());
    Frame::new()
        .outer_margin(Margin::symmetric(16, 15))
        .show(ui, |ui| {
            ui.painter().hline(
                ui.max_rect().x_range(),
                ui.cursor().top(),
                Stroke::new(1.0, t.color.border),
            );
            recovery_contract_row(
                ui,
                "Saved source",
                &candidate.original.display().to_string(),
                layout,
            );
            // The autosave's own path is a UUID-named file inside RSpice's
            // bookkeeping; the list above picks one by its age.
            match &candidate.integrity {
                RecoveryIntegrity::Verified { baseline_note, .. } => {
                    // "Recommended action" said what the two buttons under it
                    // already do. Only an unexpected saved version has a row.
                    if let Some(note) = baseline_note {
                        recovery_contract_row(ui, "Saved version", note, layout);
                    }
                }
                RecoveryIntegrity::Invalid(error) => {
                    recovery_contract_row(ui, "Problem", error, layout);
                }
            }
        });
}

/// Width of the label column in a desktop recovery contract row.
pub(super) const RECOVERY_CONTRACT_LABEL_COLUMN: f32 = 170.0;

pub(super) fn recovery_contract_row(ui: &mut Ui, label: &str, value: &str, layout: LauncherLayout) {
    let t = Tokens::get(ui.ctx());
    if layout.phone {
        // The mockup collapses the two-column grid into two ruled cells, not
        // one card-like stacked row.
        for (text, strong) in [(label, true), (value, false)] {
            Frame::new()
                .inner_margin(Margin::symmetric(9, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(18.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(text)
                                .font(theme::sans(
                                    tokens::FS_2,
                                    if strong {
                                        FontWeight::SemiBold
                                    } else {
                                        FontWeight::Regular
                                    },
                                ))
                                .color(if strong {
                                    t.color.text_dim
                                } else {
                                    t.color.text
                                }),
                        )
                        .wrap(),
                    );
                });
            ui.painter().hline(
                ui.max_rect().x_range(),
                ui.cursor().top(),
                Stroke::new(1.0, t.color.border),
            );
        }
        return;
    }
    Frame::new()
        .inner_margin(Margin::symmetric(9, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let add_label = |ui: &mut Ui| {
                ui.label(
                    egui::RichText::new(label)
                        .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                        .color(t.color.text_dim),
                );
            };
            let add_value = |ui: &mut Ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(value)
                            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                            .color(t.color.text),
                    )
                    .wrap(),
                );
            };
            // The label cell keeps its full column even when the label is
            // shorter, so every value starts on the same line; a sized
            // allocation alone shrinks to the label and the value ran into it.
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(
                    vec2(RECOVERY_CONTRACT_LABEL_COLUMN, 18.0),
                    egui::Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_size(vec2(RECOVERY_CONTRACT_LABEL_COLUMN, 18.0));
                        add_label(ui);
                    },
                );
                add_value(ui);
            });
        });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        Stroke::new(1.0, t.color.border),
    );
}

pub(super) fn safe_mode_page(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    action: &mut Option<LauncherAction>,
    layout: LauncherLayout,
) {
    launcher_page_heading(
        ui,
        "Safe mode",
        Some("Changes apply to this launch only."),
        layout,
        None,
    );
    let active = cx.model.safe_mode.active;
    // Starting is refused while safe mode is already on, so the disabled
    // control says what is true rather than offering the start again.
    let start_label = if active {
        "Safe mode active"
    } else {
        "Start RSpice in safe mode"
    };
    // A build with no folder to reveal (the browser) shows no button for it.
    let diagnostics_button =
        diagnostics_folder_supported().then_some(("Open diagnostic folder", false));
    let footer_buttons: Vec<_> = diagnostics_button
        .into_iter()
        .chain([(start_label, true)])
        .collect();
    let footer_height = launcher_footer_reserve(ui, layout, &footer_buttons);
    let regions = launcher_page_regions(ui, footer_height);
    let mut body_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(regions.body)
            .layout(egui::Layout::top_down(Align::Min)),
    );
    egui::ScrollArea::vertical()
        .id_salt("workbench.project_launcher.safe-mode")
        .auto_shrink([false, false])
        .show(&mut body_ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.add_enabled_ui(!active, |ui| {
                safe_mode_option(
                    ui,
                    &mut cx.model.safe_mode.draft.isolate_prior_documents,
                    "Do not reopen prior documents",
                    "Start in the empty workbench with project files closed.",
                );
                safe_mode_option(
                    ui,
                    &mut cx.model.safe_mode.draft.reset_layout,
                    "Reset dock and monitor geometry",
                    "Recover panels and windows to the primary display.",
                );
                safe_mode_option(
                    ui,
                    &mut cx.model.safe_mode.draft.open_project_read_only,
                    "Open project read-only",
                    "Prevent working-document writes while diagnosing content.",
                );
            });
        });

    let options = cx.model.safe_mode.draft;
    launcher_page_footer(ui, layout, regions.footer, |ui| {
        if diagnostics_folder_supported()
            && Button::new("Open diagnostic folder").show(ui).clicked()
        {
            *action = Some(LauncherAction::OpenDiagnosticsFolder);
        }
        let response = Button::new(start_label)
            .accent()
            .enabled(!active && options.has_effect())
            .show(ui);
        let response = if active {
            response.on_disabled_hover_text("Safe mode lasts until RSpice restarts")
        } else if !options.has_effect() {
            response.on_disabled_hover_text("Select at least one isolation option")
        } else {
            response
        };
        if response.clicked() {
            *action = Some(LauncherAction::StartSafeMode(options));
        }
    });
}

pub(super) fn safe_mode_option(ui: &mut Ui, checked: &mut bool, title: &str, detail: &str) {
    let t = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let text_color = if enabled {
        t.color.text
    } else {
        t.color.text_faint
    };
    let (row_rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width().max(1.0), two_line_row_height(ui).0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let content_rect = safe_mode_option_content_rect(row_rect);
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(content_rect)
            .layout(egui::Layout::left_to_right(Align::Center)),
    );
    row.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 11.0;
        let (check_rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        let box_rect = Rect::from_center_size(check_rect.center(), Vec2::splat(13.0));
        ui.painter().rect(
            box_rect,
            t.radius.min(2.0),
            if *checked {
                t.color.accent
            } else {
                t.color.bg_inset
            },
            Stroke::new(
                1.0,
                if *checked {
                    t.color.accent
                } else {
                    t.color.border_strong
                },
            ),
            egui::StrokeKind::Inside,
        );
        if *checked {
            Icon::Check.paint(ui.painter(), box_rect.shrink(2.0), t.color.accent_ink);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            // Painted, not labels: a label over the row takes the presses on its text.
            crate::workbench::design_system::painted_label(
                ui,
                egui::RichText::new(title)
                    .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                    .color(text_color),
                egui::TextWrapMode::Wrap,
            );
            crate::workbench::design_system::painted_label(
                ui,
                egui::RichText::new(detail)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(if enabled {
                        t.color.text_dim
                    } else {
                        t.color.text_faint
                    }),
                egui::TextWrapMode::Wrap,
            );
        });
    });
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, *checked, title));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_description(detail);
    });
    theme::paint_focus_ring(ui, &response, response.rect);
    if enabled && response_activated(ui, &response) {
        *checked = !*checked;
    }
    ui.painter().hline(
        row_rect.x_range(),
        row_rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
}

pub(super) fn safe_mode_option_content_rect(row: Rect) -> Rect {
    row.shrink2(vec2(SAFE_MODE_OPTION_HORIZONTAL_INSET, 0.0))
}

/// A page's heading actions. The flag asks for reverse allocation, which a
/// right-to-left track needs to keep the actions in their reading order.
type HeadingActions<'a> = &'a mut dyn FnMut(&mut Ui, bool);

/// A launcher page's heading: one title on a control-height track, the page's
/// actions right-aligned beside it (wrapped beneath it on compact layouts),
/// and at most one short note the page does not otherwise state.
pub(super) fn launcher_page_heading(
    ui: &mut Ui,
    title: &str,
    note: Option<&str>,
    layout: LauncherLayout,
    mut actions: Option<HeadingActions<'_>>,
) {
    let t = Tokens::get(ui.ctx());
    Frame::new()
        .inner_margin(if layout.phone {
            Margin::symmetric(11, 9)
        } else {
            Margin::symmetric(16, 10)
        })
        .show(ui, |ui| {
            // One control-height track, so the title centres on the actions
            // at touch sizes as well as desktop ones.
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), t.metrics.ctl_h),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    let heading = ui.label(
                        egui::RichText::new(title)
                            .font(theme::sans(15.0, FontWeight::SemiBold))
                            .color(t.color.text),
                    );
                    ui.ctx().accesskit_node_builder(heading.id, |node| {
                        node.set_role(egui::accesskit::Role::Heading);
                        node.set_label(title);
                        node.set_level(3);
                    });
                    if !layout.compact
                        && let Some(actions) = actions.as_deref_mut()
                    {
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            // Right-to-left allocation right-aligns the group, so
                            // the actions allocate in reverse to keep their order.
                            actions(ui, true);
                        });
                    }
                },
            );
            if let Some(note) = note {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(note)
                            .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                            .color(t.color.text_dim),
                    )
                    .wrap(),
                );
            }
            if layout.compact
                && let Some(actions) = actions
            {
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| actions(ui, false));
            }
        });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        Stroke::new(1.0, t.color.border),
    );
}
