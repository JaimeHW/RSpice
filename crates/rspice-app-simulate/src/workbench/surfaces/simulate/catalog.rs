//! Choosing an analysis to add: the catalogue and its search.
//!
//! One table of every kind a plan can take, grouped the way a designer reaches
//! for them: the kind's name, the card it writes into the deck, and what it
//! gives. A kind whose engine is still a preview says so in one muted word
//! in its name cell, and why on hover: its runs cannot be cited for sign-off.

use super::*;
use crate::ui::widgets::table::{
    Cell, Column, DataTable, Group, LineHeights, RowKey, TABLE_EDGE_INSET, TableState,
};
use crate::ui::widgets::{DIALOG_SEARCH_WIDTH, DialogHintTone, dialog_band, search_field};

/// The catalogue table's id, and the key its state is kept under while the
/// catalogue is open.
const CATALOG_TABLE: &str = "workbench.simulate.analysis_catalog";

/// The word a preview kind's name cell ends on.
const PREVIEW: &str = "Preview";

/// What that word means, on hover over the name.
const PREVIEW_HOVER: &str = "Not validated for sign-off";

/// Host the analysis catalogue, and act on the kind it chose.
pub(super) fn analysis_catalog(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if !cx.model.sim_setup.session.palette_open {
        return;
    }
    // An analysis that reads a periodic steady state is added with one that
    // names the circuit's sources: they are read while the kind is chosen.
    cx.state.periodic_sources.prepare(ctx, cx.model);
    let Some(kind) = analysis_catalog_window(ctx, &mut cx.model.sim_setup) else {
        return;
    };
    // Refused, the catalogue stays open and says why in its foot.
    let id = match try_insert_analysis_instance(cx, kind) {
        Ok(id) => id,
        Err(reason) => {
            ctx.data_mut(|data| data.insert_temp(refusal_slot(), (kind, reason)));
            return;
        }
    };
    ctx.data_mut(|data| data.remove::<(AnalysisKind, String)>(refusal_slot()));
    // Whoever adds an analysis means to configure it, and the catalogue can be
    // opened from anywhere. Carrying the reader to the one route that edits the
    // new instance is the same move `page_excitations::reveal` makes towards
    // Design: the insert alone would leave the new row on a page nobody is on.
    cx.state.active_analysis_instance = Some(id);
    cx.state.simulation_page = SimulationPage::Analyses;
    cx.wb.activate(Workspace::Simulate);
}

/// Draw the catalogue and report the kind it chose, if any: the selected row
/// on Add or Enter, or a row double-clicked.
///
/// The search field keeps the keyboard, and Up and Down move the selection
/// while it does: searching and choosing are one gesture.
pub(super) fn analysis_catalog_window(
    ctx: &egui::Context,
    setup: &mut SimSetupState,
) -> Option<AnalysisKind> {
    let mut query = setup.session.palette_query.clone();
    let mut active = setup.session.palette_active;
    // The opener asks for the selection to be shown; it is the one frame that
    // does, so it is also the one that starts the table afresh.
    let opening = setup.session.palette_scroll_to_active;
    let mut reveal = opening;
    let memory = egui::Id::new(CATALOG_TABLE);
    let mut state = if opening {
        TableState::default()
    } else {
        ctx.data(|data| data.get_temp::<TableState>(memory))
            .unwrap_or_default()
    };
    let mut chosen = None;
    // Why the kind chosen last was refused, while it is still the one
    // selected.
    let refused = ctx
        .data(|data| data.get_temp::<(AnalysisKind, String)>(refusal_slot()))
        .filter(|(kind, _)| filtered_catalog_kinds(&query).get(active) == Some(kind))
        .map(|(_, reason)| reason);
    let dialog =
        Dialog::new("Add analysis", "Add").description("Choose an analysis to add to the test.");
    let dialog = match refused {
        Some(reason) => dialog.hint(reason).hint_tone(DialogHintTone::Error),
        None => dialog,
    };
    let choice = dialog
        .size(DialogSize::WideWorkflow)
        .initial_focus(DialogInitialFocus::BodyControl)
        .primary_enabled(!filtered_catalog_kinds(&query).is_empty())
        .fill_available_height()
        .flush_body()
        .manual_body_scroll()
        .show_with_initial_body_focus(ctx, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let search = dialog_band(ui, |ui| {
                search_field(
                    ui,
                    memory.with("search"),
                    ANALYSIS_CATALOG_SEARCH_LABEL,
                    "Search analyses…",
                    DIALOG_SEARCH_WIDTH,
                    &mut query,
                )
            });
            if search.changed() {
                active = 0;
                reveal = true;
            }
            let filtered = filtered_catalog_kinds(&query);
            if filtered.is_empty() {
                active = 0;
                empty_line(ui, "No analysis matches");
                return Some(search.id);
            }
            active = active.min(filtered.len() - 1);
            if search.has_focus() {
                if ui.input(|input| input.key_pressed(egui::Key::ArrowDown)) {
                    active = (active + 1).min(filtered.len() - 1);
                    reveal = true;
                }
                if ui.input(|input| input.key_pressed(egui::Key::ArrowUp)) {
                    active = active.saturating_sub(1);
                    reveal = true;
                }
            }
            let keys = filtered
                .iter()
                .map(|kind| RowKey::from(kind.stable_id()))
                .collect::<Vec<_>>();
            state.select(active, keys.get(active).cloned());
            // A search result is one short list; the groups are for reading
            // the whole catalogue.
            let groups = if query.trim().is_empty() {
                catalog_groups(&filtered)
            } else {
                Vec::new()
            };
            let columns = [
                Column::name("Analysis", 190.0).unsortable(),
                Column::words("Netlist", 80.0)
                    .unsortable()
                    .tooltip("The card the analysis writes into the deck"),
                Column::name("What it gives", 300.0).unsortable(),
            ];
            let response = DataTable::new(CATALOG_TABLE, &columns, filtered.len())
                .state(&mut state)
                .keys(&keys)
                .groups(&groups)
                .ends_on_rule()
                .reveal_selection(reveal)
                .max_height(ui.available_height())
                .show(ui, |index| catalog_cells(filtered[index], &query));
            if let Some(row) = state.selected_row() {
                active = row;
            }
            if let Some(row) = response.activate {
                chosen = filtered.get(row).copied();
            }
            Some(search.id)
        });

    if choice == DialogChoice::Primary && chosen.is_none() {
        chosen = filtered_catalog_kinds(&query).get(active).copied();
    }
    // A chosen kind closes the catalogue once it is added.
    if choice == DialogChoice::Cancelled {
        setup.session.palette_open = false;
        ctx.data_mut(|data| data.remove::<TableState>(memory));
        ctx.data_mut(|data| data.remove::<(AnalysisKind, String)>(refusal_slot()));
    } else {
        ctx.data_mut(|data| data.insert_temp(memory, state));
    }
    setup.session.palette_query = query;
    setup.session.palette_active = active;
    setup.session.palette_scroll_to_active = false;
    chosen
}

/// Where the catalogue keeps the kind last refused, and why.
fn refusal_slot() -> egui::Id {
    egui::Id::new(CATALOG_TABLE).with("refused")
}

/// One kind's row: its name, marked when its engine is a preview; its card;
/// what it gives; each with what the search `query` found in it in semibold.
fn catalog_cells(kind: AnalysisKind, query: &str) -> Vec<Cell> {
    let name = Cell::text(kind.label()).found(query);
    let name = if is_preview(kind) {
        name.state(PREVIEW, None).hint(PREVIEW_HOVER)
    } else {
        name
    };
    let card = kind.card().map_or_else(Cell::empty, Cell::code);
    vec![
        name,
        card.found(query),
        Cell::faint(kind.detail()).found(query),
    ]
}

/// Each group's head over the first of its kinds in `filtered`, which runs
/// group by group because the manifest does.
fn catalog_groups(filtered: &[AnalysisKind]) -> Vec<Group> {
    ANALYSIS_CATEGORY_ORDER
        .into_iter()
        .filter_map(|group| {
            filtered
                .iter()
                .position(|kind| analysis_catalog_group(*kind) == group)
                .map(|first| Group::new(group, first))
        })
        .collect()
}

/// Whether `kind`'s engine is still a preview, whose runs cannot be cited for
/// sign-off.
const fn is_preview(kind: AnalysisKind) -> bool {
    matches!(
        kind.availability(),
        crate::simulation::plan::AnalysisAvailability::Preview
    )
}

/// One faint line where the search left no rows, a row tall and ruled as one.
fn empty_line(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), LineHeights::grid(&t).row),
        Sense::hover(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    ui.painter().text(
        egui::pos2(rect.left() + TABLE_EDGE_INSET, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
}

/// What the catalogue's search field is called.
///
/// Separate from its hint text because the two are different things: the hint
/// says what may be typed, the name says which control the reader is on. egui
/// publishes `hint_text` as a placeholder, so a field with only a hint
/// announces no name at all.
pub const ANALYSIS_CATALOG_SEARCH_LABEL: &str = "Search the analysis catalogue";

/// The kinds whose name, card, detail, group or preview mark holds `query`,
/// ignoring case: first those whose name holds it, then those whose card does,
/// then the rest, each in manifest order but for a name or a card that is the
/// query or starts with it, which comes before one that only holds it.
pub(super) fn filtered_catalog_kinds(query: &str) -> Vec<AnalysisKind> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return AnalysisKind::MANIFEST_ORDER.to_vec();
    }
    let mut found = AnalysisKind::MANIFEST_ORDER
        .into_iter()
        .filter_map(|kind| Some((catalog_rank(kind, &query)?, kind)))
        .collect::<Vec<_>>();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, kind)| kind).collect()
}

/// How well `kind` answers `query`, in lower case, the lowest best; `None`
/// where nothing of it holds the query.
fn catalog_rank(kind: AnalysisKind, query: &str) -> Option<(u8, u8)> {
    let holds = |text: &str, query: &str| {
        let text = text.to_lowercase();
        if text == query {
            Some(0)
        } else if text.starts_with(query) {
            Some(1)
        } else {
            text.contains(query).then_some(2)
        }
    };
    if let Some(how) = holds(kind.label(), query) {
        return Some((0, how));
    }
    let card = query.strip_prefix('.').unwrap_or(query);
    let cards = [kind.stable_id(), kind.code(), kind.card().unwrap_or(".")];
    if let Some(how) = cards
        .into_iter()
        .filter_map(|text| holds(text.strip_prefix('.').unwrap_or(text), card))
        .min()
    {
        return Some((1, how));
    }
    let preview: &[&str] = if is_preview(kind) {
        &[PREVIEW, PREVIEW_HOVER]
    } else {
        &[]
    };
    [kind.detail(), analysis_catalog_group(kind)]
        .iter()
        .chain(preview)
        .any(|text| holds(text, query).is_some())
        .then_some((2, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// The catalogue window itself, driven one frame per keystroke.
    struct Catalogue {
        ctx: egui::Context,
        setup: SimSetupState,
        shapes: Vec<egui::epaint::ClippedShape>,
        chosen: Option<AnalysisKind>,
    }

    impl Catalogue {
        /// Open the window as the command does, settled.
        ///
        /// Twice, because a content-height surface lays out against its
        /// previous measurement, and because the field the dialog focuses
        /// takes that focus at the end of the opening pass.
        fn open() -> Self {
            let ctx = egui::Context::default();
            crate::ui::Theme::default().apply(&ctx);
            let mut setup = SimSetupState::default();
            setup.session.palette_open = true;
            setup.session.palette_scroll_to_active = true;
            let mut catalogue = Self {
                ctx,
                setup,
                shapes: Vec::new(),
                chosen: None,
            };
            catalogue.frame(Vec::new());
            catalogue.frame(Vec::new());
            catalogue
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let Self {
                ctx,
                setup,
                shapes,
                chosen,
            } = self;
            let output = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1_400.0, 900.0))),
                    events,
                    ..egui::RawInput::default()
                },
                |ctx| {
                    if let Some(kind) = analysis_catalog_window(ctx, setup) {
                        *chosen = Some(kind);
                    }
                },
            );
            *shapes = output.shapes;
        }

        /// How high the dialog's title and its button stand, which are its
        /// top and its bottom.
        fn stands(&self) -> Vec<(String, f32)> {
            let mut painted = self.painted();
            painted.retain(|(text, _)| matches!(text.as_str(), "Add analysis" | "Add"));
            assert_eq!(painted.len(), 2, "the title and the button: {painted:?}");
            painted
        }

        /// Every text painted where it shows, and how high, from the top.
        fn painted(&self) -> Vec<(String, f32)> {
            fn collect(shape: &egui::epaint::Shape, clip: Rect, out: &mut Vec<(String, f32)>) {
                match shape {
                    egui::epaint::Shape::Text(text) if clip.contains(text.pos) => {
                        out.push((text.galley.job.text.clone(), text.pos.y));
                    }
                    egui::epaint::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, clip, out);
                        }
                    }
                    _ => {}
                }
            }

            let mut painted = Vec::new();
            for clipped in &self.shapes {
                collect(&clipped.shape, clipped.clip_rect, &mut painted);
            }
            painted.sort_by(|a, b| a.1.total_cmp(&b.1));
            painted
        }

        fn press(&mut self, key: egui::Key) {
            self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }

        /// The kinds' names the reader can actually see.
        ///
        /// A row scrolled out of the viewport is still laid out and still
        /// paints — into a clip rectangle that holds none of it. Asking
        /// whether the name's origin is inside the rectangle it was painted
        /// into is what separates a row that is on screen from one that is
        /// merely drawn.
        fn visible_names(&mut self) -> Vec<String> {
            self.frame(Vec::new());
            let names = AnalysisKind::MANIFEST_ORDER.map(AnalysisKind::label);
            self.painted()
                .into_iter()
                .map(|(text, _)| text)
                .filter(|text| names.contains(&text.as_str()))
                .collect()
        }
    }

    /// Up and Down move the selection while the reader is still typing.
    #[test]
    fn the_catalogue_steps_rows_while_the_reader_is_still_typing() {
        let mut catalogue = Catalogue::open();
        assert_eq!(catalogue.setup.session.palette_active, 0);
        catalogue.press(egui::Key::ArrowDown);
        assert_eq!(catalogue.setup.session.palette_active, 1);
        catalogue.press(egui::Key::ArrowUp);
        assert_eq!(catalogue.setup.session.palette_active, 0);
    }

    /// A step that moves the selection brings it into view; one that cannot
    /// move leaves the list alone.
    #[test]
    fn catalogue_travel_keeps_the_selection_in_view() {
        let mut catalogue = Catalogue::open();
        let opened = catalogue.visible_names();
        assert!(
            opened.len() > 4,
            "the catalogue is showing rows to begin with: {opened:?}"
        );

        catalogue.press(egui::Key::ArrowUp);
        assert_eq!(catalogue.setup.session.palette_active, 0);
        assert_eq!(
            catalogue.visible_names(),
            opened,
            "a step that cannot move the selection does not move the list"
        );

        let last = AnalysisKind::MANIFEST_ORDER.len() - 1;
        for _ in 0..=last {
            catalogue.press(egui::Key::ArrowDown);
        }
        assert_eq!(catalogue.setup.session.palette_active, last);
        let active = AnalysisKind::MANIFEST_ORDER[last].label();
        let travelled = catalogue.visible_names();
        assert!(
            travelled.iter().any(|name| name == active),
            "the row the arrows landed on is on screen: {active} in {travelled:?}"
        );
        assert_ne!(
            travelled, opened,
            "the list moved to keep the selection in view"
        );
    }

    /// A search lists a kind it finds by its name before one it finds by its
    /// card, and both before one whose description alone holds the words.
    #[test]
    fn a_search_lists_a_name_before_a_card_before_a_description() {
        let noise = filtered_catalog_kinds("noise");
        assert_eq!(noise[0], AnalysisKind::Noise);
        let named = noise
            .iter()
            .take_while(|kind| kind.label().to_lowercase().contains("noise"))
            .count();
        assert!(
            noise[named..]
                .iter()
                .all(|kind| !kind.label().to_lowercase().contains("noise")),
            "{noise:?}"
        );
        assert!(noise[named..].contains(&AnalysisKind::Transient));
        for typed in ["tran", ".tran", "TRAN"] {
            assert_eq!(
                filtered_catalog_kinds(typed)[0],
                AnalysisKind::Transient,
                "{typed}"
            );
        }
        assert_eq!(filtered_catalog_kinds("ac")[0], AnalysisKind::Ac);
        assert_eq!(filtered_catalog_kinds(".dc")[0], AnalysisKind::DcSweep);
    }

    /// Typing narrows the table, and Enter adds the row it leaves selected:
    /// "noise" finds Noise first, by its name.
    #[test]
    fn enter_adds_the_first_kind_the_search_finds() {
        let mut catalogue = Catalogue::open();
        catalogue.frame(vec![egui::Event::Text("noise".to_owned())]);
        assert_eq!(catalogue.setup.session.palette_query, "noise");
        assert_eq!(catalogue.chosen, None);
        catalogue.press(egui::Key::Enter);
        assert_eq!(catalogue.chosen, Some(AnalysisKind::Noise));
        assert!(
            catalogue.setup.session.palette_open,
            "the catalogue stays open until the kind it chose is added"
        );
    }

    /// The dialog stands still while the search narrows its list, to nothing
    /// too.
    #[test]
    fn the_dialog_keeps_its_place_however_few_kinds_match() {
        let mut catalogue = Catalogue::open();
        let opened = catalogue.stands();
        for typed in ["a", "c", "x", "x"] {
            catalogue.frame(vec![egui::Event::Text(typed.to_owned())]);
            assert_eq!(catalogue.stands(), opened, "after typing {typed}");
        }
        assert!(filtered_catalog_kinds(&catalogue.setup.session.palette_query).is_empty());
    }

    /// The groups head the kinds they name, and a search shows none.
    #[test]
    fn every_group_heads_its_first_kind() {
        let all = filtered_catalog_kinds("");
        let groups = catalog_groups(&all);
        assert_eq!(
            groups
                .iter()
                .map(|group| group.label.as_str())
                .collect::<Vec<_>>(),
            AnalysisKind::GROUPS
        );
        for group in &groups {
            assert_eq!(analysis_catalog_group(all[group.first_row]), group.label);
        }
    }
}
