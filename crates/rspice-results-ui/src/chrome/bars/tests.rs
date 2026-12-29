use super::*;
use rspice_ui_kit::raster::HeadlessContext as _;

#[derive(Default)]
struct FilterHost {
    filter: String,
}

impl SheetBarHost for FilterHost {
    fn viewer(&self) -> ResultViewer {
        ResultViewer::Op
    }
    fn export(&mut self, _: ExportRequests) {}
    fn operating_point_filter(&mut self) -> &mut String {
        &mut self.filter
    }
    fn instrument(&mut self, _: &mut Ui) {}
    fn eye_actions(&mut self, _: &mut Ui) {}
    fn table_actions(&mut self, _: &mut Ui) {}
    fn domain_controls(&mut self, _: &mut Ui) -> bool {
        false
    }
    fn purpose(&self) -> String {
        String::new()
    }
    fn zooms_plot(&self) -> bool {
        false
    }
    fn view_gesture(&mut self, _: crate::session::ViewGesture) {}
}

fn strip() -> egui::Context {
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    ctx
}

fn frame(ctx: &egui::Context, host: &mut FilterHost, events: Vec<egui::Event>) {
    let mut input = rspice_ui_kit::raster::display_input(egui::vec2(900.0, 40.0), 1.0);
    input.events = events;
    let _ = ctx.run_headless(input, |ui| show_structured_result_strip(ui, host));
}

fn settle(ctx: &egui::Context, host: &mut FilterHost) {
    for _ in 0..3 {
        frame(ctx, host, Vec::new());
    }
}

fn field_rect(ctx: &egui::Context) -> egui::Rect {
    ctx.read_response(operating_point_filter_id())
        .expect("the strip drew the filter field")
        .rect
}

#[test]
fn escape_empties_the_filter_the_reader_is_in() {
    let ctx = strip();
    let mut host = FilterHost {
        filter: "linear".to_owned(),
    };
    settle(&ctx, &mut host);
    ctx.memory_mut(|memory| memory.request_focus(operating_point_filter_id()));
    settle(&ctx, &mut host);

    frame(
        &ctx,
        &mut host,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert_eq!(host.filter, "");
}

#[test]
fn the_clear_mark_empties_the_filter_and_leaves_the_reader_in_it() {
    let ctx = strip();
    let mut host = FilterHost {
        filter: "linear".to_owned(),
    };
    settle(&ctx, &mut host);
    let field = field_rect(&ctx);
    let at = egui::pos2(field.right() - 15.0, field.center().y);
    let pointer = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };

    frame(&ctx, &mut host, vec![egui::Event::PointerMoved(at)]);
    frame(&ctx, &mut host, vec![pointer(true)]);
    frame(&ctx, &mut host, vec![pointer(false)]);
    settle(&ctx, &mut host);

    assert_eq!(host.filter, "");
    assert!(ctx.memory(|memory| memory.has_focus(operating_point_filter_id())));
    assert_eq!(field_rect(&ctx), field);
}

/// A strip of one tab folds into the sheet bar; two tabs, a page picker, or
/// a tab that is not the sheet being shown keep the strip.
#[test]
fn only_a_strip_of_the_one_view_shown_folds_into_the_sheet_bar() {
    let pz = ResultViewer::PoleZero;
    let standing = DocumentStanding {
        tracking: DocumentTracking::Latest,
        runs: "Run 1",
        changed: None,
        archive: DocumentArchive::Available,
    };
    assert_eq!(
        folded_document_bar(pz, &[pz], DocumentBarSource::QuickView),
        Some(FoldedDocumentBar { document: None })
    );
    let one_page = ["Page 1".to_owned()];
    assert_eq!(
        folded_document_bar(
            pz,
            &[pz],
            DocumentBarSource::Document {
                pages: &one_page,
                page: 0,
                standing,
            },
        ),
        Some(FoldedDocumentBar {
            document: Some(standing)
        })
    );
    let two_pages = ["Page 1".to_owned(), "Page 2".to_owned()];
    assert_eq!(
        folded_document_bar(
            pz,
            &[pz],
            DocumentBarSource::Document {
                pages: &two_pages,
                page: 0,
                standing,
            },
        ),
        None
    );
    assert_eq!(
        folded_document_bar(pz, &[pz, ResultViewer::Table], DocumentBarSource::QuickView),
        None
    );
    assert_eq!(
        folded_document_bar(ResultViewer::Table, &[pz], DocumentBarSource::QuickView),
        None
    );
}
