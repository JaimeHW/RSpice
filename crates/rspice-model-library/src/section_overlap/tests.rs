//! Two sections of one file read together, judged card by card.

use crate::ModelLibrary;
use crate::source_bundle::{ImportLimits, prepare};

/// A file whose `tt` and `ss` sections define `nch` each in its own way and
/// `pch` with the same text, spaced differently; both read `common`, which
/// defines `nres`.
const FOUNDRY: &str = "\
.lib tt
.model nch nmos (level=1 kp=1e-3)
.model pch pmos (level=1
+ kp=4e-4)
.lib 'foundry.lib' common
.endl tt
.lib ss
.model nch nmos (level=1 kp=8e-4)
* the same card as tt's
.model PCH  pmos (level=1
+   kp=4e-4)
.lib 'foundry.lib' common
.endl ss
.lib common
.model nres r (rsh=10)
.endl common
";

fn foundry() -> ModelLibrary {
    prepare(
        "foundry.lib",
        Some("foundry.lib"),
        vec![("foundry.lib".to_owned(), FOUNDRY.as_bytes().to_vec())],
        None,
        ImportLimits {
            max_total_bytes: 1 << 20,
        },
    )
    .and_then(|prepared| prepared.into_model_library(Vec::new()))
    .expect("the file reads")
    .1
}

#[test]
fn two_sections_clash_only_on_a_card_each_writes_its_own_way() {
    let library = foundry();
    assert_eq!(library.defined_differently("tt", "ss"), ["nch"]);
    assert_eq!(library.defined_differently("TT", "ss"), ["nch"]);
}

#[test]
fn a_section_and_a_section_it_reads_do_not_clash() {
    assert!(foundry().defined_differently("tt", "common").is_empty());
}
