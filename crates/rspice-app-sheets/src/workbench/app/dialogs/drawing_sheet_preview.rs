//! Shared physical drawing-sheet preview for supporting setup surfaces.

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};

use rspice_schematic_editor::view::drawing_sheet::{DrawingSheetPalette, owner_logo_texture};

use crate::state::{
    DrawingSheetFrameLayer, DrawingSheetFrameMark, DrawingSheetOwnerLogo, DrawingSheetRect,
    SchematicSheetFormat,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// `format` drawn as the sheet it prints, its title block seating the
/// project's `owner_logo` where the form has room for one.
pub fn drawing_sheet_preview(
    ui: &mut Ui,
    format: &SchematicSheetFormat,
    height: f32,
    label: &str,
    owner_logo: Option<&DrawingSheetOwnerLogo>,
) {
    drawing_sheet_preview_impl(ui, format, height, label, owner_logo);
}

/// The desk (backdrop) color the preview paints behind the paper, exposed so
/// a fused surface can extend the same desk across its whole preview region.
pub(super) fn sheet_desk_color(ctx: &egui::Context) -> Color32 {
    DrawingSheetPalette::resolve(&Tokens::get(ctx)).desk
}

fn drawing_sheet_preview_impl(
    ui: &mut Ui,
    format: &SchematicSheetFormat,
    height: f32,
    label: &str,
    owner_logo: Option<&DrawingSheetOwnerLogo>,
) {
    let t = Tokens::get(ui.ctx());
    let palette = DrawingSheetPalette::resolve(&t);
    let width = ui.available_width().max(1.0);
    let total_height = height.max(72.0);
    let (stage, response) = ui.allocate_exact_size(vec2(width, total_height), Sense::hover());

    let caption_height = if label.trim().is_empty() { 0.0 } else { 20.0 };
    // The desk covers the whole stage, caption track included, so the preview
    // reads as one surface: a desk that stopped short of the caption left a
    // band of dialog background under the sheet and set the format line on it.
    ui.painter().rect_filled(stage, 0.0, palette.desk);
    let canvas = Rect::from_min_max(
        stage.min,
        pos2(
            stage.right(),
            (stage.bottom() - caption_height).max(stage.top()),
        ),
    );

    let Ok(geometry) = format.geometry() else {
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Image,
                true,
                format!("{label}. Invalid physical sheet."),
            )
        });
        ui.painter().text(
            canvas.center(),
            Align2::CENTER_CENTER,
            "Invalid physical sheet",
            theme::sans(tokens::FS_0, FontWeight::Medium),
            t.color.err,
        );
        paint_caption(ui, stage, caption_height, label, t.color.text_dim);
        return;
    };
    let accessible_description = preview_accessible_description(format, &geometry, label);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Image,
            true,
            accessible_description.clone(),
        )
    });

    let paper = geometry.paper;
    let pad_um = paper.width_um.max(paper.height_um) as f32 * 0.06;
    let min_x_um = -pad_um;
    let min_y_um = -pad_um;
    let max_x_um = paper.width_um as f32 + pad_um;
    let max_y_um = paper.height_um as f32 + pad_um;
    let extent_um = vec2(max_x_um - min_x_um, max_y_um - min_y_um);
    let available = canvas.shrink2(vec2(10.0, 9.0));
    let scale = (available.width() / extent_um.x)
        .min(available.height() / extent_um.y)
        .max(f32::EPSILON);
    let extent_screen = Rect::from_center_size(available.center(), extent_um * scale);
    let map = |x_um: f32, y_um: f32| -> Pos2 {
        pos2(
            extent_screen.left() + (x_um - min_x_um) * scale,
            extent_screen.top() + (y_um - min_y_um) * scale,
        )
    };
    let map_rect = |rect: DrawingSheetRect| -> Rect {
        Rect::from_min_max(
            map(rect.x_um as f32, rect.y_um as f32),
            map(
                rect.x_um as f32 + rect.width_um as f32,
                rect.y_um as f32 + rect.height_um as f32,
            ),
        )
    };

    let paper_rect = map_rect(paper);
    ui.painter().rect_filled(paper_rect, 0.0, palette.paper);
    ui.painter().rect_stroke(
        paper_rect,
        0.0,
        Stroke::new(1.25, palette.edge),
        egui::StrokeKind::Inside,
    );

    paint_frame(ui, format, &geometry, &map, scale, palette);

    if let Some(title_block) = geometry.title_block {
        paint_title_block(
            ui,
            map_rect(title_block),
            format,
            &geometry,
            palette,
            owner_logo,
        );
    }
    paint_caption(ui, stage, caption_height, label, t.color.text_dim);
}

fn preview_accessible_description(
    format: &SchematicSheetFormat,
    geometry: &crate::state::DrawingSheetGeometry,
    label: &str,
) -> String {
    let unit = format.display_unit;
    let mut description = format!(
        "{label}. {} drawing sheet; paper {}; drawing area {}.",
        format.authored_size.label(),
        unit.format_size_um(geometry.paper.width_um, geometry.paper.height_um),
        unit.format_size_um(
            geometry.drawing_area.width_um,
            geometry.drawing_area.height_um
        ),
    );
    if let Some(zones) = geometry.zones {
        description.push_str(&format!(
            " Zone grid {} columns by {} rows.",
            zones.columns, zones.rows
        ));
    } else {
        description.push_str(" No zone grid.");
    }
    description
}

fn paint_frame(
    ui: &Ui,
    format: &SchematicSheetFormat,
    geometry: &crate::state::DrawingSheetGeometry,
    map: &impl Fn(f32, f32) -> Pos2,
    scale: f32,
    palette: DrawingSheetPalette,
) {
    let at = |(x_um, y_um): (i64, i64)| map(x_um as f32, y_um as f32);
    let width = |width_um: u64| (width_um as f32 * scale).max(0.55);
    let lettered = geometry.border_band_um as f32 * scale >= 4.5;
    for item in &format.frame_artwork(geometry).items {
        let ink = match item.layer {
            DrawingSheetFrameLayer::Border | DrawingSheetFrameLayer::CentringMarks => {
                palette.border
            }
            DrawingSheetFrameLayer::ZoneLabels | DrawingSheetFrameLayer::SizeDesignation => {
                palette.zone_ink
            }
            DrawingSheetFrameLayer::Zones => palette.zone,
        };
        match &item.mark {
            DrawingSheetFrameMark::Line { from, to, width_um } => {
                ui.painter()
                    .line_segment([at(*from), at(*to)], Stroke::new(width(*width_um), ink));
            }
            DrawingSheetFrameMark::Rect { rect, width_um } => {
                let (right, bottom) = (
                    rect.x_um + rect.width_um as i64,
                    rect.y_um + rect.height_um as i64,
                );
                ui.painter().rect_stroke(
                    Rect::from_min_max(at((rect.x_um, rect.y_um)), at((right, bottom))),
                    0.0,
                    Stroke::new(width(*width_um), ink),
                    egui::StrokeKind::Middle,
                );
            }
            DrawingSheetFrameMark::FilledPolygon { points } => {
                ui.painter().add(Shape::convex_polygon(
                    points.iter().copied().map(at).collect(),
                    ink,
                    Stroke::NONE,
                ));
            }
            DrawingSheetFrameMark::Text {
                centre,
                text,
                lettering_um,
            } => {
                if lettered {
                    let font_size = (*lettering_um as f32 * scale / 0.698).clamp(5.0, 8.0);
                    ui.painter().text(
                        at(*centre),
                        Align2::CENTER_CENTER,
                        text,
                        FontId::monospace(font_size),
                        ink,
                    );
                }
            }
        }
    }
}

fn paint_title_block(
    ui: &Ui,
    title: Rect,
    format: &SchematicSheetFormat,
    geometry: &crate::state::DrawingSheetGeometry,
    palette: DrawingSheetPalette,
    owner_logo: Option<&DrawingSheetOwnerLogo>,
) {
    // The cells the canvas and the plot draw, scaled to the preview, the
    // owner's cell seating the project's logo as they do.
    let Some((layout, logo_seat)) =
        crate::state::drawing_sheet_title_layout_with_owner_logo(format, geometry, owner_logo)
    else {
        return;
    };
    let authored = title;
    let outline = [
        authored.left_top(),
        authored.right_top(),
        authored.right_bottom(),
        authored.left_bottom(),
    ];
    // The plot's widths in proportion: ISO 7200's 0.7 mm outline and 0.35 mm
    // rules draw at 1 and 0.55 points, and the ASME form's thick and thin
    // lines in the same ratio.
    let outline_width =
        layout.outline_um as f32 / crate::state::DRAWING_SHEET_TITLE_OUTLINE_UM as f32;
    let rule_stroke = |width_um: u64| {
        Stroke::new(
            0.55 * width_um as f32 / crate::state::DRAWING_SHEET_TITLE_RULE_UM as f32,
            palette.zone,
        )
    };
    ui.painter().add(Shape::convex_polygon(
        outline.to_vec(),
        palette.block,
        Stroke::NONE,
    ));
    let x_at =
        |x_um: u64| authored.left() + authored.width() * x_um as f32 / layout.width_um as f32;
    let y_at =
        |y_um: u64| authored.top() + authored.height() * y_um as f32 / layout.height_um as f32;

    // The owner's logo where the form seats it, on its plate of paper in
    // the dark, as the canvas draws it.
    let logo_picture = logo_seat.zip(owner_logo).and_then(|(seat, logo)| {
        let texture = owner_logo_texture(ui.ctx(), logo)?;
        let picture = Rect::from_min_max(
            pos2(x_at(seat.x_um), y_at(seat.y_um)),
            pos2(
                x_at(seat.x_um + seat.width_um),
                y_at(seat.y_um + seat.height_um),
            ),
        );
        if let Some(plate) = palette.logo_plate {
            ui.painter().rect_filled(picture, 0.0, plate);
        }
        ui.painter().image(
            texture.id(),
            picture,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        Some(picture)
    });

    for rule in &layout.rules {
        ui.painter().line_segment(
            [
                pos2(x_at(rule.from_x_um), y_at(rule.from_y_um)),
                pos2(x_at(rule.to_x_um), y_at(rule.to_y_um)),
            ],
            rule_stroke(rule.width_um),
        );
    }
    // The outline goes on last, so the cell rules end at it rather than
    // cutting across it.
    ui.painter().add(Shape::closed_line(
        outline.to_vec(),
        Stroke::new(outline_width, palette.border),
    ));
    // At preview scale, field text would become an illegible grey smear.
    // A short stroke on each value's line still communicates the populated
    // form without claiming values the preview cannot resolve.
    for (value_index, (cell, value)) in layout
        .cells
        .iter()
        .flat_map(|cell| cell.values.iter().map(move |value| (cell, value)))
        .enumerate()
    {
        let (cell_left, cell_right) = (x_at(cell.x_um), x_at(cell.x_um + cell.width_um));
        let cell_width = cell_right - cell_left;
        let cell_height = y_at(cell.y_um + cell.height_um) - y_at(cell.y_um);
        if cell_width >= 7.0 && cell_height >= 4.0 {
            let inset = (cell_width * 0.12).clamp(1.0, 4.0);
            let width_ratio = 0.42 + (value_index % 3) as f32 * 0.12;
            let y = y_at(value.seat_um);
            // A value beside the logo starts after it, as its lettering does,
            // and runs over as much of the room left.
            let (start_x, end_x) = match logo_picture.filter(|picture| {
                picture.y_range().contains(y)
                    && picture.left() >= cell_left
                    && picture.right() <= cell_right
            }) {
                Some(picture) => {
                    let start_x = picture.right() + inset;
                    (start_x, start_x + (cell_right - start_x) * width_ratio)
                }
                None => (cell_left + inset, cell_left + cell_width * width_ratio),
            };
            let end_x = end_x.min(cell_right - inset);
            if start_x < end_x {
                ui.painter().line_segment(
                    [pos2(start_x, y), pos2(end_x, y)],
                    Stroke::new(0.65, palette.block_ink),
                );
            }
        }
    }
}

fn paint_caption(ui: &Ui, stage: Rect, caption_height: f32, label: &str, color: Color32) {
    if caption_height <= 0.0 {
        return;
    }
    ui.painter().text(
        pos2(stage.center().x, stage.bottom() - caption_height * 0.5),
        Align2::CENTER_CENTER,
        label,
        FontId::monospace(tokens::FS_0),
        color,
    );
}
