//! A multi-tone sine's added tones as a table: one row per tone, its
//! amplitude, frequency and phase in three cells, a press over the table that
//! adds a tone and one on each row that removes it.
//!
//! An E or G source's frequency table is the same table with its own
//! columns, each head carrying the unit its caller gives, and a press that
//! pastes three columns from the clipboard.
//!
//! The stimulus editor and Component Properties both edit added tones in this
//! table, and both read and write the field through
//! [`rspice_design::properties::tones_table`] and
//! [`rspice_design::properties::tones_text`], so a tone reads the same
//! wherever it is edited. The table draws and its caller owns the tones:
//! [`ToneTable::show`] says what the reader did as [`ToneTableEvent`]s. A
//! cell keeps what is being typed into it until it is left, so a space or a
//! comma typed into a cell never splits its tone before the cell is done.

use egui::{Rect, Response, Ui, UiBuilder};
use rspice_ui_kit::panels::{WorkbenchIcon, icon_button, labeled_icon_button_sized};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};

/// Height of one editable row, and of the title row over the table.
const ROW_HEIGHT: f32 = 24.0;
/// Height of the column heads.
const HEADER_HEIGHT: f32 = 20.0;
/// How many tones the table shows before it scrolls.
const VISIBLE_ROWS: usize = 6;
/// Air above the table, and under it once its caller has said its problem.
pub const TABLE_GAP: f32 = 6.0;
/// Inset of the table from its column, matching a property row's label.
pub const INSET: f32 = 10.0;
const INDEX_WIDTH: f32 = 26.0;
const REMOVE_WIDTH: f32 = 24.0;
const CELL_GAP: f32 = 6.0;
/// The number's column and the gaps of a table too narrow for
/// [`ROOMY_CELL`] with its own: what they give up goes to the values.
const TIGHT_INDEX_WIDTH: f32 = 16.0;
const TIGHT_GAP: f32 = 3.0;
/// The narrowest cell that shows a value and its head as they are set in a
/// wide table.
const ROOMY_CELL: f32 = 72.0;
/// How far in from a cell's edges its text stands.
const CELL_TEXT_INSET: f32 = 6.0;
/// The Add press, and the room the title row keeps for it.
const ADD_SIZE: egui::Vec2 = egui::vec2(72.0, 22.0);
const ADD_ROOM: f32 = 86.0;
/// The room the title row keeps for a Paste press besides Add.
const PASTE_ROOM: f32 = 80.0;

/// The words a table is drawn and announced with, in its caller's language.
pub trait ToneTableWords {
    /// The title over the table, counting `tones`.
    fn title(&self, tones: usize) -> String;
    /// The press that adds a tone.
    fn add(&self) -> String;
    /// The name of `column`: 0 the amplitude, 1 the frequency, 2 the phase.
    fn column(&self, column: usize) -> String;
    /// A cell's accessible name: its column's head, of tone `tone`, counted
    /// from 1.
    fn cell(&self, head: &str, tone: usize) -> String;
    /// A row's accessible name: tone `tone`, counted from 1, and its values
    /// with their units.
    fn row(&self, tone: usize, values: [&str; 3]) -> String;
    /// The press that removes tone `tone`, counted from 1.
    fn remove(&self, tone: usize) -> String;
    /// The press that pastes rows from the clipboard, where the caller
    /// offers one.
    fn paste(&self) -> Option<String> {
        None
    }
}

/// The text a cell shows when it is not being typed into, where that is not
/// the tone's own value.
type Shown<'f> = &'f dyn Fn(usize) -> Option<String>;
/// Whether a cell's text is refused, which outlines it.
type Refused<'f> = &'f dyn Fn(usize, &str) -> bool;

/// What the reader did to the table in one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToneTableEvent {
    /// Text typed into the cell at `slot` (three to a tone), or the cell
    /// entered, before it is left.
    Typed { slot: usize, text: String },
    /// The cell at `slot` left, with what it holds; `escaped` when Escape
    /// left it, which drops what was typed.
    Left {
        slot: usize,
        text: String,
        escaped: bool,
    },
    /// The Add press.
    Add,
    /// The press that removes the tone at this row, counted from 0.
    Remove(usize),
    /// The clipboard's text, which the Paste press asked for.
    Paste(String),
}

/// One table of added tones.
pub struct ToneTable<'a> {
    id_salt: &'a str,
    rows: &'a [[String; 3]],
    /// Each column's unit, in its head and in what a row says.
    units: [&'a str; 3],
    read_only: bool,
    every_row: bool,
    words: &'a dyn ToneTableWords,
}

impl<'a> ToneTable<'a> {
    /// The tones `rows`, each an amplitude in `amplitude_unit`, a frequency
    /// and a phase, drawn under `id_salt` with `words`.
    #[must_use]
    pub fn new(
        id_salt: &'a str,
        rows: &'a [[String; 3]],
        amplitude_unit: &'a str,
        words: &'a dyn ToneTableWords,
    ) -> Self {
        Self {
            id_salt,
            rows,
            units: [amplitude_unit, "Hz", "deg"],
            read_only: false,
            every_row: false,
            words,
        }
    }

    /// Head the columns with these units instead: a frequency table's
    /// hertz and the units its response is stated in. A column with no unit
    /// is headed by its name alone.
    #[must_use]
    pub fn units(mut self, units: [&'a str; 3]) -> Self {
        self.units = units;
        self
    }

    /// Draw every value as the fact it is, with no press and no field.
    #[must_use]
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Show every tone, for a table in a panel that scrolls: nothing scrolls
    /// inside the panel's own scroll.
    #[must_use]
    pub fn every_row(mut self) -> Self {
        self.every_row = true;
        self
    }

    /// Draw the table. `shown` is the text a cell shows when it is not being
    /// typed into, where that is not the tone's own value (a value its field
    /// refused and keeps, say); `refused` says whether a cell's text is
    /// refused, which outlines it; `each_cell` sees every cell's response.
    pub fn show(
        self,
        ui: &mut Ui,
        shown: Shown<'_>,
        refused: Refused<'_>,
        each_cell: &mut dyn FnMut(&Response),
    ) -> Vec<ToneTableEvent> {
        let mut events = Vec::new();
        ui.add_space(TABLE_GAP);
        self.title_row(ui, &mut events);
        self.take_paste(ui, &mut events);
        if self.rows.is_empty() {
            return events;
        }
        let heads = self.heads();
        self.header(ui, &heads);
        let mut rows = |ui: &mut Ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for index in 0..self.rows.len() {
                self.row(ui, index, &heads, (shown, refused), each_cell, &mut events);
            }
        };
        if self.every_row {
            ui.scope(rows);
            return events;
        }
        egui::ScrollArea::vertical()
            .id_salt((self.id_salt, "rows"))
            .auto_shrink([false, false])
            .max_height(self.rows.len().min(VISIBLE_ROWS) as f32 * ROW_HEIGHT)
            // A scroll area is otherwise at least 64 points tall, two and a
            // half rows: one or two tones would sit over a gap the caller's
            // height does not count.
            .min_scrolled_height(0.0)
            .show(ui, |ui| rows(ui));
        events
    }

    /// Each column's head, with its unit.
    fn heads(&self) -> [String; 3] {
        std::array::from_fn(|column| match self.units[column] {
            "" => self.words.column(column),
            unit => format!("{} ({unit})", self.words.column(column)),
        })
    }

    /// The frame the Paste press asked for the clipboard in.
    fn paste_asked_id(&self) -> egui::Id {
        egui::Id::new((self.id_salt, "paste asked"))
    }

    /// The clipboard's text, on the frames just after the Paste press asked
    /// for it.
    fn take_paste(&self, ui: &mut Ui, events: &mut Vec<ToneTableEvent>) {
        let id = self.paste_asked_id();
        let Some(asked) = ui.data(|data| data.get_temp::<u64>(id)) else {
            return;
        };
        if ui.ctx().cumulative_frame_nr() > asked + 2 {
            ui.data_mut(|data| data.remove::<u64>(id));
            return;
        }
        let pasted = ui.input_mut(|input| {
            let text = input.events.iter().find_map(|event| match event {
                egui::Event::Paste(text) => Some(text.clone()),
                _ => None,
            });
            if text.is_some() {
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Paste(_)));
            }
            text
        });
        if let Some(text) = pasted {
            ui.data_mut(|data| data.remove::<u64>(id));
            events.push(ToneTableEvent::Paste(text));
        }
    }

    /// The title, and the Add press at the row's end.
    fn title_row(&self, ui: &mut Ui, events: &mut Vec<ToneTableEvent>) {
        let width = ui.available_width();
        let (row, _) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), egui::Sense::hover());
        let paste = self.words.paste().filter(|_| !self.read_only);
        let room = if self.read_only {
            0.0
        } else {
            (ADD_ROOM + if paste.is_some() { PASTE_ROOM } else { 0.0 }).min(row.width())
        };
        let lead = Rect::from_min_max(row.min, egui::pos2(row.right() - room, row.bottom()));
        let clip = ui.clip_rect();
        let mut lead_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(lead)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        lead_ui.set_clip_rect(clip.intersect(lead));
        lead_ui.add_space(INSET);
        lead_ui.add(
            egui::Label::new(
                egui::RichText::new(self.words.title(self.rows.len()))
                    .font(theme::sans(tokens::FS_0, FontWeight::Medium))
                    .color(Tokens::get(ui.ctx()).color.text_dim),
            )
            .truncate(),
        );
        if self.read_only {
            return;
        }
        let tail = Rect::from_min_max(egui::pos2(lead.right(), row.top()), row.max);
        let mut tail_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(tail)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        tail_ui.set_clip_rect(clip.intersect(tail));
        tail_ui.add_space(INSET);
        if labeled_icon_button_sized(
            &mut tail_ui,
            WorkbenchIcon::Add,
            &self.words.add(),
            false,
            ADD_SIZE.x,
            ADD_SIZE.y,
        )
        .clicked()
        {
            events.push(ToneTableEvent::Add);
        }
        if let Some(label) = paste {
            tail_ui.add_space(CELL_GAP);
            if rspice_ui_kit::widgets::Button::new(&label)
                .ghost()
                .compact()
                .show(&mut tail_ui)
                .clicked()
            {
                let frame = tail_ui.ctx().cumulative_frame_nr();
                tail_ui.data_mut(|data| data.insert_temp(self.paste_asked_id(), frame));
                tail_ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
        }
    }

    /// The column heads: each name and its unit on one line, or the unit
    /// under the name in a table whose cells are too narrow for both.
    fn header(&self, ui: &mut Ui, heads: &[String; 3]) {
        let palette = Tokens::get(ui.ctx()).color;
        let font = theme::sans(tokens::FS_MICRO, FontWeight::Medium);
        let width = ui.available_width();
        let cell = Columns::of(Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, HEADER_HEIGHT),
        ))
        .cells[0]
            .width();
        let galleys = heads.each_ref().map(|head| {
            ui.painter()
                .layout_no_wrap(head.clone(), font.clone(), palette.text_faint)
        });
        let widest = galleys
            .iter()
            .map(|galley| galley.size().x)
            .fold(0.0, f32::max);
        let two_lines = CELL_TEXT_INSET + widest > cell;
        let galleys = if two_lines {
            std::array::from_fn(|column| {
                let name = self.words.column(column);
                let head = match self.units[column] {
                    "" => name,
                    unit => format!("{name}\n({unit})"),
                };
                ui.painter()
                    .layout_no_wrap(head, font.clone(), palette.text_faint)
            })
        } else {
            galleys
        };
        let height = galleys
            .iter()
            .map(|galley| galley.size().y + TABLE_GAP)
            .fold(HEADER_HEIGHT, f32::max);
        let (row, response) = ui.allocate_exact_size(
            egui::vec2(width, if two_lines { height } else { HEADER_HEIGHT }),
            egui::Sense::hover(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), heads.join(", "))
        });
        let columns = Columns::of(row);
        ui.painter().text(
            egui::pos2(columns.index.right(), row.center().y),
            egui::Align2::RIGHT_CENTER,
            "#",
            font,
            palette.text_faint,
        );
        for (rect, galley) in columns.cells.iter().zip(galleys) {
            // Over the text inside the cell, not over the cell's frame.
            let left = rect.left() + CELL_TEXT_INSET;
            let top = row.center().y - galley.size().y * 0.5;
            ui.painter().with_clip_rect(*rect).galley(
                egui::pos2(left, top),
                galley,
                palette.text_faint,
            );
        }
        ui.painter().hline(
            (row.left() + INSET)..=(row.right() - INSET),
            row.bottom() - 0.5,
            egui::Stroke::new(1.0, palette.border),
        );
    }

    /// One tone: its number, its three cells and the press that removes it.
    fn row(
        &self,
        ui: &mut Ui,
        index: usize,
        heads: &[String; 3],
        (shown, refused): (Shown<'_>, Refused<'_>),
        each_cell: &mut dyn FnMut(&Response),
        events: &mut Vec<ToneTableEvent>,
    ) {
        let palette = Tokens::get(ui.ctx()).color;
        let (row, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), ROW_HEIGHT),
            egui::Sense::hover(),
        );
        let tone = &self.rows[index];
        let values: [String; 3] = std::array::from_fn(|column| {
            format!("{} {}", tone[column], self.units[column])
                .trim()
                .to_owned()
        });
        let spoken = self.words.row(
            index + 1,
            [values[0].as_str(), values[1].as_str(), values[2].as_str()],
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
        });
        let columns = Columns::of(row);
        ui.painter().text(
            egui::pos2(columns.index.right(), row.center().y),
            egui::Align2::RIGHT_CENTER,
            (index + 1).to_string(),
            theme::mono(tokens::FS_0, FontWeight::Regular),
            palette.text_faint,
        );
        for (column, cell) in columns.cells.into_iter().enumerate() {
            let slot = index * 3 + column;
            let label = self.words.cell(&heads[column], index + 1);
            self.cell(
                ui,
                slot,
                (cell, &label),
                (shown, refused),
                each_cell,
                events,
            );
        }
        if self.read_only {
            return;
        }
        let remove = ui
            .scope_builder(UiBuilder::new().max_rect(columns.remove), |ui| {
                icon_button(
                    ui,
                    WorkbenchIcon::Trash,
                    &self.words.remove(index + 1),
                    false,
                    columns.remove.size(),
                )
            })
            .inner;
        if remove.clicked() {
            events.push(ToneTableEvent::Remove(index));
        }
    }

    /// One cell, editing the value at `slot`. What is typed is held until
    /// the cell is left; a read-only table draws the value as the fact it is.
    fn cell(
        &self,
        ui: &mut Ui,
        slot: usize,
        (cell, label): (Rect, &str),
        (shown, refused): (Shown<'_>, Refused<'_>),
        each_cell: &mut dyn FnMut(&Response),
        events: &mut Vec<ToneTableEvent>,
    ) {
        let value = &self.rows[slot / 3][slot % 3];
        if self.read_only {
            ui.painter().with_clip_rect(cell).text(
                egui::pos2(cell.left() + CELL_TEXT_INSET, cell.center().y),
                egui::Align2::LEFT_CENTER,
                value,
                theme::mono(tokens::FS_0, FontWeight::Regular),
                Tokens::get(ui.ctx()).color.text,
            );
            return;
        }
        let id = ui.make_persistent_id((self.id_salt, "cell", slot));
        let typing = ui.data(|data| data.get_temp::<String>(id));
        let mut text = typing
            .clone()
            .or_else(|| shown(slot))
            .unwrap_or_else(|| value.clone());
        let response = ui.put(
            cell,
            egui::TextEdit::singleline(&mut text)
                .font(theme::mono(tokens::FS_0, FontWeight::Regular))
                .desired_width(cell.width())
                .margin(egui::Margin::symmetric(6, 3))
                .id(id),
        );
        if refused(slot, &text) {
            ui.painter().rect_stroke(
                cell,
                2.0,
                egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.err),
                egui::StrokeKind::Inside,
            );
        }
        each_cell(&response);
        let width = ui
            .painter()
            .layout_no_wrap(
                text.clone(),
                theme::mono(tokens::FS_0, FontWeight::Regular),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x;
        // The whole of a value longer than its cell is its tip.
        let response = if width > cell.width() - 2.0 * CELL_TEXT_INSET {
            response.on_hover_text(text.as_str())
        } else {
            response
        };
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(label);
        });
        if response.lost_focus() {
            ui.data_mut(|data| data.remove::<String>(id));
            events.push(ToneTableEvent::Left {
                slot,
                text,
                escaped: ui.input(|input| input.key_pressed(egui::Key::Escape)),
            });
        } else if response.changed() || response.gained_focus() {
            ui.data_mut(|data| data.insert_temp(id, text.clone()));
            events.push(ToneTableEvent::Typed { slot, text });
        }
    }
}

/// Where the columns of the table sit inside one row.
struct Columns {
    index: Rect,
    cells: [Rect; 3],
    remove: Rect,
}

impl Columns {
    /// The columns of `row`: the number's column and the gaps at their own
    /// widths, or at their tightest where that leaves the values too little.
    fn of(row: Rect) -> Self {
        let roomy = Self::spaced(row, INDEX_WIDTH, CELL_GAP);
        if roomy.cells[0].width() >= ROOMY_CELL {
            roomy
        } else {
            Self::spaced(row, TIGHT_INDEX_WIDTH, TIGHT_GAP)
        }
    }

    fn spaced(row: Rect, index_width: f32, gap: f32) -> Self {
        let left = row.left() + INSET;
        let right = row.right() - INSET;
        let cell = ((right - left - index_width - REMOVE_WIDTH - 4.0 * gap) / 3.0).max(40.0);
        let span = |from: f32, width: f32| {
            Rect::from_min_max(
                egui::pos2(from, row.top() + 1.0),
                egui::pos2(from + width, row.bottom() - 1.0),
            )
        };
        let index = span(left, index_width);
        let amplitude = span(index.right() + gap, cell);
        let frequency = span(amplitude.right() + gap, cell);
        let phase = span(frequency.right() + gap, cell);
        let remove = span(phase.right() + gap, REMOVE_WIDTH);
        Self {
            index,
            cells: [amplitude, frequency, phase],
            remove,
        }
    }
}
