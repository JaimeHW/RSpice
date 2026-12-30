//! The generated netlist leaving the project: its export dialog.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app_state::Model;
use crate::workbench::code::SourceFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::menu_bar::netlist_export::{GeneratedExport, export_generated_netlist};
use crate::workbench::{MessageCatalog, MessageId};

/// Why the netlist of the design as it stands cannot leave the project: it
/// has nothing to netlist, or cannot be built, for each cause of it. A build
/// kept from before is not its netlist.
pub(crate) fn unbuilt_refusal(model: &Model, messages: MessageCatalog) -> Option<String> {
    use crate::state::GenerationRefusal;
    match model.netlist_artifacts.generation_refusal.as_ref()? {
        GenerationRefusal::NothingToNetlist { cell } => {
            Some(messages.format(MessageId::NetlistExportNothingToNetlist, &[("cell", cell)]))
        }
        GenerationRefusal::Refused { causes, .. } => Some(
            causes
                .iter()
                .map(|cause| cause.observed.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

pub fn export_generated_dialog_window(ctx: &egui::Context, cx: &mut Cx<'_, SourceFeature>) {
    if !cx.state.netlist.export_dialog.open {
        return;
    }
    let mut dialog = cx.state.netlist.export_dialog.clone();
    let messages = cx.wb.messages();
    let netlist = &cx.model.netlist_artifacts;
    let files = netlist
        .generated_document
        .as_ref()
        .and_then(|document| cx.state.generated.files_of(document));
    // The deck alone reads its other files where they are, by their full path,
    // and has its Verilog-A copied beside it, as File ▸ Export ▸ Netlist
    // writes it. Where a saved file cannot be opened again, a deck that
    // reads other files travels in the .zip with them.
    let read_in_place = files.map_or(0, |files| files.read_in_place);
    // The files a deck includes are among those it reads where they are.
    let read = read_in_place
        + netlist.generated_document.as_ref().map_or(0, |document| {
            document
                .dependencies()
                .iter()
                .filter(|file| file.locator().native_origin().is_none())
                .count()
        })
        + files.map_or(0, |files| {
            files
                .model_library_veriloga
                .iter()
                .map(|library| library.files.len())
                .sum()
        });
    let requires_bundle = read > 0 && !cx.handles.export_io.saved_paths_are_reopenable();
    if requires_bundle {
        dialog.bundle_dependencies = true;
    }
    // The files the netlist was built from are looked at as the dialog opens.
    // On a disk that is over before it could be read, so only a slow share is
    // spoken of.
    let looking = cx.state.generated.looking_for();
    const SPOKEN_OF: std::time::Duration = std::time::Duration::from_millis(300);
    if let Some(left) = looking.and_then(|looking| SPOKEN_OF.checked_sub(looking)) {
        ctx.request_repaint_after(left);
    }
    // Each refusal is one line over Cancel and Export…: the page's own
    // state, in its words.
    let refusal = match unbuilt_refusal(cx.model, messages) {
        Some(refusal) => Some(refusal),
        None if cx.state.generated.under_way() => {
            Some(messages.text(MessageId::NetlistExportStillBuilding))
        }
        None if files.is_none() => Some(messages.text(MessageId::NetlistExportNotGenerated)),
        None if looking.is_some_and(|looking| looking >= SPOKEN_OF) => {
            Some(messages.text(MessageId::NetlistExportLookingAtFiles))
        }
        None => None,
    };
    let error = dialog.error.clone();
    let status = match (error.as_deref(), refusal.as_deref()) {
        (Some(error), _) => Err(error),
        (None, Some(refusal)) => Err(refusal),
        (None, None) => Ok(None),
    };
    let format_label = messages.text(MessageId::NetlistExportFormat);
    let formats = [
        messages.text(MessageId::NetlistExportPlainDeck),
        messages.text(MessageId::NetlistExportDependencyBundle),
    ];
    let source_map_label = messages.text(MessageId::NetlistExportSourceMap);
    let bundled_includes = requires_bundle.then(|| {
        messages.counted(
            read,
            MessageId::NetlistExportIncludesSingular,
            MessageId::NetlistExportIncludes,
        )
    });
    // What the deck alone leaves behind, said while it is chosen.
    let left_in_place = (read_in_place > 0).then(|| {
        messages.counted(
            read_in_place,
            MessageId::NetlistExportReadInPlaceSingular,
            MessageId::NetlistExportReadInPlace,
        )
    });
    let include_column = messages.text(MessageId::NetlistExportIncludeColumn);
    let before = (dialog.bundle_dependencies, dialog.include_source_map);
    let choice = CommandForm::new(
        &messages.text(MessageId::NetlistExportTitle),
        &messages.text(MessageId::NetlistExportDeck),
    )
    .option_columns()
    .describe(&messages.text(MessageId::NetlistExportDescription))
    .primary_enabled(refusal.is_none() && looking.is_none())
    .status(status)
    .show(ctx, |rows| {
        if let Some(bundled) = &bundled_includes {
            rows.derived(bundled);
        } else {
            let mut format = usize::from(dialog.bundle_dependencies);
            if rows.choice(&format_label, &[&formats[0], &formats[1]], &mut format) {
                dialog.bundle_dependencies = format == 1;
            }
            if let Some(left) = left_in_place
                .as_deref()
                .filter(|_| !dialog.bundle_dependencies)
            {
                rows.derived(left);
            }
        }
        rows.check_columns(
            &include_column,
            &mut [(source_map_label.as_str(), &mut dialog.include_source_map)],
        );
        None
    });
    // A source map travels in the bundle: asking for one asks for the
    // bundle, and leaving the bundle leaves the map.
    if dialog.include_source_map && !before.1 {
        dialog.bundle_dependencies = true;
    } else if !dialog.bundle_dependencies && before.0 {
        dialog.include_source_map = false;
    }
    if (dialog.bundle_dependencies, dialog.include_source_map) != before {
        dialog.error = None;
    }
    match choice {
        DialogChoice::Primary => {
            let export = if dialog.bundle_dependencies {
                GeneratedExport::Bundle {
                    source_map: dialog.include_source_map,
                }
            } else {
                GeneratedExport::Deck
            };
            match export_generated_netlist(
                cx.model,
                &mut cx.state.export_checks,
                &cx.state.generated,
                export,
                cx.handles.export_io,
                messages,
            ) {
                Ok(Some(_)) => {
                    dialog.open = false;
                    dialog.error = None;
                }
                // The picker was cancelled: the dialog stays as it was.
                Ok(None) => {}
                Err(reason) => dialog.error = Some(reason),
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => dialog.open = false,
        DialogChoice::None | DialogChoice::Secondary => {}
    }
    cx.state.netlist.export_dialog = dialog;
}
