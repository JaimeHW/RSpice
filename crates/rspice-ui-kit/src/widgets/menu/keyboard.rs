//! The keyboard of an open menu. Up, Down, Home and End walk the rows of the
//! deepest menu open, a submenu over the menu it opened from; Space and
//! Enter press the row they reach, as egui presses any control that holds
//! the keyboard; Escape closes the menu, as egui closes every popup.
//!
//! The first step takes the keyboard from whatever held it, most often the
//! table the menu was opened on, which reads no keys while a popup is open
//! over it; when the menu closes it hands the keyboard back. A menu that
//! answers these keys itself takes them first, and this leaves them be.

use std::collections::BTreeMap;

use egui::{
    Context, Event, EventFilter, FocusDirection, Id, Key, LayerId, Modifiers, Order, Ui, ViewportId,
};

/// The widget that held the keyboard before a menu took it, by viewport,
/// with the menu that took it, until the menu closes.
#[derive(Default)]
struct MenuKeyboard {
    resume: BTreeMap<ViewportId, (LayerId, Id)>,
}

impl egui::Plugin for MenuKeyboard {
    fn debug_name(&self) -> &'static str {
        "RSpice menu keyboard"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        let viewport = ctx.viewport_id();
        let Some(&(menu, holder)) = self.resume.get(&viewport) else {
            return;
        };
        if ctx.memory(|memory| memory.areas().visible_last_frame(&menu)) {
            return;
        }
        self.resume.remove(&viewport);
        // A row of the closed menu is gone from the last pass; a control the
        // reader clicked to close it keeps the keyboard.
        let lost = ctx
            .memory(|memory| memory.focused())
            .is_none_or(|id| ctx.read_response(id).is_none());
        if lost
            && ctx.read_response(holder).is_some_and(|response| {
                response.enabled()
                    && response.sense.is_focusable()
                    && ctx.memory(|memory| memory.allows_interaction(response.layer_id))
            })
        {
            ctx.memory_mut(|memory| memory.request_focus(holder));
        }
    }
}

/// The menus open from the menu on `layer` this pass, the menu first: a
/// submenu opened from one of its rows, then that submenu's, and so on to
/// the deepest.
fn open_chain(ctx: &Context, layer: LayerId) -> Vec<LayerId> {
    ctx.viewport(|viewport| {
        let layers = &viewport.this_pass.layers;
        let mut chain = vec![layer];
        // Each step goes one menu deeper; there are no more steps than
        // layers that opened a popup.
        for _ in 0..layers.len() {
            let Some(&child) = chain
                .last()
                .and_then(|deepest| layers.get(deepest))
                .and_then(|state| state.open_popups.iter().next())
            else {
                break;
            };
            chain.push(LayerId::new(Order::Foreground, child));
        }
        chain
    })
}

/// The rows of the menu on `layer` the keys walk, top to bottom: every
/// enabled control in it that takes a press and the keyboard. A control
/// dragged (a text field, a scroll bar) is no row, nor the menu's surface.
fn rows(ctx: &Context, layer: LayerId) -> Vec<Id> {
    let surface = layer.id.with("move");
    let mut rows: Vec<(f32, f32, Id)> = ctx.viewport(|viewport| {
        viewport
            .this_pass
            .widgets
            .get_layer(layer)
            .filter(|widget| {
                widget.id != surface
                    && widget.enabled
                    && widget.sense.senses_click()
                    && widget.sense.is_focusable()
                    && !widget.sense.senses_drag()
            })
            .map(|widget| (widget.rect.top(), widget.rect.left(), widget.id))
            .collect()
    });
    rows.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut ids: Vec<Id> = rows.into_iter().map(|(_, _, id)| id).collect();
    ids.dedup();
    ids
}

/// Where a key takes the keyboard's focus among a menu's rows.
#[derive(Clone, Copy)]
enum Step {
    Next,
    Previous,
    First,
    Last,
}

impl Step {
    /// The step a press of `key` takes, if any.
    const fn of(key: Key) -> Option<Self> {
        match key {
            Key::ArrowDown => Some(Self::Next),
            Key::ArrowUp => Some(Self::Previous),
            Key::Home => Some(Self::First),
            Key::End => Some(Self::Last),
            _ => None,
        }
    }

    /// The row this step reaches among `rows` rows from row `at`, the row
    /// holding the keyboard if one does. From none, Down reaches the first
    /// row and Up the last; both wrap around the ends.
    fn to(self, at: Option<usize>, rows: usize) -> usize {
        let last = rows - 1;
        match self {
            Self::Next => at.map_or(0, |at| if at >= last { 0 } else { at + 1 }),
            Self::Previous => at.map_or(last, |at| at.checked_sub(1).unwrap_or(last)),
            Self::First => 0,
            Self::Last => last,
        }
    }
}

/// Answer the keys no row of the open menu drawn on `ui` took this pass.
/// Called last in the menu, once every row and any submenu is drawn.
pub(crate) fn walk_rows(ui: &Ui) {
    let ctx = ui.ctx();
    let root = ui.layer_id();
    let chain = open_chain(ctx, root);
    let deepest = *chain.last().unwrap_or(&root);
    let rows = rows(ctx, deepest);
    let focused = ctx.memory(|memory| memory.focused());
    let at = focused.and_then(|id| rows.iter().position(|row| *row == id));
    // A row of the menu or of a submenu open from it holds the keyboard: the
    // arrows are the menu's, not egui's to move the focus to whatever lies
    // that way under the menu.
    let held = focused.filter(|id| {
        ctx.viewport(|viewport| {
            viewport
                .this_pass
                .widgets
                .get(*id)
                .is_some_and(|widget| chain.contains(&widget.layer_id))
        })
    });
    let mut arrows = false;
    let step = ui.input_mut(|input| {
        arrows = input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key {
                    key: Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                    pressed: true,
                    ..
                }
            )
        });
        if rows.is_empty() {
            return None;
        }
        [Key::ArrowDown, Key::ArrowUp, Key::Home, Key::End]
            .into_iter()
            .find(|key| input.consume_key(Modifiers::NONE, *key))
            .and_then(Step::of)
    });
    if let Some(step) = step {
        let row = rows[step.to(at, rows.len())];
        if held.is_none()
            && let Some(holder) = focused
        {
            ctx.plugin_or_default::<MenuKeyboard>()
                .lock()
                .resume
                .insert(ctx.viewport_id(), (root, holder));
        }
        ctx.memory_mut(|memory| {
            memory.request_focus(row);
            // egui read the same arrow when the pass began and would move
            // the focus on from the row just reached when it ends.
            memory.move_focus(FocusDirection::None);
        });
        ctx.request_repaint();
    } else if let Some(id) = held {
        ctx.memory_mut(|memory| {
            if arrows {
                memory.move_focus(FocusDirection::None);
            }
            memory.set_focus_lock_filter(
                id,
                EventFilter {
                    tab: false,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
    }
}
