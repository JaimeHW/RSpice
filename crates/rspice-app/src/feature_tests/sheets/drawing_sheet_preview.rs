//! The drawing-sheet preview over a whole application.

use egui::{Pos2, Rect, Shape, vec2};
use rspice_app_sheets::workbench::app::dialogs::drawing_sheet_preview::*;
use rspice_app_state::state::{
    DrawingSheetFrameLayer, DrawingSheetFrameMark, SchematicSheetFormat,
};
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn the_preview_letters_the_zones_the_sheet_model_letters() {
    // The preview keeps no alphabet of its own: it letters the
    // references the canvas and the plot letter, from the sheet model.
    let format = SchematicSheetFormat::from_standard(
        rspice_app_state::state::DrawingSheetStandard::IsoA0,
        rspice_app_state::state::SchematicPageOrientation::Landscape,
    );
    let geometry = format.geometry().unwrap();
    let expected = format
        .frame_artwork(&geometry)
        .layer(DrawingSheetFrameLayer::ZoneLabels)
        .filter_map(|mark| match mark {
            DrawingSheetFrameMark::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert!(expected.contains("Q") && expected.contains("R") && expected.contains("24"));
    // Wide enough that the 5 mm band carries legible references.
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(6_000.0, 4_500.0))),
        ..Default::default()
    };
    let output = egui::Context::default().run_headless(input, |ui| {
        drawing_sheet_preview(ui, &format, 4_000.0, "", None);
    });
    let lettered = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) => Some(text.galley.text().to_owned()),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        expected.is_subset(&lettered),
        "the preview letters {lettered:?}, not the model's {expected:?}"
    );
}

#[test]
fn the_preview_seats_the_projects_logo_in_its_title_block() {
    use rspice_schematic_editor::view::drawing_sheet::DrawingSheetPalette;
    use rspice_ui_kit::tokens::Tokens;

    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 6, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0x40; 6 * 2 * 4]).unwrap();
    writer.finish().unwrap();
    let logo = rspice_app_state::state::DrawingSheetOwnerLogo::from_png(png, "Acme logo").unwrap();
    let format = SchematicSheetFormat::default();
    let painted = |logo: Option<&rspice_app_state::state::DrawingSheetOwnerLogo>| {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let output = ctx.run_headless(input, |ui| {
            drawing_sheet_preview(ui, &format, 560.0, "", logo);
        });
        let block_fill = DrawingSheetPalette::resolve(&Tokens::get(&ctx)).block;
        let mut block = None;
        let mut pictures = Vec::new();
        for clipped in &output.shapes {
            match &clipped.shape {
                Shape::Path(path) if path.fill == block_fill => {
                    block = Some(Rect::from_points(&path.points));
                }
                Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => {
                    pictures.push(mesh.calc_bounds());
                }
                _ => {}
            }
        }
        (block.expect("the preview draws the title block"), pictures)
    };
    assert!(painted(None).1.is_empty(), "no logo, no picture");
    let (block, pictures) = painted(Some(&logo));
    let [picture] = pictures[..] else {
        panic!("the preview paints {} pictures", pictures.len());
    };
    assert!(
        block.contains_rect(picture),
        "{picture:?} outside {block:?}"
    );
    assert!(
        (picture.width() - 3.0 * picture.height()).abs() < 0.1,
        "the logo keeps its proportions: {picture:?}"
    );
}
