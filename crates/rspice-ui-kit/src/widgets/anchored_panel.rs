//! A panel anchored under the bar button that opens it.
//!
//! Not a menu: its rows are a form's, each change applies as it is made, and
//! it stays open while the reader works in it. Its button, Escape or a click
//! outside closes it. It opens under its button with its left edge on the
//! button's, and is never taller than the window leaves below the button:
//! the strip across its top and the footer across its bottom stay put while
//! the body between them scrolls.

use egui::{Id, Response, Stroke, Ui};

use crate::tokens::{self, Tokens};

/// From the button's bottom edge to the panel's top: as far as a form row
/// is from the well it opens from.
const PANEL_GAP: f32 = tokens::FORM_ROW_GAP;
/// What the panel leaves clear of the window's bottom edge.
const WINDOW_MARGIN: f32 = tokens::SP_4;

/// An anchored panel: its identity and its width.
#[derive(Debug, Clone, Copy)]
pub struct AnchoredPanel<'a> {
    id_salt: &'a str,
    width: f32,
}

impl<'a> AnchoredPanel<'a> {
    #[must_use]
    pub const fn new(id_salt: &'a str, width: f32) -> Self {
        Self { id_salt, width }
    }

    /// The identity the panel opens under.
    #[must_use]
    pub fn id(self) -> Id {
        Id::new(("rspice.anchored_panel", self.id_salt))
    }

    /// Whether the panel is open.
    #[must_use]
    pub fn is_open(self, ctx: &egui::Context) -> bool {
        egui::Popup::is_id_open(ctx, self.id())
    }

    /// Open the panel, as a press on its button does.
    pub fn open(self, ctx: &egui::Context) {
        egui::Popup::open_id(ctx, self.id());
    }

    /// Draw the panel under `anchor` while it is open; a press on `anchor`
    /// opens or closes it. `strip` draws across its top, `body` below it,
    /// scrolling when the window is short, and `footer` across its bottom.
    /// Returns what each returned while the panel is open.
    pub fn show<S, B, F>(
        self,
        ui: &Ui,
        anchor: &Response,
        strip: impl FnOnce(&mut Ui) -> S,
        body: impl FnOnce(&mut Ui) -> B,
        footer: impl FnOnce(&mut Ui) -> F,
    ) -> Option<(S, B, F)> {
        let ctx = ui.ctx();
        let id = self.id();
        if anchor.clicked() {
            egui::Popup::toggle_id(ctx, id);
        }
        let open = egui::Popup::is_id_open(ctx, id);
        ctx.accesskit_node_builder(anchor.id, |node| node.set_expanded(open));
        if !open {
            return None;
        }
        // Escape in a field puts back what the field held; Escape anywhere
        // else closes the panel.
        let field_holds_keyboard = ctx.memory(|memory| memory.focused().is_some());
        let t = Tokens::get(ctx);
        let room = (ctx.content_rect().bottom() - anchor.rect.bottom() - PANEL_GAP - WINDOW_MARGIN)
            .max(t.metrics.ctl_h * 4.0);
        let frame = egui::Frame::NONE
            .fill(t.color.bg_app)
            .stroke(Stroke::new(1.0, t.color.border))
            .corner_radius(t.radius)
            .shadow(t.shadow());
        // The strip's and the footer's heights as last drawn: the body's
        // room is known before the footer is laid out.
        let measured = id.with("measured");
        let width = self.width;
        let shown = egui::Popup::new(id, ctx.clone(), anchor.rect, ui.layer_id())
            .open_memory(None)
            .align(egui::RectAlign::BOTTOM_START)
            .gap(PANEL_GAP)
            .width(width)
            .frame(frame)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                let (_, footer_height) = ui
                    .ctx()
                    .data(|data| data.get_temp::<(f32, f32)>(measured))
                    .unwrap_or_default();
                let top = ui.cursor().top();
                let strip = strip(ui);
                let strip_height = ui.cursor().top() - top;
                let body = egui::ScrollArea::vertical()
                    .id_salt(id.with("body"))
                    .max_height((room - strip_height - footer_height).max(t.metrics.ctl_h))
                    .auto_shrink([false, true])
                    .show(ui, body)
                    .inner;
                let footer_top = ui.cursor().top();
                let footer = footer(ui);
                let footer_height = ui.cursor().top() - footer_top;
                ui.ctx().data_mut(|data| {
                    data.insert_temp(measured, (strip_height, footer_height));
                });
                (strip, body, footer)
            });
        if !field_holds_keyboard && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            egui::Popup::close_id(ctx, id);
        }
        shown.map(|shown| shown.inner)
    }
}
