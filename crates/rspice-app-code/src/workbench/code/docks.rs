//! The source feature's navigator and inspector, over what the feature lends
//! the docks that draw them.

use crate::workbench::MessageId;
use crate::workbench::design_system::inspector::muted_inspector_copy;
use crate::workbench::docks::inspector::source_editing::{
    SourceInspector, missing_deck_rows, source_editing_inspector,
};
use crate::workbench::docks::inspector::veriloga;
use crate::workbench::docks::navigator::netlist::{NetlistNavigator, netlist as netlist_navigator};
use crate::workbench::docks::navigator::source_bundle::{RailAction, SourceRail};
use crate::workbench::docks::navigator::veriloga as veriloga_navigator;
use crate::workbench::documents::netlist_document::{
    NetlistRoot, active_dependency_in, cross_probe, root_deck_source_index,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::OpenInDesign;
use crate::workbench::state::Workspace;

use super::SourceFeature;
use super::commands::SourceRequest;
use super::netlist_first::{self, DeckFacts, NoDeckYet, deck_fact_rows};

/// The navigator of the code document in front: the Netlist workspace's
/// outline, or the rail of the Verilog-A view the Design workspace shows.
/// What the navigator changes of the feature's own state it changes in
/// place; what it asks of the whole application is raised for the shell,
/// which answers it once the navigator has drawn.
pub(super) fn show_navigator(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui) {
    // A deck project's Design page has no schematic, so nothing of one to
    // list: every group would be empty, and its one occurrence the empty top
    // cell. Its Simulate page has no plan, whose setup is what Simulate's
    // navigator lists.
    if deck_page(cx) {
        let says = if cx.wb.workspace == Workspace::Simulate {
            MessageId::NetlistFirstNoPlan
        } else {
            MessageId::NetlistFirstNoSchematic
        };
        muted_inspector_copy(ui, &cx.wb.messages().text(says));
        return;
    }
    if cx.wb.workspace != Workspace::Netlist {
        let asked = veriloga_navigator::show(ui, &mut source_rail(cx));
        answer_rail(cx, asked);
        return;
    }
    let messages = cx.wb.messages();
    let asked = netlist_navigator(
        ui,
        &mut NetlistNavigator {
            model: cx.model,
            runs: cx.runs,
            netlist: &mut cx.state.netlist,
            source_editing: &mut cx.state.source_editing,
            outline_collapsed: &mut cx.state.netlist_outline_collapsed,
            open_documents: &mut cx.state.netlist_open_documents,
            building: cx.state.generated.under_way(),
            filter: cx.wb.navigator_filter(),
            messages,
        },
    );
    if let Some(text) = asked.prompt {
        cx.wb.prompt(text);
    }
    if let Some((title, why)) = asked.failure {
        cx.model.report_failure(title, why);
    }
    if let Some((id, _)) = asked.open_deck {
        open_project_deck(cx, id);
    }
    if asked.open_generated {
        crate::workbench::documents::netlist_document::front_generated(
            cx.model,
            &mut cx.state.netlist,
        );
    }
    if let Some(command) = asked.command {
        cx.execute(command.key());
    }
    if let Some(id) = asked.remove_deck {
        remove_project_deck(cx, id);
    }
    if let Some(folder) = asked.show_in_folder {
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(error) = reveal(&folder) {
            let title = cx.wb.messages().text(MessageId::SourceFolderNotShownTitle);
            cx.model.report_failure(title, error);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = folder;
    }
    if let Some(rewrite) = asked.use_section {
        cx.wb.outbox.push(SourceRequest::UseLibSection {
            dependency: rewrite.dependency,
            original: rewrite.original,
            replacement: rewrite.replacement,
            selected: rewrite.selected,
        });
    }
    if let Some(reference) = asked.open_in_design {
        cx.wb.outbox.push(OpenInDesign(reference));
    }
}

/// Remove from project on a deck's row: a deck holding unsaved edits asks
/// Save, Don't save or Cancel first, and the removal follows the answer;
/// any other is removed at once. Its file stays where it is.
fn remove_project_deck(cx: &mut Cx<'_, SourceFeature>, id: crate::state::DeckId) {
    use crate::workbench::documents::deck_files;
    // Browser decks store edits directly in the project. Only files on
    // disk may need a separate save.
    #[cfg(not(target_arch = "wasm32"))]
    {
        use deck_files::discard::{AfterDeckChoice, DeckChoice};
        let tab =
            crate::workbench::state::WorkspaceDocumentId::NetlistOwned(deck_files::deck_tab_id(id));
        if let Some(choice) = DeckChoice::closing(&cx.state.netlist, &tab) {
            cx.state.deck_choice = Some(Box::new(DeckChoice {
                then: AfterDeckChoice::RemoveDeck(id),
                ..choice
            }));
            return;
        }
    }
    let messages = cx.wb.messages();
    let said = if deck_files::missing_deck_of(cx.model, &cx.state.netlist, id).is_some() {
        MessageId::NetlistMissingDeckRemoved
    } else {
        MessageId::NetlistDeckRemoved
    };
    let removed = deck_files::remove_deck(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.netlist_open_documents,
        cx.runs,
        id,
        messages,
    );
    let _ = cx
        .wb
        .report(removed.map(|name| messages.format(said, &[("name", &name)])));
}

/// Bring the project's deck `id` to the front, opening it beside the decks
/// open when it is not open yet.
fn open_project_deck(cx: &mut Cx<'_, SourceFeature>, id: crate::state::DeckId) {
    let messages = cx.wb.messages();
    if let Err(error) = crate::workbench::documents::deck_files::open_deck_by_id(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.netlist_open_documents,
        cx.runs,
        id,
        messages,
    ) {
        cx.model
            .report_failure(messages.text(MessageId::NetlistDeckNotOpenedTitle), error);
    }
}

/// What a source bundle rail reads, lent from the feature's context.
fn source_rail<'a>(cx: &'a mut Cx<'_, SourceFeature>) -> SourceRail<'a> {
    SourceRail {
        model: cx.model,
        source_editing: &mut cx.state.source_editing,
        platform: cx.platform,
        messages: cx.wb.messages(),
    }
}

/// Carry out what a rail asked: say why its choice failed, or raise the
/// file action or the placed instance for the shell to open.
fn answer_rail(cx: &mut Cx<'_, SourceFeature>, asked: Option<RailAction>) {
    match asked {
        None => {}
        Some(RailAction::NewFile { bundle_id, path }) => cx
            .wb
            .outbox
            .push(SourceRequest::NewSourceFile { bundle_id, path }),
        Some(RailAction::OpenInstance(usage)) => {
            cx.wb.outbox.push(SourceRequest::OpenCellInstance(usage));
        }
        Some(RailAction::ShowInFolder(folder)) => {
            #[cfg(not(target_arch = "wasm32"))]
            if let Err(error) = reveal(&folder) {
                let title = cx.wb.messages().text(MessageId::SourceFolderNotShownTitle);
                cx.model.report_failure(title, error);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = folder;
        }
    }
}

/// Show `folder` in the computer's file manager.
#[cfg(all(not(any(test, feature = "test-support")), not(target_arch = "wasm32")))]
fn reveal(folder: &std::path::Path) -> Result<(), String> {
    crate::io::native_window::reveal_directory(folder)
}

/// A test opens no file manager on the screen it runs on.
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
fn reveal(_: &std::path::Path) -> Result<(), String> {
    Ok(())
}

/// The inspector of the code document in front: the Netlist workspace's
/// deck, or the Verilog-A view the Design workspace shows.
pub(super) fn show_inspector(cx: &mut Cx<'_, SourceFeature>, ui: &mut egui::Ui) {
    // A deck project's Design and Simulate pages inspect the deck: the facts
    // the Netlist workspace lists beside it.
    if deck_page(cx) {
        netlist_first::open_deck(cx);
        match root_deck_facts(cx, ui.ctx()) {
            Some(facts) => deck_fact_rows(ui, &facts, &[], cx.wb.messages()),
            None => {
                let messages = cx.wb.messages();
                match NoDeckYet::of(cx.model, &cx.state.netlist, messages) {
                    NoDeckYet::Missing(missing) => missing_deck_rows(ui, &missing, messages),
                    NoDeckYet::Unread(why) => muted_inspector_copy(ui, &why),
                    NoDeckYet::Reading => netlist_first::reading_line(ui, messages),
                }
            }
        }
        return;
    }
    if cx.wb.workspace != Workspace::Netlist {
        veriloga::show(ui, cx.model, &cx.state.source_editing, cx.wb.messages());
        return;
    }
    // A file being read says so where its facts will be.
    if crate::workbench::documents::deck_files::reading_in_front(&cx.state.netlist) {
        netlist_first::reading_line(ui, cx.wb.messages());
        return;
    }
    // The deck's own facts while the deck is in front; an include, the
    // generated netlist or a run's input states its own.
    let netlist = &cx.state.netlist;
    let deck_in_front = netlist.front_deck().is_some()
        && netlist.front.shows_deck()
        && netlist.front.root_kind() == NetlistRoot::Deck
        && active_dependency_in(cx.model, netlist).is_none();
    let generated_in_front = cross_probe::generated_netlist_in_front(netlist)
        && active_dependency_in(cx.model, netlist).is_none();
    let messages = cx.wb.messages();
    // The index of the deck or of the Generated netlist, and what Netlist
    // details shows of the card under the caret, read again only when the
    // caret reaches another card.
    let index = if deck_in_front || generated_in_front {
        crate::workbench::documents::netlist_document::language::project_index_in(
            ui.ctx(),
            cx.model,
            &mut cx.state.netlist,
        )
    } else {
        None
    };
    let netlist = &cx.state.netlist;
    let card = index.as_ref().and_then(|index| {
        crate::workbench::documents::netlist_document::language::kept_card(
            ui.ctx(),
            index,
            netlist.front.include(),
            netlist.cursor_line + 1,
            messages,
        )
    });
    let asked = source_editing_inspector(
        ui,
        &SourceInspector {
            model: cx.model,
            netlist,
            index: index.as_deref(),
            card: card.as_deref(),
            // A deck with its language features off has no index: the band
            // says so, and nothing is being read.
            reading_deck: deck_in_front && index.is_none() && !netlist.shown_language_off(),
            messages,
        },
    );
    // What wrote the line, whatever name the caret is on.
    if asked.show_in_schematic {
        super::show_line_in_schematic(cx, None);
    }
}

/// Whether the docks are the Design page's of a project whose simulation is
/// its deck and which has no schematic, or the Simulate page's of a project
/// that runs its deck.
fn deck_page(cx: &Cx<'_, SourceFeature>) -> bool {
    match cx.wb.workspace {
        Workspace::Design => cx.model.is_netlist_first_without_schematic(),
        Workspace::Simulate => cx.model.runs_its_deck(),
        _ => false,
    }
}

/// The project's deck's facts, counted from its root file: `None` until
/// its first read is done.
fn root_deck_facts(cx: &mut Cx<'_, SourceFeature>, ctx: &egui::Context) -> Option<DeckFacts> {
    let index = root_deck_source_index(ctx, cx.model, &mut cx.state.netlist)?;
    Some(netlist_first::deck_facts(
        cx.model,
        &cx.state.netlist,
        &index,
        cx.wb.messages(),
    ))
}
