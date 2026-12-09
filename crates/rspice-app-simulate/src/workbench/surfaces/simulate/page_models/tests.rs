//! How the Models page moves rows: each selected row one place, a block
//! together, and nothing past either end.

use super::{Step, can_move, moved};

#[test]
fn selected_rows_move_one_place_and_a_block_moves_together() {
    let mut list = vec!["a", "b", "c", "d"];
    moved(&mut list, &[1, 3], Step::Up);
    assert_eq!(list, ["b", "a", "d", "c"]);
    moved(&mut list, &[0, 1], Step::Down);
    assert_eq!(list, ["d", "b", "a", "c"]);
}

#[test]
fn rows_packed_against_an_end_do_not_move_past_it() {
    let mut list = vec!["a", "b", "c"];
    assert!(!can_move(&[0, 1], 3, Step::Up));
    assert!(can_move(&[0, 2], 3, Step::Up));
    assert!(!can_move(&[1, 2], 3, Step::Down));
    assert!(can_move(&[0], 3, Step::Down));
    moved(&mut list, &[0, 2], Step::Up);
    assert_eq!(list, ["a", "c", "b"]);
}
