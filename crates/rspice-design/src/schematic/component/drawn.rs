//! What of a part somebody else can take over by itself.

use super::Component;
use crate::schematic::change::object::drawn;

drawn!(Component as Component(Box) {
    // Which symbol it draws decides where its pins are.
    stands: [
        kind,
        pos,
        rotation,
        mirror_h,
        mirror_v,
        symbol_variant,
        source_symbol,
        source_symbol_is_glyph,
        library_cell,
    ],
    says: [
        name,
        value,
        params,
        ground_glyph,
        name_label_pos,
        value_label_pos,
        value_pieces,
        display_mode,
        multiplicity,
        follows,
        no_connect_pins,
        pin_nets,
        excluded_from_simulation,
    ],
});
