//! What the Component shelf offers, and what a click on one of its rows does.
//!
//! Three claims carry most of these. A row's identity survives storage — the
//! pin set and the recent history hold opaque keys, so what a reader pinned
//! outlives the session, the project, and a detached library. A placement is
//! credited to the shelf only when the shelf offered it, so a paste, an
//! import, or a script never writes the reader's history. And every glyph in
//! the identity column is painted rather than typeset, because the bundled
//! faces do not hold the marks the mockup's catalog uses.

#[cfg(any(test, not(target_arch = "wasm32")))]
use super::super::shelf::*;
#[cfg(any(test, not(target_arch = "wasm32")))]
use super::*;
#[cfg(test)]
use crate::schematic::{ComponentCategory, component_palette, supply_palette};
#[cfg(test)]
use crate::schematic::{PaletteRow, palette_rows};
use crate::state::model_library::{ModelLibrary, ModelSourceAuthority};
#[cfg(test)]
use crate::state::{ComponentType, engine_only_xspice_devices};
#[cfg(test)]
use rspice_app_state::veriloga_library::BUILTIN_VERILOGA_MODELS;

/// The shelf's built-in Verilog-A rows read and stand as the Library page
/// lists them: its name, its device class and its order.
#[test]
fn built_in_veriloga_models_read_and_stand_as_the_library_lists_them() {
    let library = BUILTIN_VERILOGA_MODELS;
    let first = &library[0];
    assert_ne!(first.registry_name, first.name);
    assert_eq!(builtin_label(first.registry_name), first.name);
    assert_eq!(
        builtin_meta(4, first.registry_name, first.module),
        format!("4 pin \u{00b7} {}", first.class.label())
    );

    let mut names = library
        .iter()
        .rev()
        .map(|model| model.registry_name)
        .collect::<Vec<_>>();
    in_library_order(&mut names, |name| *name);
    assert_eq!(
        names,
        library
            .iter()
            .map(|model| model.registry_name)
            .collect::<Vec<_>>()
    );
}

/// Every built-in part is filed under exactly one functional group, and a
/// label names one row: two rows a reader cannot tell apart are one too many.
#[test]
fn every_built_in_part_is_filed_once_and_no_two_rows_share_a_label() {
    let rows = ComponentCategory::ALL
        .into_iter()
        .flat_map(palette_rows)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), catalog_row_count());
    let mut labels = HashSet::new();
    for row in &rows {
        assert!(
            labels.insert(row.label().to_lowercase()),
            "two shelf rows are labelled {:?}, in some case",
            row.label()
        );
    }
    let entries = component_palette()
        .iter()
        .map(|section| section.entries.len())
        .sum::<usize>();
    let filed_primitives = rows
        .iter()
        .filter(|row| matches!(row, PaletteRow::Primitive(_)))
        .count();
    assert_eq!(filed_primitives, entries);

    // A code model is filed unless it duplicates a native part, which the
    // shelf offers instead.
    let filed_models = rows
        .iter()
        .filter(|row| matches!(row, PaletteRow::Xspice(_)))
        .count();
    let grouped = engine_only_xspice_devices()
        .iter()
        .filter(|descriptor| descriptor.category.is_some())
        .count();
    assert_eq!(filed_models, grouped);
    for duplicate in [
        "capacitor",
        "capacitoric",
        "inductor",
        "inductoric",
        "memristor",
        "zener",
        "tline",
        "cpline",
        "hyst",
        "s_h",
        "aswitch",
        "pswitch",
        "potentiometer",
        "oneshot",
    ] {
        let descriptor = engine_only_xspice_devices()
            .iter()
            .find(|descriptor| descriptor.model_type == duplicate)
            .expect("the duplicate is still a valid code model");
        assert_eq!(
            descriptor.category, None,
            "{duplicate} duplicates a native part and stays off the shelf"
        );
    }
}

/// A listed code model never answers to a functional part's name: the shelf
/// offers that part once. The event-driven digital models are the exception,
/// as the event-driven twins of the analog-threshold gates and counter.
#[test]
fn no_listed_code_model_answers_to_a_functional_parts_name() {
    let rows = ComponentCategory::ALL
        .into_iter()
        .flat_map(palette_rows)
        .collect::<Vec<_>>();
    let functional = rows
        .iter()
        .filter_map(|row| match row {
            PaletteRow::Functional(descriptor) => Some(descriptor.display_name),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!functional.is_empty());
    for row in &rows {
        let PaletteRow::Xspice(model) = row else {
            continue;
        };
        if model.category == Some(ComponentCategory::DigitalEventDriven) {
            continue;
        }
        for name in &functional {
            assert!(
                !model.display_name.eq_ignore_ascii_case(name)
                    && !model
                        .keywords
                        .iter()
                        .any(|keyword| keyword.eq_ignore_ascii_case(name)),
                "the {} code model answers to the {name} part's name",
                model.display_name
            );
        }
    }
}

/// A list of ten thousand rows draws the rows in view and the first and
/// last, and the scroll area still holds the whole list's height: a kit's
/// parts are listed without a cap and without drawing every one.
#[test]
fn a_long_list_draws_only_the_rows_in_view() {
    let ctx = egui::Context::default();
    let mut drawn = Vec::new();
    let mut height = 0.0;
    for _ in 0..2 {
        drawn.clear();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(300.0, 240.0),
                )),
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let output = egui::ScrollArea::vertical().show(ui, |ui| {
                        virtual_rows::<()>(ui, "rows", 10_000, |ui, index| {
                            drawn.push(index);
                            // accessibility-pointer-shim: a stand-in for a drawn row.
                            let (_, response) = ui
                                .allocate_exact_size(egui::vec2(100.0, 24.0), egui::Sense::click());
                            (response, None)
                        })
                    });
                    height = output.content_size.y;
                });
            },
        );
    }
    assert!(drawn.len() < 20, "drawn: {drawn:?}");
    assert_eq!((drawn.first(), drawn.last()), (Some(&0), Some(&9_999)));
    assert_eq!(height, 240_000.0);
}

#[test]
fn shelf_search_matches_labels_case_insensitively() {
    assert!(matches_query("nmos", &["NMOS", "Semiconductors"]));
    assert!(!matches_query("nmos", &["Resistor", "Passives"]));
}

/// A library of pinned bytes the project retained: one macromodel, one card a
/// device family draws, one card no family does, and one section-scoped
/// subcircuit key a netlist cannot reference by name.
pub fn retained_model_library(name: &str) -> ModelLibrary {
    use crate::state::model_library::{DeviceModel, ModelSubcircuitInterface, ModelType};

    let mut library = ModelLibrary::new(name);
    library.source_authority = ModelSourceAuthority::External;
    for (key, name, section) in [
        ("PROVING_DIV", "PROVING_DIV", None),
        (
            "SECTIONED\u{1f}LOCAL",
            "LOCAL",
            Some("SECTIONED".to_owned()),
        ),
    ] {
        library.subcircuits.insert(
            key.to_owned(),
            ModelSubcircuitInterface {
                name: name.to_owned(),
                ports: vec!["IN".to_owned(), "OUT".to_owned(), "GND".to_owned()],
                parameter_defaults: std::collections::BTreeMap::new(),
                description: None,
                file_path: None,
                source_line: None,
                section,
                calls: Vec::new(),
                power_mosfet: None,
            },
        );
    }
    let mut zener = DeviceModel::new("BZX84C5V1", ModelType::Diode);
    zener.spice_type = Some("D".to_owned());
    library.add_model(zener);
    library.add_model(DeviceModel::new("VENDOR_PRIVATE", ModelType::Other));
    library
}

// ------------------------------------------------------------ shelf identity

/// Every glyph the Component shelf can paint, deduplicated: each placeable
/// palette entry's, each primitive group band's, and the marks the XSPICE,
/// Verilog-A and library sections use.
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
fn every_shelf_glyph() -> Vec<ShelfGlyph> {
    let mut glyphs = vec![
        // Built-in XSPICE rows and their band.
        ShelfGlyph::Event,
        // Generated Verilog-A rows and their band.
        ShelfGlyph::Text("VA"),
        // Library parts and project-library bands.
        ShelfGlyph::Icon(WorkbenchIcon::Models),
    ];
    glyphs.extend(ComponentCategory::ALL.map(category_glyph));
    glyphs.extend(
        supply_palette()
            .iter()
            .map(|entry| ShelfGlyph::Supply(entry.glyph())),
    );
    for section in component_palette() {
        for entry in section.entries {
            glyphs.push(primitive_shelf_glyph(entry.kind));
        }
    }
    let mut distinct = Vec::new();
    for glyph in glyphs {
        if !distinct.contains(&glyph) {
            distinct.push(glyph);
        }
    }
    distinct
}

/// Every glyph in the shelf table puts real ink in the glyph slot, and no
/// text glyph is the replacement box the text layouter substitutes for a
/// character the bundled faces lack.
///
/// The tofu reference is rendered through the same paint path from two
/// characters no bundled face holds; that the pair renders identically is
/// what proves a missing glyph has one shape, which every table glyph must
/// then differ from. This is the gate that catches a future table entry
/// reaching for ◯, ▷, ⊞, Σ, Ω or anything else outside the Latin-subset
/// Plex cuts: it would compile, paint a plausible box of ink, and fail here.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_shelf_glyph_paints_ink_and_no_text_glyph_is_a_tofu_box() {
    let pattern = |glyph: ShelfGlyph| -> Vec<egui::Color32> {
        let canvas = glyph_canvas(glyph);
        canvas
            .pixels_in(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(24.0, 24.0),
            ))
            .collect()
    };
    let background = glyph_canvas(ShelfGlyph::Text(" ")).background();
    let tofu = pattern(ShelfGlyph::Text("\u{2603}"));
    assert_eq!(
        tofu,
        pattern(ShelfGlyph::Text("\u{E001}")),
        "two characters the faces lack must share one replacement shape for \
         the tofu comparison to mean anything"
    );

    let glyphs = every_shelf_glyph();
    assert!(
        glyphs.len() >= 20,
        "the table lost its vocabulary: {glyphs:?}"
    );
    for glyph in glyphs {
        let painted = pattern(glyph);
        assert!(
            painted.iter().any(|pixel| *pixel != background),
            "{glyph:?} paints no ink in the glyph slot"
        );
        if let ShelfGlyph::Text(text) = glyph {
            assert_ne!(
                painted, tofu,
                "'{text}' is not in the bundled faces and would reach the \
                 shelf as a tofu box"
            );
        }
    }
}

// -------------------------------------------------- shelf pinning and recents

/// The whole Component shelf, through the entry point the dock calls.
#[cfg(not(target_arch = "wasm32"))]
pub fn draw_component_shelf(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    component_shelf(ui, cx);
}

/// Every shelf-entry key survives the round trip through the durable form,
/// including names that carry the characters a naive encoding would split on.
#[test]
fn every_shelf_entry_kind_round_trips_through_its_stored_key() {
    for entry in [
        ShelfEntry::Primitive(ComponentType::Resistor),
        ShelfEntry::Primitive(ComponentType::Ground),
        ShelfEntry::Variant("Zener Diode".to_owned()),
        ShelfEntry::LibraryPart {
            library: "vendor diodes".to_owned(),
            part: "1N4148".to_owned(),
        },
        ShelfEntry::BuiltinXspice("gain".to_owned()),
        ShelfEntry::Converter("rspice.converter.adc".to_owned()),
        ShelfEntry::GeneratedVerilogA("bsimcmg".to_owned()),
        ShelfEntry::Supply("VDD".to_owned()),
        ShelfEntry::Cell {
            library: "work".to_owned(),
            cell: "opamp".to_owned(),
            view: "schematic".to_owned(),
        },
        // A cell whose names carry the slash a display path joins on and the
        // colon a key tag would.
        ShelfEntry::Cell {
            library: "an/odd lib".to_owned(),
            cell: "cell:with:colons".to_owned(),
            view: "symbol".to_owned(),
        },
    ] {
        let key = entry.storage_key();
        assert_eq!(
            ShelfEntry::from_storage_key(&key).as_ref(),
            Some(&entry),
            "{entry:?} did not survive the key {key:?}"
        );
    }

    // A key this build does not understand is refused rather than guessed at,
    // which is what lets the stored list keep it untouched.
    for unknown in ["", "future-family\u{1f}x", "primitive\u{1f}NoSuchType"] {
        assert_eq!(
            ShelfEntry::from_storage_key(unknown),
            None,
            "{unknown:?} must not resolve"
        );
    }
}

/// A fresh profile writes nothing: the domain is absent from the wire until
/// the reader has an answer of their own, so an untouched shelf costs a saved
/// session no bytes and no forward-compatibility surface.
#[test]
fn an_untouched_shelf_writes_no_preference_domain() {
    use crate::workbench::preferences::ComponentShelfPreferences;

    let mut preferences = crate::workbench::UserPreferences::default();
    let untouched = serde_json::to_value(&preferences).expect("preferences encode");

    preferences.set_component_shelf(ComponentShelfPreferences {
        pinned: Some(Vec::new()),
        recent: Vec::new(),
    });
    assert_ne!(
        serde_json::to_value(&preferences).expect("preferences encode"),
        untouched,
        "a set the reader emptied on purpose is not the same answer as no set"
    );

    preferences.set_component_shelf(ComponentShelfPreferences::default());
    assert_eq!(
        serde_json::to_value(&preferences).expect("preferences encode"),
        untouched,
        "and returning to the shipped default clears the domain again"
    );
}
