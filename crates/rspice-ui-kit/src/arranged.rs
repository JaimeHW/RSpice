//! What only egui keeps of how a window is arranged: how far its lists are
//! scrolled, which groups are folded, and where each control and plot is. The
//! window of somebody who follows this one in a live session shows the same.
//!
//! An [`Id`] is a hash of names that are the same in every window, so its
//! value says in another window which list, fold or control is meant.

use egui::{Context, Id, LayerId, Pos2, Rect, Vec2, WidgetRect, pos2, scroll_area, vec2};
use serde::{Deserialize, Serialize};

/// How far from the edge of a list the pointer of the other person is kept.
const MARGIN: f32 = 24.0;

/// A list as it was drawn last.
#[derive(Clone, Copy)]
struct List {
    id: Id,
    view: Rect,
    offset: Vec2,
}

#[derive(Clone, Default)]
struct Drawn {
    pass: u64,
    lists: Vec<List>,
    folds: Vec<(Id, bool)>,
    plots: Vec<(Id, Rect)>,
}

impl Drawn {
    fn begin(&mut self, pass: u64) -> &mut Self {
        if self.pass != pass {
            self.pass = pass;
            self.lists.clear();
            self.folds.clear();
            self.plots.clear();
        }
        self
    }
}

/// Where each window of the application keeps what it drew.
fn key(ctx: &Context) -> Id {
    Id::new("window.arranged").with(ctx.viewport_id())
}

fn note(ctx: &Context, add: impl FnOnce(&mut Drawn)) {
    let (key, pass) = (key(ctx), ctx.cumulative_pass_nr());
    ctx.data_mut(|data| {
        let drawn = data.get_temp_mut_or_default::<Drawn>(key);
        add(drawn.begin(pass));
    });
}

/// What was drawn in this pass, or in the last one while this one has not
/// begun to draw.
fn drawn(ctx: &Context) -> Drawn {
    let (key, pass) = (key(ctx), ctx.cumulative_pass_nr());
    ctx.data(|data| data.get_temp::<Drawn>(key))
        .filter(|drawn| drawn.pass + 1 >= pass)
        .unwrap_or_default()
}

/// A list that was drawn.
pub trait Noted {
    /// Remember how far it is scrolled, for whoever follows this window.
    fn noted(self, ctx: &Context) -> Self;
}

impl<R> Noted for scroll_area::ScrollAreaOutput<R> {
    fn noted(self, ctx: &Context) -> Self {
        let list = List {
            id: self.id,
            view: self.inner_rect,
            offset: self.state.offset,
        };
        note(ctx, |drawn| drawn.lists.push(list));
        self
    }
}

/// A fold was drawn, `open` or not.
pub(crate) fn note_fold(ctx: &Context, id: Id, open: bool) {
    note(ctx, |drawn| drawn.folds.push((id, open)));
}

/// The plot `id` was drawn with its curves in `rect`.
#[cfg(feature = "plot")]
pub(crate) fn note_plot(ctx: &Context, id: Id, rect: Rect) {
    note(ctx, |drawn| drawn.plots.push((id, rect)));
}

/// How far a list is scrolled, and how much of it is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
struct Scrolled {
    list: u64,
    offset: (f32, f32),
    view: (f32, f32),
}

/// The lists and folds of a window, for another one.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Arranged {
    lists: Vec<Scrolled>,
    folds: Vec<(u64, bool)>,
}

/// How the lists and folds that `ctx` drew last stand.
#[must_use]
pub fn arranged(ctx: &Context) -> Arranged {
    let drawn = drawn(ctx);
    let lists = (drawn.lists.iter())
        .map(|list| Scrolled {
            list: list.id.value(),
            offset: list.offset.into(),
            view: list.view.size().into(),
        })
        .collect();
    let folds = (drawn.folds.iter())
        .map(|(id, open)| (id.value(), *open))
        .collect();
    Arranged { lists, folds }
}

/// Have the lists and folds here stand like `theirs`, where this window has
/// them too. `spot` is where the other person points. Says which lists have
/// moved and where to, for a page that keeps that itself.
pub fn arrange(ctx: &Context, theirs: &Arranged, spot: Option<&Spot>) -> Vec<(Id, Vec2)> {
    let drawn = drawn(ctx);
    let mut moved = Vec::new();
    for &(fold, open) in &theirs.folds {
        let own = drawn.folds.iter().find(|(id, _)| id.value() == fold);
        if let Some((id, was)) = own
            && *was != open
        {
            ctx.data_mut(|data| data.insert_persisted(*id, open));
        }
    }
    for scrolled in &theirs.lists {
        let own = (drawn.lists.iter()).find(|list| list.id.value() == scrolled.list);
        let Some(own) = own else {
            continue;
        };
        let at = spot
            .and_then(|spot| spot.list)
            .filter(|at| at.list == scrolled.list);
        let to = vec2(
            offset(
                (own.offset.x, own.view.width()),
                (scrolled.offset.0, scrolled.view.0),
                at.map(|at| at.x),
            ),
            offset(
                (own.offset.y, own.view.height()),
                (scrolled.offset.1, scrolled.view.1),
                at.map(|at| at.y),
            ),
        );
        if to != own.offset
            && let Some(mut state) = scroll_area::State::load(ctx, own.id)
        {
            state.offset = to;
            state.store(ctx, own.id);
            moved.push((own.id, to));
        }
    }
    moved
}

/// How far to scroll a list, which stands at an offset with so much of it on
/// screen, when it stands at `theirs` in the other window. It moves no further
/// than it takes to show nothing else than they see, or all that they see where
/// there is room for more, and in any case what they point at.
fn offset(own: (f32, f32), theirs: (f32, f32), at: Option<f32>) -> f32 {
    let (offset, room) = own;
    let first = theirs.0;
    let last = theirs.0 + theirs.1 - room;
    if ![offset, first, last].iter().all(|value| value.is_finite()) {
        return offset;
    }
    let mut to = offset.clamp(first.min(last), first.max(last));
    if let Some(at) = at.filter(|at| at.is_finite() && room > 2.0 * MARGIN) {
        let at = first + at;
        to = to.clamp(at + MARGIN - room, at - MARGIN);
    }
    to.max(0.0)
}

/// Something that both windows draw.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
enum On {
    /// A place in a plot or a control is a share of its width and height.
    Plot(u64),
    Control(u64),
    /// What is not a control begins at its top left corner in every window,
    /// and ends where there is no more room.
    Ground(u64),
}

/// A place in a list, from the corner of what is on screen of it.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
struct InList {
    list: u64,
    x: f32,
    y: f32,
}

/// What somebody points at.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Spot {
    on: On,
    list: Option<InList>,
}

/// What was drawn last at `at`, and the place on it. A `text` begins at its
/// top left corner too.
#[must_use]
pub fn spot(ctx: &Context, at: Pos2, text: Option<Id>) -> Option<(Spot, Vec2)> {
    let drawn = drawn(ctx);
    let layer = ctx.layer_id_at(at).unwrap_or_else(LayerId::background);
    let list = (drawn.lists.iter().rev())
        .find(|list| list.view.contains(at))
        .map(|list| InList {
            list: list.id.value(),
            x: at.x - list.view.left(),
            y: at.y - list.view.top(),
        });
    let share = |rect: Rect| (at - rect.min) / rect.size();
    if layer == LayerId::background()
        && let Some((id, rect)) = drawn.plots.iter().find(|(_, rect)| rect.contains(at))
    {
        let on = On::Plot(id.value());
        return Some((Spot { on, list }, share(*rect)));
    }
    // The least of what is there: a mark in a row before the row, and both
    // before the panel they are in.
    let area = |widget: &WidgetRect| widget.interact_rect.area();
    let under = ctx.viewport(|viewport| {
        let widgets = viewport.prev_pass.widgets.layers();
        (widgets.filter(|(of, _)| **of == layer))
            .flat_map(|(_, widgets)| widgets.iter())
            .filter(|widget| widget.interact_rect.contains(at))
            .min_by(|one, other| area(one).total_cmp(&area(other)))
            .copied()
    })?;
    let id = under.id.value();
    Some(if under.sense.interactive() && Some(under.id) != text {
        let on = On::Control(id);
        (Spot { on, list }, share(under.rect))
    } else {
        let on = On::Ground(id);
        (Spot { on, list }, at - under.rect.min)
    })
}

/// Where the place `at` on `spot` is in what `ctx` drew in this pass, unless it
/// is not on screen here.
#[must_use]
pub fn place(ctx: &Context, spot: &Spot, at: Vec2) -> Option<Pos2> {
    let share = |rect: Rect| rect.min + at * rect.size();
    let id = match spot.on {
        On::Plot(id) => {
            let plots = drawn(ctx).plots;
            let (_, rect) = plots.into_iter().find(|(plot, _)| plot.value() == id)?;
            return Some(share(rect)).filter(|at| rect.contains(*at));
        }
        On::Control(id) | On::Ground(id) => id,
    };
    let widget = ctx.viewport(|viewport| {
        (viewport.this_pass.widgets.layers())
            .flat_map(|(_, widgets)| widgets.iter())
            .find(|widget| widget.id.value() == id)
            .copied()
    })?;
    let rect = widget.rect;
    let place = match spot.on {
        On::Ground(_) => {
            let place = rect.min + at;
            pos2(place.x.min(rect.right()), place.y.min(rect.bottom()))
        }
        On::Plot(_) | On::Control(_) => share(rect),
    };
    // Half a point more, for what lies on the edge.
    let seen = widget.interact_rect.expand(0.5);
    Some(place).filter(|place| seen.contains(*place))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part of a list on screen in two windows of different heights.
    #[test]
    fn a_list_moves_only_as_far_as_it_takes_to_see_the_same() {
        // A lower window anywhere within what they see stays there.
        assert_eq!(offset((40.0, 300.0), (0.0, 400.0), None), 40.0);
        assert_eq!(offset((0.0, 300.0), (200.0, 400.0), None), 200.0);
        assert_eq!(offset((900.0, 300.0), (200.0, 400.0), None), 300.0);
        // It moves on to what they point at, near the end of what they see.
        assert_eq!(offset((0.0, 300.0), (0.0, 400.0), Some(390.0)), 114.0);
        // A higher one shows all that they see.
        assert_eq!(offset((100.0, 500.0), (200.0, 400.0), None), 100.0);
        assert_eq!(offset((0.0, 500.0), (200.0, 400.0), None), 100.0);
        assert_eq!(offset((7.0, 300.0), (f32::NAN, 400.0), None), 7.0);
    }
}
