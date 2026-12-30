//! Choose model…: the parts table, narrowed to the models a component can
//! take, with the Models page's search. A pick binds the model to the part,
//! or to every selected part at once.
//!
//! The rows are the parts index's, so a search lists here what it lists on
//! the Models page and on the Design shelf, in the same order, less what the
//! component cannot take. A library folder's part is bound once its file is
//! in the project, which whoever opened the dialog copies there. A family of
//! size bins is one row, bound by the family's name, as a Spectre or HSPICE
//! deck binds a foundry device: the simulator chooses the bin from the
//! instance's L and W.

use std::sync::Arc;

use egui::{Context, Ui, vec2};

use rspice_app_state::workbench::app_state::parts_index::{Catalog, PartQuery, PartRow, SourceKey};

use crate::state::model_library::ModelLibraryManager;
use crate::state::{ComponentType, FunctionalPartDescriptor};
use crate::ui::widgets::table::TableState;
use crate::ui::widgets::{
    Button, Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize, PageBar,
    PageBarFilter,
};
use crate::workbench::app::parts_table::{PartsList, PartsTable};
use crate::workbench::design_system::{WorkbenchIcon, empty_state_with_actions};

const TABLE_ID: &str = "workbench.choose_model.parts";

/// The body's height, whatever the filter leaves, so typing never shrinks
/// the dialog under the reader.
const BODY_HEIGHT: f32 = 420.0;

/// One session of Choose model…: what it chooses for, the filter and the
/// pick.
#[derive(Debug, Clone, Default)]
pub struct ChooseModelState {
    /// Whether the dialog is open.
    pub open: bool,
    target: Option<Target>,
    filter: String,
    table: TableState,
    /// The picked part, by its key in the parts index.
    pick: Option<String>,
    /// Whether the pick has been taken from the model in use yet.
    seeded: bool,
    /// The part last chosen and refused, by its key, and why: said in the
    /// footer while it is still the pick.
    refused: Option<(String, String)>,
    /// The models last listed.
    listed: Option<Listed>,
}

/// The models the target can take, as last listed.
#[derive(Debug, Clone)]
struct Listed {
    /// Whether the target can take any, whatever the filter.
    any: bool,
    filter: String,
    /// Those the filter finds.
    list: Arc<PartsList>,
}

/// What a model is being chosen for.
#[derive(Debug, Clone)]
struct Target {
    /// `D1`, or `3 zener diodes` for a selection.
    named: String,
    /// The kinds the parts are of: a model fits when it fits every one.
    kinds: Vec<ComponentType>,
    /// The functional part they are placements of, whose devices fit them.
    functional: Option<&'static FunctionalPartDescriptor>,
    /// The model the parts name now, where they agree, with the file it
    /// was bound from where it was bound from one.
    current: Option<(String, Option<String>)>,
    /// The parts' drawn sizes, where they were given.
    sizes: Vec<PartSize>,
}

/// One part's drawn size, in metres, which selects the bin of a binned
/// family. A size that cannot be read as a number, such as an expression of
/// design variables, is `None` and selects no bin.
#[derive(Debug, Clone, PartialEq)]
pub struct PartSize {
    /// The part, by its name.
    pub part: String,
    pub length: Option<f64>,
    pub width: Option<f64>,
}

impl ChooseModelState {
    /// Open Choose model… for parts of `kind` that `named` names, which now
    /// name `model` from `library`.
    pub fn open_for(
        &mut self,
        named: &str,
        kind: ComponentType,
        model: Option<String>,
        library: Option<String>,
    ) {
        *self = Self {
            open: true,
            target: Some(Target {
                named: named.to_owned(),
                kinds: vec![kind],
                functional: None,
                current: model.map(|model| (model, library)),
                sizes: Vec::new(),
            }),
            ..Self::default()
        };
    }

    /// Say that the parts are of `kinds`, which one model can fit: only the
    /// models that fit every one are listed.
    pub fn of_kinds(&mut self, mut kinds: Vec<ComponentType>) {
        kinds.sort_unstable_by_key(|kind| *kind as usize);
        kinds.dedup();
        if let Some(target) = &mut self.target {
            target.kinds = kinds;
        }
    }

    /// Say that the parts are all placements of `part`: the devices that run
    /// on it are listed.
    pub fn of_functional_part(&mut self, part: Option<&'static FunctionalPartDescriptor>) {
        if let Some(target) = &mut self.target {
            let named = |part: Option<&FunctionalPartDescriptor>| part.map(|part| part.stable_id);
            if named(target.functional) != named(part) {
                target.functional = part;
                (self.listed, self.seeded) = (None, false);
            }
        }
    }

    /// Give the drawn sizes of the parts it was opened for, so the footer
    /// can say when the picked family has no size bin for one of them.
    pub fn sized(&mut self, sizes: Vec<PartSize>) {
        if let Some(target) = &mut self.target {
            target.sizes = sizes;
        }
    }

    /// Close the dialog.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Open again on the model just chosen, refused for `reason`: the
    /// footer says why, in the error's tone, until another model is picked.
    pub fn refuse(&mut self, reason: String) {
        self.open = true;
        self.refused = self.pick.clone().map(|key| (key, reason));
    }
}

/// What Choose model… decided this frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ChooseModelResult {
    /// Still open, or closed without a decision.
    #[default]
    None,
    /// Dismissed without binding anything.
    Cancelled,
    /// Bind this model, from this library.
    Chosen { library: String, model: String },
    /// Copy the file of this library folder's part, by its key in the parts
    /// index, into the project, and bind the project's copy of the part.
    ChosenInFolder { key: String },
    /// The reader asked to add a model file: the dialog has closed.
    AddModelFile,
}

impl Target {
    /// Whether every one of the parts can take `part` as its model.
    fn takes(&self, part: &PartRow, manager: &ModelLibraryManager) -> bool {
        match self.functional {
            Some(functional) => part.runs_on(functional, manager),
            None => self.kinds.iter().all(|kind| part.fits(*kind, manager)),
        }
    }
}

/// Whether `part` is the copy the target names now.
fn is_current(target: &Target, part: &PartRow) -> bool {
    target.current.as_ref().is_some_and(|(name, library)| {
        part.in_folder.is_none()
            && part.name.eq_ignore_ascii_case(name)
            && match library {
                Some(library) => part.library.as_deref() == Some(library.as_str()),
                None => part.runs,
            }
    })
}

/// The parts the target can take that the filter finds, and whether it can take any at all: worked out again only when the filter or
/// the index changes.
fn fitting(
    listed: &mut Option<Listed>,
    index: &Arc<Catalog>,
    manager: &ModelLibraryManager,
    target: &Target,
    filter: &str,
) -> (Arc<PartsList>, bool) {
    let held = listed.as_ref().filter(|held| held.list.is_of(index));
    if let Some(held) = held
        && held.filter == filter
    {
        return (Arc::clone(&held.list), held.any);
    }
    let fits = |part: &PartRow| target.takes(part, manager);
    let query = PartQuery::new(filter);
    let list = Arc::new(PartsList::new(index, &SourceKey::All, &query, None, fits).rated_by_type());
    let any = match held {
        Some(held) => held.any,
        None => !list.is_empty() || index.in_scope(&SourceKey::All).any(|(_, part)| fits(part)),
    };
    *listed = Some(Listed {
        any,
        filter: filter.to_owned(),
        list: Arc::clone(&list),
    });
    (list, any)
}

/// Draw Choose model… while it is open, over the parts `index` lists.
pub fn render_choose_model(
    ctx: &Context,
    state: &mut ChooseModelState,
    index: &Arc<Catalog>,
    manager: &ModelLibraryManager,
) -> ChooseModelResult {
    if !state.open {
        return ChooseModelResult::None;
    }
    let Some(target) = state.target.clone() else {
        state.close();
        return ChooseModelResult::Cancelled;
    };
    let (shown, any) = fitting(&mut state.listed, index, manager, &target, &state.filter);
    if !state.seeded {
        state.seeded = true;
        state.pick = (0..shown.len())
            .filter_map(|row| shown.get(row))
            .find(|part| is_current(&target, part))
            .map(|part| part.key.clone());
    }
    let picked = state.pick.as_deref().and_then(|key| index.part(key));
    let refused = state
        .refused
        .as_ref()
        .filter(|(key, _)| state.pick.as_ref() == Some(key))
        .map(|(_, reason)| reason.clone());
    let (hint, tone, can_choose) = match refused {
        Some(reason) => (reason, DialogHintTone::Error, false),
        None => footer(&target, picked, any, index, manager),
    };
    let mut dialog = Dialog::new(format!("Choose a model for {}", target.named), "Choose")
        .description(
            "Choose the model the part runs with from the project's model files and the RSpice \
             library",
        )
        .size(DialogSize::StimulusLink)
        .flush_body()
        .manual_body_scroll()
        .hint(hint)
        .hint_tone(tone)
        .ghost("Cancel")
        .primary_enabled(can_choose)
        .initial_focus(DialogInitialFocus::BodyControl);
    if !any {
        dialog = dialog.primary_enabled(false);
    }
    let mut filter = std::mem::take(&mut state.filter);
    let mut table = std::mem::take(&mut state.table);
    let mut pick = state.pick.take();
    let mut activated = false;
    let mut add = false;
    let mut clear = false;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        let width = ui.available_width();
        ui.allocate_ui(vec2(width, BODY_HEIGHT), |ui| {
            ui.set_min_size(vec2(width, BODY_HEIGHT));
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let count = match shown.len() {
                1 => "1 model".to_owned(),
                count => format!("{count} models"),
            };
            // The bar of the Models page's parts, which this table is.
            let viewport = ui.ctx().content_rect().size();
            PageBar::new()
                .height(crate::workbench::layout::document_bar_height(
                    viewport.x, viewport.y,
                ))
                .count(count)
                .filter(
                    PageBarFilter::new(TABLE_ID, "Filter models").hint("Filter models\u{2026}"),
                    &mut filter,
                )
                .show(ui, |_| {});
            if shown.is_empty() {
                let files = index.has_files();
                empty(ui, &target, (any, files), &filter, &mut add, &mut clear);
                return;
            }
            let response = PartsTable {
                id: TABLE_ID,
                shown: &shown,
                unsaved: None,
                selected: pick.as_deref(),
            }
            .show(ui, &mut table, width);
            if response.selection_changed || response.clicked.is_some() {
                pick = table
                    .selected_row()
                    .and_then(|row| shown.get(row))
                    .map(|part| part.key.clone());
            }
            if let Some(row) = response.activate
                && let Some(part) = shown.get(row)
            {
                pick = Some(part.key.clone());
                activated = true;
            }
        });
        None
    });
    if clear {
        filter.clear();
    }
    state.filter = filter;
    state.table = table;
    state.pick = pick;
    if add {
        state.close();
        return ChooseModelResult::AddModelFile;
    }
    let commit = choice == DialogChoice::Primary || activated;
    match choice {
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            state.close();
            ChooseModelResult::Cancelled
        }
        _ if commit => {
            let chosen = state
                .pick
                .as_deref()
                .and_then(|key| index.part(key))
                .filter(|part| target.takes(part, manager) && !is_current(&target, part));
            state.close();
            match chosen {
                Some(part) if part.in_folder.is_some() => ChooseModelResult::ChosenInFolder {
                    key: part.key.clone(),
                },
                Some(part) => ChooseModelResult::Chosen {
                    library: part.library.clone().unwrap_or_default(),
                    model: part.name.clone(),
                },
                None => ChooseModelResult::Cancelled,
            }
        }
        _ => ChooseModelResult::None,
    }
}

/// The footer's sentence: what Choose would do, or why there is nothing to
/// choose; how it is marked; and whether Choose is live.
fn footer(
    target: &Target,
    picked: Option<&PartRow>,
    any: bool,
    index: &Catalog,
    manager: &ModelLibraryManager,
) -> (String, DialogHintTone, bool) {
    let named = &target.named;
    let Some(part) = picked else {
        // With nothing listed, the table's place says why and how to go on.
        let hint = if any {
            format!("Pick the model for {named}.")
        } else {
            String::new()
        };
        return (hint, DialogHintTone::Neutral, false);
    };
    let name = &part.name;
    if is_current(target, part) {
        return (
            if target.sizes.len() > 1 {
                format!("{named} already use {name}.")
            } else {
                format!("{named} already uses {name}.")
            },
            DialogHintTone::Neutral,
            false,
        );
    }
    let from = match part.source {
        SourceKey::RSpiceLibrary => format!("the {}", part.source_name),
        _ => part.source_name.clone(),
    };
    let hint = match &target.current {
        Some((current, _)) => format!("Replaces {current} with {name} from {from} on {named}."),
        None => format!("Gives {named} the model {name} from {from}."),
    };
    let hint = match &part.in_folder {
        Some(file) => format!(
            "{hint} Choosing it copies {from} into the project from the library folder {}.",
            index.folder_named(&file.folder)
        ),
        None => hint,
    };
    // Choose names the copy's file on the part, and a run reads the copy a
    // part names when the test reads it, so it is the one every part that
    // uses the name runs. Where the test does not read it, a run reads the
    // first copy it does read, or none.
    let mut warnings = Vec::new();
    if let (false, Some(section)) = (part.read, part.section.as_deref()) {
        let read_elsewhere = index.parts.iter().find(|other| {
            other.key != part.key
                && other.library.is_some()
                && other.read
                && other.name.eq_ignore_ascii_case(name)
        });
        warnings.push(match read_elsewhere {
            Some(other) => format!(
                "The test does not read section {section}, which holds it, so a run reads the \
                 copy in {} until that section is chosen on Simulate.",
                other.source_name
            ),
            None => format!(
                "The test does not read section {section}, which holds it, so a run will not \
                 find it until that section is chosen on Simulate."
            ),
        });
    } else if !part.runs || (part.in_folder.is_some() && index.part_read(name).is_some()) {
        warnings.push(format!(
            "A file read earlier also defines {name}, but a run reads the copy a part names, so \
             every part that uses {name} will run this copy."
        ));
    }
    // The binding is right whatever the size; it is the size that has to
    // change, so Choose stays live.
    warnings.extend(unbinned(target, part, manager));
    if warnings.is_empty() {
        return (hint, DialogHintTone::Neutral, true);
    }
    warnings.insert(0, hint);
    (warnings.join(" "), DialogHintTone::Warn, true)
}

/// What the footer says when the picked part is a family of size bins and
/// no bin covers a part's drawn size: a run refuses such a part.
fn unbinned(target: &Target, part: &PartRow, manager: &ModelLibraryManager) -> Option<String> {
    let library = part.file(manager)?;
    let family = library.bin_family(&part.name)?;
    let outside = target
        .sizes
        .iter()
        .filter(|size| {
            size.length.is_some()
                && size.width.is_some()
                && family.selected(size.length, size.width).is_none()
        })
        .collect::<Vec<_>>();
    let name = &part.name;
    let size = |size: &PartSize| {
        format!(
            "W={}, L={}",
            crate::quantity::format_engineering_value(size.width.unwrap_or_default()),
            crate::quantity::format_engineering_value(size.length.unwrap_or_default())
        )
    };
    match outside.as_slice() {
        [] => None,
        [one] if target.sizes.len() == 1 => Some(format!(
            "No size bin of {name} covers {}, so a run will refuse {}.",
            size(one),
            one.part
        )),
        [one] => Some(format!(
            "No size bin of {name} covers {}, the size of {}, so a run will refuse it.",
            size(one),
            one.part
        )),
        several => {
            // The footer is a line or two, so of many parts it names the
            // first few and counts the rest.
            let named = if several.len() > 4 {
                3
            } else {
                several.len() - 1
            };
            let last = match &several[named..] {
                [last] => last.part.clone(),
                rest => format!("{} more", rest.len()),
            };
            let parts = several[..named]
                .iter()
                .map(|size| size.part.as_str())
                .collect::<Vec<_>>();
            Some(format!(
                "No size bin of {name} covers the sizes of {} and {last}, so a run will refuse \
                 them.",
                parts.join(", ")
            ))
        }
    }
}

/// The table's place when it has no rows: why, and the way on.
fn empty(
    ui: &mut Ui,
    target: &Target,
    (any, files): (bool, bool),
    filter: &str,
    add: &mut bool,
    clear: &mut bool,
) {
    let typed = filter.trim();
    let device = in_a_sentence(target.functional.map_or_else(
        || rspice_design::schematic::component_palette::primitive_name(target.kinds[0]),
        |part| part.display_name,
    ));
    let article = rspice_design::schematic::component_palette::indefinite_article(&device);
    let (title, words) = if any {
        (
            format!("No model matches \u{201c}{typed}\u{201d}"),
            format!(
                "No model {} can take has that name or description.",
                target.named
            ),
        )
    } else if !files {
        (
            "No model file in this project".to_owned(),
            format!(
                "Add the model file that holds {article} {device} model, and its models are \
                 listed here."
            ),
        )
    } else {
        (
            format!("No model here fits {}", target.named),
            format!(
                "None of the project's model files holds {article} {device} model. Add the file \
                 that holds one, and its models are listed here."
            ),
        )
    };
    empty_state_with_actions(ui, WorkbenchIcon::Search, &title, &words, |ui| {
        if any {
            *clear = Button::new("Clear the filter").show(ui).clicked();
        } else {
            *add = Button::new("Add model file\u{2026}")
                .accent()
                .show(ui)
                .clicked();
        }
    });
}

/// A kind's name as it reads inside a sentence: a word written capitalised,
/// such as Diode or Op-Amp, in lower case, and an initialism, such as NMOS, as
/// it is.
fn in_a_sentence(name: &str) -> String {
    name.split_inclusive([' ', '-'])
        .map(|word| {
            let mut letters = word.chars();
            match (letters.next(), letters.next()) {
                (Some(first), Some(second)) if first.is_uppercase() && second.is_lowercase() => {
                    first.to_lowercase().chain(word.chars().skip(1)).collect()
                }
                _ => word.to_owned(),
            }
        })
        .collect::<String>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::workbench::app_state::model::Model;

    /// The footer for a pick of `fast` from `late` for one diode, with
    /// `early.lib` holding `early` and `late.lib` holding `late`, the test
    /// reading section tt of late.
    fn footer_for(early: &str, late: &str) -> String {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        for (file, text) in [("early.lib", early), ("late.lib", late)] {
            model
                .model_library_manager
                .load_library_bytes(file, text.as_bytes().to_vec(), None)
                .expect("the fixture source parses");
        }
        model
            .sim_setup
            .model_file_choices
            .push(crate::state::model_library::ModelFileChoice {
                file: "late".to_owned(),
                enabled: true,
                sections: vec!["tt".to_owned()],
            });
        let index = model.parts_index();
        let picked = index
            .parts
            .iter()
            .find(|part| part.name == "fast" && part.library.as_deref() == Some("late"))
            .expect("late.lib holds fast");
        let target = Target {
            named: "D1".to_owned(),
            kinds: vec![ComponentType::Diode],
            functional: None,
            current: None,
            sizes: Vec::new(),
        };
        footer(
            &target,
            Some(picked),
            true,
            &index,
            &model.model_library_manager,
        )
        .0
    }

    /// A run reads the copy a part names when the test reads it, so a copy
    /// a file read earlier also defines is the one every part runs; one in
    /// a section the test does not read gives way to a copy the test reads.
    #[test]
    fn the_footer_says_which_copy_a_run_reads() {
        let tt = ".lib tt\n.model spare D(Is=9n)\n.endl tt\n";
        assert_eq!(
            footer_for(
                ".model fast D(Is=1n)\n",
                &format!(".model fast D(Is=2n)\n{tt}")
            ),
            "Gives D1 the model fast from late.lib. A file read earlier also defines fast, but a \
             run reads the copy a part names, so every part that uses fast will run this copy."
        );
        let dio = format!(".lib dio\n.model fast D(Is=2n)\n.endl dio\n{tt}");
        assert_eq!(
            footer_for(".model fast D(Is=1n)\n", &dio),
            "Gives D1 the model fast from late.lib. The test does not read section dio, which \
             holds it, so a run reads the copy in early.lib until that section is chosen on \
             Simulate."
        );
        assert_eq!(
            footer_for(".model other D(Is=1n)\n", &dio),
            "Gives D1 the model fast from late.lib. The test does not read section dio, which \
             holds it, so a run will not find it until that section is chosen on Simulate."
        );
    }
}
