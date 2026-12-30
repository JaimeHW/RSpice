//! The page as other people will see it, before it is published.

use egui::Context;

use super::Trouble;
use super::window::trouble_words;
use crate::services::preview::Preview;

/// What was chosen beside a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Chosen {
    Nothing,
    Back,
    Publish,
}

pub(super) const ONLY_YOU: &str = "Preview. Only you can see this page.";

/// Draw what goes with the page in the browser: a small window.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn show(
    ctx: &Context,
    preview: &mut Preview,
    leaves_out: Option<&Trouble>,
    publish: (&str, bool),
) -> Chosen {
    use crate::ui::widgets::{Dialog, DialogChoice, DialogSize};
    use crate::workbench::window_parts::{SMALL, sentence};

    if !preview.is_open() {
        return Chosen::Back;
    }
    let choice = Dialog::new("Preview", publish.0)
        .step_of("Publish")
        .description(ONLY_YOU)
        .size(DialogSize::Confirmation)
        .width_from_content(SMALL)
        .ghost("Back")
        .secondary("Open it again")
        .primary_enabled(publish.1)
        .primary_on_enter(false)
        .show(ctx, |ui| {
            sentence(ui, "The page is open in your browser. Only you can see it.");
            if let Some(leaves_out) = leaves_out {
                ui.add_space(8.0);
                sentence(ui, &trouble_words(leaves_out));
            }
        });
    match choice {
        DialogChoice::None => Chosen::Nothing,
        DialogChoice::Primary => Chosen::Publish,
        DialogChoice::Secondary => {
            ctx.open_url(egui::OpenUrl::new_tab(preview.url()));
            Chosen::Nothing
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => Chosen::Back,
    }
}

/// Draw the bar above the page.
#[cfg(target_arch = "wasm32")]
pub(super) fn show(
    ctx: &Context,
    preview: &mut Preview,
    leaves_out: Option<&Trouble>,
    publish: (&str, bool),
) -> Chosen {
    use crate::ui::tokens::Tokens;
    use crate::ui::widgets::Button;
    use crate::workbench::window_parts::plain;

    const BAR: f32 = 44.0;
    if !preview.is_open() {
        return Chosen::Back;
    }
    let screen = ctx.content_rect();
    preview.place_below(BAR * ctx.zoom_factor());
    let mut chosen = Chosen::Nothing;
    egui::Area::new(egui::Id::new("rspice.publish.preview"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let t = Tokens::get(ui.ctx());
            // accessibility-pointer-shim: this keeps the pointer from what is
            // behind the page, and is no control.
            ui.allocate_rect(
                screen,
                egui::Sense::click_and_drag().difference(egui::Sense::focusable_noninteractive()),
            );
            ui.painter().rect_filled(screen, 0.0, t.color.bg_app);
            let bar = egui::Rect::from_min_size(screen.min, egui::vec2(screen.width(), BAR));
            let inside = bar.shrink2(egui::vec2(14.0, 0.0));
            let mut ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inside)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            ui.spacing_mut().item_spacing.x = 6.0;
            let primary = Button::new(publish.0).accent().enabled(publish.1);
            if primary.show(&mut ui).clicked() {
                chosen = Chosen::Publish;
            }
            if Button::new("Back").show(&mut ui).clicked() {
                chosen = Chosen::Back;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(plain(ONLY_YOU).color(t.color.text_dim)).truncate());
                if let Some(leaves_out) = leaves_out {
                    let words = plain(&trouble_words(leaves_out)).color(t.color.text);
                    ui.add(egui::Label::new(words).truncate());
                }
            });
        });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        chosen = Chosen::Back;
    }
    chosen
}
