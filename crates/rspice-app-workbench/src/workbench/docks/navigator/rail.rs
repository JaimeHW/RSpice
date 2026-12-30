//! The traversal grammar the design side panel's rails answer to.
//!
//! Every rail of the Design navigator and of the Component shelf is one
//! vertical list of rows, and a reader without a pointer moves through it the
//! way a reader of any other production tree does: Up and Down step, Home and
//! End reach the ends, Right and Left unfold and fold, Enter and Space
//! activate. egui gives none of that on its own — a stack using `Sense::click`
//! is a Tab ring and nothing more — so the rails publish what they paint
//! and this module answers the keys over it.
//!
//! # Why an index rather than a widget
//!
//! Those rows are laid down by six painters across three modules, and what a
//! traversal needs from each of them is the same four facts: the id the row
//! keeps, where it was laid out, how deep it sits, and whether it discloses
//! children. Each painter publishes those as it paints — in paint order, which
//! is the order the reader meets the rows in — and [`traverse`] answers the
//! keys once the rail is complete.
//!
//! The ids are the rows' own persisted identities: `("navigator-occurrence",
//! fold key)` and its like, never a frame-local index. A `ScrollArea` that
//! re-lays out between two frames would otherwise hand the focus to whatever
//! row happens to occupy the position the old one had.
//!
//! # What consumes a key
//!
//! Nothing here consumes anything unless one of the published rows — or the
//! disclosure control of one — holds the keyboard focus. The canvas owns the
//! arrows the rest of the time: it nudges a selection and traverses objects
//! with them, and a panel that ate them from the side would take the canvas's
//! own keys away from it. The single exception is the filter field's Down,
//! which the field consumes itself and hands here as [`traverse`]'s
//! `enter_rows`, because stepping from the field into the rows is the one move
//! that starts outside the rail.

use egui::{FocusDirection, Id, Key, Modifiers, Rect, Response, Ui};

use crate::workbench::state::navigator_tree::NavigatorTreeNode;

/// Where one row's fold position is kept, so a key can move it.
///
/// Both spellings are already in the panel; neither is introduced here. What
/// this enum adds is a way to name one of them without a closure, so the index
/// stays a plain value the frame can carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailFold {
    /// A `bool` under the row's own persisted id, where the shelf's catalog
    /// groups hold their position.
    Persisted(Id),
    /// A node of this workspace's navigator tree: a row of the design tree, or
    /// a net or bus of the list under it.
    Tree(NavigatorTreeNode),
}

/// A row that discloses children: the position it is in, and where that
/// position is kept.
#[derive(Clone, Debug)]
pub struct RailDisclosure {
    pub unfolded: bool,
    pub fold: RailFold,
}

/// One published row.
#[derive(Clone, Debug)]
struct RailRow {
    id: Id,
    /// The disclosure control's own hit target, where the row draws one. It is
    /// in the Tab ring beside the row, so a reader can arrive on it, and the
    /// traversal treats it as the row it belongs to rather than as a gap.
    caret: Option<Id>,
    rect: Rect,
    /// How deep the row sits in its rail. A section band is 0 and its rows are
    /// one deeper than their own indentation, so Left has somewhere to climb
    /// to from the outermost row of every rail.
    level: usize,
    disclosure: Option<RailDisclosure>,
}

impl RailRow {
    /// Whether the keyboard is on this row, wherever in it the Tab ring left.
    fn holds(&self, focus: Id) -> bool {
        self.id == focus || self.caret == Some(focus)
    }
}

/// The rail being published this frame.
#[derive(Clone, Default)]
struct RailIndex {
    /// A panel that traverses opened this index at the top of its frame.
    ///
    /// The flag, rather than the index's presence, is what scopes the
    /// collection: [`row`] is called from painters the rest of the workbench
    /// shares, and a panel that never traverses must not grow a list nothing
    /// ever reads.
    collecting: bool,
    rows: Vec<RailRow>,
}

fn index_id() -> Id {
    Id::new("workbench.navigator.rail")
}

/// Begin publishing a rail. Called once, above the rows it will hold.
pub fn open(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        let index = data.get_temp_mut_or_default::<RailIndex>(index_id());
        index.collecting = true;
        index.rows.clear();
    });
}

/// Publish one painted row.
///
/// A no-op unless a rail is open, and unless the row can take the focus at
/// all: a row painted disabled is not in the Tab ring, and a traversal that
/// stepped onto one would strand the keyboard on a row that answers nothing.
pub fn row(ui: &Ui, response: &Response, level: usize, disclosure: Option<RailDisclosure>) {
    publish(ui, response, None, level, disclosure);
}

/// Publish one painted row whose disclosure control is a second hit target of
/// its own.
pub fn row_with_caret(
    ui: &Ui,
    response: &Response,
    caret: Id,
    level: usize,
    disclosure: Option<RailDisclosure>,
) {
    publish(ui, response, Some(caret), level, disclosure);
}

fn publish(
    ui: &Ui,
    response: &Response,
    caret: Option<Id>,
    level: usize,
    disclosure: Option<RailDisclosure>,
) {
    if !ui.is_enabled() {
        return;
    }
    let row = RailRow {
        id: response.id,
        caret,
        rect: response.rect,
        level,
        disclosure,
    };
    ui.ctx().data_mut(|data| {
        let index = data.get_temp_mut_or_default::<RailIndex>(index_id());
        if index.collecting {
            index.rows.push(row);
        }
    });
}

/// What the shell's filter field above the rows leaves for the rail below it:
/// whether Down was pressed in the field on this frame.
#[derive(Clone, Copy, Default)]
struct EnterRows(bool);

/// Tell the rail drawn next whether Down was `pressed` in the filter field
/// above it, which puts the keyboard on its first row.
pub fn enter_from_filter(ctx: &egui::Context, pressed: bool) {
    ctx.data_mut(|data| data.insert_temp(index_id(), EnterRows(pressed)));
}

/// What one press asks of the rail.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RailStep {
    Previous,
    Next,
    First,
    Last,
    /// Unfold the row, or step onto the first child of one already unfolded.
    Into,
    /// Fold the row, or climb to the row that holds it.
    Out,
}

/// Answer this frame's traversal keys over the rail just published, and close
/// it.
///
/// Call this from inside the rail's own `ScrollArea`, below its last row. The
/// scroll target it sets is read by the scroll area as that area closes, so a
/// call made outside it would move the focus and leave the row off screen.
///
/// Returns the tree node whose fold the reader moved, for the caller to apply
/// to the workspace's own tree. A band's persisted position is moved here
/// instead of returned, because this module can reach it and no caller has to.
pub fn traverse(ui: &mut Ui, enter_rows: bool) -> Option<NavigatorTreeNode> {
    let rows = ui.ctx().data_mut(|data| {
        let index = data.get_temp_mut_or_default::<RailIndex>(index_id());
        index.collecting = false;
        std::mem::take(&mut index.rows)
    });
    if rows.is_empty() {
        return None;
    }
    // A row's context menu is raised from these same rows and anchored to the
    // one it was raised from, so while one is open the reader is in the menu
    // and the arrows are the menu's — walking the rail behind it would move
    // the anchor out from under the thing on screen. The canvas guards its own
    // object traversal the same way.
    //
    // Tooltips are not this: egui files them outside the popup registry, so a
    // row merely being hovered goes on answering the keys.
    if egui::Popup::is_any_open(ui.ctx()) {
        return None;
    }
    let last = rows.len() - 1;

    // The filter field consumed the press already; what is left is to land on
    // a row, which only the finished rail knows.
    if enter_rows {
        focus(ui, &rows[0]);
        return None;
    }

    let focused = ui.memory(|memory| memory.focused())?;
    let current = rows.iter().position(|row| row.holds(focused))?;

    let step = take_step(ui)?;
    let disclosure = rows[current].disclosure.as_ref();
    let unfolded = disclosure.map(|disclosure| disclosure.unfolded);
    if let Some(disclosure) = disclosure.filter(|_| step.folds(unfolded)) {
        return finish(ui, fold(ui, disclosure));
    }
    match step.destination(current, last, unfolded, |row| rows[row].level) {
        Some(index) => focus(ui, &rows[index]),
        // A leaf asked to unfold: the press is still the rail's, so egui does
        // not get to move the focus off the row with it.
        None => cancel_spatial_move(ui),
    }
    None
}

/// Land the keyboard on one row and bring it into view.
///
/// `None` rather than a fixed alignment: a step to the neighbouring row should
/// scroll by one row, not re-centre the whole rail under the reader.
fn focus(ui: &mut Ui, row: &RailRow) {
    cancel_spatial_move(ui);
    ui.memory_mut(|memory| memory.request_focus(row.id));
    ui.scroll_to_rect(row.rect, None);
}

/// Take the press back from egui's own focus machinery.
///
/// egui reads the arrow keys at the top of the pass, before any of this runs,
/// and moves the focus to the nearest widget in that direction as the pass
/// closes. Consuming the event does not undo that — the direction is already
/// recorded — so a rail that only consumed would move the focus once itself
/// and then have egui move it again from the row it just landed on.
fn cancel_spatial_move(ui: &Ui) {
    ui.memory_mut(|memory| memory.move_focus(FocusDirection::None));
}

/// Move one row's fold position, and hand back the one this module cannot
/// reach.
fn fold(ui: &Ui, disclosure: &RailDisclosure) -> Option<NavigatorTreeNode> {
    match &disclosure.fold {
        RailFold::Persisted(id) => {
            let id = *id;
            let unfolded = !disclosure.unfolded;
            ui.data_mut(|data| data.insert_persisted(id, unfolded));
            None
        }
        RailFold::Tree(node) => Some(node.clone()),
    }
}

fn finish(ui: &Ui, folded: Option<NavigatorTreeNode>) -> Option<NavigatorTreeNode> {
    cancel_spatial_move(ui);
    folded
}

/// Take the press this frame holds, when it is one of the rail's.
fn take_step(ui: &Ui) -> Option<RailStep> {
    ui.input_mut(|input| {
        [
            (Key::ArrowDown, RailStep::Next),
            (Key::ArrowUp, RailStep::Previous),
            (Key::Home, RailStep::First),
            (Key::End, RailStep::Last),
            (Key::ArrowRight, RailStep::Into),
            (Key::ArrowLeft, RailStep::Out),
        ]
        .into_iter()
        .find_map(|(key, step)| input.consume_key(Modifiers::NONE, key).then_some(step))
    })
}

impl RailStep {
    /// Whether the press folds or unfolds a row that is `unfolded`, `None`
    /// for one that discloses nothing: the caret's own semantics, reached
    /// from the keyboard.
    fn folds(self, unfolded: Option<bool>) -> bool {
        matches!(
            (self, unfolded),
            (Self::Into, Some(false)) | (Self::Out, Some(true))
        )
    }

    /// The row the press moves to from row `current` of `0..=last`, whose
    /// levels `level` gives, once [`Self::folds`] is answered.
    fn destination(
        self,
        current: usize,
        last: usize,
        unfolded: Option<bool>,
        level: impl Fn(usize) -> usize,
    ) -> Option<usize> {
        match self {
            Self::Next => Some((current + 1).min(last)),
            Self::Previous => Some(current.saturating_sub(1)),
            Self::First => Some(0),
            Self::Last => Some(last),
            // An unfolded row is already showing its children, and the press
            // steps onto the first of them: the row after it exactly when
            // that row sits deeper. An unfolded row can still have nothing
            // under it — a rail whose whole contents were filtered away is
            // open and empty — and stepping to the row after it there would
            // be a Down wearing the other key's name.
            Self::Into => {
                (unfolded.is_some() && current < last && level(current + 1) > level(current))
                    .then_some(current + 1)
            }
            // To the row that holds it: the nearest above that sits
            // shallower.
            Self::Out => {
                let own = level(current);
                (0..current).rev().find(|row| level(*row) < own)
            }
        }
    }
}

/// A rail most of whose rows are out of view and not laid down: a deck's
/// outline of a hundred thousand devices lays down the forty a frame shows.
///
/// Its rows are numbered from its top, drawn or not, and the keys move over
/// the numbers as [`traverse`] moves over drawn rows. The row that holds the
/// keyboard is laid down wherever it is, since egui takes the keyboard from
/// a widget a frame leaves out.
pub struct LongRail<'a> {
    id: Id,
    held: Option<Held>,
    keys: RowKeys,
    runs: Vec<Run<'a>>,
    /// How many rows are numbered so far.
    rows: usize,
}

/// The row that holds the keyboard, and the widget it is: none on the frame
/// it is moved to, before it is drawn.
#[derive(Clone, Copy)]
struct Held {
    row: usize,
    widget: Option<Id>,
}

/// Rows of one height, one under the other.
struct Run<'a> {
    first: usize,
    count: usize,
    top: f32,
    height: f32,
    level: Box<dyn Fn(usize) -> usize + 'a>,
}

/// The press waiting for the row that holds the keyboard. A row that opens
/// asks it whether the press opens or closes the row.
#[derive(Default)]
pub struct RowKeys {
    step: Option<RailStep>,
    unfolded: Option<bool>,
    folded: bool,
}

impl RowKeys {
    /// Say that the row opens and whether it is `unfolded` now; returns
    /// whether the reader's press opens or closes it.
    pub fn fold(&mut self, unfolded: bool) -> bool {
        self.unfolded = Some(unfolded);
        self.folded = self.step.is_some_and(|step| step.folds(self.unfolded));
        self.folded
    }
}

/// Which of `count` uniform rows a viewport can show, given the offset of the
/// first row from its top. `ScrollArea::show_rows` does this for a scroll area
/// it owns; the rows of a long rail share one with the rows above and below
/// them, so the span is computed here and the remainder becomes space.
#[must_use]
pub fn visible_row_span(
    first_row_offset: f32,
    viewport_height: f32,
    row_height: f32,
    count: usize,
) -> std::ops::Range<usize> {
    if count == 0 || row_height <= 0.0 {
        return 0..0;
    }
    let first = ((-first_row_offset / row_height).floor()).max(0.0) as usize;
    let first = first.min(count);
    let end = (((viewport_height - first_row_offset) / row_height).ceil()).max(0.0) as usize;
    first..end.clamp(first, count)
}

impl<'a> LongRail<'a> {
    /// Begin the rail `id`, above its first row and inside its own
    /// `ScrollArea`, and take this frame's press when one of its rows holds
    /// the keyboard.
    #[must_use]
    pub fn open(ui: &Ui, id: Id) -> Self {
        let entered = ui
            .data_mut(|data| data.remove_temp::<EnterRows>(index_id()))
            .is_some_and(|entered| entered.0);
        let held = if entered {
            Some(Held {
                row: 0,
                widget: None,
            })
        } else {
            ui.data(|data| data.get_temp::<Held>(id)).filter(|held| {
                held.widget
                    .is_none_or(|widget| ui.memory(|memory| memory.has_focus(widget)))
            })
        };
        // While a menu raised from a row is open, the arrows are the menu's.
        let step = (held.is_some() && !entered && !egui::Popup::is_any_open(ui.ctx()))
            .then(|| take_step(ui))
            .flatten();
        Self {
            id,
            held,
            keys: RowKeys {
                step,
                ..RowKeys::default()
            },
            runs: Vec::new(),
            rows: 0,
        }
    }

    /// Lay down the next `count` rows, each `height` tall and as deep in the
    /// rail as `level` says: `row` draws those in view, and the one that
    /// holds the keyboard.
    pub fn rows(
        &mut self,
        ui: &mut Ui,
        height: f32,
        count: usize,
        level: impl Fn(usize) -> usize + 'a,
        mut row: impl FnMut(&mut Ui, usize, &mut RowKeys) -> Response,
    ) {
        let first = self.rows;
        let top = ui.cursor().top();
        self.rows += count;
        self.runs.push(Run {
            first,
            count,
            top,
            height,
            level: Box::new(level),
        });
        let clip = ui.clip_rect();
        let span = visible_row_span(top - clip.top(), clip.height(), height, count);
        let held = self
            .held
            .and_then(|held| held.row.checked_sub(first))
            .filter(|at| *at < count && !span.contains(at));
        let mut next = 0;
        for at in held
            .filter(|at| *at < span.start)
            .into_iter()
            .chain(span.clone())
            .chain(held.filter(|at| *at >= span.end))
        {
            if at > next {
                ui.add_space((at - next) as f32 * height);
            }
            next = at + 1;
            let number = first + at;
            let holds = self.held.is_some_and(|held| held.row == number);
            let mut idle = RowKeys::default();
            let keys = if holds { &mut self.keys } else { &mut idle };
            // The row keeps its id wherever the rail is scrolled to.
            let response = ui
                .scope_builder(egui::UiBuilder::new().id(self.id.with(number)), |ui| {
                    row(ui, at, keys)
                })
                .inner;
            // Until the row a press moved to is drawn, the row above it that
            // gives the keyboard up still has it, and holds the rail no more.
            let waits = self.held.is_some_and(|held| held.widget.is_none());
            if holds && waits {
                response.request_focus();
                ui.ctx().request_repaint();
            } else if waits || !response.has_focus() {
                continue;
            }
            self.held = Some(Held {
                row: number,
                widget: Some(response.id),
            });
        }
        if next < count {
            ui.add_space((count - next) as f32 * height);
        }
    }

    /// Answer the press over the rows laid down, below the last of them and
    /// still inside their `ScrollArea`, which scrolls to the row it lands on.
    pub fn close(self, ui: &mut Ui) {
        // A row moved to that is no longer there holds nothing.
        let held = self.held.filter(|held| held.widget.is_some());
        let mut keeps = held;
        if let (Some(held), Some(step)) = (held, self.keys.step) {
            cancel_spatial_move(ui);
            let run_of = |row: usize| {
                self.runs
                    .iter()
                    .find(|run| (run.first..run.first + run.count).contains(&row))
            };
            let destination = if self.keys.folded {
                None
            } else {
                step.destination(
                    held.row,
                    self.rows.saturating_sub(1),
                    self.keys.unfolded,
                    |row| run_of(row).map_or(0, |run| (run.level)(row - run.first)),
                )
            };
            if let Some((row, run)) = destination
                .filter(|row| *row != held.row)
                .and_then(|row| Some((row, run_of(row)?)))
            {
                let top = run.top + (row - run.first) as f32 * run.height;
                let rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=top + run.height);
                ui.scroll_to_rect(rect, None);
                ui.ctx().request_repaint();
                keeps = Some(Held { row, widget: None });
            }
        }
        ui.data_mut(|data| match keeps {
            Some(held) => {
                data.insert_temp(self.id, held);
            }
            None => {
                data.remove::<Held>(self.id);
            }
        });
    }
}
