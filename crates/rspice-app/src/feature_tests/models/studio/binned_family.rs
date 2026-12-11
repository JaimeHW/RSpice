//! A binned family is one row of the parts table, named as a design places
//! it.
//!
//! A foundry kit's `nch.1` … `nch.48` were 48 rows, and taking one pinned
//! the instance to that bin, which then ran at every size. The row is the
//! family now: its head counts its bins, the instances its bins run for are
//! counted against it, and Place puts down a part naming `nch`, whose size
//! chooses the bin a run reads.

use super::*;
use rspice_app_models::workbench::models::tests::kit_project;

/// The parts table lists the family once, counts the instance pinned to one
/// of its bins against it, and Place arms the family, not the bin on show.
#[test]
fn placing_from_the_catalog_places_the_family() {
    let mut app = RSpiceApp::test_instance();
    kit_project(&mut app.state.model, &mut app.state.models, &["nch.1"]);
    let mut studio = ModelsStudio::open(app);
    let family = |label: &str| label.starts_with("Name: nch,");
    assert!(
        studio.announces(family),
        "the family is one row; the page announces {:#?}",
        studio.announcements()
    );
    assert!(
        !studio.announces(
            |label| label.starts_with("Name: nch.1,") || label.starts_with("Name: nch.2,")
        ),
        "no bin is a row of its own; the page announces {:#?}",
        studio.announcements()
    );
    assert!(
        studio.announces(|label| family(label) && label.contains("Used: 1")),
        "M1, pinned to nch.1, is counted against the family; the page announces {:#?}",
        studio.announcements()
    );

    studio.click(family);
    assert!(
        studio
            .painted
            .iter()
            .any(|(text, _)| text.contains("2 size bins")),
        "the family's head counts its bins"
    );
    assert!(
        studio.painted.iter().any(|(text, _)| text == "M1"),
        "the family says M1 uses it"
    );

    studio.click(|label| label == "Place");
    let armed = studio
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_part_model
        .as_ref()
        .map(|pending| pending.model.as_str());
    assert_eq!(
        armed,
        Some("nch"),
        "Place puts down the family, not the bin its row reads"
    );
}
