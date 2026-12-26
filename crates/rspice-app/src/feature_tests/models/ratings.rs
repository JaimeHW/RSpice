//! The Ratings filter in the parts' bar: a range of each rating the type's
//! parts state narrows the parts to those whose rating is in it, by its
//! size, as a datasheet search does.

use crate::feature_tests::replay::{Control, Replay, only};
use egui::accesskit::Role;
use rspice_app_models::workbench::surfaces::workspace::DeviceClass;
use rspice_app_state::workbench::workspace::Workspace;

/// Power MOSFETs of either channel and a smaller one, and one that states
/// no breakdown voltage.
const FILE: &str = ".model XFN530 VDMOS(Vds=100 Ron=90m Qg=26n)\n\
                    .model XFP9540 VDMOS(PCHAN Vds=-100 Ron=0.2 Qg=44n)\n\
                    .model XFN30 VDMOS(Vds=30 Ron=20m Qg=8n)\n\
                    .model XFNRON VDMOS(Ron=1)\n";

fn page() -> Replay {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    manager
        .load_library_bytes("discretes.lib", FILE.as_bytes().to_vec(), None)
        .expect("the fixture file reads");
    let mut replay = Replay::of(app).sized(egui::vec2(1600.0, 900.0));
    replay.app.state.workbench.activate(Workspace::Models);
    replay
}

/// The parts the table lists, from the top.
fn listed(shown: &[Control]) -> Vec<String> {
    let mut rows = shown
        .iter()
        .filter(|control| control.role == Role::Row)
        .filter_map(|control| {
            let (name, _) = control.label.strip_prefix("Name: ")?.split_once(',')?;
            Some((control.center.y, name.to_owned()))
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.0.total_cmp(&right.0));
    rows.into_iter().map(|(_, name)| name).collect()
}

/// Those of [`listed`] that the project's own file defines: how many devices
/// the RSpice library names in a range changes as it grows.
fn of_the_file(shown: &[Control]) -> Vec<String> {
    let mut names = listed(shown);
    names.retain(|name| rspice_core::builtin_lib::parts::named_part(name).is_none());
    names
}

fn ratings(shown: &[Control]) -> Option<&Control> {
    shown
        .iter()
        .find(|control| control.role == Role::ComboBox && control.label == "Ratings")
}

#[test]
fn a_range_of_a_rating_keeps_the_parts_whose_rating_is_that_size() {
    let mut page = page();
    let shown = page.frames(Vec::new());
    assert!(ratings(&shown).is_none(), "with no type picked, no ratings");

    page.app.state.models.workspace.class = Some(DeviceClass::Mosfet);
    let shown = page.frames(Vec::new());
    let every = listed(&shown);
    assert!(
        every.len() > 4,
        "the RSpice library's MOSFETs too: {every:?}"
    );
    assert_eq!(
        ratings(&shown).map(|control| control.value.as_str()),
        Some("")
    );

    // The panel gives its first end the keyboard as it opens.
    page.click("Ratings", Role::ComboBox);
    let shown = page.type_text("40");
    assert_eq!(
        of_the_file(&shown),
        ["XFN530", "XFP9540"],
        "the P-channel part's -100 V is 100 V in size, and a part that \
         states no Vds is left out"
    );
    assert!(
        listed(&shown).contains(&"2N7002".to_owned()),
        "a named device of the RSpice library has ratings too, here 60 V"
    );
    let said = ratings(&shown).map(|control| control.value.clone());
    assert_eq!(said.as_deref(), Some("Vds from 40 V"));

    page.click("Vds to", Role::TextInput);
    let shown = page.type_text("1k");
    let said = ratings(&shown).map(|control| control.value.clone());
    assert_eq!(said.as_deref(), Some("Vds 40 V to 1 kV"));
    assert_eq!(of_the_file(&shown), ["XFN530", "XFP9540"]);

    page.click("Rds(on) to", Role::TextInput);
    let shown = page.type_text("0.1");
    assert_eq!(of_the_file(&shown), ["XFN530"]);
    let said = ratings(&shown).map(|control| control.value.clone());
    assert_eq!(said.as_deref(), Some("2 ratings"));

    let shown = page.click("Clear Ratings", Role::Button);
    assert_eq!(listed(&shown), every, "the cross clears every range");
}

#[test]
fn an_end_that_is_no_number_says_so_and_narrows_nothing() {
    let mut page = page();
    page.app.state.models.workspace.class = Some(DeviceClass::Mosfet);
    let every = listed(&page.frames(Vec::new()));
    page.click("Ratings", Role::ComboBox);
    let shown = page.type_text("forty");
    assert_eq!(listed(&shown), every);
    only(
        &shown,
        "\u{201c}forty\u{201d} is not a number.",
        Role::Status,
    );
}
