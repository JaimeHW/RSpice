//! Formatting the deck or include the netlist editor shows, answered for the
//! source feature's request.

use crate::workbench::code::SourceFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::workflows::netlist_workflow::formatted_deck_text;

/// Whether the file the netlist editor shows is a Spectre file, which a `+`
/// does not continue.
fn shows_spectre(cx: &Cx<'_, SourceFeature>) -> bool {
    crate::workbench::documents::netlist_document::dialect::shown_source_in(
        cx.model,
        &cx.state.netlist,
    )
    .is_some_and(|shown| {
        matches!(
            shown.syntax(),
            crate::workbench::text_editor::text_editor_commands::EditorSyntax::Spectre
        )
    })
}

/// Format the deck or the include the netlist editor shows, when it is
/// editable and its check finds no error: trailing blanks come off every
/// card but a deck's title, and the text ends with a line end. The
/// formatting is one step of the page's history, after the typing before it.
pub fn format_owned_netlist(cx: &mut Cx<'_, SourceFeature>) {
    if !crate::workbench::documents::netlist_document::active_netlist_source_is_editable_in(
        cx.model,
        &cx.state.netlist,
    ) {
        return;
    }
    let has_errors = cx.state.netlist.diagnostics.iter().any(|diagnostic| {
        diagnostic.is_current()
            && diagnostic.severity
                == crate::workbench::documents::netlist_document::DiagnosticSeverity::Error
    });
    if has_errors {
        cx.wb.prompt_warning(
            cx.wb
                .messages()
                .text(crate::workbench::MessageId::NetlistFormatHasErrors),
        );
        return;
    }
    let source = cx.model.simulation.source.netlist_content.clone();
    // A deck's first line is its title; an include has none.
    let title = cx.state.netlist.front.include().is_none();
    let formatted = formatted_deck_text(&source, shows_spectre(cx), title);
    if formatted == source {
        cx.wb.prompt(
            cx.wb
                .messages()
                .text(crate::workbench::MessageId::NetlistFormatUnchanged),
        );
    } else if crate::workbench::documents::netlist_document::replace_front_file(
        cx.model,
        &mut cx.state.netlist,
        formatted,
        cx.wb
            .messages()
            .text(crate::workbench::MessageId::NetlistFormatStep),
    ) {
        cx.wb.prompt(
            cx.wb
                .messages()
                .text(crate::workbench::MessageId::NetlistFormatted),
        );
    }
}
