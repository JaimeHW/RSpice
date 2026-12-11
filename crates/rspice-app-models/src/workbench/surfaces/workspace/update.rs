//! Update…: what the RSpice library now writes for a functional part that
//! the design keeps older text of, parameter by parameter, and giving the
//! design the newer text. Nothing changes until Update is pressed, and Undo
//! takes it back.

use egui::{Context, Margin, RichText, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, band_header};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::card;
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
/// the library writes them, then those only the kept text writes.
fn changed_parameters(kept: &str, library: &str) -> Vec<Changed> {
    let kept = card::read_card(kept, true).written;
    let library = card::read_card(library, true).written;
    let find = |written: &[card::Written], name: &str| {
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
    match (card::read_number(left), card::read_number(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left.eq_ignore_ascii_case(right),
    }
}

/// Whether the circuit inside the part differs: the lines after its first
/// line and the `+` lines that continue it, comments and blank lines aside.
fn circuit_changed(kept: &str, library: &str) -> bool {
    fn circuit(text: &str) -> Vec<String> {
        let mut header = true;
        text.lines()
            .enumerate()
            .filter(|(line, source)| {
                header &= *line == 0 || source.trim_start().starts_with('+');
                !header
            })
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
/// keeps, in the order the first of each is listed.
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
    groups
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

/// The Update sheet, while a part is waiting on it.
pub(super) fn show(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(key) = cx.state.workspace.updating.clone() else {
        return;
    };
    let Some((part, library)) = catalog
        .part(&key)
        .filter(|part| !part.older.is_empty())
        .and_then(|part| Some((part, part.text.as_deref()?)))
    else {
        cx.state.workspace.updating = None;
        return;
    };
    let groups = kept_texts(part);
    let names = older_names(part);
    let version = rspice_core::library::LIBRARY_VERSION;
    let description = format!(
        "{}. Update gives {} the text RSpice {version} writes; Undo takes it back.",
        keeping(part),
        if names.len() == 1 { "it" } else { "them" },
    );
    let several = groups.len() > 1;
    let choice = Dialog::new(format!("Update {}?", part.name), "Update")
        .description(description.clone())
        .size(DialogSize::Confirmation)
        .flush_body()
        .secondary("Cancel")
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            words(ui, &description);
            for (index, group) in groups.iter().enumerate() {
                let changed = changed_parameters(group.text, library);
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
                let circuit = circuit_changed(group.text, library);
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
        DialogChoice::Primary => {
            match cx.model.update_functional_part(&part.card) {
                Ok(_) => cx.wb.prompt(format!(
                    "{} now {} the {} RSpice {version} writes.",
                    name_list(&names),
                    if names.len() == 1 { "runs" } else { "run" },
                    part.name
                )),
                Err(refusal) => cx
                    .wb
                    .prompt(format!("{} was not updated. {refusal}", part.name)),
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
            changed_parameters(KEPT, library),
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
        assert!(changed_parameters(KEPT, &rewired).is_empty());
    }
}
