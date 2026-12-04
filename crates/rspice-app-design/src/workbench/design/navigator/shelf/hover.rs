//! What a built-in shelf row shows under the pointer: the symbol the canvas
//! draws for it, its name and what it is for, as KiCad's symbol chooser shows
//! a preview beside the description. The row itself keeps its card letter,
//! name and value; the tooltip holds the rest.

use egui::{Response, Sense, Ui};

use super::ShelfArm;
use crate::schematic::symbols::SymbolLibrary;
use crate::schematic::view::SchematicSymbolContext;
use crate::schematic::{ComponentPaletteEntry, component_palette};
use crate::state::{Component, ComponentType, Point};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use rspice_schematic_editor::session::visibility::SchematicParameterLabelVisibility;
use rspice_schematic_editor::view::drawing::draw_component;
use rspice_schematic_editor::view::viewport::Viewport;

/// The preview's box: wide enough for a four-pin device on its side, short
/// enough that the tooltip stays a tooltip.
const PREVIEW: egui::Vec2 = egui::vec2(132.0, 76.0);
const PREVIEW_INSET: f32 = 10.0;
/// The largest a small symbol (ground, a two-pin part) is drawn, so it reads
/// at the canvas's own weight rather than as a poster.
const PREVIEW_MAX_ZOOM: f32 = 2.0;

/// Put a built-in part row's symbol and description in its hover tooltip.
/// Rows of other kinds pass through untouched.
pub(super) fn built_in_hover(
    response: Response,
    arm: &ShelfArm,
    symbols: Option<&SymbolLibrary>,
) -> Response {
    let (kind, entry) = match arm {
        ShelfArm::Primitive(kind) => (*kind, palette_entry(*kind)),
        ShelfArm::Variant(entry) => (entry.kind, Some(*entry)),
        _ => return response,
    };
    let label = entry.map_or_else(|| kind.display_name(), |entry| entry.label);
    let mut component = Component::new(0, kind, Point::new(0, 0));
    component.symbol_variant = entry.and_then(|entry| entry.variant).map(str::to_owned);
    let purpose = entry.map(purpose_line).filter(|line| !line.is_empty());
    response.on_hover_ui(|ui| {
        symbol_preview(ui, &component, symbols);
        ui.label(egui::RichText::new(label).font(theme::sans(tokens::FS_1, FontWeight::Medium)));
        if let Some(purpose) = &purpose {
            ui.label(egui::RichText::new(purpose).color(Tokens::get(ui.ctx()).color.text_dim));
        }
    })
}

/// The shelf's plain row for `kind`, which names it and lists its words.
fn palette_entry(kind: ComponentType) -> Option<&'static ComponentPaletteEntry> {
    component_palette()
        .iter()
        .flat_map(|section| section.entries.iter())
        .find(|entry| entry.kind == kind && entry.variant.is_none())
}

/// What the row is for, in the catalog's own words: the phrases among its
/// search words ("voltage controlled switch", "behavioral switch"). A word
/// like "res" or a card letter says nothing a reader does not see already.
fn purpose_line(entry: &ComponentPaletteEntry) -> String {
    entry
        .keywords
        .iter()
        .filter(|keyword| keyword.contains(' '))
        .copied()
        .collect::<Vec<_>>()
        .join(", ")
}

/// The part's symbol as the canvas draws it, fitted and centred in a small
/// box, without its name or value.
fn symbol_preview(ui: &mut Ui, component: &Component, symbols: Option<&SymbolLibrary>) {
    let (rect, _) = ui.allocate_exact_size(PREVIEW, Sense::hover());
    let context = SchematicSymbolContext::default();
    let (min, max) = context.component_bounds(component);
    let width = (max.x - min.x).max(1) as f32;
    let height = (max.y - min.y).max(1) as f32;
    let zoom = ((rect.width() - 2.0 * PREVIEW_INSET) / width)
        .min((rect.height() - 2.0 * PREVIEW_INSET) / height)
        .min(PREVIEW_MAX_ZOOM);
    let centre = egui::vec2(
        (min.x + max.x) as f32 * 0.5 * zoom,
        (min.y + max.y) as f32 * 0.5 * zoom,
    );
    let viewport = Viewport {
        offset: (rect.size() * 0.5 - centre).to_pos2(),
        zoom,
        bounds: rect,
    };
    draw_component(
        &ui.painter().with_clip_rect(rect),
        &viewport,
        component,
        false,
        symbols,
        &context,
        SchematicParameterLabelVisibility::Hidden,
        &Tokens::get(ui.ctx()).color,
    );
}
