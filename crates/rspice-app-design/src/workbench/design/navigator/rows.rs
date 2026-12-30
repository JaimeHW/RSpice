//! One row as the tree, the lists and the search results draw it, and a list
//! of such rows that draws only those in view.

use egui::{Align, Response, Sense, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::workbench::design_system::{WorkbenchIcon, elide_text};
use crate::workbench::docks::navigator::rail::{self, RailDisclosure};
use crate::workbench::docks::navigator::{
    SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT,
};

/// How far one level of a tree is set in.
pub(super) const LEVEL_INDENT: f32 = 12.0;
/// From the icon's centre to the caret's, and to the name.
const CARET_BEFORE_ICON: f32 = 18.0;
pub(super) const NAME_AFTER_ICON: f32 = 13.5;
/// Air at the row's right end, and between the name and what stands there.
const RIGHT_INSET: f32 = 8.0;
const META_GAP: f32 = 8.0;
/// The mark at the row where the canvas stands.
const PLACE_BAR_W: f32 = 3.0;
/// The outline of a page before a sheet's name, and the face of its number.
const PAGE_SIZE: egui::Vec2 = egui::vec2(12.0, 15.0);
const PAGE_NUMBER_SIZE: f32 = 9.5;

/// Where the icons of a list stand, from the row's left end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Column {
    /// A list whose rows unfold: a caret's room before the icon.
    Unfolding,
    /// A list of plain rows.
    Plain,
    /// The rows under a band's title, set in from it.
    UnderBand,
}

impl Column {
    pub(super) const fn icon_x(self) -> f32 {
        match self {
            Self::Unfolding => 30.0,
            Self::Plain => 18.0,
            Self::UnderBand => 32.0,
        }
    }
}

/// What stands in front of a row's name.
#[derive(Debug, Clone, Copy)]
pub(super) enum Lead {
    Icon(WorkbenchIcon),
    /// A sheet's page number.
    Page(u32),
}

/// One row's paint request.
pub(super) struct Row<'a> {
    pub id: egui::Id,
    pub column: Column,
    pub level: usize,
    /// Present where the row unfolds: which way it stands, and what keeps
    /// that, so the keyboard can move it too.
    pub disclosure: Option<RailDisclosure>,
    pub lead: Lead,
    /// Where the object stands when that is not here (`X1 / X3 / `), in front
    /// of its name and fainter: the name is the object's own.
    pub path: &'a str,
    pub name: &'a str,
    /// What a screen reader is told in place of the name, where the row's
    /// lead says part of it.
    pub spoken: &'a str,
    /// The name is an electrical or a deck name, set in the mono face the
    /// deck is read in.
    pub mono: bool,
    /// What stands dim at the right: a value, a count, a cell.
    pub meta: &'a str,
    /// `meta` states something wrong, so it takes the warning colour.
    pub alert: bool,
    /// The row picked.
    pub selected: bool,
    /// The row where the canvas stands.
    pub place: bool,
    /// The row is one of the design's structure: its name is bright, and a
    /// line under each row that holds it comes down past it.
    pub structure: bool,
    /// The row can be dragged to another place.
    pub draggable: bool,
}

impl<'a> Row<'a> {
    pub fn new(id: egui::Id, column: Column, lead: Lead, name: &'a str) -> Self {
        Self {
            id,
            column,
            level: 0,
            disclosure: None,
            lead,
            path: "",
            name,
            spoken: "",
            mono: true,
            meta: "",
            alert: false,
            selected: false,
            place: false,
            structure: false,
            draggable: false,
        }
    }
}

/// What the reader did to one row.
pub(super) struct RowResponse {
    pub row: Response,
    /// Whether the caret was pressed: unfolding a row reads it, and pressing
    /// the row goes to it.
    pub caret_pressed: bool,
}

/// Draw one row, its caret a hit target of its own. The name reads whole and
/// what stands at the right takes the room left, cut with an ellipsis and
/// said whole on hover.
pub(super) fn draw(ui: &mut Ui, row: Row<'_>) -> RowResponse {
    let t = Tokens::get(ui.ctx());
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT));
    let mut sense = Sense::click();
    if row.draggable {
        sense |= Sense::DRAG;
    }
    let response = ui.interact(rect, row.id, sense);
    let spoken = if row.spoken.is_empty() {
        row.name
    } else {
        row.spoken
    };
    let announced = if row.meta.is_empty() {
        format!("{}{spoken}", row.path)
    } else {
        format!("{}{spoken}, {}", row.path, row.meta)
    };
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            row.selected,
            announced.as_str(),
        )
    });
    let unfolded = row.disclosure.as_ref().map(|fold| fold.unfolded);
    if unfolded.is_some() || row.place {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            if let Some(unfolded) = unfolded {
                node.set_expanded(unfolded);
            }
            if row.place {
                node.set_aria_current(egui::accesskit::AriaCurrent::Location);
            }
        });
    }
    if row.selected || response.hovered() || response.dragged() {
        let fill = if row.selected {
            t.color.accent_dim
        } else {
            t.color.bg_hover
        };
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    if row.place {
        let bar = rect.with_max_x(rect.left() + PLACE_BAR_W);
        ui.painter().rect_filled(bar, 0.0, t.color.accent);
    }
    let bright = row.selected || row.place || row.structure;
    let icon_x = rect.left() + row.column.icon_x() + LEVEL_INDENT * row.level as f32;
    if row.structure {
        for level in 0..row.level {
            let caret = row.column.icon_x() + LEVEL_INDENT * level as f32 - CARET_BEFORE_ICON;
            ui.painter().vline(
                rect.left() + caret,
                rect.y_range(),
                egui::Stroke::new(1.0, t.color.border),
            );
        }
    }
    let caret_id = row.id.with("disclosure");
    let caret_pressed = unfolded.is_some_and(|unfolded| {
        let caret = egui::Rect::from_center_size(
            egui::pos2(icon_x - CARET_BEFORE_ICON, rect.center().y),
            egui::vec2(LEVEL_INDENT + 6.0, SCHEMATIC_NAV_ROW_HEIGHT),
        );
        let response = ui.interact(caret, caret_id, Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                ui.is_enabled(),
                unfolded,
                if unfolded { "Collapse" } else { "Expand" },
            )
        });
        let glyph = if unfolded {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        };
        glyph.paint(
            ui.painter(),
            egui::Rect::from_center_size(caret.center(), egui::Vec2::splat(9.0)),
            if response.hovered() {
                t.color.text
            } else {
                t.color.text_faint
            },
        );
        theme::paint_focus_ring(ui, &response, caret);
        response.clicked()
    });
    let ink = if bright {
        t.color.text
    } else {
        t.color.text_dim
    };
    let meta_font = theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular);
    let middle = rect.center().y;
    match row.lead {
        Lead::Icon(icon) => icon.paint(
            ui.painter(),
            egui::Rect::from_center_size(egui::pos2(icon_x, middle), egui::Vec2::splat(15.0)),
            if row.place {
                t.color.accent
            } else if row.structure {
                t.color.text_dim
            } else {
                ink
            },
        ),
        Lead::Page(page) => paint_page(ui, egui::pos2(icon_x, middle), page, row.place),
    }
    // The cell at the top of the design heads what stands under it.
    let weight = if row.place || (row.structure && row.level == 0) {
        FontWeight::SemiBold
    } else {
        FontWeight::Regular
    };
    let font = if row.mono {
        theme::mono(SCHEMATIC_NAV_LABEL_SIZE, weight)
    } else {
        theme::sans(SCHEMATIC_NAV_LABEL_SIZE, weight)
    };
    let left = icon_x + NAME_AFTER_ICON;
    let room = (rect.right() - RIGHT_INSET - left).max(0.0);
    let width = |ui: &Ui, text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), ink)
            .size()
            .x
    };
    let path_width = if row.path.is_empty() {
        0.0
    } else {
        width(ui, row.path)
    };
    // A name wider than the row is cut, with room kept for what stands at
    // the right: two fifths of the row at most.
    let name_width = path_width + width(ui, row.name);
    let meta_room = (room - META_GAP - name_width).max(room * 0.4);
    let meta = if row.meta.is_empty() {
        String::new()
    } else {
        elide_text(ui, row.meta, &meta_font, meta_room)
    };
    let meta_color = if row.alert {
        t.color.warn
    } else {
        t.color.text_faint
    };
    let meta_width = if meta.is_empty() {
        0.0
    } else {
        let drawn = ui.painter().text(
            egui::pos2(rect.right() - RIGHT_INSET, middle),
            egui::Align2::RIGHT_CENTER,
            meta.as_str(),
            meta_font,
            meta_color,
        );
        drawn.width() + META_GAP
    };
    let name_room = (room - meta_width).max(0.0);
    let mut name_left = left;
    let mut cut = false;
    for (text, color) in [(row.path, t.color.text_faint), (row.name, ink)] {
        if text.is_empty() {
            continue;
        }
        let shown = elide_text(ui, text, &font, (left + name_room - name_left).max(0.0));
        cut |= shown != text;
        name_left = ui
            .painter()
            .text(
                egui::pos2(name_left, middle),
                egui::Align2::LEFT_CENTER,
                shown,
                font.clone(),
                color,
            )
            .right();
    }
    theme::paint_focus_ring(ui, &response, rect);
    rail::row_with_caret(ui, &response, caret_id, row.level, row.disclosure);
    let whole = (cut || meta != row.meta).then_some(announced);
    RowResponse {
        row: match whole {
            Some(whole) => response.on_hover_text(whole),
            None => response,
        },
        caret_pressed,
    }
}

/// A sheet of the drawing at `center`: the outline of a page with its number
/// in it, in the accent where the canvas stands on it.
pub(super) fn paint_page(ui: &Ui, center: egui::Pos2, page: u32, place: bool) {
    let t = Tokens::get(ui.ctx());
    let ink = if place {
        t.color.accent
    } else {
        t.color.text_dim
    };
    let number = ui.painter().layout_no_wrap(
        page.to_string(),
        theme::mono(PAGE_NUMBER_SIZE, FontWeight::Medium),
        ink,
    );
    let width = PAGE_SIZE.x.max(number.size().x.ceil() + 4.0);
    let sheet = egui::Rect::from_center_size(center, egui::vec2(width, PAGE_SIZE.y));
    ui.painter().rect_stroke(
        sheet,
        1.5,
        egui::Stroke::new(1.0, ink),
        egui::StrokeKind::Inside,
    );
    let at = sheet.center() - number.size() * 0.5;
    ui.painter().galley(at, number, ink);
}

/// A list of `count` rows of one height, drawn only where they are in view.
pub(super) struct VirtualRows<'a> {
    pub salt: &'a str,
    pub count: usize,
    /// The row to bring into view this pass, if one was asked for.
    pub scroll_to: Option<usize>,
    /// The row that holds a row, where rows nest, so Left climbs to one that
    /// is out of view.
    pub parent: &'a dyn Fn(usize) -> Option<usize>,
}

impl<'a> VirtualRows<'a> {
    /// A list whose rows do not nest.
    pub fn flat(salt: &'a str, count: usize) -> Self {
        Self {
            salt,
            count,
            scroll_to: None,
            parent: &|_| None,
        }
    }

    /// Draw the list, and return what a row's press asked for.
    ///
    /// A row is drawn by `row`, which hands back the row's response and its
    /// request. The first and last rows are always drawn, and so are the
    /// rows on either side of the one the keyboard is on and the row that
    /// holds it, so the rail's Home, End and arrows reach past the view.
    /// Every row keeps one id wherever the view is, and so does everything
    /// drawn after the list.
    pub fn show<R>(
        &self,
        ui: &mut Ui,
        mut row: impl FnMut(&mut Ui, usize) -> (Response, Option<R>),
    ) -> Option<R> {
        let count = self.count;
        if count == 0 {
            return None;
        }
        let id = ui.make_persistent_id(self.salt);
        let focus = ui.memory(|memory| memory.focused());
        let held = ui
            .data(|data| data.get_temp::<(usize, egui::Id)>(id))
            .filter(|(index, row_id)| *index < count && Some(*row_id) == focus)
            .map(|(index, _)| index);
        let mut requested = None;
        let mut focused = None;
        ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
            let mut draw = |ui: &mut Ui, index: usize| {
                let (response, request) = ui
                    .scope_builder(egui::UiBuilder::new().id(id.with(index)), |ui| {
                        row(ui, index)
                    })
                    .inner;
                if response.has_focus() {
                    focused = Some((index, response.id));
                }
                if request.is_some() {
                    requested = request;
                }
            };
            let top = ui.cursor().top();
            draw(ui, 0);
            let step = (ui.cursor().top() - top).max(1.0);
            let clip = ui.clip_rect();
            let row_at = |y: f32| ((y - top) / step).floor().max(0.0) as usize;
            let mut drawn = (row_at(clip.top()).saturating_sub(1)
                ..(row_at(clip.bottom()) + 2).min(count))
                .collect::<Vec<_>>();
            if let Some(index) = held {
                drawn.extend([index.saturating_sub(1), index, index + 1]);
                drawn.extend((self.parent)(index));
            }
            drawn.push(count - 1);
            drawn.retain(|index| (1..count).contains(index));
            drawn.sort_unstable();
            drawn.dedup();
            let mut next = 1;
            for index in drawn {
                if index > next {
                    ui.add_space((index - next) as f32 * step);
                }
                draw(ui, index);
                next = index + 1;
            }
            if let Some(index) = self.scroll_to.filter(|index| *index < count) {
                let row = egui::Rect::from_min_size(
                    egui::pos2(clip.left(), top + index as f32 * step),
                    egui::vec2(1.0, step),
                );
                if !clip.y_range().contains(row.top()) || !clip.y_range().contains(row.bottom()) {
                    ui.scroll_to_rect(row, Some(Align::Center));
                }
            }
        });
        ui.data_mut(|data| match focused {
            Some(focused) => {
                data.insert_temp(id, focused);
            }
            None => data.remove::<(usize, egui::Id)>(id),
        });
        requested
    }
}
