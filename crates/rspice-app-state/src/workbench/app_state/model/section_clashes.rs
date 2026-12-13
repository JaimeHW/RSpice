//! Two sections of one model file that a run reads together and that both
//! define a card, each with its own text. The run refuses them and the
//! file's row says so, both from here. They are read again only when the
//! catalogue or the test moves: a foundry's file defines thousands of cards,
//! and its row is drawn on every frame.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_simulation_contract::run_set::{RunMode, resolve_space};

use super::Model;

/// Two sections a run of the open test reads together of one model file, and
/// the cards both define, each with its own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionClash {
    /// The model library the file was read into.
    pub library: String,
    /// The two sections, in the order the run reads them.
    pub sections: [String; 2],
    /// The cards both define, in the order the file declares them: one at
    /// least.
    pub cards: Vec<String>,
    /// The run set's row that reads the two together; `None` where the test
    /// itself chooses both.
    pub run_set_row: Option<String>,
}

impl SectionClash {
    /// What the two define: "nch", "nch and 1 more card".
    fn counted_cards(&self) -> String {
        let first = self.cards.first().map_or("", String::as_str);
        match self.cards.len().saturating_sub(1) {
            0 => first.to_owned(),
            1 => format!("{first} and 1 more card"),
            more => format!("{first} and {more} more cards"),
        }
    }

    /// The clash in a few words, for the file's own row: "TT and SS both
    /// define nch".
    #[must_use]
    pub fn label(&self) -> String {
        let [first, second] = &self.sections;
        format!("{first} and {second} both define {}", self.counted_cards())
    }

    /// What is wrong and what to do, with the file named `file`.
    #[must_use]
    pub fn sentence(&self, file: &str) -> String {
        let [first, second] = &self.sections;
        format!(
            "{first} and {second} in {file} both define {}. Choose one of them.",
            self.counted_cards()
        )
    }
}

/// The stamps of the catalogue and the test, and the clashes read from them.
type ReadClashes = ([u64; 2], Arc<[SectionClash]>);

/// The clashes last read, and the stamps of the catalogue and the test they
/// were read from. Runtime only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct SectionClashesMemo(RefCell<Option<ReadClashes>>);

impl Clone for SectionClashesMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// Each two sections of a model file that a run of the open test reads
    /// together and that define one card, each with its own text: two the
    /// test chooses, or two one point of its run set reads. Each pair is
    /// listed once, however many points read it, and two sections that give
    /// a card the same text, as a file both include does, define it once.
    #[must_use]
    pub fn section_clashes(&self) -> Arc<[SectionClash]> {
        let key = [
            self.model_library_manager.content_stamp(),
            self.sim_setup.setup.content_stamp(),
        ];
        if let Some((read, clashes)) = &*self.section_clashes_memo.0.borrow()
            && *read == key
        {
            return Arc::clone(clashes);
        }
        let clashes: Arc<[SectionClash]> = self.read_section_clashes().into();
        *self.section_clashes_memo.0.borrow_mut() = Some((key, Arc::clone(&clashes)));
        clashes
    }

    fn read_section_clashes(&self) -> Vec<SectionClash> {
        let choices = &self.sim_setup.model_file_choices;
        let run_set = &self.sim_setup.run_set;
        // An optimization runs each candidate at the nominal point alone.
        let points = if run_set.mode == RunMode::Optimization {
            Vec::new()
        } else {
            resolve_space(run_set).unwrap_or_default()
        };
        let mut clashes = Vec::new();
        for library in self.model_library_manager.lookup_order() {
            if !rspice_model_library::reads_model_file(choices, &library.name) {
                continue;
            }
            // What each point that names the file reads of it, then what the
            // test chooses of it, which every other point reads.
            let mut reads: Vec<(Vec<String>, Option<String>)> = Vec::new();
            let mut every_point_names_it = !points.is_empty();
            for point in &points {
                let mut named = false;
                for (dimension, value) in &point.coordinates {
                    if dimension
                        .target
                        .model_file()
                        .is_some_and(|file| file.eq_ignore_ascii_case(&library.name))
                    {
                        named = true;
                        reads.push((value.sections.clone(), Some(dimension.id.clone())));
                    }
                }
                every_point_names_it &= named;
            }
            if !every_point_names_it {
                let chosen = rspice_model_library::corners_read(library, choices)
                    .into_iter()
                    .flatten()
                    .collect();
                reads.insert(0, (chosen, None));
            }
            // Every pair is judged once, however many points read it.
            let mut judged: Vec<[String; 2]> = Vec::new();
            for (sections, run_set_row) in reads {
                for (index, first) in sections.iter().enumerate() {
                    for second in &sections[index + 1..] {
                        let pair = [first.to_ascii_lowercase(), second.to_ascii_lowercase()];
                        if judged.contains(&pair) {
                            continue;
                        }
                        judged.push(pair);
                        let cards = library.defined_differently(first, second);
                        if !cards.is_empty() {
                            clashes.push(SectionClash {
                                library: library.name.clone(),
                                sections: [first.clone(), second.clone()],
                                cards,
                                run_set_row: run_set_row.clone(),
                            });
                        }
                    }
                }
            }
        }
        clashes
    }
}
