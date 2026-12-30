//! Workspace-scoped document tabs. Stable project identities drive every tab;
//! the shell never fabricates datasets, source files, or verification records.

use egui::{Frame, Layout, Panel, Rect, Sense, Ui, Vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::framework::host::DocumentHost;
use crate::workbench::framework::workbench_host::{ConsoleHost, WorkbenchHost};

use super::super::layout::LayoutSpec;
use super::super::state::{WorkbenchSession, Workspace, WorkspaceDocumentId};
use crate::ui::panels::{WorkbenchIcon, elide_text};
use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};
use crate::workbench::text_editor::text_editor_commands::request_text_keyboard;

/// How wide every tab stands while the strip has room for them all.
pub const TAB_WIDTH: f32 = 160.0;
/// The narrowest the tabs shrink, the start of a name beside its close:
/// past that the strip scrolls.
pub const TAB_MIN_WIDTH: f32 = 80.0;
/// A tab's room before its name, and after it on a tab with no close.
const TAB_PADDING_X: f32 = 8.0;
/// The gap between a tab's name and the box that holds its dot or close.
const TAB_MARK_GAP: f32 = 2.0;
/// The box that holds a tab's unsaved dot or its close.
const TAB_MARK_SIZE: f32 = 16.0;
/// A tab's room after that box.
const TAB_MARK_PADDING: f32 = 4.0;
const TAB_DIRTY_SIZE: f32 = 6.0;
const TAB_ACTIVE_EDGE: f32 = 2.0;
/// The padlock before the name of a tab whose document cannot be edited,
/// or the mark in its place when what the document shows is not current,
/// and its gap to the name.
const TAB_LOCK_SIZE: f32 = 12.0;
const TAB_LOCK_GAP: f32 = 4.0;
const STRIP_FADE_WIDTH: f32 = 24.0;
/// The width of Results' "+" button, which makes a new result document,
/// and the side of its glyph.
const CREATE_BUTTON_WIDTH: f32 = 40.0;
const CREATE_ICON_SIZE: f32 = 16.0;
/// Past this many hidden tabs, their menu offers a filter.
const HIDDEN_MENU_FILTER_THRESHOLD: usize = 8;
/// A hidden tab's menu row: its name, the gap, the slot for its unsaved dot,
/// and its padding. The name starts where the kit menu rows' words start.
const MENU_ROW_PADDING: f32 = 8.0;
const MENU_WORDS_LEFT: f32 = 31.0;
const MENU_ROW_END: f32 = MENU_ROW_PADDING + TAB_MARK_SIZE + MENU_ROW_PADDING;

/// The session the bar and its commands are handed: the workbench session's
/// record of the open documents, and the shell's answers for the documents
/// each workspace offers. Any session that is both is one.
pub trait DocumentSession:
    ConsoleHost
    + DocumentHost<
        WorkspaceKey = Workspace,
        DocumentId = WorkspaceDocumentId,
        Document = WorkspaceDocument,
    >
{
}

impl<S> DocumentSession for S where
    S: ConsoleHost
        + DocumentHost<
            WorkspaceKey = Workspace,
            DocumentId = WorkspaceDocumentId,
            Document = WorkspaceDocument,
        >
{
}

pub fn show(root: &mut Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    reconcile_document_registry(app.session_mut());
    let documents = visible_documents(app.session());
    if !document_strip_visible(app.workbench().workspace, documents.len()) {
        return;
    }

    let t = Tokens::get(ctx);
    // The strip is window chrome and wears the toolbar's tone. The active tab
    // wears the page's and covers the hairline, so it opens onto the document
    // beneath it; painted in the page's tone, the strip ran into the page.
    Panel::top("workbench.document_bar")
        .exact_size(layout.document_bar_height)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(false)
        .show(root, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let rect = ui.max_rect();
            let height = layout.document_bar_height;
            ui.painter().hline(
                rect.x_range(),
                (rect.bottom() - 0.5).max(rect.top()),
                egui::Stroke::new(1.0, t.color.border),
            );
            let closable = closable_documents(app.session(), &documents);
            let messages = app.workbench().messages();
            // "+N" is as wide as the most tabs it can count, so the tabs
            // before it stay put as the count changes, and never narrower
            // than a control.
            let hidden_button_width =
                crate::ui::widgets::overflow_button_width(ui, documents.len()).max(t.metrics.ctl_h);
            // Results' strip ends in a "+" that makes a new result document,
            // right after its last tab.
            let create = (app.workbench().workspace == Workspace::Results).then(|| {
                let key = crate::state::command_catalog::CommandKey::new(CREATE_RESULT_DOCUMENT);
                match app.availability(key) {
                    crate::workbench::framework::command_registry::CommandAvailability::Disabled(
                        reason,
                    ) => Some(reason),
                    _ => None,
                }
            });
            let create_width = if create.is_some() {
                CREATE_BUTTON_WIDTH.max(t.metrics.ctl_h)
            } else {
                0.0
            };
            let fit = StripFit::resolve(
                documents.len(),
                (rect.width() - create_width).max(0.0),
                hidden_button_width,
                HeldTabs::extent(ui, rect, documents.len()),
            );
            // The tabs' track: the strip's width while tabs scroll in it, else
            // just the tabs, so the "+" stands right after the last one.
            let track = if create.is_some() && !fit.overflowing {
                (documents.len() as f32 * fit.width).min(fit.tabs_width)
            } else {
                fit.tabs_width
            };
            let tab_menu = (app.workbench().workspace == Workspace::Results)
                .then(|| result_document_tab_menu_rows(app, ctx));
            let mut request = StripRequest::default();
            // Whether the strip ends on a whole tab, short of its right edge.
            let mut ends_whole = false;
            // Every row of the strip is laid out at the strip's height from
            // its top. A row at egui's default height, a control's, was
            // centred in the strip and stood its tabs that far below its top.
            let row = Vec2::new(rect.width(), height);
            ui.allocate_ui_with_layout(row, Layout::left_to_right(egui::Align::Min), |ui| {
                let scroll = ui
                    .allocate_ui_with_layout(
                        Vec2::new(track, height),
                        Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            // The track, not the content: the button after it
                            // must sit at the strip's right end.
                            ui.set_min_width(track);
                            egui::ScrollArea::horizontal()
                                .id_salt("workbench.document_tabs.scroll")
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    let clip = ui.clip_rect();
                                    let offset = clip.left() - ui.max_rect().left();
                                    let mut drawn = vec![fit.width; documents.len()];
                                    if fit.overflowing {
                                        share_what_is_left(&mut drawn, offset, clip.width());
                                    }
                                    // Scrolled, the strip ends on a whole
                                    // tab, as it starts on one: the tab its
                                    // right edge would cut is left out of
                                    // view, and "+N" lists it.
                                    if fit.overflowing {
                                        ends_whole = true;
                                        if let Some(end) = whole_tabs_end(
                                            drawn.iter().copied(),
                                            offset,
                                            clip.width(),
                                        ) {
                                            ui.set_clip_rect(clip.with_max_x(clip.left() + end));
                                        }
                                    }
                                    let row = Vec2::new(ui.available_size_before_wrap().x, height);
                                    let tabs = ui.allocate_ui_with_layout(
                                        row,
                                        Layout::left_to_right(egui::Align::Min),
                                        |ui| {
                                            let tabs = document_tabs(
                                                ui,
                                                app.session_mut(),
                                                StripTabs {
                                                    documents: &documents,
                                                    closable: &closable,
                                                    widths: &drawn,
                                                    menu: tab_menu.as_deref(),
                                                    messages,
                                                },
                                                height,
                                            );
                                            ui.add_space(trailing_room(&tabs.rects, track));
                                            tabs
                                        },
                                    );
                                    ui.ctx().accesskit_node_builder(tabs.response.id, |node| {
                                        node.set_role(egui::accesskit::Role::TabList);
                                        node.set_label("Open documents");
                                    });
                                    let tabs = tabs.inner;
                                    request.menu = tabs.menu;
                                    if let Some(closed) = tabs.closed_by_pointer
                                        && !fit.overflowing
                                    {
                                        HeldTabs::after_closing(closed, documents.len(), fit.width)
                                            .store(ui.ctx());
                                    }
                                    tabs.rects
                                })
                                .noted(ui.ctx())
                        },
                    )
                    .inner;
                if fit.overflowing {
                    stand_tabs_whole(ui, app.session(), &documents, &scroll);
                } else if let Some(active) =
                    authoritative_active_document(app.session(), &documents)
                {
                    // Every tab is in view: the active one is revealed.
                    let key = egui::Id::new(("workbench.document_tabs.active", &active));
                    ctx.data_mut(|data| data.insert_temp(revealed_key(), (key, true)));
                }
                paint_scroll_fades(ui, &scroll, t.color.bg_panel, ends_whole);
                if let Some(refusal) = &create {
                    request.create = create_document_button(
                        ui,
                        refusal.as_deref(),
                        Vec2::new(create_width, height),
                    );
                }
                if fit.overflowing {
                    let hidden = documents
                        .iter()
                        .zip(&scroll.inner)
                        .filter(|(_, tab)| !in_view(scroll.inner_rect, **tab))
                        .map(|(document, _)| document)
                        .collect::<Vec<_>>();
                    let button = Rect::from_min_size(
                        ui.cursor().min,
                        Vec2::new(hidden_button_width, height),
                    );
                    hidden_documents_button(ui, app.session_mut(), &hidden, button);
                }
            });
            run_strip_request(app, request, &documents);
        });
}

/// Do what the strip was asked for. A tab's Rename and Delete act on the
/// document shown, so the tab's document is shown first, as Close others
/// keeps the one shown.
fn run_strip_request(
    app: &mut impl WorkbenchHost,
    request: StripRequest,
    documents: &[WorkspaceDocument],
) {
    use crate::state::command_catalog::CommandKey;
    if request.create {
        app.execute(CommandKey::new(CREATE_RESULT_DOCUMENT));
    }
    let Some((document, choice)) = request.menu else {
        return;
    };
    match choice {
        TabMenuChoice::Close => {
            close_document(app.session_mut(), &document, documents);
        }
        TabMenuChoice::CloseOthers => {
            if activate_document(app.session_mut(), &document) {
                close_other_documents(app.session_mut());
            }
        }
        TabMenuChoice::Rename => {
            if activate_document(app.session_mut(), &document) {
                app.execute(CommandKey::new(RENAME_RESULT_DOCUMENT));
            }
        }
        TabMenuChoice::Delete => {
            if activate_document(app.session_mut(), &document) {
                app.execute(CommandKey::new(DELETE_RESULT_DOCUMENT));
            }
        }
    }
}

/// The "+" at the end of Results' strip, which opens the New result
/// document form; greyed, saying why, while no document can be made. True
/// when it was pressed.
fn create_document_button(ui: &mut Ui, refusal: Option<&str>, size: Vec2) -> bool {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        size,
        if refusal.is_none() {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            refusal.is_none(),
            NEW_RESULT_DOCUMENT,
        )
    });
    if response.hovered() && refusal.is_none() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    WorkbenchIcon::Add.paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(CREATE_ICON_SIZE)),
        match (refusal, response.hovered()) {
            (Some(_), _) => t.color.text_faint,
            (None, true) => t.color.text,
            (None, false) => t.color.text_dim,
        },
    );
    theme::paint_focus_ring(ui, &response, rect);
    let response = match refusal {
        Some(refusal) => {
            let mut reason = refusal.chars();
            let reason = reason.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(reason).collect()
            });
            response.on_hover_text(format!("{NEW_RESULT_DOCUMENT}\n{reason}"))
        }
        None => response.on_hover_text(NEW_RESULT_DOCUMENT),
    };
    response.clicked()
}

/// The command that opens the New result document form, which Results'
/// strip offers at its end.
const CREATE_RESULT_DOCUMENT: &str = "create-result-document";
/// The commands that rename and delete the saved result document shown,
/// which a result document's tab offers in its menu.
const RENAME_RESULT_DOCUMENT: &str = "rename-result-document";
const DELETE_RESULT_DOCUMENT: &str = "delete-result-document";
/// The commands that close the document in front and every other one, whose
/// keys a result document's tab menu shows beside its Close rows.
const CLOSE_DOCUMENT: &str = "close-document";
const CLOSE_OTHER_DOCUMENTS: &str = "close-other-documents";
/// What Results' strip offers at its end.
const NEW_RESULT_DOCUMENT: &str = "New result document\u{2026}";

/// What a tab's menu asked for, of the tab it was opened on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabMenuChoice {
    Rename,
    Close,
    CloseOthers,
    Delete,
}

/// What the reader asked of the strip that only its host can do: a tab's
/// menu choice, or the strip's "+".
#[derive(Default)]
struct StripRequest {
    menu: Option<(WorkspaceDocumentId, TabMenuChoice)>,
    create: bool,
}

/// How the strip's tabs share its width.
///
/// Every tab is as wide as every other, the active one too, so choosing
/// another document moves none of them: [`TAB_WIDTH`] while the strip has
/// room, and past that they shrink together to [`TAB_MIN_WIDTH`], whatever
/// they name. Only past that does the strip scroll, and only then does it give
/// up room for the button that lists the tabs scrolled out of view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StripFit {
    /// The width of every tab.
    pub width: f32,
    /// The width the tabs scroll within.
    pub tabs_width: f32,
    /// Whether some tabs are out of view even at their narrowest.
    pub overflowing: bool,
}

impl StripFit {
    /// How `count` tabs share `strip_width`, or `held` where the strip keeps
    /// them to less ([`HeldTabs`]).
    pub fn resolve(
        count: usize,
        strip_width: f32,
        hidden_button_width: f32,
        held: Option<f32>,
    ) -> Self {
        let room = held.map_or(strip_width, |held| held.min(strip_width));
        let width = (room / count.max(1) as f32).min(TAB_WIDTH);
        let overflowing = count > 1 && width < TAB_MIN_WIDTH - 0.01;
        Self {
            width: if overflowing { TAB_MIN_WIDTH } else { width },
            tabs_width: if overflowing {
                (strip_width - hidden_button_width).max(1.0)
            } else {
                strip_width
            },
            overflowing,
        }
    }
}

/// The room the tabs keep to after the pointer closed one, until it leaves
/// the strip.
///
/// The tabs left would otherwise grow at once into the closed one's room and
/// carry their closes away from under the pointer. Held, the next tab's close
/// comes to where the closed one's was, so several tabs close one after
/// another without moving the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HeldTabs {
    /// How many tabs are left once the close is done.
    count: usize,
    /// The width they share.
    extent: f32,
}

impl HeldTabs {
    fn key() -> egui::Id {
        egui::Id::new("workbench.document_tabs.held")
    }

    /// What `count` tabs, each `width` wide, keep to once the one at `closed`
    /// is gone. The tab after it moves into its place at the width it has; the
    /// last one has none after it, so the others grow to end where it ended.
    fn after_closing(closed: usize, count: usize, width: f32) -> Self {
        let left = count - 1;
        let places = if closed == left { count } else { left };
        Self {
            count: left,
            extent: places as f32 * width,
        }
    }

    fn store(self, ctx: &egui::Context) {
        ctx.data_mut(|data| data.insert_temp(Self::key(), self));
    }

    /// The room `count` tabs keep to, while the pointer that closed the last
    /// one is still over `strip`.
    fn extent(ui: &Ui, strip: Rect, count: usize) -> Option<f32> {
        let held = ui.data(|data| data.get_temp::<Self>(Self::key()))?;
        let over = ui.input(|input| {
            input
                .pointer
                .hover_pos()
                .is_some_and(|pointer| strip.contains(pointer))
        });
        if !over || count < held.count {
            ui.data_mut(|data| data.remove::<Self>(Self::key()));
            return None;
        }
        // A tab more than that is one whose close is still being asked about,
        // or one just opened.
        (count == held.count).then_some(held.extent)
    }
}

/// The tabs wholly in view of a scrolled strip, at `drawn` widths, share
/// what the viewport `width` wide at `offset` has left after them, so they
/// reach "+N" with no band of empty strip before it.
fn share_what_is_left(drawn: &mut [f32], offset: f32, width: f32) {
    let mut start = 0.0;
    let mut shown: Option<(usize, usize, f32)> = None;
    for (index, tab) in drawn.iter().enumerate() {
        let end = start + tab;
        if start >= offset - 0.5 {
            if end > offset + width + 0.5 {
                break;
            }
            shown = Some(shown.map_or((index, index, end), |(first, _, _)| (first, index, end)));
        }
        start = end;
    }
    if let Some((first, last, end)) = shown {
        let left = offset + width - end;
        if left > 0.5 {
            let each = left / (last - first + 1) as f32;
            drawn[first..=last].iter_mut().for_each(|tab| *tab += each);
        }
    }
}

/// Fade the strip's ends where tabs carry on out of view, above the hairline.
/// A strip that `ends_whole`, on a whole tab short of its right edge, fades
/// no tab there: the room after the tab and "+N" say that more follow.
fn paint_scroll_fades(
    ui: &Ui,
    scroll: &egui::scroll_area::ScrollAreaOutput<Vec<Rect>>,
    color: egui::Color32,
    ends_whole: bool,
) {
    let band = scroll
        .inner_rect
        .with_max_y(scroll.inner_rect.bottom() - 1.0);
    let before = scroll.state.offset.x;
    let after = scroll.content_size.x
        - trailing_room(&scroll.inner, scroll.inner_rect.width())
        - band.width()
        - before;
    let width = STRIP_FADE_WIDTH.min(band.width() * 0.5);
    if before > 0.5 {
        let edge = Rect::from_min_size(band.left_top(), Vec2::new(width, band.height()));
        paint_horizontal_fade(ui.painter(), edge, color, egui::Color32::TRANSPARENT);
    }
    if after > 0.5 && !ends_whole {
        let edge = Rect::from_min_max(egui::pos2(band.right() - width, band.top()), band.max);
        paint_horizontal_fade(ui.painter(), edge, egui::Color32::TRANSPARENT, color);
    }
}

fn paint_horizontal_fade(
    painter: &egui::Painter,
    rect: Rect,
    left: egui::Color32,
    right: egui::Color32,
) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), left);
    mesh.colored_vertex(rect.right_top(), right);
    mesh.colored_vertex(rect.right_bottom(), right);
    mesh.colored_vertex(rect.left_bottom(), left);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

/// "+N" at the strip's right end while tabs are out of view, the kit's
/// overflow button as a trace legend ends in; its menu lists those tabs and
/// only those, and a choice opens the document, which scrolls its tab into
/// view.
fn hidden_documents_button(
    ui: &mut Ui,
    state: &mut impl DocumentSession,
    hidden: &[&WorkspaceDocument],
    rect: Rect,
) {
    let t = Tokens::get(ui.ctx());
    let active = active_document_id(state);
    let description = match hidden.len() {
        1 => "1 more open document".to_owned(),
        count => format!("{count} more open documents"),
    };
    let filter_id = egui::Id::new("workbench.document_tabs.hidden_filter");
    let mut chosen = None;
    let response = crate::ui::widgets::overflow_button(ui, rect, hidden.len(), None, &description);
    // The strip's hairline runs on under the button, lit or not.
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    crate::ui::widgets::menu_popup(&response).show(|ui| {
        // The menu is as wide as its widest row, measured from the hidden
        // documents' names, so every name shows whole. The filter spans the
        // same width: it neither widens the menu nor holds it wider.
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let widest = hidden
            .iter()
            .map(|document| {
                let words = ui
                    .painter()
                    .layout_no_wrap(document.label(), font.clone(), egui::Color32::PLACEHOLDER)
                    .size()
                    .x;
                MENU_WORDS_LEFT + words + MENU_ROW_END
            })
            .fold(0.0, f32::max);
        ui.set_width(widest.ceil());
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut filter = String::new();
        if hidden.len() > HIDDEN_MENU_FILTER_THRESHOLD {
            filter = ui
                .data(|data| data.get_temp::<String>(filter_id))
                .unwrap_or_default();
            ui.add(
                egui::TextEdit::singleline(&mut filter)
                    .hint_text("Filter")
                    .desired_width(f32::INFINITY),
            );
            ui.data_mut(|data| data.insert_temp(filter_id, filter.clone()));
            ui.add_space(4.0);
        }
        let needle = filter.trim().to_lowercase();
        for document in hidden
            .iter()
            .filter(|document| document.label().to_lowercase().contains(&needle))
        {
            let row = hidden_document_row(ui, document, active.as_ref() == Some(&document.id));
            if row.clicked() {
                chosen = Some(document.id.clone());
                ui.close();
            }
        }
    });
    if let Some(document) = chosen {
        ui.data_mut(|data| data.remove::<String>(filter_id));
        activate_document(state, &document);
        request_text_keyboard(ui.ctx());
    }
    response.on_hover_text(description);
}

/// One hidden tab in the "+N" menu, laid out as the kit lays a menu row: at
/// the menu row height, left-aligned, the document's full name where the kit
/// rows' words start, and its unsaved dot at the right end.
/// The pointer or the keyboard's focus lights the row; the open document's
/// row wears the selection's fill.
fn hidden_document_row(
    ui: &mut Ui,
    document: &WorkspaceDocument,
    selected: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let label = document.label();
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::MENU_ROW_HEIGHT),
        Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            &label,
        )
    });
    if document.dirty {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description("Unsaved changes.");
        });
    }
    let mut shortened = false;
    if ui.is_rect_visible(rect) {
        let highlighted = response.has_focus() || response.hovered();
        if selected {
            ui.painter().rect_filled(rect, t.radius, t.color.accent_dim);
        } else if highlighted {
            ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
        }
        let words_left = rect.left() + MENU_WORDS_LEFT;
        let words_right = rect.right() - MENU_ROW_END;
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let shown = cut_label(ui, document, &font, (words_right - words_left).max(0.0));
        shortened = shown != label;
        ui.painter().text(
            egui::pos2(words_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            if selected || highlighted {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        if document.dirty {
            paint_unsaved_dot(
                ui,
                egui::pos2(
                    rect.right() - MENU_ROW_PADDING - TAB_MARK_SIZE * 0.5,
                    rect.center().y,
                ),
            );
        }
    }
    theme::paint_focus_ring(ui, &response, rect);
    if shortened {
        response.on_hover_text(label)
    } else {
        response
    }
}

/// A document's unsaved marker, on its tab and on its menu row: a live
/// state, not a warning, so a dot in the secondary text tone, not amber.
fn paint_unsaved_dot(ui: &Ui, center: egui::Pos2) {
    let t = Tokens::get(ui.ctx());
    ui.painter()
        .circle_filled(center, TAB_DIRTY_SIZE * 0.5, t.color.text_dim);
}

pub fn is_visible(app: &impl WorkbenchHost) -> bool {
    document_strip_visible(
        app.workbench().workspace,
        visible_documents(app.session()).len(),
    )
}

/// Read-only document metadata used by shell-owned document/session managers.
///
/// The descriptor is deliberately derived from the same authoritative source
/// as the tab strip. Consumers cannot mutate project documents by editing a
/// cached presentation model.
#[derive(Debug, Clone)]
pub struct WorkspaceDocumentDescriptor {
    pub id: WorkspaceDocumentId,
    pub label: String,
    pub dirty: bool,
    pub active: bool,
    pub open: bool,
    pub closable: bool,
}

pub fn document_descriptors(state: &impl DocumentSession) -> Vec<WorkspaceDocumentDescriptor> {
    let available = available_documents(state);
    let active = authoritative_active_document(state, &available);
    let root = available.first().map(|root| root.id.clone());
    available
        .into_iter()
        .enumerate()
        .map(|(index, document)| WorkspaceDocumentDescriptor {
            open: (index == 0 && !document.id.closes_when_first())
                || document.id.is_pinned()
                || !state.workbench().documents.is_closed(&document.id)
                || active.as_ref() == Some(&document.id),
            active: active.as_ref() == Some(&document.id),
            closable: closable(&document.id, root.as_ref()),
            label: document.label(),
            id: document.id,
            dirty: document.dirty,
        })
        .collect()
}

pub fn active_document_id(state: &impl DocumentSession) -> Option<WorkspaceDocumentId> {
    let available = owned_available_documents(state);
    authoritative_active_document(state, &available)
}

/// The active document of the workspace `workbench` shows, as
/// [`active_document_id`] resolves it, for a caller that holds the session,
/// the model, and that workspace's `documents` and `page_document` rather
/// than the whole host.
pub fn active_document_among(
    workbench: &WorkbenchSession,
    model: &Model,
    documents: Vec<WorkspaceDocument>,
    page_document: Option<WorkspaceDocumentId>,
) -> Option<WorkspaceDocumentId> {
    let available = owned_documents(workbench, documents);
    resolve_active_document(workbench, model, page_document, &available)
}

pub fn activate_document_by_id(
    state: &mut impl DocumentSession,
    document: &WorkspaceDocumentId,
) -> bool {
    activate_document(state, document)
}

pub fn cycle_document(state: &mut impl DocumentSession, previous: bool) -> bool {
    reconcile_document_registry(state);
    let documents = visible_documents(state);
    if documents.len() < 2 {
        return false;
    }
    let active = authoritative_active_document(state, &documents);
    let current = active
        .as_ref()
        .and_then(|active| documents.iter().position(|document| document.id == *active))
        .unwrap_or_default();
    let next = if previous {
        (current + documents.len() - 1) % documents.len()
    } else {
        (current + 1) % documents.len()
    };
    activate_document(state, &documents[next].id)
}

pub fn close_other_documents(state: &mut impl DocumentSession) -> usize {
    reconcile_document_registry(state);
    let documents = owned_available_documents(state);
    let active = authoritative_active_document(state, &documents);
    let mut closed = 0;
    for document in &documents {
        if document_is_closable(state, &document.id) && active.as_ref() != Some(&document.id) {
            let was_closed = state.workbench().documents.is_closed(&document.id);
            state.workbench_mut().documents.close(&document.id);
            closed += usize::from(!was_closed);
        }
    }
    closed
}

pub fn close_all_documents(state: &mut impl DocumentSession) -> usize {
    if !state.commit_pending_edit() {
        return 0;
    }
    reconcile_document_registry(state);
    let documents = owned_available_documents(state);
    let root = documents
        .iter()
        .find(|document| !document_is_closable(state, &document.id))
        .or_else(|| documents.first())
        .map(|document| document.id.clone());
    let Some(root) = root else {
        return 0;
    };
    if !activate_document(state, &root) {
        return 0;
    }
    let mut closed = 0;
    for document in &documents {
        if !document_is_closable(state, &document.id) {
            continue;
        }
        let was_closed = state.workbench().documents.is_closed(&document.id);
        state.workbench_mut().documents.close(&document.id);
        closed += usize::from(!was_closed);
    }
    closed
}

fn available_documents(state: &impl DocumentSession) -> Vec<WorkspaceDocument> {
    available_documents_for_workspace(state, state.workbench().workspace)
}

pub fn available_documents_for_workspace(
    state: &impl DocumentSession,
    workspace: Workspace,
) -> Vec<WorkspaceDocument> {
    #[cfg(any(test, feature = "test-support"))]
    DOCUMENT_LISTS.with(|lists| lists.set(lists.get() + 1));
    state.workspace_documents(workspace)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread listed a workspace's documents.
    pub static DOCUMENT_LISTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tabs this thread laid out and painted.
    pub static TABS_LAID_OUT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn owned_available_documents(state: &impl DocumentSession) -> Vec<WorkspaceDocument> {
    owned_documents(state.workbench(), available_documents(state))
}

/// The `documents` the current window holds, in its order, the pinned ones
/// first: the generated netlist leads the strip however late it was built.
fn owned_documents(
    workbench: &WorkbenchSession,
    documents: Vec<WorkspaceDocument>,
) -> Vec<WorkspaceDocument> {
    let current = workbench.window_session.current();
    let order = workbench
        .window_session
        .state(current)
        .map(|window| window.documents.clone())
        .unwrap_or_default();
    let mut documents = documents
        .into_iter()
        .filter(|document| workbench.window_session.belongs_to_current(&document.id))
        .collect::<Vec<_>>();
    documents.sort_by_key(|document| {
        (
            !document.id.is_pinned(),
            order
                .iter()
                .position(|candidate| candidate == &document.id)
                .unwrap_or(usize::MAX),
        )
    });
    documents
}

/// Whether `document` can be closed, its workspace's first document being
/// `root`: never a pinned one, and otherwise any but the root, or the root
/// too on a page that stands with none open. The strip's close mark, its
/// spoken "Press Delete to close.", the descriptors and the close itself all
/// ask this, so a tab that offers a close closes.
fn closable(document: &WorkspaceDocumentId, root: Option<&WorkspaceDocumentId>) -> bool {
    !document.is_pinned()
        && (document.closes_when_first() || root.is_some_and(|root| root != document))
}

fn document_is_closable(state: &impl DocumentSession, document: &WorkspaceDocumentId) -> bool {
    closable(
        document,
        available_documents_for_workspace(state, document.workspace())
            .first()
            .map(|root| &root.id),
    )
}

/// Whether each of `documents` can be closed, as [`closable`] answers it,
/// with each workspace's documents listed once rather than once a tab: a
/// strip can hold hundreds of retained runs.
fn closable_documents(state: &impl DocumentSession, documents: &[WorkspaceDocument]) -> Vec<bool> {
    let mut roots = Vec::<(Workspace, Option<WorkspaceDocumentId>)>::new();
    documents
        .iter()
        .map(|document| {
            let workspace = document.id.workspace();
            let at = roots
                .iter()
                .position(|(listed, _)| *listed == workspace)
                .unwrap_or_else(|| {
                    let root = available_documents_for_workspace(state, workspace)
                        .into_iter()
                        .next()
                        .map(|root| root.id);
                    roots.push((workspace, root));
                    roots.len() - 1
                });
            closable(&document.id, roots[at].1.as_ref())
        })
        .collect()
}

fn authoritative_active_document(
    state: &impl DocumentSession,
    available: &[WorkspaceDocument],
) -> Option<WorkspaceDocumentId> {
    resolve_active_document(
        state.workbench(),
        state.model(),
        state.page_document(state.workbench().workspace),
        available,
    )
}

/// Which of the `available` documents of the workspace `workbench` shows is
/// active: the page's own document where this window holds it, then the
/// window's choice, then the workspace's own candidate, then the window's
/// first.
fn resolve_active_document(
    workbench: &WorkbenchSession,
    model: &Model,
    page_document: Option<WorkspaceDocumentId>,
    available: &[WorkspaceDocument],
) -> Option<WorkspaceDocumentId> {
    let current_window = workbench.window_session.current();
    if let Some(document) = page_document
        && available.iter().any(|candidate| candidate.id == document)
        && workbench.window_session.owner(&document) == current_window
    {
        return Some(document);
    }
    if let Some(document) = workbench
        .window_session
        .active_document(current_window, workbench.workspace)
        .filter(|document| {
            available.iter().any(|candidate| candidate.id == **document)
                && workbench.window_session.owner(document) == current_window
        })
    {
        return Some(document.clone());
    }
    let candidate = match workbench.workspace {
        Workspace::Results => model
            .simulation
            .active_run()
            .map(|run| WorkspaceDocumentId::ResultDataset(run.dataset_id)),
        workspace => workbench.documents.active(workspace).cloned(),
    };
    candidate
        .filter(|candidate| {
            available.iter().any(|document| document.id == *candidate)
                && workbench.window_session.owner(candidate) == current_window
        })
        .or_else(|| {
            available
                .iter()
                .find(|document| workbench.window_session.owner(&document.id) == current_window)
                .map(|document| document.id.clone())
        })
}

pub fn visible_documents(state: &impl DocumentSession) -> Vec<WorkspaceDocument> {
    let available = owned_available_documents(state);
    let active = authoritative_active_document(state, &available);
    available
        .into_iter()
        .enumerate()
        .filter(|(index, document)| {
            *index == 0
                || !state.workbench().documents.is_closed(&document.id)
                || active.as_ref() == Some(&document.id)
        })
        .map(|(_, document)| document)
        .collect()
}

fn reconcile_document_registry(state: &mut impl DocumentSession) {
    let available = available_documents(state);
    let workspace = state.workbench().workspace;
    state.workbench_mut().documents.retain_available(
        workspace,
        available.iter().map(|document| document.id.clone()),
    );
    if let Some(active) = authoritative_active_document(state, &available) {
        state.workbench_mut().documents.activate(active);
    }
    let all_available = Workspace::ALL
        .into_iter()
        .flat_map(|workspace| available_documents_for_workspace(state, workspace))
        .map(|document| document.id)
        .collect::<Vec<_>>();
    state
        .workbench_mut()
        .window_session
        .retain_documents(all_available);
}

/// Whether `workspace`'s strip shows with `document_count` documents open.
/// A workspace that opens documents shows its strip from the first, so the
/// tab says what is open and the strip does not appear and vanish as a
/// second document opens and closes. Models is one fixed page, with nothing
/// to switch to or close, and draws none.
pub fn document_strip_visible(workspace: Workspace, document_count: usize) -> bool {
    match workspace {
        Workspace::Models => false,
        _ => document_count > 0,
    }
}

/// The tabs a strip draws: its documents, whether each can be closed, and
/// the width each is drawn at.
struct StripTabs<'a> {
    documents: &'a [WorkspaceDocument],
    closable: &'a [bool],
    widths: &'a [f32],
    /// The rows of a result document's tab menu, in Results.
    menu: Option<&'a [super::title_bar::menu_entries::MenuRow]>,
    /// What a read-only tab is called to a screen reader.
    messages: crate::workbench::localization::MessageCatalog,
}

/// What drawing the tabs came to.
struct DrawnTabs {
    /// Where each tab went, in document order.
    rects: Vec<Rect>,
    /// What a tab's menu asked for.
    menu: Option<(WorkspaceDocumentId, TabMenuChoice)>,
    /// The tab the pointer closed, by its close or the middle button.
    closed_by_pointer: Option<usize>,
}

/// Draw every tab as the strip's fit has them share it.
///
/// A tab wholly outside the strip's view is given its room and nothing
/// else: no pointer can reach it and no key can focus it, since only the
/// active tab takes focus. The active tab is always drawn, and so is every
/// tab while a reader of the accessibility tree is listening, which must
/// hear them all.
fn document_tabs(
    ui: &mut egui::Ui,
    state: &mut impl DocumentSession,
    tabs: StripTabs<'_>,
    height: f32,
) -> DrawnTabs {
    let StripTabs {
        documents,
        closable,
        widths,
        menu: tab_menu,
        messages,
    } = tabs;
    let active = authoritative_active_document(state, documents);
    // A strip of schematics from the default library can omit the repeated
    // view suffix when it shrinks. Mixed views keep it to distinguish them.
    let compact = documents.iter().all(|doc| {
        matches!(&doc.id, WorkspaceDocumentId::CellView(v) if v.view == "schematic")
            && doc.library.is_none()
    });
    let mut menu = None;
    let listened = ui.ctx().accesskit_node_builder(ui.id(), |_| ()).is_some();
    let view = ui.clip_rect().x_range();
    let mut open = None;
    let mut close = None;
    let mut focus_index = None;
    let mut closed_by_pointer = None;
    let mut tab_ids = Vec::with_capacity(documents.len());
    let mut tab_rects = Vec::with_capacity(documents.len());

    for (index, document) in documents.iter().enumerate() {
        let selected = active.as_ref() == Some(&document.id);
        let size = Vec2::new(widths[index], height);
        let left = ui.cursor().min.x;
        if !selected && !listened && (left + size.x < view.min || left > view.max) {
            let (rect, response) = ui
                .push_id(("document", &document.id), |ui| {
                    ui.allocate_exact_size(size, Sense::hover())
                })
                .inner;
            tab_ids.push(response.id);
            tab_rects.push(rect);
            continue;
        }
        let tab = ui
            .push_id(("document", &document.id), |ui| {
                document_tab(
                    ui,
                    DocumentTabPresentation {
                        compact,
                        document,
                        selected,
                        closable: closable[index],
                        size,
                        messages,
                    },
                )
            })
            .inner;
        tab_ids.push(tab.response.id);
        tab_rects.push(tab.response.rect);

        // A pointer press activates a tab without taking keyboard focus, so
        // the focus ring appears only for a reader who is using the keys.
        // The middle button closes a tab, as its close does.
        if tab.close_clicked || (tab.response.middle_clicked() && closable[index]) {
            close = Some((index, document.id.clone(), tab.response.has_focus()));
            closed_by_pointer = Some(index);
        } else if tab.response.clicked() {
            // A click on a tab is a click into its page: its text takes the
            // keyboard. The arrow keys keep it on the strip.
            request_text_keyboard(ui.ctx());
            if !selected {
                open = Some(document.id.clone());
            }
        }
        if let WorkspaceDocumentId::VisualizationDocument(_) = document.id
            && let Some(rows) = tab_menu
            && let Some(choice) = result_document_tab_menu(&tab.response, rows)
        {
            menu = Some((document.id.clone(), choice));
        }

        if tab.response.has_focus() {
            let key = ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                    Some(TabKey::Previous)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
                    Some(TabKey::Next)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                    Some(TabKey::First)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                    Some(TabKey::Last)
                } else {
                    None
                }
            });
            let key = if key.is_none() && crate::ui::input::take_delete_key(ui.ctx()) {
                Some(TabKey::Close)
            } else {
                key
            };
            match key {
                Some(TabKey::Previous) => {
                    focus_index = Some((index + documents.len() - 1) % documents.len())
                }
                Some(TabKey::Next) => focus_index = Some((index + 1) % documents.len()),
                Some(TabKey::First) => focus_index = Some(0),
                Some(TabKey::Last) => focus_index = Some(documents.len() - 1),
                Some(TabKey::Close) if closable[index] => {
                    close = Some((index, document.id.clone(), true))
                }
                Some(TabKey::Close) | None => {}
            }
        }
    }

    if let Some(index) = focus_index {
        open = Some(documents[index].id.clone());
        ui.memory_mut(|memory| memory.request_focus(tab_ids[index]));
    }
    if let Some(document) = open {
        activate_document(state, &document);
    }
    if let Some((closed_index, document, had_focus)) = close {
        let focus_after_close = if closed_index + 1 < documents.len() {
            closed_index + 1
        } else {
            closed_index.saturating_sub(1)
        };
        if close_document(state, &document, documents) && had_focus {
            ui.memory_mut(|memory| memory.request_focus(tab_ids[focus_after_close]));
        }
    }
    DrawnTabs {
        rects: tab_rects,
        menu,
        closed_by_pointer,
    }
}

/// The rows of a saved result document's tab menu: its name, closing it or
/// the others, and deleting it, each with the key its command is bound to.
/// Closing never deletes; deleting asks nothing, since Undo puts the
/// document back, and neither renaming nor deleting is offered on a project
/// open read-only.
fn result_document_tab_menu_rows(
    app: &impl WorkbenchHost,
    ctx: &egui::Context,
) -> Vec<super::title_bar::menu_entries::MenuRow> {
    use super::title_bar::menu_entries::{CommandRow, MenuRow};
    use crate::state::command_catalog::CommandKey;
    use crate::workbench::framework::command_registry::CommandAvailability;
    let platform = crate::workbench::app_state::session::shortcuts::runtime_command_platform(ctx);
    let editable = if app.model().safe_mode.project_read_only() {
        CommandAvailability::Disabled("the project is open read-only")
    } else {
        CommandAvailability::Available
    };
    let row = |command: &'static str, label: &'static str, availability: CommandAvailability| {
        let command = CommandKey::new(command);
        MenuRow::Command(CommandRow::new(
            command,
            label,
            app.shortcut_label(command, platform, ctx.os()),
            availability,
        ))
    };
    vec![
        row(RENAME_RESULT_DOCUMENT, "Rename\u{2026}", editable),
        MenuRow::Separator,
        row(CLOSE_DOCUMENT, "Close", CommandAvailability::Available),
        row(
            CLOSE_OTHER_DOCUMENTS,
            "Close others",
            CommandAvailability::Available,
        ),
        MenuRow::Separator,
        row(DELETE_RESULT_DOCUMENT, "Delete", editable),
    ]
}

/// A saved result document's tab menu of `rows`, drawn as the menu bar
/// draws its menus and hung below the tab as they hang below their names,
/// and what the reader chose from it.
fn result_document_tab_menu(
    tab: &egui::Response,
    rows: &[super::title_bar::menu_entries::MenuRow],
) -> Option<TabMenuChoice> {
    let choice = super::title_bar::context_menu_below(tab, "Document tab menu", |_| rows.to_vec())?;
    match choice.command().as_str() {
        RENAME_RESULT_DOCUMENT => Some(TabMenuChoice::Rename),
        CLOSE_DOCUMENT => Some(TabMenuChoice::Close),
        CLOSE_OTHER_DOCUMENTS => Some(TabMenuChoice::CloseOthers),
        DELETE_RESULT_DOCUMENT => Some(TabMenuChoice::Delete),
        _ => None,
    }
}

/// Where the strip remembers which tab was last made active and whether it
/// has been brought into view.
fn revealed_key() -> egui::Id {
    egui::Id::new("workbench.document_tabs.revealed")
}

/// The room the strip's scroll keeps after its last tab, `tabs` laid out
/// along a viewport `width` wide, so that every tab can stand first at its
/// left edge: none while every tab is in view.
fn trailing_room(tabs: &[Rect], width: f32) -> f32 {
    let (Some(first), Some(last)) = (tabs.first(), tabs.last()) else {
        return 0.0;
    };
    let end = last.right() - first.left();
    if end <= width + 0.5 {
        return 0.0;
    }
    // The first tab whose start leaves every tab after it in view.
    let start = tabs
        .iter()
        .map(|tab| tab.left() - first.left())
        .find(|start| end - start <= width + 0.5)
        .unwrap_or(end);
    (start + width - end).max(0.0)
}

/// Where the last tab wholly in view ends, from the left edge of a viewport
/// `width` wide scrolled to `offset`, when the viewport's right edge cuts the
/// tab after it: tabs `widths` wide laid end to end. `None` when no tab is
/// cut there, or when no tab stands wholly in view to end on.
fn whole_tabs_end(widths: impl IntoIterator<Item = f32>, offset: f32, width: f32) -> Option<f32> {
    let right = offset + width;
    let mut start = 0.0;
    let mut whole = None;
    for tab in widths {
        let end = start + tab;
        if end > right + 0.5 {
            // The first tab past the right edge: cut by it, or after it.
            return whole
                .filter(|_| start < right - 0.5)
                .map(|end: f32| end - offset);
        }
        if start >= offset - 0.5 {
            whole = Some(end);
        }
        start = end;
    }
    None
}

/// Stand the scrolled strip on a tab's start, so no tab is cut at its left
/// edge, and bring the active tab into view when it becomes active, whether
/// by a press, Ctrl+Tab or the navigator. The active tab is brought in only
/// until it is in view: brought in every frame, it would undo every turn of
/// the wheel over the strip. While the wheel turns the strip is left alone,
/// and it settles on a tab's start when the wheel stops.
fn stand_tabs_whole(
    ui: &Ui,
    state: &impl DocumentSession,
    documents: &[WorkspaceDocument],
    scroll: &egui::scroll_area::ScrollAreaOutput<Vec<Rect>>,
) {
    let viewport = scroll.inner_rect;
    let wheeling = ui.rect_contains_pointer(viewport)
        && ui.input(|input| input.smooth_scroll_delta != Vec2::ZERO);
    if wheeling {
        return;
    }
    let active = authoritative_active_document(state, documents);
    let index = active
        .as_ref()
        .and_then(|active| documents.iter().position(|document| &document.id == active));
    let key = active
        .as_ref()
        .map(|active| egui::Id::new(("workbench.document_tabs.active", active)));
    let held = ui
        .ctx()
        .data(|data| data.get_temp::<(egui::Id, bool)>(revealed_key()));
    let revealing = key.is_some_and(|key| held != Some((key, true)));
    let offset = scroll.state.offset.x;
    let tabs: Vec<(f32, f32)> = scroll
        .inner
        .iter()
        .map(|tab| {
            let start = tab.left() - viewport.left() + offset;
            (start, start + tab.width())
        })
        .collect();
    let farthest = (scroll.content_size.x - viewport.width()).max(0.0);
    let target = whole_tab_offset(
        &tabs,
        viewport.width(),
        offset,
        index.map(|index| (index, revealing)),
    )
    .clamp(0.0, farthest);
    if (target - offset).abs() > 0.5 {
        let mut stood = scroll.state;
        stood.offset.x = target;
        stood.store(ui.ctx(), scroll.id);
        ui.ctx().request_repaint();
    }
    if let (Some(key), Some(index)) = (key, index) {
        let shown = tabs.get(index).is_none_or(|(start, end)| {
            *start >= target - 0.5
                && (*end <= target + viewport.width() + 0.5 || *start <= target + 0.5)
        });
        ui.ctx()
            .data_mut(|data| data.insert_temp(revealed_key(), (key, shown)));
    }
}

/// Where a strip of `tabs`, each its start and end along the scroll, stands
/// in a viewport `width` wide now at `offset`: on a tab's start, with the
/// active tab, when `active` says it is being brought into view, all in
/// view. The tab cut at the left edge goes out of view, unless the active
/// tab would go with it.
fn whole_tab_offset(
    tabs: &[(f32, f32)],
    width: f32,
    offset: f32,
    active: Option<(usize, bool)>,
) -> f32 {
    let mut target = offset;
    let held = active.and_then(|(index, _)| tabs.get(index).copied());
    if let Some((index, true)) = active
        && let Some(&(start, end)) = tabs.get(index)
    {
        if start < target - 0.5 {
            target = start;
        } else if end > target + width + 0.5 {
            target = tabs
                .iter()
                .map(|(start, _)| *start)
                .find(|start| end - start <= width + 0.5)
                .unwrap_or(start);
        }
    }
    if tabs.iter().any(|(start, _)| (start - target).abs() <= 0.5) {
        return target;
    }
    let next = tabs
        .iter()
        .map(|(start, _)| *start)
        .find(|start| *start > target);
    let previous = tabs
        .iter()
        .map(|(start, _)| *start)
        .rfind(|start| *start < target);
    match (next, previous) {
        (Some(next), _) if held.is_none_or(|(start, _)| start >= next - 0.5) => next,
        (_, Some(previous)) => previous,
        (Some(next), None) => next,
        (None, None) => target,
    }
}

/// Whether all of `tab` is inside the strip's `viewport` across. Only the
/// horizontal extent counts: the strip scrolls one way, and its viewport can
/// be a fraction of a point shorter than the tabs it holds.
fn in_view(viewport: Rect, tab: Rect) -> bool {
    tab.left() >= viewport.left() - 0.5 && tab.right() <= viewport.right() + 0.5
}

pub fn activate_document(state: &mut impl DocumentSession, document: &WorkspaceDocumentId) -> bool {
    if document.workspace() != state.workbench().workspace {
        return false;
    }
    let activated = state.activate_owned_document(document);
    if activated {
        record_active_document(state.workbench_mut(), document);
    }
    activated
}

/// Make `document`, which its owner has just shown, the active document of
/// its workspace and of the window that holds it.
pub fn record_active_document(workbench: &mut WorkbenchSession, document: &WorkspaceDocumentId) {
    workbench.documents.activate(document.clone());
    let window = workbench.window_session.current();
    let _ = workbench
        .window_session
        .set_active_document(window, document.clone());
}

pub fn close_document(
    state: &mut impl DocumentSession,
    document: &WorkspaceDocumentId,
    documents: &[WorkspaceDocument],
) -> bool {
    let Some(closed_index) = documents
        .iter()
        .position(|candidate| candidate.id == *document)
    else {
        return false;
    };
    if !document_is_closable(state, document) || document.workspace() != state.workbench().workspace
    {
        return false;
    }
    if !state.commit_pending_edit() {
        return false;
    }
    // The document in front stays in front when another one closes. A cell
    // view is brought forward to close, so the one it covered is put back.
    let shown = authoritative_active_document(state, documents);
    let was_active = shown.as_ref() == Some(document);
    let fallback = if was_active {
        documents
            .get(closed_index + 1)
            .or_else(|| documents.get(closed_index.saturating_sub(1)))
            .map(|document| document.id.clone())
    } else {
        shown
    };

    let closed = state.close_owned_document(document).unwrap_or_else(|| {
        state.workbench_mut().documents.close(document);
        true
    });
    if closed
        && (was_active || matches!(document, WorkspaceDocumentId::CellView(_)))
        && let Some(fallback) = fallback
    {
        let source = state.workbench().window_session.owner(document);
        let primary = state.workbench().window_session.primary();
        if source != primary {
            let _ = state.workbench_mut().window_session.move_document(
                document.clone(),
                source,
                primary,
            );
        }
        activate_document(state, &fallback);
    }
    closed
}

#[derive(Clone, Copy)]
enum TabKey {
    Previous,
    Next,
    First,
    Last,
    Close,
}

struct DocumentTabResponse {
    response: egui::Response,
    close_clicked: bool,
}

struct DocumentTabPresentation<'a> {
    document: &'a WorkspaceDocument,
    compact: bool,
    selected: bool,
    closable: bool,
    size: Vec2,
    messages: crate::workbench::localization::MessageCatalog,
}

/// The room before a tab's name that its padlock takes, on the tab of a
/// document that cannot be edited: the generated netlist's. A mark that
/// says what the document shows is not current takes the same room, in the
/// padlock's place.
fn lock_width(document: &WorkspaceDocument) -> f32 {
    if document.id.reads_only() || document.standing != DocumentStanding::Current {
        TAB_LOCK_SIZE + TAB_LOCK_GAP
    } else {
        0.0
    }
}

fn text_width(painter: &egui::Painter, text: String, font: &egui::FontId) -> f32 {
    painter
        .layout_no_wrap(text, font.clone(), egui::Color32::WHITE)
        .size()
        .x
}

/// What follows a document's name to name its kind: " · symbol".
fn kind_suffix(kind: &str) -> String {
    format!(" \u{b7} {kind}")
}

/// `document`'s label as its tab or menu row shows it in `room`: whole
/// where it fits, else cut so that what tells it apart lasts longest. Its
/// kind stays whole; a library before its name gives way first, cut from
/// its end, "us…/filter", then dropped; only then is the name cut from its
/// end, "bandg… · symbol". Where that would leave under three characters of
/// the name, the whole label is cut from its end instead, "trim · sy…", as a
/// label with neither is, and never just after its dot.
fn cut_label(ui: &Ui, document: &WorkspaceDocument, font: &egui::FontId, room: f32) -> String {
    let label = document.label();
    if text_width(ui.painter(), label.clone(), font) <= room {
        return label;
    }
    if document.kind.is_none() && document.library.is_none() {
        return elide_text(ui, &label, font, room);
    }
    let suffix = document
        .kind
        .as_deref()
        .map(kind_suffix)
        .unwrap_or_default();
    let name_room = room - text_width(ui.painter(), suffix.clone(), font);
    if let Some(library) = &document.library {
        let cell = format!("/{}", document.name);
        let library_room = name_room - text_width(ui.painter(), cell.clone(), font);
        let kept = elide_text(ui, library, font, library_room);
        // A library cut to fewer than two characters says too little to
        // keep; the name alone reads better.
        if kept == *library
            || kept
                .strip_suffix('\u{2026}')
                .is_some_and(|start| start.chars().count() >= 2)
        {
            return kept + &cell + &suffix;
        }
    }
    let name = elide_text(ui, &document.name, font, name_room);
    if name == document.name
        || name
            .strip_suffix('\u{2026}')
            .is_some_and(|start| start.chars().count() >= 3)
    {
        name + &suffix
    } else {
        let cut = elide_text(ui, &label, font, room);
        match cut.strip_suffix('\u{2026}') {
            Some(kept) => format!("{}\u{2026}", kept.trim_end_matches([' ', '\u{b7}'])),
            None => cut,
        }
    }
}

fn document_tab(
    ui: &mut egui::Ui,
    presentation: DocumentTabPresentation<'_>,
) -> DocumentTabResponse {
    let DocumentTabPresentation {
        compact,
        document,
        selected,
        closable,
        size,
        messages,
    } = presentation;
    let label = document.label();
    // A document that cannot be edited says so by its padlock, and to a
    // screen reader in its name. One whose last build is kept, or is being
    // replaced, says that by a mark in the padlock's place, and after its
    // name.
    let lock = lock_width(document);
    let spoken = if document.id.reads_only() {
        messages.format(
            crate::workbench::localization::MessageId::DocumentTabReadOnlySpoken,
            &[("name", &label)],
        )
    } else {
        label.clone()
    };
    let spoken = match &document.standing {
        DocumentStanding::Current => spoken,
        DocumentStanding::Kept { .. } => messages.format(
            crate::workbench::localization::MessageId::DocumentTabKeptSpoken,
            &[("name", &spoken)],
        ),
        DocumentStanding::Updating { .. } => messages.format(
            crate::workbench::localization::MessageId::DocumentTabUpdatingSpoken,
            &[("name", &spoken)],
        ),
    };
    let dirty = document.dirty;
    #[cfg(any(test, feature = "test-support"))]
    TABS_LAID_OUT.with(|tabs| tabs.set(tabs.get() + 1));
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let mut sense = Sense::click();
    if !selected {
        sense = sense.difference(Sense::focusable_noninteractive());
    }
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            &spoken,
        )
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Tab);
        node.set_selected(selected);
        let description = match (dirty, closable) {
            (true, true) => "Unsaved changes. Press Delete to close.",
            (true, false) => "Unsaved changes.",
            (false, true) => "Press Delete to close.",
            (false, false) => "Pinned primary document.",
        };
        node.set_description(description);
    });

    // The tab runs from the strip's top to its hairline. The active one
    // wears the page's tone over the hairline too, so it opens onto the
    // document beneath it; a hovered one stops at the hairline.
    if selected {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_app);
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.right(), rect.top() + TAB_ACTIVE_EDGE),
            ),
            0.0,
            t.color.accent,
        );
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect.with_max_y(rect.bottom() - 1.0), 0.0, t.color.bg_hover);
    }
    ui.painter().vline(
        rect.right(),
        rect.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );

    // An inactive tab's name is dim; the active one's is bright.
    let ink = if selected {
        t.color.text
    } else {
        t.color.text_dim
    };
    let label_left = rect.left() + TAB_PADDING_X + lock;
    let simple = compact && size.x < TAB_WIDTH;
    let mark_space = if simple && !t.touch && !ui.rect_contains_pointer(rect) {
        if dirty { 17.0 } else { TAB_PADDING_X }
    } else {
        mark_width(ui.ctx(), dirty, closable)
    };
    let label_right = rect.right() - mark_space;
    let label_clip = egui::Rect::from_min_max(
        egui::pos2(label_left, rect.top()),
        egui::pos2(label_right.max(label_left), rect.bottom()),
    );
    let room = (label_right - label_left).max(0.0);
    let painted_label = if simple {
        elide_text(ui, &document.name, &font, room)
    } else {
        cut_label(ui, document, &font, room)
    };
    let shortened = painted_label != label;
    let galley = ui.painter().layout_no_wrap(painted_label, font, ink);
    ui.painter().with_clip_rect(label_clip).galley(
        egui::pos2(label_left, rect.center().y - galley.size().y * 0.5),
        galley,
        ink,
    );
    if lock > 0.0 {
        let lead = egui::Rect::from_center_size(
            egui::pos2(label_left - lock + TAB_LOCK_SIZE * 0.5, rect.center().y),
            Vec2::splat(TAB_LOCK_SIZE),
        );
        match &document.standing {
            DocumentStanding::Current => {
                crate::ui::icons::Icon::Lock.paint(ui.painter(), lead, ink);
            }
            DocumentStanding::Kept { .. } => crate::ui::widgets::paint_problem_mark(
                ui.painter(),
                lead,
                crate::ui::widgets::Problem::Warning,
            ),
            DocumentStanding::Updating { .. } => {
                crate::ui::widgets::paint_busy_mark_in(ui.painter(), lead, t.color.text_faint);
            }
        }
    }

    // The box at the tab's end that holds its dot or its close.
    let mark = egui::Rect::from_center_size(
        egui::pos2(
            rect.right() - TAB_MARK_PADDING - TAB_MARK_SIZE * 0.5,
            rect.center().y,
        ),
        Vec2::splat(TAB_MARK_SIZE),
    );
    let paint_dirty = || paint_unsaved_dot(ui, mark.center());
    let dot_before_close = dot_beside_close(ui.ctx(), dirty, closable);
    if dirty && !closable {
        paint_dirty();
    }
    if dot_before_close {
        paint_unsaved_dot(
            ui,
            egui::pos2(
                mark.left() - TAB_MARK_GAP - TAB_DIRTY_SIZE * 0.5,
                mark.center().y,
            ),
        );
    }
    let mut close_clicked = false;
    if closable {
        // accessibility-pointer-shim: the close glyph is a pointer shortcut;
        // the semantic tab exposes the equivalent Delete-key action.
        let close_response = ui.interact(
            mark,
            response.id.with("close"),
            Sense::click().difference(Sense::focusable_noninteractive()),
        );
        // An unsaved tab's marker holds the close's place and turns into
        // the close while the pointer is over the tab, as an editor's tab
        // does, so a tab never shows both. Any other tab shows its close
        // only in front, with the keyboard on it or under the pointer, so
        // a strip of tabs is not a row of closes. A finger hovers nowhere,
        // so on touch the close stands at all times with the dot before it.
        let pointer = response.contains_pointer() || close_response.contains_pointer();
        let shows_close = pointer || selected || response.has_focus() || t.touch;
        if dirty && !dot_before_close && !pointer {
            paint_dirty();
        } else if shows_close {
            if close_response.hovered() {
                ui.painter().rect_filled(mark, 2.0, t.color.bg_active);
            }
            ui.painter().text(
                mark.center(),
                egui::Align2::CENTER_CENTER,
                "×",
                theme::sans(14.0, FontWeight::Regular),
                if close_response.hovered() {
                    t.color.text
                } else {
                    t.color.text_faint
                },
            );
        }
        close_clicked = close_response.clicked();
    }
    theme::paint_focus_ring(ui, &response, rect);
    // Hovering a cell view's tab reveals the complete library, cell and view.
    let whole = match &document.id {
        WorkspaceDocumentId::CellView(reference) => Some(format!(
            "{} / {} / {}",
            reference.library, reference.cell, reference.view
        )),
        _ => shortened.then_some(label),
    };
    // A tab whose document is not current says why under its name.
    let hover = match (whole, document.standing.why()) {
        (Some(whole), Some(why)) => Some(format!("{whole}\n{why}")),
        (whole, why) => whole.or_else(|| why.map(str::to_owned)),
    };
    let response = match hover {
        Some(hover) => response.on_hover_text(hover),
        None => response,
    };
    DocumentTabResponse {
        response,
        close_clicked,
    }
}

/// The room a tab keeps after its name: the gap, the box for its dot or
/// close and the room after it, or just its padding when it shows neither.
/// A tab whose dot stands before its close keeps room for the dot too,
/// with as much air on its name's side as the close's glyph leaves on the
/// other.
fn mark_width(ctx: &egui::Context, dirty: bool, closable: bool) -> f32 {
    let dot = if dot_beside_close(ctx, dirty, closable) {
        TAB_DIRTY_SIZE + 3.0 * TAB_MARK_GAP
    } else {
        0.0
    };
    if dirty || closable {
        TAB_MARK_GAP + dot + TAB_MARK_SIZE + TAB_MARK_PADDING
    } else {
        TAB_PADDING_X
    }
}

/// Whether an unsaved tab with a close shows its dot before the close
/// rather than in its place: on touch, where no pointer hovers to turn the
/// dot into the close, so a tap on the dot never closes the tab blind.
fn dot_beside_close(ctx: &egui::Context, dirty: bool, closable: bool) -> bool {
    dirty && closable && Tokens::get(ctx).touch
}

#[cfg(test)]
mod strip_fit_tests {
    use super::*;

    const BUTTON: f32 = 40.0;

    #[test]
    fn tabs_are_one_width_and_shrink_together_down_to_their_narrowest() {
        let widths = |count: usize, strip: f32| {
            let fit = StripFit::resolve(count, strip, BUTTON, None);
            (fit.width, fit.tabs_width, fit.overflowing)
        };
        assert_eq!(widths(1, 1000.0), (160.0, 1000.0, false));
        assert_eq!(widths(6, 1000.0), (160.0, 1000.0, false));
        assert_eq!(widths(8, 1000.0), (125.0, 1000.0, false));
        // Twelve tabs at their narrowest take 960 pt, thirteen 1040.
        assert_eq!(widths(12, 1000.0), (1000.0 / 12.0, 1000.0, false));
        assert_eq!(widths(13, 1000.0), (80.0, 960.0, true));
    }

    /// Closed by the pointer, a tab's place is taken by the next one at the
    /// width it had; where the last tab closes, the others grow to end where
    /// it ended. Either way a close is under the pointer again.
    #[test]
    fn a_tab_closed_by_the_pointer_brings_the_next_close_under_it() {
        let end = |width: f32, index: usize| (index + 1) as f32 * width;
        // Shrunk, shrunk nearly to the narrowest, and whole.
        for strip in [1000.0, 700.0, 2000.0] {
            let fit = StripFit::resolve(8, strip, BUTTON, None);
            for closed in [2, 7] {
                let held = HeldTabs::after_closing(closed, 8, fit.width);
                assert_eq!(held.count, 7);
                let left = StripFit::resolve(7, strip, BUTTON, Some(held.extent));
                let next = closed.min(6);
                if left.width < TAB_WIDTH {
                    assert!(
                        (end(left.width, next) - end(fit.width, closed)).abs() < 1.0e-3,
                        "{strip} pt, tab {closed}: {left:?} after {fit:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod cut_label_tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// As its room shrinks a point at a time, a tab naming its library
    /// gives up the library first, cut and then dropped, and only then cuts
    /// its cell name, keeping the name's start and its kind whole.
    #[test]
    fn a_library_gives_way_before_the_cell_name_and_the_kind_last() {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let document = WorkspaceDocument {
            id: WorkspaceDocumentId::Project,
            library: Some("vendor".to_owned()),
            name: "filter".to_owned(),
            kind: Some("symbol".to_owned()),
            dirty: false,
            standing: DocumentStanding::Current,
        };
        let mut shown = Vec::new();
        let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
            let font = theme::sans(tokens::FS_1, FontWeight::Regular);
            let mut room = text_width(ui.painter(), document.label(), &font).ceil();
            while room > 0.0 {
                shown.push(cut_label(ui, &document, &font, room));
                room -= 1.0;
            }
        });
        // Whole, the library cut, the library gone, the name cut, and past
        // that, in less room than any tab has, the kind cut too.
        let stage = |text: &str| {
            if text == "vendor/filter \u{b7} symbol" {
                0
            } else if text.ends_with("\u{2026}/filter \u{b7} symbol") {
                let start = text.split('\u{2026}').next().unwrap_or_default();
                assert!(
                    start.len() >= 2 && "vendor".starts_with(start),
                    "{text} keeps the library's start"
                );
                1
            } else if text == "filter \u{b7} symbol" {
                2
            } else if text.ends_with("\u{2026} \u{b7} symbol") {
                let start = text.split('\u{2026}').next().unwrap_or_default();
                assert!(
                    !start.is_empty() && "filter".starts_with(start),
                    "{text} keeps the name's start"
                );
                3
            } else {
                4
            }
        };
        let stages = shown.iter().map(|text| stage(text)).collect::<Vec<_>>();
        assert!(
            stages.windows(2).all(|pair| pair[0] <= pair[1]),
            "{shown:?}"
        );
        for kept in 1..=3 {
            assert!(stages.contains(&kept), "no stage {kept} in {shown:?}");
        }
    }
}

#[cfg(test)]
mod whole_tab_tests {
    use super::*;

    const TABS: [(f32, f32); 4] = [(0.0, 100.0), (100.0, 200.0), (200.0, 300.0), (300.0, 400.0)];

    #[test]
    fn a_tab_cut_at_the_left_edge_goes_out_of_view_unless_it_is_the_active_one() {
        assert_eq!(whole_tab_offset(&TABS, 250.0, 50.0, None), 100.0);
        assert_eq!(
            whole_tab_offset(&TABS, 250.0, 50.0, Some((2, false))),
            100.0
        );
        assert_eq!(whole_tab_offset(&TABS, 250.0, 50.0, Some((0, false))), 0.0);
    }

    #[test]
    fn a_tab_made_active_out_of_view_is_brought_in_on_a_tabs_start() {
        assert_eq!(whole_tab_offset(&TABS, 250.0, 0.0, Some((3, true))), 200.0);
        assert_eq!(whole_tab_offset(&TABS, 250.0, 200.0, Some((0, true))), 0.0);
        // Once it is in view, the wheel's place is kept.
        assert_eq!(
            whole_tab_offset(&TABS, 250.0, 100.0, Some((3, false))),
            100.0
        );
    }

    #[test]
    fn the_strip_keeps_room_after_its_last_tab_for_every_tab_to_stand_first() {
        let rects = TABS
            .map(|(start, end)| Rect::from_min_max(egui::pos2(start, 0.0), egui::pos2(end, 28.0)));
        assert_eq!(trailing_room(&rects, 250.0), 50.0);
        assert_eq!(trailing_room(&rects, 400.0), 0.0);
    }

    #[test]
    fn the_tabs_in_view_share_what_is_left_of_a_scrolled_strip() {
        // Two tabs stand wholly in a 250 pt view from the start, 200 pt of
        // it: they share the 50 pt after them.
        let mut drawn = [100.0; 4];
        share_what_is_left(&mut drawn, 0.0, 250.0);
        assert_eq!(drawn, [125.0, 125.0, 100.0, 100.0]);
        // Stood on the second tab, the second and third share it.
        let mut drawn = [100.0; 4];
        share_what_is_left(&mut drawn, 100.0, 250.0);
        assert_eq!(drawn, [100.0, 125.0, 125.0, 100.0]);
        // Tabs that fill the view are left as they are.
        let mut drawn = [125.0; 4];
        share_what_is_left(&mut drawn, 0.0, 250.0);
        assert_eq!(drawn, [125.0; 4]);
    }

    #[test]
    fn the_strip_ends_on_the_last_whole_tab_its_right_edge_does_not_cut() {
        let widths = TABS.map(|(start, end)| end - start);
        // At the start the third tab is cut: the strip ends on the second.
        assert_eq!(whole_tabs_end(widths, 0.0, 250.0), Some(200.0));
        // Stood on the second tab's start, it ends on the third.
        assert_eq!(whole_tabs_end(widths, 100.0, 250.0), Some(200.0));
        // Every tab after the offset in view, or every tab: nothing is cut.
        assert_eq!(whole_tabs_end(widths, 100.0, 300.0), None);
        assert_eq!(whole_tabs_end(widths, 0.0, 400.0), None);
        // A tab ending on the edge leaves the next one out of view whole.
        assert_eq!(whole_tabs_end(widths, 0.0, 200.0), None);
        // A tab wider than the viewport is no tab to end on.
        assert_eq!(whole_tabs_end([300.0, 100.0], 0.0, 250.0), None);
    }
}
