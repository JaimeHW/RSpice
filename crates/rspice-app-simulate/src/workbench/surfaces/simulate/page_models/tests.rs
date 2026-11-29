//! How the Models page moves rows: each selected row one place, a block
//! together, and nothing past either end.

use super::{SimulationPlanModelBinding, Step, can_move, moved};

fn bindings(names: &[&str]) -> Vec<SimulationPlanModelBinding> {
    names
        .iter()
        .map(|name| SimulationPlanModelBinding {
            library_name: (*name).to_owned(),
            source_digest: crate::product::ContentDigest::from_bytes([1; 32]),
            selected_corner: None,
            enabled: true,
        })
        .collect()
}

fn names(bindings: &[SimulationPlanModelBinding]) -> Vec<&str> {
    bindings
        .iter()
        .map(|binding| binding.library_name.as_str())
        .collect()
}

#[test]
fn selected_rows_move_one_place_and_a_block_moves_together() {
    let mut list = bindings(&["a", "b", "c", "d"]);
    moved(&mut list, &[1, 3], Step::Up);
    assert_eq!(names(&list), ["b", "a", "d", "c"]);
    moved(&mut list, &[0, 1], Step::Down);
    assert_eq!(names(&list), ["d", "b", "a", "c"]);
}

#[test]
fn rows_packed_against_an_end_do_not_move_past_it() {
    let mut list = bindings(&["a", "b", "c"]);
    assert!(!can_move(&[0, 1], 3, Step::Up));
    assert!(can_move(&[0, 2], 3, Step::Up));
    assert!(!can_move(&[1, 2], 3, Step::Down));
    assert!(can_move(&[0], 3, Step::Down));
    moved(&mut list, &[0, 2], Step::Up);
    assert_eq!(names(&list), ["a", "c", "b"]);
}
