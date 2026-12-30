//! The secondary hardcopy bodies: printer properties and custom paper.
//!
//! Each edits one part of the plan and refreshes the preview when it changes,
//! so what is shown always corresponds to the settings currently entered. The
//! custom-paper form works in the plan's exact micrometre units rather than
//! the display unit, so switching units never perturbs a stored size.

use super::*;

pub(super) fn printer_properties_body(ui: &mut Ui, draft: &mut HardcopyDialogState) -> BodyAction {
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let mut action = BodyAction::None;
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let action = BodyAction::None;
    dialog_split(ui, |ui, column| match column {
        0 => {
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            {
                let selected_name = match draft.printer_id.as_str() {
                    "" => "No printer selected",
                    printer => printer,
                };
                let mut selected_device = None;
                field(ui, "Printer", |ui| {
                    crate::ui::widgets::Combo::from_id_salt("hardcopy-printer")
                        .selected_text(selected_name)
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for name in draft.printers.names() {
                                if printer_choice(ui, draft, name, draft.printer_id == *name) {
                                    selected_device = Some(name.clone());
                                }
                            }
                        });
                });
                if let Some(device_id) = selected_device {
                    action = BodyAction::SelectPrinter(device_id);
                }
                if let Some(capabilities) = draft.printer_capabilities.clone() {
                    let shown = draft.printer_choices.on(&capabilities);
                    let mut media = shown.media_source.clone();
                    field(ui, "Media source", |ui| {
                        crate::ui::widgets::Combo::from_id_salt("hardcopy-printer-media")
                            .selected_text(media_label(&media))
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut media,
                                    rspice_hardcopy_contract::PrinterMediaSource::AutomaticCompatibleTray,
                                    "Automatic compatible tray",
                                );
                                if capabilities
                                    .trays()
                                    .iter()
                                    .any(|tray| matches!(tray.platform_id(), 4 | 6))
                                {
                                    ui.selectable_value(
                                        &mut media,
                                        rspice_hardcopy_contract::PrinterMediaSource::ManualFeed,
                                        "Manual feed",
                                    );
                                }
                                for tray in capabilities.trays() {
                                    ui.selectable_value(
                                        &mut media,
                                        rspice_hardcopy_contract::PrinterMediaSource::NamedTray(
                                            tray.display_name().to_owned(),
                                        ),
                                        tray.display_name(),
                                    );
                                }
                            });
                    });
                    let mut dpi = shown.resolution_dpi;
                    field(ui, "Resolution", |ui| {
                        crate::ui::widgets::Combo::from_id_salt("hardcopy-printer-resolution")
                            .selected_text(dpi.map_or_else(String::new, |dpi| format!("{dpi} dpi")))
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for resolution in
                                    capabilities.resolutions().iter().filter(|resolution| {
                                        resolution.horizontal_dpi() == resolution.vertical_dpi()
                                    })
                                {
                                    let value = resolution.horizontal_dpi();
                                    ui.selectable_value(
                                        &mut dpi,
                                        Some(value),
                                        format!("{value} dpi"),
                                    );
                                }
                            });
                    });
                    let mut duplex = shown.duplex;
                    field(ui, "Duplex", |ui| {
                        crate::ui::widgets::Combo::from_id_salt("hardcopy-printer-duplex")
                            .selected_text(duplex_label(duplex))
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for value in capabilities.duplex_modes() {
                                    ui.selectable_value(&mut duplex, *value, duplex_label(*value));
                                }
                            });
                    });
                    let choices = &mut draft.printer_choices;
                    let before = choices.clone();
                    if media != shown.media_source {
                        choices.media_source = media;
                    }
                    if dpi != shown.resolution_dpi {
                        choices.resolution_dpi = dpi;
                    }
                    if duplex != shown.duplex {
                        choices.duplex = duplex;
                    }
                    if *choices != before {
                        draft.refresh_preview();
                    }
                }
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
            ui.label("Printer selection and properties are owned by the browser print dialog.");
        }
        _ => {
            if let (Some(capabilities), Some(job)) = (
                draft.printer_capabilities.as_ref(),
                draft.printer_job.as_ref(),
            ) {
                let (_, _, printable_width, printable_height) =
                    job.raster_geometry().printable_rect_px();
                property_list(ui, |ui| {
                    property(
                        ui,
                        "Printable area",
                        &if capabilities.states_printable_area(job.selected_paper_id()) {
                            format!(
                                "{:.2} × {:.2} in",
                                printable_width as f64 / f64::from(job.resolution_dpi()),
                                printable_height as f64 / f64::from(job.resolution_dpi())
                            )
                        } else {
                            "Not stated by this printer".to_owned()
                        },
                    );
                    property(
                        ui,
                        "Color",
                        if capabilities.supports_color() {
                            "Driver color output"
                        } else {
                            "Monochrome only"
                        },
                    );
                    property(
                        ui,
                        "Print pipeline",
                        &format!("RSpice raster · {} dpi", job.resolution_dpi()),
                    );
                    property(ui, "Driver", capabilities.driver_name());
                });
            } else {
                note_block(
                    ui,
                    "Capabilities unavailable",
                    "Select a system printer to see what its driver supports.",
                );
            }
            #[cfg(target_os = "windows")]
            if Button::new("Open operating-system driver properties…")
                .enabled(!draft.printer_id.is_empty())
                .show(ui)
                .clicked()
            {
                action = BodyAction::DriverProperties;
            }
        }
    });
    action
}

pub(super) fn custom_paper_body(ui: &mut Ui, draft: &mut HardcopyDialogState) {
    let before = content_inputs(draft);
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    if !matches!(draft.paper, PaperDraft::Custom { .. }) {
        draft.paper = custom_from_current(draft);
    }
    dialog_split(ui, |column, column_index| match column_index {
        0 => {
            if let PaperDraft::Custom {
                name,
                width,
                height,
            } = &mut draft.paper
            {
                field(column, "Paper name", |ui| {
                    ui.text_edit_singleline(name);
                });
                length_field(column, "Width", width, draft.display_unit);
                length_field(column, "Height", height, draft.display_unit);
            }
            let old_unit = draft.display_unit;
            enum_combo(
                column,
                "Units",
                "hardcopy-units",
                &mut draft.display_unit,
                &[
                    (LengthUnit::Inches, "inches"),
                    (LengthUnit::Millimetres, "millimeters"),
                ],
            );
            if draft.display_unit != old_unit {
                let target = draft.display_unit;
                draft.display_unit = old_unit;
                // A preset's margins are read to each unit's own step, so
                // the choice is kept and they are set again in the new one.
                draft.margins_choice = Some(super::settings::margins_choice(draft));
                if let Err(error) = draft.set_display_unit(target) {
                    draft.error = Some(DialogError::settings(error.to_string()));
                }
            }
            enum_combo(
                column,
                "Orientation",
                "hardcopy-custom-orientation",
                &mut draft.orientation,
                &[
                    (Orientation::Landscape, "Landscape"),
                    (Orientation::Portrait, "Portrait"),
                ],
            );
        }
        _ => {
            let typed = [
                draft.margin_top.clone(),
                draft.margin_right.clone(),
                draft.margin_bottom.clone(),
                draft.margin_left.clone(),
            ];
            length_field(
                column,
                "Top margin",
                &mut draft.margin_top,
                draft.display_unit,
            );
            length_field(
                column,
                "Right margin",
                &mut draft.margin_right,
                draft.display_unit,
            );
            length_field(
                column,
                "Bottom margin",
                &mut draft.margin_bottom,
                draft.display_unit,
            );
            length_field(
                column,
                "Left margin",
                &mut draft.margin_left,
                draft.display_unit,
            );
            if typed
                != [
                    draft.margin_top.as_str(),
                    draft.margin_right.as_str(),
                    draft.margin_bottom.as_str(),
                    draft.margin_left.as_str(),
                ]
            {
                draft.margins_choice = Some(MarginsChoice::Custom);
            }
            let native_job_ok = draft.remake_printer_job();
            super::settings::follow_margins_choice(draft);
            let native_target = draft.format == OutputFormat::NativePrinter;
            // Page validity is a semantic setup/plan contract. It must not
            // flicker while the asynchronous preview raster is being replaced,
            // and an unrelated missing source must not make valid physical
            // dimensions appear invalid in this subflow.
            let setup = draft.build_setup().ok();
            let exact_plan_ok = match (
                setup.as_ref(),
                draft.source.as_ref(),
                draft.preview_plan.as_ref(),
            ) {
                (Some(setup), Some(_), Some(plan)) => plan.setup() == setup,
                (Some(_), None, _) => true,
                _ => false,
            };
            let capability_ok = native_job_ok && setup.is_some() && exact_plan_ok;
            if draft.waits_for_printer() {
                workflow_status(
                    column,
                    true,
                    "Waiting for the printer",
                    "The page is checked as soon as the printer answers.",
                );
                return;
            }
            workflow_status(
                column,
                capability_ok,
                if capability_ok {
                    if native_target {
                        "Within printer capabilities"
                    } else {
                        "Page setup valid"
                    }
                } else {
                    if native_target {
                        "Outside current capabilities"
                    } else {
                        "Page setup invalid"
                    }
                },
                if capability_ok {
                    if native_target {
                        "Header, provenance footer and legends fit the printer safe area."
                    } else {
                        "Header, provenance footer and legends fit the configured page."
                    }
                } else {
                    if native_target {
                        "Adjust the page or margins to a mode supported by the current printer."
                    } else {
                        "Adjust the page or margins until the setup is valid."
                    }
                },
            );
        }
    });
    if content_inputs(draft) != before {
        draft.refresh_preview();
    }
}

/// One printer to choose from a list, and whether it was. One that cannot be
/// used is grey and says why.
pub(super) fn printer_choice(
    ui: &mut Ui,
    draft: &HardcopyDialogState,
    printer: &str,
    selected: bool,
) -> bool {
    let refusal = draft.printers.refusal(printer);
    let choice = ui.add_enabled(
        refusal.is_none(),
        egui::Button::selectable(selected, printer),
    );
    match refusal {
        Some(refusal) => {
            choice.on_disabled_hover_text(super::sentence(&refusal));
            false
        }
        None => choice.clicked(),
    }
}

pub(super) fn split_column<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::NONE
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            add_contents(ui)
        })
        .inner
}
