//! The Print and Export dialogs' preview: the page on its desk, and one line
//! under it saying which page it is.
//!
//! Every page shown is the renderer's own raster of the planned page, cached
//! in one of two rotating texture slots by its digest, so the desk shows
//! exactly what export and print will produce. It is rendered at the size it
//! is shown, pixel for pixel, so no line is lost to resampling.
//!
//! It opens whole. The wheel zooms at the pointer and a drag moves the page,
//! as on the canvas, and past the whole page the zoom reads its real scale,
//! as a PDF reader's does.

use super::*;
use rspice_hardcopy::render::PREVIEW_DPI;

/// The line under the page: its number and the zoom.
const PAGE_BAR_INSET_Y: i8 = 6;
/// The bare desk around a page shown whole.
const DESK_MARGIN: f32 = 24.0;
/// A point of the screen is a 96th of an inch, which makes a page at 100%
/// its own size on it.
const POINTS_PER_INCH: f32 = 96.0;
/// The most a page is enlarged, unless the desk shows a small one whole
/// larger still.
const LARGEST_SHARE: f32 = 4.0;
/// What one press of a zoom button does.
const ZOOM_STEP: f32 = 1.25;
/// The points of wheel travel that enlarge the page by a factor of e.
const WHEEL_POINTS: f32 = 250.0;
/// The most pixels a page is rendered in; one shown larger is stretched. The
/// browser hands two pages at once from its worker, inside 48 MB.
const MOST_PIXELS: f64 = if cfg!(target_arch = "wasm32") {
    6.0e6
} else {
    24.0e6
};

/// How the desk shows the page.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) enum PreviewView {
    /// Whole, as large as the desk takes it.
    #[default]
    Fit,
    /// At `share` of its real size, with the point `centre` of the page, in
    /// shares of its width and height, in the middle of the desk.
    Close { share: f32, centre: Vec2 },
}

/// The desk, and the size the page takes on it whole and at its real size.
#[derive(Debug, Clone, Copy)]
struct Desk {
    size: Vec2,
    fitted: Vec2,
    real: Vec2,
}

impl Desk {
    /// The size `view` draws the page at, and the point of it in the middle.
    fn drawn(self, view: PreviewView) -> (Vec2, Vec2) {
        match view {
            PreviewView::Fit => (self.fitted, Vec2::splat(0.5)),
            PreviewView::Close { share, centre } => {
                let drawn = self.real * share;
                (drawn, self.held(centre, drawn))
            }
        }
    }

    /// `centre` as far as the page, drawn this large, can move: its edge
    /// comes no further in than it stands when the page is shown whole.
    fn held(self, centre: Vec2, drawn: Vec2) -> Vec2 {
        let along = |centre: f32, drawn: f32, desk: f32| {
            let free = ((drawn + 2.0 * DESK_MARGIN - desk) / (2.0 * drawn.max(1.0))).max(0.0);
            centre.clamp(0.5 - free, 0.5 + free)
        };
        vec2(
            along(centre.x, drawn.x, self.size.x),
            along(centre.y, drawn.y, self.size.y),
        )
    }

    /// `view` enlarged by `factor`, the point of the page `at` from the
    /// middle of the desk staying where it is.
    fn zoomed(self, view: PreviewView, factor: f32, at: Vec2) -> PreviewView {
        let whole = self.fitted.x / self.real.x;
        let (drawn, centre) = self.drawn(view);
        let share = (drawn.x / self.real.x * factor).min(LARGEST_SHARE.max(whole));
        if share <= whole * 1.001 {
            return PreviewView::Fit;
        }
        let larger = self.real * share;
        PreviewView::Close {
            share,
            centre: self.held(centre + at / drawn - at / larger, larger),
        }
    }

    /// `view` with the page moved `by`.
    fn dragged(self, view: PreviewView, by: Vec2) -> PreviewView {
        match view {
            PreviewView::Fit => view,
            PreviewView::Close { share, .. } => {
                let (drawn, centre) = self.drawn(view);
                PreviewView::Close {
                    share,
                    centre: self.held(centre - by / drawn, drawn),
                }
            }
        }
    }
}

pub(super) fn preview_column(ui: &mut Ui, draft: &mut HardcopyDialogState, height: f32) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    Frame::NONE.fill(t.color.bg_inset).show(ui, |ui| {
        ui.set_min_size(vec2(width, height));
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let bar_height = t.metrics.ctl_h + 2.0 * f32::from(PAGE_BAR_INSET_Y);
        let desk_height = (height - bar_height).max(160.0);
        let desk = preview_desk(ui, draft, width, desk_height);
        // The desk takes more or fewer ids as the page comes and goes; the
        // bar under it keeps its own.
        let bar = egui::UiBuilder::new().id(ui.id().with("hardcopy-page-bar"));
        ui.scope_builder(bar, |ui| page_bar(ui, draft, desk, (width, bar_height)));
    });
}

fn preview_desk(
    ui: &mut Ui,
    draft: &mut HardcopyDialogState,
    width: f32,
    height: f32,
) -> Option<Desk> {
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(paper) = draft.preview_plan.as_ref().map(|plan| {
        let pages = plan.pagination().pages();
        pages
            .get(draft.preview_page as usize)
            .or_else(|| pages.first())
            .map(|page| {
                let (width, height) = page.geometry().physical_size();
                (width.micrometres(), height.micrometres())
            })
    }) else {
        let wait = draft.preview_wait();
        let (desk, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(desk)
                .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
            |ui| {
                let words = wait
                    .as_deref()
                    .unwrap_or("Finish the setup to see the page.");
                ui.add(egui::Label::new(words).wrap());
            },
        );
        if wait.is_some() {
            let side = ui.spacing().interact_size.y;
            let above = desk.center() - vec2(0.0, 1.5 * side);
            egui::Spinner::new().paint_at(ui, Rect::from_center_size(above, Vec2::splat(side)));
        }
        return None;
    };
    // The page is sized from the planned paper, so it does not change shape
    // when its raster arrives.
    let aspect = paper.map_or_else(
        || match draft.orientation {
            Orientation::Portrait => 1.0 / std::f32::consts::SQRT_2,
            _ => std::f32::consts::SQRT_2,
        },
        |(width, height)| width as f32 / height.max(1) as f32,
    );
    let margins = 2.0 * DESK_MARGIN;
    let fitted = fit_aspect(
        vec2((width - margins).max(40.0), (height - margins).max(40.0)),
        aspect,
    );
    let real = paper.map_or(fitted, |(width, height)| {
        let points = |um: u64| (um as f32 / 25_400.0 * POINTS_PER_INCH).max(1.0);
        vec2(points(width), points(height))
    });
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::drag());
    let desk = Desk {
        size: rect.size(),
        fitted,
        real,
    };
    let view = moved_view(ui, draft.preview_view, desk, &response);
    draft.preview_view = view;
    let (drawn, centre) = desk.drawn(view);
    // The page is rendered at the resolution it is shown at, and again when
    // the zoom changes: a raster drawn smaller than it was rendered drops
    // the thin lines that fall between the pixels it samples, and a trace
    // then reads as dashes.
    let mut sharp = false;
    if let Some(paper) = paper {
        let dpi = shown_dpi(drawn.x * ui.ctx().pixels_per_point(), paper.0);
        let rendered = dpi.min(most_dpi(paper));
        sharp = rendered == dpi;
        draft.preview_dpi = Some(rendered);
    }
    let preview = draft.preview.as_deref();
    // A page rendered for this view is drawn pixel for pixel, on whole
    // pixels; one rendered for another zoom is stretched to its place until
    // its own arrives.
    let own = preview.filter(|page| sharp && draft.preview_dpi == Some(page.dpi()));
    let size = own.map_or(drawn, |page| {
        vec2(page.width() as f32, page.height() as f32) / ui.ctx().pixels_per_point()
    });
    preview_page(ui, rect, preview, (size, centre));
    Some(desk)
}

/// `view` after what the pointer did over the desk: the wheel, or two
/// fingers, zoom at the pointer, and a drag moves a page larger than the
/// desk.
fn moved_view(ui: &Ui, view: PreviewView, desk: Desk, response: &egui::Response) -> PreviewView {
    let mut view = view;
    if let Some(pointer) = response.hover_pos() {
        let factor = ui.input_mut(|input| {
            let wheel = std::mem::take(&mut input.smooth_scroll_delta).y;
            input.zoom_delta() * (wheel / WHEEL_POINTS).exp()
        });
        if factor != 1.0 {
            view = desk.zoomed(view, factor, pointer - response.rect.center());
        }
    }
    if response.dragged() {
        view = desk.dragged(view, response.drag_delta());
    }
    if view != PreviewView::Fit {
        if response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
    view
}

/// The line under the page: which page of how many, the arrows that turn
/// them where there are several, and the zoom.
fn page_bar(
    ui: &mut Ui,
    draft: &mut HardcopyDialogState,
    desk: Option<Desk>,
    (width, height): (f32, f32),
) {
    let t = Tokens::get(ui.ctx());
    let (Some(plan), Some(desk)) = (draft.preview_plan.clone(), desk) else {
        ui.add_space(height);
        return;
    };
    let pages = plan.pagination().pages();
    let count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let total = plan.pagination().total_page_count();
    let current = pages
        .get(draft.preview_page as usize)
        .map_or(1, |page| page.number());
    let mut page = draft.preview_page;
    let mut view = draft.preview_view;
    let bar = Frame::NONE
        .fill(t.color.bg_panel)
        .inner_margin(Margin::symmetric(10, PAGE_BAR_INSET_Y))
        .show(ui, |ui| {
            ui.set_width((width - 20.0).max(0.0));
            ui.set_height(t.metrics.ctl_h);
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if count > 1
                    && IconButton::new(Icon::ChevronLeft)
                        .tooltip("Previous page")
                        .enabled(page > 0)
                        .show(ui)
                        .clicked()
                {
                    page -= 1;
                }
                let words = if total == 1 {
                    "1 page".to_owned()
                } else {
                    format!("Page {current} of {total}")
                };
                ui.label(
                    egui::RichText::new(words)
                        .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                        .color(t.color.text),
                );
                if count > 1
                    && IconButton::new(Icon::ChevronRight)
                        .tooltip("Next page")
                        .enabled(page + 1 < count)
                        .show(ui)
                        .clicked()
                {
                    page += 1;
                }
                // Its own id, so the zoom keeps its buttons' ids whether or
                // not the page arrows stand before it.
                let zoom_bar = egui::UiBuilder::new()
                    .id(ui.id().with("hardcopy-preview-zoom"))
                    .layout(Layout::right_to_left(Align::Center));
                ui.scope_builder(zoom_bar, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if IconButton::new(Icon::ZoomFit)
                        .tooltip("Fit page")
                        .show(ui)
                        .clicked()
                    {
                        view = PreviewView::Fit;
                    }
                    let closer = desk.zoomed(view, ZOOM_STEP, Vec2::ZERO);
                    if IconButton::new(Icon::ZoomIn)
                        .tooltip("Zoom in")
                        .enabled(closer != view)
                        .show(ui)
                        .clicked()
                    {
                        view = closer;
                    }
                    let scale = match view {
                        PreviewView::Fit => "Fit".to_owned(),
                        PreviewView::Close { share, .. } => {
                            format!("{:.0}%", share * 100.0)
                        }
                    };
                    ui.label(
                        egui::RichText::new(scale)
                            .font(theme::field_mono())
                            .color(t.color.text_dim),
                    );
                    if IconButton::new(Icon::ZoomOut)
                        .tooltip("Zoom out")
                        .enabled(view != PreviewView::Fit)
                        .show(ui)
                        .clicked()
                    {
                        view = desk.zoomed(view, 1.0 / ZOOM_STEP, Vec2::ZERO);
                    }
                });
            });
        });
    ui.painter().hline(
        bar.response.rect.x_range(),
        bar.response.rect.top(),
        Stroke::new(1.0, t.color.border),
    );
    if page != draft.preview_page {
        draft.preview_page = page;
        draft.invalidate_preview_raster();
    }
    draft.preview_view = view;
}

/// The most whole pixels per inch at which `paper`, its width and height in
/// micrometres, is rendered in [`MOST_PIXELS`].
fn most_dpi((width, height): (u64, u64)) -> u16 {
    let inches = |um: u64| um.max(1) as f64 / 25_400.0;
    let dpi = (MOST_PIXELS / (inches(width) * inches(height))).sqrt();
    dpi.clamp(
        f64::from(*PREVIEW_DPI.start()),
        f64::from(*PREVIEW_DPI.end()),
    ) as u16
}

/// The whole pixels per inch at which paper `paper_um` wide fills `pixels`
/// of the screen without passing it.
fn shown_dpi(pixels: f32, paper_um: u64) -> u16 {
    let dpi = (f64::from(pixels) * 25_400.0 / paper_um.max(1) as f64).floor();
    let (least, most) = (*PREVIEW_DPI.start(), *PREVIEW_DPI.end());
    dpi.clamp(f64::from(least), f64::from(most)) as u16
}

/// The page, white on the desk under a thin neutral edge and a soft shadow,
/// or a blank sheet of its size while it renders, with its point `centre` in
/// the middle of the desk.
fn preview_page(
    ui: &mut Ui,
    desk: Rect,
    preview: Option<&HardcopyPreviewPage>,
    (drawn, centre): (Vec2, Vec2),
) {
    let pixels_per_point = ui.ctx().pixels_per_point();
    let corner = desk.center() - drawn * centre;
    let whole = |points: f32| (points * pixels_per_point).round() / pixels_per_point;
    let sheet = Rect::from_min_size(egui::pos2(whole(corner.x), whole(corner.y)), drawn);
    let painter = ui.painter().with_clip_rect(desk);
    painter.add(
        egui::epaint::Shadow {
            offset: [0, 3],
            blur: 14,
            spread: 0,
            color: egui::Color32::from_black_alpha(90),
        }
        .as_shape(sheet, 0),
    );
    painter.rect_filled(sheet, 0.0, egui::Color32::WHITE);
    if let Some(preview) = preview {
        let texture = preview_texture(ui.ctx(), preview, 0);
        painter.image(
            texture.id(),
            sheet,
            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        let side = ui.spacing().interact_size.y;
        egui::Spinner::new()
            .color(egui::Color32::from_gray(150))
            .paint_at(
                ui,
                Rect::from_center_size(sheet.intersect(desk).center(), Vec2::splat(side)),
            );
    }
    painter.rect_stroke(
        sheet,
        0.0,
        Stroke::new(1.0, egui::Color32::from_gray(120)),
        egui::StrokeKind::Outside,
    );
}

fn preview_texture(ctx: &Context, preview: &HardcopyPreviewPage, slot: usize) -> TextureHandle {
    let id = preview_texture_slot_id(slot);
    if let Some(cache) = ctx.data(|data| data.get_temp::<PreviewTexture>(id))
        && cache.digest == preview.digest()
    {
        return cache.handle;
    }
    let image = ColorImage::from_rgba_unmultiplied(
        [preview.width() as usize, preview.height() as usize],
        preview.rgba(),
    );
    let handle = ctx.load_texture(
        "RSpice exact hardcopy preview",
        image,
        TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| {
        data.insert_temp(
            id,
            PreviewTexture {
                digest: preview.digest(),
                handle: handle.clone(),
            },
        );
    });
    handle
}

pub(super) fn preview_texture_slot_id(slot: usize) -> egui::Id {
    egui::Id::new(("rspice-hardcopy-preview-texture", slot.min(1)))
}

fn fit_aspect(max: egui::Vec2, aspect: f32) -> egui::Vec2 {
    if max.x / max.y > aspect {
        vec2(max.y * aspect, max.y)
    } else {
        vec2(max.x, max.x / aspect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The point under the pointer stays there when the wheel turns, a drag
    /// stops at the page's edge, and zooming out ends at the whole page.
    #[test]
    fn the_preview_zooms_at_the_pointer_and_moves_as_far_as_its_edges() {
        // A landscape A4 sheet whole on a desk 800 points wide.
        let desk = Desk {
            size: vec2(800.0, 600.0),
            fitted: vec2(752.0, 532.0),
            real: vec2(1122.5, 794.1),
        };
        let at = vec2(300.0, -200.0);
        let under = |view: PreviewView| {
            let (drawn, centre) = desk.drawn(view);
            centre + at / drawn
        };
        let close = desk.zoomed(PreviewView::Fit, 2.0, at);
        let (drawn, _) = desk.drawn(close);
        assert!((drawn.x - 1504.0).abs() < 0.1, "{drawn}");
        let moved = under(close) - under(PreviewView::Fit);
        assert!(moved.length() < 1.0e-4, "{moved}");

        let edge = desk.dragged(close, vec2(5_000.0, 0.0));
        let (drawn, centre) = desk.drawn(edge);
        let left = desk.size.x / 2.0 - drawn.x * centre.x;
        assert!((left - DESK_MARGIN).abs() < 0.01, "{left}");

        assert_eq!(desk.zoomed(close, 0.4, at), PreviewView::Fit);
        let PreviewView::Close { share, .. } = desk.zoomed(close, 100.0, at) else {
            panic!("a page zoomed in is not shown whole");
        };
        assert_eq!(share, LARGEST_SHARE);
    }
}
