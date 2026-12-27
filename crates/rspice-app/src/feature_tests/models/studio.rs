//! The Models workspace drawn through a whole application, a frame at a
//! time: the shell answers what the workspace raised once it has drawn, as
//! the frame does, so a control pressed here reaches whatever part carries
//! it out.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::path::PathBuf;

use egui::Color32;

use crate::workbench::{RSpiceApp, features};
use rspice_app_models::workbench::models::ModelsFeature;
use rspice_app_models::workbench::models::tests::painted_text;
use rspice_app_state::state::model_library::{DeviceModel, ModelLibrary, ModelType};
use rspice_app_state::state::{Component, ComponentType, Point};

mod binned_family;
mod new_model;
mod newer_model;
mod placing;
mod saving;
mod saving_in_place;
mod users;

/// The Models page, rendered until its layout settles, holding both what it
/// published to AccessKit and what it painted.
///
/// A control found by the announcement it publishes and pressed in the middle
/// of the rectangle that announcement carried is what proves a painted cell is
/// both reachable and wired: this page's rows are drawn rather than built, so
/// a route with no node reaches nobody and a node with no handler reaches
/// nothing.
struct ModelsStudio {
    ctx: egui::Context,
    app: RSpiceApp,
    controls: Vec<(String, egui::Rect)>,
    painted: Vec<(String, Color32)>,
}

/// Wide enough for the parts table's every column beside the part in hand.
const STUDIO_SIZE: egui::Vec2 = egui::vec2(1400.0, 1000.0);

impl ModelsStudio {
    fn open(app: RSpiceApp) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut studio = Self {
            ctx,
            app,
            controls: Vec::new(),
            painted: Vec::new(),
        };
        // Fonts build on the first pass, sizing settles on the second, and the
        // third is the steady-state frame these assertions read.
        for _ in 0..3 {
            studio.pass(Vec::new());
        }
        studio
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, STUDIO_SIZE)),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        ModelsFeature::show_workspace(&mut features::cx(app), ui)
                    });
                // The shell answers what the workspace raised once it has
                // drawn.
                app.after_contribution();
            },
        );
        self.painted = painted_text(&output);
        self.controls = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let bounds = node.bounds()?;
                        Some((
                            node.label()?.to_owned(),
                            egui::Rect::from_min_max(
                                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn announcements(&self) -> Vec<&str> {
        self.controls
            .iter()
            .map(|(label, _)| label.as_str())
            .collect()
    }

    fn announces(&self, matches: impl Fn(&str) -> bool) -> bool {
        self.controls.iter().any(|(label, _)| matches(label))
    }

    /// Click the one control whose announcement satisfies `matches`.
    ///
    /// An ambiguous match is refused rather than resolved by taking the first:
    /// two controls answering one description means the test is not saying
    /// which of them it pressed.
    fn click(&mut self, matches: impl Fn(&str) -> bool) {
        let hits = self
            .controls
            .iter()
            .filter(|(label, _)| matches(label))
            .collect::<Vec<_>>();
        assert_eq!(
            hits.len(),
            1,
            "expected exactly one matching control; the page announces {:#?}",
            self.announcements()
        );
        let at = hits[0].1.center();
        self.pass(vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            },
        ]);
        self.pass(Vec::new());
    }
}

/// A project reading one model file, `alpha.lib` in `folder`, whose NMOS
/// card `nch` starts on the file's third line, and one instance using it.
fn one_model_project(folder: &std::path::Path) -> RSpiceApp {
    std::fs::create_dir_all(folder).expect("the fixture folder is made");
    let path = folder.join("alpha.lib");
    std::fs::write(
        &path,
        "* alpha process\n* typical corner\n.model nch NMOS (LEVEL=1 VTO=0.7)\n",
    )
    .expect("the model file is written");
    let mut app = RSpiceApp::test_instance();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    manager
        .load_library_file(&path, None)
        .expect("the model file reads");

    let mut component = Component::new(1, ComponentType::Nmos, Point::origin());
    component.name = "M1".to_owned();
    component.params = "model=nch".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    app
}

/// A part states the file its card is written in and the line the card
/// starts on.
///
/// A file's name alone is a claim a reader has no way to check; the line
/// under it is what makes the part's origin worth stating.
#[test]
fn a_part_states_where_its_card_is_written() {
    let folder =
        std::env::temp_dir().join(format!("rspice-models-studio-{}", uuid::Uuid::new_v4()));
    let studio = ModelsStudio::open(one_model_project(&folder));
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        studio
            .painted
            .iter()
            .any(|(text, _)| text.contains("alpha.lib, line 3")),
        "the part never stated its file and line; it painted {:#?}",
        studio
            .painted
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
    );
}

/// Every heading of the parts table stands over its own column while the
/// rows scroll.
///
/// The rows are laid out inside a scroll area, which takes its bar's gutter
/// out of their width once they overflow it, while the header spanned the
/// whole pane: each heading drifted right of its column by a share of the
/// gutter.
#[test]
fn the_catalog_headings_stand_over_their_columns_while_the_rows_scroll() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager.clear();
    let mut library = ModelLibrary::new("alpha");
    for index in 0..60 {
        let mut model = DeviceModel::new(format!("n{index:02}"), ModelType::Nmos);
        model.file_path = Some(PathBuf::from("alpha.lib"));
        library.add_model(model);
    }
    app.state.model.model_library_manager.add_library(library);
    app.state.models.workspace.scope =
        rspice_app_state::workbench::app_state::parts_index::SourceKey::File("alpha".to_owned());
    let studio = ModelsStudio::open(app);
    let rect = |wanted: &str| {
        studio
            .controls
            .iter()
            .find(|(label, _)| label.starts_with(wanted))
            .map(|(_, rect)| *rect)
            .unwrap_or_else(|| {
                panic!(
                    "nothing announces {wanted:?}; the page announces {:#?}",
                    studio.announcements()
                )
            })
    };
    // No part is used or says its maker, so neither is a column: what each
    // part is ends the row.
    let first = rect("Sort by Name");
    let last = rect("Sort by What it is");
    let row = rect("Name: n00,");
    assert!(
        (first.left() - row.left()).abs() < 0.5 && (last.right() - row.right()).abs() < 0.5,
        "the headings span {:.0}..{:.0} over rows spanning {:.0}..{:.0}",
        first.left(),
        last.right(),
        row.left(),
        row.right()
    );
}

/// A name the design gives that no model file defines leads Used in this
/// design, in the error colour, and in hand it offers the model file that
/// would define it.
#[test]
fn a_name_no_model_file_defines_leads_used_in_this_design() {
    let folder =
        std::env::temp_dir().join(format!("rspice-models-studio-{}", uuid::Uuid::new_v4()));
    let mut app = one_model_project(&folder);
    let mut ghost = Component::new(2, ComponentType::Nmos, Point::new(200, 0));
    ghost.name = "M2".to_owned();
    ghost.params = "model=Ghost_N".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(ghost);
    app.state.models.workspace.scope =
        rspice_app_state::workbench::app_state::parts_index::SourceKey::UsedInDesign;
    let studio = ModelsStudio::open(app);
    let _ = std::fs::remove_dir_all(&folder);
    let texts = studio
        .painted
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>();
    let ghost = texts.iter().position(|text| *text == "Ghost_N");
    let nch = texts.iter().position(|text| *text == "nch");
    assert!(
        ghost.is_some() && nch.is_some() && ghost < nch,
        "the name nothing defines leads the list, as the design spells it: {texts:#?}"
    );
    let error = rspice_app_workbench::ui::tokens::Tokens::get(&studio.ctx)
        .color
        .err;
    assert!(
        studio
            .painted
            .iter()
            .any(|(text, colour)| text == "No model file defines it" && *colour == error),
        "the row says so in the error colour: {texts:#?}"
    );
    assert!(
        studio.announces(|label| label == "Add model file\u{2026}"),
        "in hand, the name offers the model file that would define it: {:#?}",
        studio.announcements()
    );
}

/// Show in Models on a part whose model no file defines opens Used in this
/// design with the name in hand, whatever the page showed before.
#[test]
fn show_in_models_opens_a_name_no_file_defines_in_hand() {
    let folder =
        std::env::temp_dir().join(format!("rspice-models-studio-{}", uuid::Uuid::new_v4()));
    let mut app = one_model_project(&folder);
    let mut ghost = Component::new(2, ComponentType::Nmos, Point::new(200, 0));
    ghost.name = "M2".to_owned();
    ghost.params = "model=Ghost_N".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(ghost);
    app.state.models.workspace.filter = "nch".to_owned();
    let mut studio = ModelsStudio::open(app);
    let _ = std::fs::remove_dir_all(&folder);
    ModelsFeature::reveal_undefined_model(&mut features::cx(&mut studio.app), "ghost_n".to_owned());
    studio.pass(Vec::new());
    let workspace = &studio.app.state.models.workspace;
    assert_eq!(
        workspace.scope,
        rspice_app_state::workbench::app_state::parts_index::SourceKey::UsedInDesign
    );
    assert!(workspace.filter.is_empty(), "nothing filters the name away");
    let in_hand = workspace
        .selected
        .as_deref()
        .and_then(|key| studio.app.state.model.parts_index().part(key).cloned())
        .expect("a part is in hand");
    assert!(in_hand.is_undefined() && in_hand.name == "Ghost_N");
    assert!(
        studio.announces(|label| label == "Add model file\u{2026}"),
        "{:#?}",
        studio.announcements()
    );
}
