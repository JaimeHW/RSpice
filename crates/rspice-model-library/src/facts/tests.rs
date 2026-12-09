//! The boundary cases where the old duplicated derivations disagreed.

use super::*;
use crate::ModelType;

fn binned(name: &str, l_min: f64, l_max: f64, w_min: f64, w_max: f64) -> DeviceModel {
    DeviceModel::new(name, ModelType::Nmos).with_geometry(l_min, l_max, w_min, w_max)
}

#[test]
fn a_fixed_geometry_bin_is_valid_because_the_engine_range_test_includes_both_ends() {
    // The page said valid (`min > max`), the inspector said invalid
    // (`min >= max`). Core's `validate_model_bin_range` only rejects a genuine
    // reversal, so the page was right and the inspector was inventing a fault.
    let point = binned("nch_fixed", 5e-7, 5e-7, 1e-6, 1e-6);
    assert!(!envelope_is_invalid(&point));

    let reversed = binned("nch_reversed", 9e-7, 5e-7, 1e-6, 2e-6);
    assert!(envelope_is_invalid(&reversed));
}

#[test]
fn a_reversal_inside_the_boundary_tolerance_is_not_a_finding() {
    // A deck writing 0.22u lands one ULP off a card's 2.2e-007. Comparing
    // exactly would report a reversal the engine does not have.
    let mut model = binned("nch_ulp", 2.2e-7, 2.2e-7, 1e-6, 2e-6);
    model.l_min = Some(2.2e-7 + 1e-12);
    assert!(!envelope_is_invalid(&model));
}

#[test]
fn the_section_index_reads_what_parsing_produced_not_the_retained_bytes() {
    let mut library = ModelLibrary::new("pdk");
    let mut typical = DeviceModel::new("nch", ModelType::Nmos);
    typical.section = Some("TT".to_owned());
    let mut slow = DeviceModel::new("nch_ss", ModelType::Nmos);
    slow.section = Some("ss".to_owned());
    library.add_model(typical);
    library.add_model(slow);

    let index = library.section_index();
    assert!(
        index.contains("tt"),
        "section names are matched case-folded"
    );
    assert!(index.contains("ss"));
    assert!(library.defines_section("tt"));
    assert!(library.defines_section("TT"));
    assert!(
        !library.defines_section("ff"),
        "a section nothing defines must not resolve"
    );
}
