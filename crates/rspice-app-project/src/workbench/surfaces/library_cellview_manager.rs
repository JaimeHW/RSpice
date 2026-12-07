//! The Symbol and form manager: a specialist route over the project's
//! library browser. It draws its own header, then the Project workspace's
//! Library page itself; no catalog, symbol or mutation state lives here.

use egui::{Align, Frame, Layout, Margin, RichText, Stroke, Ui, Vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::design_system::{Problem, paint_problem_mark};
use crate::workbench::framework::feature::Cx;
use crate::workbench::project::ProjectFeature;
use crate::workbench::surfaces::project::library;

const COMPACT_BREAKPOINT: f32 = 820.0;
/// Side of a header chip's problem mark: the kit's own, so it matches every
/// other marked line in the product.
use crate::ui::widgets::PROBLEM_MARK_SIDE as HEADER_CHIP_MARK_SIDE;

/// Named for what it manages: the Project workspace's Library page is the
/// Library Manager.
const SURFACE_TITLE: &str = "Symbol and form manager";

/// The manager in the project feature's context: its identity, then the
/// project's Library page. The shell draws that page's dialogs once what
/// the manager raised has been answered.
pub fn show(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>) {
    let tokens = Tokens::get(ui.ctx());
    Frame::new().fill(tokens.color.bg_app).show(ui, |ui| {
        surface_header(ui, cx);
        library::page(ui, cx);
    });
}

fn surface_header(ui: &mut Ui, cx: &Cx<'_, ProjectFeature>) {
    let tokens = Tokens::get(ui.ctx());
    let compact = ui.available_width() <= COMPACT_BREAKPOINT;
    let shown = Frame::new()
        .fill(tokens.color.bg_panel)
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let access = project_access(cx);
            if compact {
                identity_block(ui, &tokens);
                if let Some((value, problem)) = access {
                    ui.add_space(6.0);
                    header_chip(ui, "Access", value, problem, &tokens);
                }
            } else {
                ui.horizontal(|ui| {
                    identity_block(ui, &tokens);
                    if let Some((value, problem)) = access {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            header_chip(ui, "Access", value, problem, &tokens);
                        });
                    }
                });
            }
        });
    ui.painter().hline(
        shown.response.rect.x_range(),
        shown.response.rect.bottom() - 0.5,
        Stroke::new(1.0, tokens.color.border_strong),
    );
    ui.ctx().accesskit_node_builder(shown.response.id, |node| {
        node.set_role(egui::accesskit::Role::Region);
        node.set_label(SURFACE_TITLE);
    });
}

fn identity_block(ui: &mut Ui, tokens: &Tokens) {
    ui.label(
        RichText::new(SURFACE_TITLE)
            .font(theme::sans(tokens::FS_3, FontWeight::SemiBold))
            .color(tokens.color.text),
    );
}

/// What the reader cannot do here, if anything. An open, writable project is
/// the ordinary case and says nothing.
fn project_access(cx: &Cx<'_, ProjectFeature>) -> Option<(&'static str, Option<Problem>)> {
    if !cx.platform.project_lifecycle.is_open() {
        Some(("closed", None))
    } else if cx.model.safe_mode.project_read_only() {
        Some(("safe-mode read only", Some(Problem::Warning)))
    } else {
        None
    }
}

fn header_chip(ui: &mut Ui, label: &str, value: &str, problem: Option<Problem>, tokens: &Tokens) {
    Frame::new()
        .fill(tokens.color.bg_inset)
        .stroke(Stroke::new(1.0, tokens.color.border))
        .corner_radius(tokens.radius)
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(label)
                        .font(theme::sans(tokens::FS_0, FontWeight::SemiBold))
                        .color(tokens.color.text_faint),
                );
                if let Some(problem) = problem {
                    let (mark, _) = ui.allocate_exact_size(
                        Vec2::splat(HEADER_CHIP_MARK_SIDE),
                        egui::Sense::hover(),
                    );
                    paint_problem_mark(ui.painter(), mark, problem);
                }
                ui.label(
                    RichText::new(value)
                        .font(theme::mono(tokens::FS_0, FontWeight::Medium))
                        .color(tokens.color.text_dim),
                );
            });
        });
}
