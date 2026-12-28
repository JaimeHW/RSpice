//! Update…: what the RSpice library now writes for a functional part or a
//! named device that the design keeps older text of, parameter by parameter,
//! and giving the design the newer text. Nothing changes until Update is
//! pressed, and Undo takes it back. A part whose pins changed cannot take the
//! newer text in place: the sheet names the pins, says to place the new part,
//! and closes.

use egui::{Context, Margin, RichText, Ui};
use rspice_core::library::{WrittenParameter, card_value, written_definition};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, band_header};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::catalog::{Catalog, PartRow};

/// One parameter the library's text writes differently from the text the
/// design keeps: `None` on the side that does not write it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Changed {
    name: String,
    kept: Option<String>,
    library: Option<String>,
}

/// The parameters `library` writes differently from `kept`, in the order
/// the library writes them, then those only the kept text writes. Both are a
/// `subcircuit`'s text, or a device's.
fn changed_parameters(kept: &str, library: &str, subcircuit: bool) -> Vec<Changed> {
    let kept = written_definition(kept, subcircuit).parameters;
    let library = written_definition(library, subcircuit).parameters;
    let find = |written: &[WrittenParameter], name: &str| {
        written
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(name))
            .map(|value| value.text.clone())
    };
    let mut changed = Vec::new();
    for value in &library {
        let before = find(&kept, &value.name);
        if !before
            .as_deref()
            .is_some_and(|before| same_value(before, &value.text))
        {
            changed.push(Changed {
                name: value.name.clone(),
                kept: before,
                library: Some(value.text.clone()),
            });
        }
    }
    for value in &kept {
        if find(&library, &value.name).is_none() {
            changed.push(Changed {
                name: value.name.clone(),
                kept: Some(value.text.clone()),
                library: None,
            });
        }
    }
    changed
}

/// Whether two written values are the same: as numbers when both are one,
/// else as text, whatever their case.
fn same_value(left: &str, right: &str) -> bool {
    match (card_value(left), card_value(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left.eq_ignore_ascii_case(right),
    }
}

/// Whether the circuit inside the part differs: the lines its header does
/// not take, comments and blank lines aside.
fn circuit_changed(kept: &str, library: &str) -> bool {
    fn circuit(text: &str) -> Vec<String> {
        let header = written_definition(text, true).lines;
        text.lines()
            .enumerate()
            .filter(|(line, _)| !header.contains(line))
            .map(|(_, source)| source.trim())
            .filter(|source| !source.is_empty() && !source.starts_with('*'))
            .map(|source| source.split_whitespace().collect::<Vec<_>>().join(" "))
            .map(|source| source.to_ascii_uppercase())
            .collect()
    }
    circuit(kept) != circuit(library)
}

/// `names` as a sentence lists them: "X1", "X1 and X2", "X1, X2 and X3".
fn name_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The text one group of placements keeps, the version that wrote it and
/// the placements keeping it.
struct Kept<'a> {
    text: &'a str,
    version: &'a str,
    names: Vec<String>,
}

/// The placements of `part` that keep older text, grouped by the text each
/// keeps, in the order the first of each is listed, each group's names in
/// name order.
fn kept_texts(part: &PartRow) -> Vec<Kept<'_>> {
    let mut groups: Vec<Kept<'_>> = Vec::new();
    for placement in &part.older {
        let name = placement.instance.clone();
        match groups
            .iter_mut()
            .find(|group| group.text == placement.kept.text)
        {
            Some(group) => {
                if !group.names.contains(&name) {
                    group.names.push(name);
                }
            }
            None => groups.push(Kept {
                text: &placement.kept.text,
                version: &placement.kept.version,
                names: vec![name],
            }),
        }
    }
    for group in &mut groups {
        group.names.sort_by_key(|name| name.to_ascii_lowercase());
    }
    groups
}

/// `pins` as a sentence names them: "a pin named EN", "pins named EN and SD".
fn pins_named(pins: &[String]) -> String {
    match pins {
        [only] => format!("a pin named {only}"),
        _ => format!("pins named {}", name_list(pins)),
    }
}

/// Why the placements cannot take the newer text in place, in words: the
/// pins `part` has in RSpice `version` and those each group's text has
/// differ by, then what to do instead. None when every group keeps the pins
/// the library's part has.
fn rewiring(part: &str, groups: &[Kept<'_>], library: &str, version: &str) -> Option<String> {
    let mut sentences = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let mut affected: Vec<String> = Vec::new();
    for group in groups {
        let Some(change) = crate::state::pin_change(group.text, library) else {
            continue;
        };
        let names = name_list(&group.names);
        let several = group.names.len() > 1;
        let have = if several { "have" } else { "has" };
        if !change.added.is_empty() {
            sentences.push(format!(
                "The {part} in RSpice {version} has {} that {names} {} not have.",
                pins_named(&change.added),
                if several { "do" } else { "does" }
            ));
        }
        if !change.removed.is_empty() {
            sentences.push(format!(
                "{names} {have} {} that the {part} in RSpice {version} does not have.",
                pins_named(&change.removed),
            ));
        }
        if change.added.is_empty() && change.removed.is_empty() {
            sentences.push(format!(
                "The {part} in RSpice {version} has the pins {names} {have}, in another order."
            ));
        }
        for pin in change.added {
            if !added.iter().any(|known| known.eq_ignore_ascii_case(&pin)) {
                added.push(pin);
            }
        }
        affected.extend(group.names.iter().cloned());
    }
    if sentences.is_empty() {
        return None;
    }
    affected.sort_by_key(|name| name.to_ascii_lowercase());
    affected.dedup();
    let names = name_list(&affected);
    sentences.push(match added.as_slice() {
        [] => format!("To use the new {part}, replace {names} with it and wire its pins."),
        [pin] => format!("To use the new {part}, replace {names} with it and wire its {pin} pin."),
        pins => format!(
            "To use the new {part}, replace {names} with it and wire its {} pins.",
            name_list(pins)
        ),
    });
    Some(sentences.join(" "))
}

/// Which RSpice wrote `version`'s text, in words that stay true when this
/// build carries the same version number.
fn written_by(version: &str) -> String {
    if version == rspice_core::library::LIBRARY_VERSION {
        format!("an earlier build of RSpice {version}")
    } else {
        format!("RSpice {version}")
    }
}

/// The placements of `part` that keep older text, each once, in name order.
fn older_names(part: &PartRow) -> Vec<String> {
    let mut names = part
        .older
        .iter()
        .map(|placement| placement.instance.clone())
        .collect::<Vec<_>>();
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names.dedup();
    names
}

/// Which placements of `part` keep older text and which RSpice wrote it, as
/// a sentence says it: "X1 and X2 keep the text RSpice 0.0.9 wrote".
pub(super) fn keeping(part: &PartRow) -> String {
    let names = older_names(part);
    let keep = if names.len() == 1 { "keeps" } else { "keep" };
    let groups = kept_texts(part);
    let from = match groups.as_slice() {
        [only] => format!("the text {} wrote", written_by(only.version)),
        _ => "text an earlier RSpice wrote".to_owned(),
    };
    format!("{} {keep} {from}", name_list(&names))
}

/// The text this build writes for `part`. A device's own text is the one the
/// project runs, which is the older one while the project keeps it.
fn newest_text(part: &PartRow) -> Option<&str> {
    if part.is_library_device() {
        return rspice_core::builtin_lib::parts::named_part(&part.name).map(|part| part.text);
    }
    part.text.as_deref()
}

/// The Update sheet, while a part is waiting on it.
pub(super) fn show(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(key) = cx.state.workspace.updating.clone() else {
        return;
    };
    let Some((part, library)) = catalog
        .part(&key)
        .filter(|part| !part.older.is_empty())
        .and_then(|part| Some((part, newest_text(part)?)))
    else {
        cx.state.workspace.updating = None;
        return;
    };
    let groups = kept_texts(part);
    let names = older_names(part);
    let version = rspice_core::library::LIBRARY_VERSION;
    // A device's pins are its symbol's, whatever its model says.
    let device = part.is_library_device();
    let rewire = (!device)
        .then(|| rewiring(&part.name, &groups, library, version))
        .flatten();
    let description = match &rewire {
        Some(rewire) => format!("{}. {rewire}", keeping(part)),
        None => format!(
            "{}. Update gives {} the text RSpice {version} writes; Undo takes it back.",
            keeping(part),
            if names.len() == 1 { "it" } else { "them" },
        ),
    };
    // A part whose pins changed is placed anew and rewired, never rebound in
    // place, so that sheet only says why and closes.
    let updates = rewire.is_none();
    let (title, primary) = if updates {
        (format!("Update {}?", part.name), "Update")
    } else {
        (format!("{} cannot be updated", part.name), "Close")
    };
    let mut dialog = Dialog::new(title, primary)
        .description(description.clone())
        .size(DialogSize::Confirmation)
        .flush_body();
    if updates {
        dialog = dialog.secondary("Cancel");
    }
    let several = groups.len() > 1;
    let choice = dialog.show(ctx, |ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        words(ui, &description);
        for (index, group) in groups.iter().enumerate() {
            let changed = changed_parameters(group.text, library, !device);
            let heading = if several {
                format!(
                    "{}, from {}",
                    name_list(&group.names),
                    written_by(group.version)
                )
            } else {
                "Changed parameters".to_owned()
            };
            band_header(ui, &heading, Some(&changed.len().to_string()));
            if !changed.is_empty() {
                parameter_table(ui, index, &changed, version);
            }
            let circuit = !device && circuit_changed(group.text, library);
            match (changed.is_empty(), circuit) {
                (true, true) => words(
                    ui,
                    "No parameter changed, but the circuit inside the part did.",
                ),
                (false, true) => words(ui, "The circuit inside the part changed as well."),
                (true, false) => words(ui, "Only the part's comments changed."),
                (false, false) => {}
            }
        }
    });
    match choice {
        DialogChoice::Primary if updates => {
            let on_a_part = part.text.as_deref().and_then(crate::state::part_of_card);
            let updated = if device && on_a_part.is_some() {
                cx.model.update_functional_device(&part.name).map(drop)
            } else if device {
                cx.model.update_library_device(&part.name)
            } else {
                cx.model.update_functional_part(&part.card).map(drop)
            };
            match updated {
                Ok(()) => cx.wb.prompt(format!(
                    "{} now {} the {} RSpice {version} writes.",
                    name_list(&names),
                    if names.len() == 1 { "runs" } else { "run" },
                    part.name
                )),
                Err(refusal) => cx
                    .wb
                    .prompt_warning(format!("{} was not updated. {refusal}", part.name)),
            }
            cx.state.workspace.updating = None;
        }
        DialogChoice::None => {}
        _ => cx.state.workspace.updating = None,
    }
}

/// The changed parameters of one kept text: the value the design keeps
/// beside the one the library writes now.
fn parameter_table(ui: &mut Ui, index: usize, changed: &[Changed], version: &str) {
    let columns = [
        Column::name("Parameter", 110.0),
        Column::reading("In this design", 140.0),
        Column::reading(format!("In RSpice {version}"), 140.0),
    ];
    let value = |text: &Option<String>| text.as_deref().map_or_else(Cell::absent, Cell::code);
    let id = format!("models.update.parameters.{index}");
    DataTable::new(&id, &columns, changed.len())
        .standard_rows()
        .show(ui, |row| {
            let Some(changed) = changed.get(row) else {
                return Vec::new();
            };
            vec![
                Cell::code(&changed.name),
                value(&changed.kept).secondary(),
                value(&changed.library).strong(),
            ]
        });
}

fn words(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE
        .inner_margin(Margin::symmetric(
            DIALOG_BODY_INSET as i8,
            tokens::SP_3 as i8,
        ))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEPT: &str =
        ".subckt AMP IN OUT\n+ GAIN=10 GBW=1meg\n+ VOS=0\nE1 OUT 0 IN 0 {GAIN}\n.ends AMP\n";

    #[test]
    fn the_sheet_lists_each_parameter_the_library_writes_differently() {
        let library =
            ".subckt AMP IN OUT\n+ GAIN=20 GBW=1Meg\n+ ROUT=50\nE1 OUT 0 IN 0 {GAIN}\n.ends AMP\n";
        assert_eq!(
            changed_parameters(KEPT, library, true),
            [
                Changed {
                    name: "GAIN".to_owned(),
                    kept: Some("10".to_owned()),
                    library: Some("20".to_owned()),
                },
                Changed {
                    name: "ROUT".to_owned(),
                    kept: None,
                    library: Some("50".to_owned()),
                },
                Changed {
                    name: "VOS".to_owned(),
                    kept: Some("0".to_owned()),
                    library: None,
                },
            ]
        );
        assert!(!circuit_changed(KEPT, library));
        let rewired = KEPT.replace("E1 OUT 0 IN 0", "E1 OUT 0 0 IN");
        assert!(circuit_changed(KEPT, &rewired));
        assert!(changed_parameters(KEPT, &rewired, true).is_empty());
        // A comment above the header or in it is no part of the circuit, and
        // hides none of the parameters.
        let noted = KEPT.replacen(
            ".subckt AMP IN OUT\n",
            "* An amplifier.\n.subckt AMP IN OUT\n* Gain.\n",
            1,
        );
        assert!(!circuit_changed(KEPT, &noted));
        assert!(changed_parameters(KEPT, &noted, true).is_empty());
    }

    #[test]
    fn the_sheet_lists_what_a_newer_device_changed() {
        let library = "* An n-channel MOSFET.\n.model Q1 VDMOS(VTO=2.4\n+ KP=0.2 RG=10)\n";
        let kept = library.replace("VTO=2.4", "VTO=2");
        assert_eq!(
            changed_parameters(&kept, library, false),
            [Changed {
                name: "VTO".to_owned(),
                kept: Some("2".to_owned()),
                library: Some("2.4".to_owned()),
            }]
        );
    }

    /// A newer part with other pins is never rebound in place: the sheet
    /// names the pins each side lacks and says to place the new part.
    #[test]
    fn the_sheet_names_the_pins_a_newer_part_changed() {
        let kept = |names: &[&str]| Kept {
            text: KEPT,
            version: "0.0.9",
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };
        assert_eq!(rewiring("Amplifier", &[kept(&["X1"])], KEPT, "0.1.0"), None);
        let enabled = KEPT.replacen("IN OUT", "IN EN OUT", 1);
        assert_eq!(
            rewiring("Amplifier", &[kept(&["X1", "X2"])], &enabled, "0.1.0").as_deref(),
            Some(
                "The Amplifier in RSpice 0.1.0 has a pin named EN that X1 and X2 do not have. \
                 To use the new Amplifier, replace X1 and X2 with it and wire its EN pin."
            )
        );
        let bare = KEPT.replacen("IN OUT", "OUT", 1);
        assert_eq!(
            rewiring("Amplifier", &[kept(&["X3"])], &bare, "0.1.0").as_deref(),
            Some(
                "X3 has a pin named IN that the Amplifier in RSpice 0.1.0 does not have. \
                 To use the new Amplifier, replace X3 with it and wire its pins."
            )
        );
        let both = KEPT.replacen("IN OUT", "INP INN OUT", 1);
        assert_eq!(
            rewiring("Amplifier", &[kept(&["X1"])], &both, "0.1.0").as_deref(),
            Some(
                "The Amplifier in RSpice 0.1.0 has pins named INP and INN that X1 does not \
                 have. X1 has a pin named IN that the Amplifier in RSpice 0.1.0 does not have. \
                 To use the new Amplifier, replace X1 with it and wire its INP and INN pins."
            )
        );
    }
}
