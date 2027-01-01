//! What the project's steps hold in memory: each drawing and model file that
//! did not change from one step to the next is held once, and what a record
//! holds is counted as it goes onto its stack.

use std::borrow::Cow;
use std::collections::HashMap;

use rspice_design::schematic::kept::{HeldStep, Weighed};

use super::*;

/// What a record holds of one thing it restores, against the record under it
/// on its stack that restores the same thing.
#[derive(Debug, Clone)]
pub(super) struct HeldPart {
    of: Part,
    whole: usize,
    apart: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Part {
    Drawing(String),
    /// The project's whole set of model files.
    ModelFiles,
    /// What only this record holds.
    Rest,
}

/// Each drawing as a step keeps it, over the one `over` names.
pub(super) fn keep_drawings<'a>(
    drawings: BTreeMap<String, SchematicState>,
    over: impl Fn(&str) -> Option<&'a KeptDrawing>,
) -> BTreeMap<String, KeptDrawing> {
    let kept = drawings.into_iter().map(|(key, drawing)| {
        let snapshot = SchematicSnapshot::capture(drawing.document());
        let kept = KeptDrawing::keep(snapshot, over(&key));
        (key, kept)
    });
    kept.collect()
}

/// The drawings a new step changes: each as it was over what the newest step
/// holds of it, and as it became over that.
pub(super) fn keep_new_drawings(
    history: &ProjectDesignHistory,
    before: BTreeMap<String, SchematicState>,
    after: BTreeMap<String, SchematicState>,
) -> (BTreeMap<String, KeptDrawing>, BTreeMap<String, KeptDrawing>) {
    let before = keep_drawings(before, |key| history.kept_drawing(key));
    let after = keep_drawings(after, |key| before.get(key));
    (before, after)
}

pub(super) fn keep_model_files(
    files: Vec<ModelLibrary>,
    over: Option<&Kept<ModelLibrary>>,
) -> Kept<ModelLibrary> {
    Kept::keep(files, over, |file| file.name.clone(), held_bytes)
}

/// About what a drawing holds in memory with the steps of its own.
pub(super) fn editor_bytes(drawing: &SchematicState) -> usize {
    held_bytes(drawing.document()) + drawing.history().bytes()
}

/// Add what the records of one stack hold to `held`.
pub(super) fn count_steps(stack: &[ProjectDesignRecord], held: &mut HeldSteps) {
    let mut chains = HashMap::<&Part, Vec<HeldStep>>::new();
    for record in stack {
        for part in &record.held {
            chains.entry(&part.of).or_default().push(HeldStep {
                sequence: record.header.sequence(),
                whole: part.whole,
                apart: part.apart,
            });
        }
    }
    for chain in chains.into_values() {
        held.add(chain);
    }
}

impl ProjectDesignHistory {
    /// The drawing `key` as the newest step that changed it left it.
    pub(super) fn kept_drawing(&self, key: &str) -> Option<&KeptDrawing> {
        self.undo
            .iter()
            .rev()
            .find_map(|record| record.body.drawing(key))
            .map(|(_, after)| after)
    }

    /// The model files as the newest step that replaced them left them.
    pub(super) fn kept_model_files(&self) -> Option<&Kept<ModelLibrary>> {
        self.undo
            .iter()
            .rev()
            .find_map(|record| record.body.model_files())
            .map(|(_, after)| after)
    }

    /// Forget the setup steps set aside that no rename still leads back to.
    pub(super) fn forget_unreachable_setups(&mut self) {
        let (undo, redo) = (&self.undo, &self.redo);
        self.setup.forget_unreachable(|test, revision| {
            undo.iter().chain(redo).any(|record| match &record.body {
                ProjectDesignBody::ComponentRename(rename) => rename.leads_back_to(test, revision),
                _ => false,
            })
        });
    }
}

impl ProjectDesignRecord {
    /// Put this record on `stack`, the undo stack with `undo` and else the
    /// redo stack, counting what it holds that the one under it does not.
    pub(super) fn stack_on(mut self, stack: &mut Vec<Self>, undo: bool) {
        let rest = std::mem::size_of::<Self>() + self.body.rest_bytes();
        let mut held = vec![HeldPart {
            of: Part::Rest,
            whole: rest,
            apart: rest,
        }];
        let under = || stack.iter().rev();
        for (key, before, after) in self.body.drawings() {
            let under = under().find_map(|record| record.body.drawing(&key));
            let (whole, apart) = weigh((before, after), under, undo);
            let of = Part::Drawing(key.into_owned());
            held.push(HeldPart { of, whole, apart });
        }
        if let Some(files) = self.body.model_files() {
            let under = under().find_map(|record| record.body.model_files());
            let (whole, apart) = weigh(files, under, undo);
            let of = Part::ModelFiles;
            held.push(HeldPart { of, whole, apart });
        }
        self.held = held;
        stack.push(self);
    }
}

/// What one thing takes as it was and as it became: by itself, and beside the
/// step under it. The undo stack runs forward, so what this step found is
/// what that one left; the redo stack runs back.
fn weigh<T: Weighed>(
    (before, after): (&T, &T),
    under: Option<(&T, &T)>,
    undo: bool,
) -> (usize, usize) {
    let whole = before.bytes() + after.bytes_beside(before);
    let apart = under.map_or(whole, |(under_before, under_after)| {
        if undo {
            before.bytes_beside(under_after) + after.bytes_beside(before)
        } else {
            after.bytes_beside(under_before) + before.bytes_beside(after)
        }
    });
    (whole, apart)
}

/// Each drawing both maps hold, as it was and as it became.
fn paired<'a>(
    before: &'a BTreeMap<String, KeptDrawing>,
    after: &'a BTreeMap<String, KeptDrawing>,
) -> Vec<(Cow<'a, str>, &'a KeptDrawing, &'a KeptDrawing)> {
    let pairs = before
        .iter()
        .filter_map(|(key, before)| Some((Cow::from(key), before, after.get(key)?)));
    pairs.collect()
}

impl ProjectDesignBody {
    /// The drawings the step changed, each as it was and as it became.
    fn drawings(&self) -> Vec<(Cow<'_, str>, &KeptDrawing, &KeptDrawing)> {
        match self {
            Self::ComponentRename(record) => {
                let [before, after] = record.drawings();
                paired(before, after)
            }
            Self::DesignManagement(record) => {
                paired(&record.before_schematics, &record.after_schematics)
            }
            Self::HierarchyExtraction(record) => vec![(
                record.parent_ref.key().into(),
                &record.before_parent,
                &record.after_parent,
            )],
            Self::LibraryOperation(record) => record
                .drawings()
                .map(|(key, before, after)| (key.into(), before, after))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn drawing(&self, key: &str) -> Option<(&KeptDrawing, &KeptDrawing)> {
        let mut drawings = self.drawings().into_iter();
        drawings
            .find(|(of, ..)| of == key)
            .map(|(_, before, after)| (before, after))
    }

    fn model_files(&self) -> Option<(&Kept<ModelLibrary>, &Kept<ModelLibrary>)> {
        match self {
            Self::ModelLibraries(record) => Some((&record.before, &record.after)),
            Self::CopiedFiles(record) => record.parts().iter().find_map(Self::model_files),
            _ => None,
        }
    }

    /// About what the step holds beside its drawings and the model files.
    fn rest_bytes(&self) -> usize {
        match self {
            Self::ComponentRename(record) => record.rest_bytes(),
            Self::HierarchyExtraction(record) => {
                record.child.bytes()
                    + editor_bytes(&record.child_template)
                    + held_bytes(&record.target_cell)
            }
            Self::DesignManagement(record) => {
                held_bytes(&record.before)
                    + held_bytes(&record.after)
                    + spelled_bytes(&record.references)
            }
            Self::LibraryOperation(record) => record.rest_bytes(),
            Self::SymbolDefinition(record) => {
                held_bytes(&record.before)
                    + held_bytes(&record.after)
                    + held_bytes(&record.model_file)
            }
            Self::ModelDefinition(record) => held_bytes(&record.before) + held_bytes(&record.after),
            Self::ModelLibraries(_) => 0,
            Self::LibraryDevice(record) => record.rest_bytes(),
            Self::CellParameters(record) => spelled_bytes(record),
            Self::VerilogABuildSettings(record) => spelled_bytes(record),
            Self::ConfigurationEdit(record) => spelled_bytes(record),
            Self::ProjectPropertiesEdit(record) => spelled_bytes(record),
            Self::LibraryReferenceEdit(record) => spelled_bytes(record),
            Self::DesignPolicyEdit(record) => spelled_bytes(record),
            Self::StimulusLibrary(record) => record.rest_bytes(),
            Self::CopiedFiles(record) => {
                let parts = record.parts().iter().map(Self::rest_bytes);
                parts.sum::<usize>() + record.own_bytes()
            }
        }
    }
}
