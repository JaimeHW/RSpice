//! The workspace's dialogs: adding model files, removing one, and starting
//! a new model.

use std::path::{Path, PathBuf};

use egui::{Context, RichText, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState};
use crate::ui::widgets::{Button, Dialog, DialogChoice, DialogSize, Problem};
use crate::workbench::design_system::{property_row_choice, property_row_input};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::catalog::{Catalog, SourceKey};

/// How the project keeps the files it adds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keep {
    /// A copy in the project folder, so the project opens the same anywhere.
    #[default]
    Copy,
    /// The files where they are, so a change there reaches the next run.
    Link,
}

/// A file chosen to add, as a first reading of it finds it.
#[derive(Debug, Clone)]
pub struct ChosenFile {
    pub path: PathBuf,
    pub parts: usize,
    /// The `.lib` sections it holds; one of them is read.
    pub sections: Vec<String>,
    pub section: Option<String>,
    /// Its part names a file read before it defines already.
    pub clashes: Vec<String>,
    pub problem: Option<String>,
}

/// What the Add model files dialog keeps while it is up.
#[derive(Debug, Clone, Default)]
pub struct AddFiles {
    pub chosen: Vec<ChosenFile>,
    pub keep: Keep,
    pub table: TableState,
}

impl AddFiles {
    /// Take `paths` into the list, each read once for what it holds.
    pub fn choose(&mut self, paths: &[PathBuf], catalog: &Catalog) {
        for path in paths {
            if self.chosen.iter().any(|chosen| &chosen.path == path) {
                continue;
            }
            self.chosen.push(scan(path, catalog));
        }
    }
}

/// What the New model dialog keeps while it is up.
#[derive(Debug, Clone)]
pub struct NewModel {
    pub name: String,
    pub spice_type: String,
}

impl Default for NewModel {
    fn default() -> Self {
        Self {
            name: String::new(),
            spice_type: "D".to_owned(),
        }
    }
}

/// The device types a new model can be, by their card type.
const NEW_TYPES: [(&str, &str); 10] = [
    ("D", "Diode"),
    ("NPN", "NPN bipolar transistor"),
    ("PNP", "PNP bipolar transistor"),
    ("NMOS", "N-channel MOSFET"),
    ("PMOS", "P-channel MOSFET"),
    ("VDMOS", "Power MOSFET"),
    ("NJF", "N-channel JFET"),
    ("PJF", "P-channel JFET"),
    ("SW", "Voltage-controlled switch"),
    ("R", "Resistor"),
];

/// Read `path` far enough to say what it holds: its parts, its sections and
/// the section a run would read.
fn scan(path: &Path, catalog: &Catalog) -> ChosenFile {
    let mut chosen = ChosenFile {
        path: path.to_owned(),
        parts: 0,
        sections: Vec::new(),
        section: None,
        clashes: Vec::new(),
        problem: None,
    };
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let added = catalog.sources.iter().find(|source| {
        source.path.as_ref().is_some_and(|known| {
            known.canonicalize().unwrap_or_else(|_| known.clone()) == canonical
        })
    });
    if let Some(source) = added {
        chosen.problem = Some(format!("The project reads it already, as {}.", source.name));
        return chosen;
    }
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            chosen.problem = Some(format!("It cannot be read: {error}."));
            return chosen;
        }
    };
    let held = super::catalog::held_by_section(&text);
    chosen.sections = held
        .iter()
        .filter_map(|held| held.section.clone())
        .collect();
    chosen.section = chosen
        .sections
        .iter()
        .find(|section| {
            ["typical", "tt", "typ", "nom"].contains(&section.to_ascii_lowercase().as_str())
        })
        .or_else(|| chosen.sections.first())
        .cloned();
    let names = super::catalog::parts_written(&held);
    chosen.parts = names.len();
    chosen.clashes = names
        .into_iter()
        .filter(|name| {
            catalog.parts.iter().any(|part| {
                part.source != SourceKey::RSpiceLibrary && part.name.eq_ignore_ascii_case(name)
            })
        })
        .collect();
    // A file of `.param` settings, as a foundry's kit has beside its
    // models, holds no part and is still read.
    if chosen.parts == 0
        && !text
            .lines()
            .any(|line| line.trim_start().to_ascii_lowercase().starts_with(".param"))
    {
        chosen.problem = Some("It holds no .model card, no .subckt and no .param.".to_owned());
    }
    chosen
}

pub(super) fn show_dialogs(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    add_files(ctx, cx, catalog);
    remove_file(ctx, cx, catalog);
    new_model(ctx, cx);
}

fn words(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new(text)
            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
            .color(t.color.text_dim),
    );
}

fn add_files(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(adding) = cx.state.workspace.adding.as_mut() else {
        return;
    };
    let count = adding
        .chosen
        .iter()
        .filter(|chosen| chosen.problem.is_none())
        .count();
    let primary = match count {
        0 | 1 => "Add file".to_owned(),
        count => format!("Add {count} files"),
    };
    let mut choose = false;
    let choice = Dialog::new("Add model files", primary)
        .size(DialogSize::Transaction)
        .primary_enabled(count > 0)
        .secondary("Cancel")
        .show(ctx, |ui| {
            words(
                ui,
                "Their parts can then be placed in the design. A run reads these files after the \
                 project's own models and the files already added, and before the RSpice library.",
            );
            ui.add_space(10.0);
            if adding.chosen.is_empty() {
                choose = Button::new("Choose files\u{2026}")
                    .accent()
                    .show(ui)
                    .clicked();
                return;
            }
            let columns = [
                Column::name("File", 150.0),
                Column::number("Parts", 48.0),
                Column::name("Section read", 90.0),
                Column::reading("Folder", 160.0),
            ];
            let rows = &adding.chosen;
            let folders = rows
                .iter()
                .map(|chosen| {
                    chosen.path.parent().map_or_else(String::new, |folder| {
                        crate::ui::panels::elide_path_front(
                            ui,
                            &super::detail::shown_path(folder),
                            &theme::sans(tokens::FS_2, FontWeight::Regular),
                            240.0,
                        )
                    })
                })
                .collect::<Vec<_>>();
            DataTable::new("workbench.models.add.files", &columns, rows.len())
                .state(&mut adding.table)
                .standard_rows()
                .max_height(180.0)
                .show(ui, |index| {
                    let Some(chosen) = rows.get(index) else {
                        return Vec::new();
                    };
                    let name = chosen
                        .path
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    let folder = folders.get(index).cloned().unwrap_or_default();
                    let Some(problem) = &chosen.problem else {
                        return vec![
                            Cell::text(name),
                            Cell::number(chosen.parts.to_string()),
                            chosen
                                .section
                                .as_ref()
                                .map_or_else(Cell::absent, Cell::code),
                            Cell::faint(folder),
                        ];
                    };
                    vec![
                        Cell::text(name).marked(Problem::Warning).dimmed(),
                        Cell::empty(),
                        Cell::empty(),
                        Cell::faint(problem.clone()),
                    ]
                });
            ui.add_space(6.0);
            choose = Button::new("Choose more files\u{2026}").show(ui).clicked();
            ui.add_space(14.0);
            let t = Tokens::get(ui.ctx());
            ui.label(
                RichText::new("How the project keeps them")
                    .font(theme::sans(tokens::FS_2, FontWeight::SemiBold))
                    .color(t.color.text),
            );
            ui.add_space(4.0);
            for (keep, label, why) in [
                (
                    Keep::Copy,
                    "Copy into the project folder",
                    "The project carries its own copy and opens the same on any machine.",
                ),
                (
                    Keep::Link,
                    "Link to where they are",
                    "The project reads them from their folder, so a newer file there reaches \
                     the next run.",
                ),
            ] {
                if ui.radio(adding.keep == keep, label).clicked() {
                    adding.keep = keep;
                }
                ui.indent(label, |ui| words(ui, why));
                ui.add_space(4.0);
            }
            let clashes = adding
                .chosen
                .iter()
                .flat_map(|chosen| chosen.clashes.iter().cloned())
                .collect::<Vec<_>>();
            if !clashes.is_empty() {
                ui.add_space(8.0);
                let shown = match clashes.len() {
                    1 => format!("{} is", clashes[0]),
                    2 => format!("{} and {} are", clashes[0], clashes[1]),
                    count => format!(
                        "{}, {} and {} others are",
                        clashes[0],
                        clashes[1],
                        count - 2
                    ),
                };
                words(
                    ui,
                    &format!(
                        "{shown} already defined in a file read earlier. Those copies keep \
                         running; the new ones are listed but not used."
                    ),
                );
            }
        });
    if choose {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(paths) = crate::io::native_window::FileDialog::new()
            .add_filter(
                "SPICE model source",
                crate::state::model_library::MODEL_SOURCE_EXTENSIONS,
            )
            .add_filter("All files", &["*"])
            .pick_files()
        {
            adding.choose(&paths, catalog);
        }
    }
    match choice {
        DialogChoice::Primary => {
            let paths = adding
                .chosen
                .iter()
                .filter(|chosen| chosen.problem.is_none())
                .map(|chosen| chosen.path.clone())
                .collect::<Vec<_>>();
            cx.state.workspace.adding = None;
            #[cfg(not(target_arch = "wasm32"))]
            for path in paths {
                ModelsFeature::start_native_model_source_parse(cx, ctx, path);
            }
        }
        DialogChoice::None => {}
        _ => cx.state.workspace.adding = None,
    }
}

fn remove_file(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(library) = cx.state.workspace.removing.clone() else {
        return;
    };
    let key = SourceKey::File(library.clone());
    let Some(source) = catalog.source(&key) else {
        cx.state.workspace.removing = None;
        return;
    };
    let users = catalog
        .parts
        .iter()
        .filter(|part| part.source == key && part.runs)
        .flat_map(|part| part.used_by.iter().map(move |user| (user.clone(), part)))
        .collect::<Vec<_>>();
    let falls_back = |name: &str| {
        catalog
            .parts
            .iter()
            .find(|other| other.source != key && other.name.eq_ignore_ascii_case(name))
            .map(|other| other.source_name.clone())
    };
    let title = format!("Remove {}?", source.name);
    let choice = Dialog::new(title, "Remove")
        .size(DialogSize::Confirmation)
        .destructive()
        .secondary("Cancel")
        .show(ctx, |ui| {
            if users.is_empty() {
                words(
                    ui,
                    &format!(
                        "No part of this design uses a model from it. Its {} parts leave the \
                         list.",
                        source.parts
                    ),
                );
            } else {
                let mut without = Vec::new();
                let mut moved = Vec::new();
                for (user, part) in &users {
                    match falls_back(&part.name) {
                        Some(other) => {
                            moved.push(format!("{user} ({}) runs the copy in {other}", part.name))
                        }
                        None => without.push(format!("{user} ({})", part.name)),
                    }
                }
                let count = users.len();
                words(
                    ui,
                    &format!(
                        "{} of this design use{} a model from it.",
                        if count == 1 {
                            "1 part".to_owned()
                        } else {
                            format!("{count} parts")
                        },
                        if count == 1 { "s" } else { "" }
                    ),
                );
                ui.add_space(6.0);
                if !without.is_empty() {
                    words(
                        ui,
                        &format!(
                            "{} will have no model, and the design will not run until {} one.",
                            without.join(", "),
                            if without.len() == 1 {
                                "it gets"
                            } else {
                                "they get"
                            }
                        ),
                    );
                }
                for line in moved {
                    words(ui, &format!("{line} instead."));
                }
            }
            ui.add_space(6.0);
            words(
                ui,
                "The file itself stays where it is; only the project stops reading it.",
            );
        });
    match choice {
        DialogChoice::Primary => {
            cx.model.model_library_manager.remove_library(&library);
            cx.state.workspace.removing = None;
            cx.state.workspace.scope = SourceKey::All;
            cx.state.workspace.selected = None;
        }
        DialogChoice::None => {}
        _ => cx.state.workspace.removing = None,
    }
}

fn new_model(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>) {
    let Some(creating) = cx.state.workspace.creating.as_mut() else {
        return;
    };
    let name = creating.name.trim().to_owned();
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    let choice = Dialog::new("New model", "Create")
        .size(DialogSize::Confirmation)
        .primary_enabled(valid)
        .secondary("Cancel")
        .show(ctx, |ui| {
            words(
                ui,
                "It starts with every parameter at the engine's default, and is written into the \
                 project's own models, which a run reads first.",
            );
            ui.add_space(10.0);
            property_row_input(ui, "Name", &mut creating.name, !valid && !name.is_empty());
            let shown = NEW_TYPES
                .iter()
                .find(|(kind, _)| *kind == creating.spice_type)
                .map_or("", |(_, label)| label);
            if let Some(kind) =
                property_row_choice(ui, "Type", "workbench.models.new.type", shown, true, || {
                    NEW_TYPES
                        .iter()
                        .map(|(kind, label)| ((*kind).to_owned(), (*label).to_owned()))
                        .collect()
                })
            {
                creating.spice_type = kind;
            }
        });
    match choice {
        DialogChoice::Primary => {
            let spice_type = creating.spice_type.clone();
            cx.state.workspace.creating = None;
            super::editor::open_new_card(&mut cx.state.workspace, &name, &spice_type);
        }
        DialogChoice::None => {}
        _ => cx.state.workspace.creating = None,
    }
}
