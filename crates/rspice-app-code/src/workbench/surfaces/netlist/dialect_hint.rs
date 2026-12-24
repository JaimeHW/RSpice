//! The band over a deck whose text names the program that wrote it, which
//! reads the deck as that program.

use egui::Ui;

use crate::ui::theme::{self, FontWeight};
use crate::ui::widgets::Button;
use crate::workbench::app_state::Model;
use crate::workbench::documents::netlist_document::dialect::{
    Dialect, DialectHint, declare, dialect_name, shown_source_in,
};
use crate::workbench::documents::netlist_document::{
    NetlistDocumentState, active_netlist_source_is_editable_in, editor_id_in,
};
use crate::workbench::{MessageCatalog, MessageId};

/// Declare `dialect` in the deck the page shows, as one edit of the editor's
/// own.
fn read_deck_as(
    context: &egui::Context,
    model: &Model,
    netlist: &NetlistDocumentState,
    dialect: Dialect,
) {
    let deck = &model.simulation.source.netlist_content;
    if let Some(edit) = declare(deck, dialect) {
        edit.queue(context, editor_id_in(model, netlist), deck);
    }
}

/// The band over the editable deck the page shows when its text names the
/// program that wrote it and declares no dialect; its button declares that
/// program's dialect in the deck.
pub(crate) fn deck_hint_band(
    ui: &mut Ui,
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
) {
    let editable_deck = shown_source_in(model, netlist).is_some_and(|source| source.root)
        && active_netlist_source_is_editable_in(model, netlist);
    let Some(hint) = netlist.dialect_hint().filter(|_| editable_deck) else {
        return;
    };
    let editor_id = editor_id_in(model, netlist);
    if let Some(dialect) = dialect_hint_band(ui, hint, editor_id, messages) {
        read_deck_as(ui.ctx(), model, netlist, dialect);
    }
}

/// The band over a deck whose text names the program that wrote it, until it
/// is dismissed: dismissing it lasts the session, for the deck `deck_id`
/// names. Returns the dialect to read the deck in when its button is
/// pressed.
fn dialect_hint_band(
    ui: &mut Ui,
    hint: DialectHint,
    deck_id: egui::Id,
    messages: MessageCatalog,
) -> Option<Dialect> {
    let dismissed_id = deck_id.with("dialect-hint-dismissed");
    if ui
        .ctx()
        .data(|data| data.get_temp::<bool>(dismissed_id))
        .unwrap_or_default()
    {
        return None;
    }
    let program = messages.text(match hint.dialect {
        Dialect::Ltspice => MessageId::NetlistDialectLtspiceProgram,
        dialect => dialect_name(dialect),
    });
    let line = hint.line.to_string();
    let mut read = false;
    let mut dismiss = false;
    super::advisory_band(ui, None, |ui| {
        let sentence = messages.format(
            MessageId::NetlistDialectHint,
            &[
                ("program", program.as_str()),
                ("marker", CARD_SLOT),
                ("line", line.as_str()),
            ],
        );
        // The buttons stand apart from each other, and further from the
        // sentence they answer.
        ui.spacing_mut().item_spacing.x = HINT_BUTTON_GAP;
        ui.label(with_card(ui, &sentence, hint.marker));
        ui.add_space(HINT_BUTTON_GAP);
        let label = messages.text(dialect_name(hint.dialect));
        let read_label = messages.format(MessageId::NetlistDialectHintRead, &[("program", &label)]);
        let dismiss_label = messages.text(MessageId::NetlistDialectHintDismiss);
        let read_button = Button::new(&read_label).compact();
        let dismiss_button = Button::new(&dismiss_label).compact();
        // The pair wraps as one: on a narrow page both go under the
        // sentence, never one beside it and the other alone below.
        let pair =
            read_button.measured_width(ui) + HINT_BUTTON_GAP + dismiss_button.measured_width(ui);
        if ui.available_width() < pair {
            ui.end_row();
        }
        read = read_button.show(ui).clicked();
        dismiss = dismiss_button.show(ui).clicked();
    });
    if dismiss {
        ui.ctx()
            .data_mut(|data| data.insert_temp(dismissed_id, true));
    }
    read.then_some(hint.dialect)
}

/// The air between the hint band's buttons, and again before the first.
const HINT_BUTTON_GAP: f32 = 8.0;

/// Stands in for a card's name while the sentence around it is formatted.
const CARD_SLOT: &str = "\u{e000}";

/// `sentence` with [`CARD_SLOT`] replaced by `card`: the card in the code
/// face, the words around it in the body face, on the body's row so the
/// sentence sits level with the buttons beside it.
fn with_card(ui: &Ui, sentence: &str, card: &str) -> egui::text::LayoutJob {
    let body = egui::TextStyle::Body.resolve(ui.style());
    let code = theme::mono(body.size, FontWeight::Regular);
    let row = ui.text_style_height(&egui::TextStyle::Body);
    let color = ui.visuals().text_color();
    let format = |font_id| egui::TextFormat {
        font_id,
        color,
        line_height: Some(row),
        valign: egui::Align::Center,
        ..Default::default()
    };
    let mut job = egui::text::LayoutJob::default();
    match sentence.split_once(CARD_SLOT) {
        Some((before, after)) => {
            job.append(before, 0.0, format(body.clone()));
            job.append(card, 0.0, format(code));
            job.append(after, 0.0, format(body));
        }
        None => job.append(sentence, 0.0, format(body)),
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::UiTextLocale;
    use rspice_ui_kit::raster::HeadlessContext as _;

    fn messages() -> MessageCatalog {
        MessageCatalog::new(UiTextLocale::EnglishUnitedStates)
    }

    fn context() -> egui::Context {
        let context = egui::Context::default();
        crate::ui::Theme::default().apply(&context);
        context
    }

    fn input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        }
    }

    /// Every text a frame painted, and where.
    fn painted(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => {
                    Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect()
    }

    /// One frame of the band for `deck` with `events`: what it returned and
    /// what it painted.
    fn band(
        context: &egui::Context,
        deck: egui::Id,
        events: Vec<egui::Event>,
    ) -> (Option<Dialect>, Vec<(String, egui::Rect)>) {
        let hint = DialectHint {
            dialect: Dialect::Ltspice,
            marker: ".backanno",
            line: 52,
        };
        let mut chosen = None;
        let output = context.run_headless(input(events), |ui| {
            chosen = dialect_hint_band(ui, hint, deck, messages());
        });
        (chosen, painted(&output))
    }

    /// Press the button `label` on the band for `deck`: what the band
    /// returned on the frame the press ended.
    fn press(context: &egui::Context, deck: egui::Id, label: &str) -> Option<Dialect> {
        let (_, shown) = band(context, deck, Vec::new());
        let at = shown
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("{label} is on the band: {shown:?}"))
            .1
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = band(context, deck, vec![egui::Event::PointerMoved(at)]);
        let _ = band(context, deck, vec![button(true)]);
        band(context, deck, vec![button(false)]).0
    }

    /// The band names the program and the card that names it; its button
    /// reads the deck as that program, and dismissing it hides it for that
    /// deck only.
    #[test]
    fn the_hint_reads_the_deck_as_its_program_or_is_dismissed_for_that_deck() {
        let context = context();
        let deck = egui::Id::new("amp.cir");
        let (_, shown) = band(&context, deck, Vec::new());
        assert!(
            shown
                .iter()
                .any(|(text, _)| text == "Written by LTspice? .backanno on line 52."),
            "{shown:?}"
        );
        assert_eq!(
            press(&context, deck, "Read as LTspice (partial)"),
            Some(Dialect::Ltspice)
        );
        assert_eq!(press(&context, deck, "Dismiss"), None);
        assert!(band(&context, deck, Vec::new()).1.is_empty(), "dismissed");
        assert!(
            !band(&context, egui::Id::new("filter.cir"), Vec::new())
                .1
                .is_empty(),
            "another deck's hint stays"
        );
    }

    /// The Netlist page over a deck, drawn as the application draws it.
    mod page {
        use rspice_ui_kit::raster::HeadlessContext as _;
        use std::path::PathBuf;

        use crate::workbench::code::tests::{SourceHarness, harness};
        use crate::workbench::documents::netlist_document::NetlistRoot;
        use crate::workbench::framework::command_registry::CommandAvailability;
        use crate::workbench::framework::feature::{Feature, ForeignAvailability};

        /// An application window at a desktop's size.
        fn input(events: Vec<egui::Event>) -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events,
                ..Default::default()
            }
        }

        /// The deck `source` open on the page as its file `path`.
        fn deck(path: &str, source: &str) -> SourceHarness {
            let mut harness = harness();
            let deck = crate::workbench::documents::deck_files::OpenDeck::in_memory(path, source);
            harness.model.workspace.content.decks = vec![crate::state::ProjectDeck {
                id: deck.id,
                source: crate::state::DeckSource::File {
                    path: PathBuf::from(path),
                },
            }];
            crate::workbench::documents::deck_files::install_open_deck(
                &mut harness.model,
                &mut harness.state.netlist,
                &mut harness.state.netlist_open_documents,
                &mut harness.runs,
                deck,
            );
            assert_eq!(harness.state.netlist.front.root_kind(), NetlistRoot::Deck);
            harness
        }

        /// Every text one frame of the page painted, and where.
        fn frame(
            context: &egui::Context,
            harness: &mut SourceHarness,
            events: Vec<egui::Event>,
        ) -> Vec<(String, egui::Rect)> {
            fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    egui::Shape::Text(text) => {
                        out.push((text.galley.text().to_owned(), text.visual_bounding_rect()));
                    }
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            walk(shape, out);
                        }
                    }
                    _ => {}
                }
            }
            // The shell lends the page with the dispatcher's answer for each
            // command it reads, Run among them.
            let answers = ForeignAvailability::take(
                <crate::workbench::code::SourceFeature as Feature>::FOREIGN_AVAILABILITY,
                |_| CommandAvailability::Available,
            );
            let output = context.run_headless(input(events), |ui| {
                super::super::super::show_prepared(
                    ui,
                    &mut harness.cx().with_foreign_availability(answers.clone()),
                );
            });
            let mut painted = Vec::new();
            for clipped in &output.shapes {
                walk(&clipped.shape, &mut painted);
            }
            painted
        }

        fn context() -> egui::Context {
            let context = egui::Context::default();
            crate::ui::Theme::default().apply(&context);
            context
        }

        /// Press what reads `label` on the page; what the page painted on the
        /// frame after the press.
        fn press(
            context: &egui::Context,
            harness: &mut SourceHarness,
            label: &str,
        ) -> Vec<(String, egui::Rect)> {
            let shown = frame(context, harness, Vec::new());
            let at = shown
                .iter()
                .rev()
                .find(|(text, _)| text == label)
                .unwrap_or_else(|| panic!("{label} is on the page: {shown:?}"))
                .1
                .center();
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = frame(context, harness, vec![egui::Event::PointerMoved(at)]);
            let _ = frame(context, harness, vec![button(true)]);
            let _ = frame(context, harness, vec![button(false)]);
            frame(context, harness, Vec::new())
        }

        /// A `.scs` deck is checked by the Spectre front end: the check
        /// reports none of the SPICE parser's reading of Spectre syntax.
        #[test]
        fn a_spectre_deck_is_checked_as_spectre() {
            let context = context();
            let mut harness = deck(
                "amp.scs",
                "simulator lang=spectre\nv1 (a 0) vsource dc=1\nr1 (a 0) resistor r=1k\n",
            );
            let _ = frame(&context, &mut harness, Vec::new());
            let _ = frame(&context, &mut harness, Vec::new());
            let findings = harness
                .state
                .netlist
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>();
            assert!(
                !findings
                    .iter()
                    .any(|message| message.contains("Expected node name")),
                "{findings:?}"
            );
        }

        /// A deck whose text names LTspice and declares nothing shows the
        /// band, and its button declares LTspice in the deck.
        #[test]
        fn the_hint_band_reads_the_deck_as_the_program_its_text_names() {
            let context = context();
            let mut harness = deck("amp.cir", "* amp.asc\nR1 a 0 1k\n.backanno\n.end\n");
            let _ = frame(&context, &mut harness, Vec::new());
            let shown = frame(&context, &mut harness, Vec::new());
            assert!(
                shown
                    .iter()
                    .any(|(text, _)| text == "Written by LTspice? .backanno on line 3."),
                "{shown:?}"
            );
            let _ = press(&context, &mut harness, "Read as LTspice (partial)");
            assert_eq!(
                harness.model.simulation.source.netlist_content,
                "* amp.asc\n.options rspice_dialect=ltspice\nR1 a 0 1k\n.backanno\n.end\n"
            );
        }
    }
}
