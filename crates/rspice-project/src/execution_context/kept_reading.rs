//! What each model file a project keeps reads as, held while the project
//! keeps the file.
//!
//! Every capture of a project, and an unsaved-work check makes one whenever
//! something moved, checks each kept file and lists its sections from the
//! bytes kept. A process kit takes seconds to read and is the same kit each
//! time, so a file is read and checked once, and its reading answers for as
//! long as the bytes and the paths between them are the ones read.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rspice_core::library::{LibParser, ResolvedLibDependency};
use rspice_model_library::{
    ModelCatalog, ModelLibrary, ModelSourceEdge, SourceBytes, refuse_unimportable_parse,
};

use super::ProjectModelLibrary;

/// The readings of the files the project last captured keeps.
pub(super) static KEPT_READINGS: KeptReadings = KeptReadings(Mutex::new(Vec::new()));

/// One kept file's closure, read.
pub(super) struct KeptReading {
    root: PathBuf,
    edges: Vec<ModelSourceEdge>,
    /// Every source the reading consumed, with the bytes it read.
    pub(super) sources: Vec<(PathBuf, SourceBytes)>,
    /// The path each source names another by, as the reading followed it.
    pub(super) dependencies: Vec<ResolvedLibDependency>,
    /// What the closure defines, as adding the file reads it: a definition
    /// that cannot be read is left out and listed.
    pub(super) definitions: ModelLibrary,
    /// Why the closure as a whole cannot be used, when it cannot: a source
    /// of it is no text, or in a dialect RSpice does not read, or what they
    /// hold is no model file.
    pub(super) refusal: Option<String>,
}

/// Readings, one to a file, and beside it for a time the one made ahead of
/// what the project is about to keep in the file's place.
pub(super) struct KeptReadings(Mutex<Vec<Arc<KeptReading>>>);

impl KeptReadings {
    /// The closure `library` keeps, rooted at `root`: the reading held of
    /// exactly these bytes and paths, or one made now and held. The reason,
    /// when the closure cannot be put together; one that is put together and
    /// cannot be used is a reading, and says why.
    pub(super) fn of(
        &self,
        library: &ProjectModelLibrary,
        root: &Path,
    ) -> Result<Arc<KeptReading>, String> {
        if let Some(reading) = self.known(library, root) {
            return Ok(reading);
        }
        // Read with the list free: another file's reading need not wait.
        let reading = Arc::new(KeptReading::read(library, root)?);
        let mut held = self.held();
        held.retain(|older| older.root != reading.root);
        held.push(Arc::clone(&reading));
        Ok(reading)
    }

    /// The reading held of `library`. One made ahead has taken the place of
    /// the one before it once it is asked for.
    fn known(&self, library: &ProjectModelLibrary, root: &Path) -> Option<Arc<KeptReading>> {
        let mut held = self.held();
        let at = held
            .iter()
            .position(|reading| reading.is_of(library, root))?;
        let reading = Arc::clone(&held[at]);
        let mut before = at;
        held.retain(|older| {
            let earlier = before > 0;
            before = before.saturating_sub(1);
            !earlier || older.root != reading.root
        });
        Some(reading)
    }

    /// Read what the project is about to keep in the place of the file at
    /// `root`, and hold its reading beside the one of the file it keeps now.
    pub(super) fn read_ahead(&self, library: &ProjectModelLibrary, root: &Path) {
        // One that cannot be read says so when the project is captured.
        let Ok(reading) = KeptReading::read(library, root) else {
            return;
        };
        let mut held = self.held();
        let mut kept = false;
        held.retain(|older| older.root != reading.root || !std::mem::replace(&mut kept, true));
        held.push(Arc::new(reading));
    }

    /// Let go of every reading but those of the files `libraries` keeps.
    pub(super) fn hold_only(&self, libraries: &[ProjectModelLibrary]) {
        self.held().retain(|reading| {
            libraries
                .iter()
                .any(|library| library.root_path.as_deref() == Some(reading.root.as_path()))
        });
    }

    fn held(&self) -> MutexGuard<'_, Vec<Arc<KeptReading>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl KeptReading {
    fn read(library: &ProjectModelLibrary, root: &Path) -> Result<Self, String> {
        if let Err(refusal) = refuse_unread_sources(library) {
            return Ok(Self {
                root: root.to_path_buf(),
                edges: library.source_edges.clone(),
                sources: (library.source_contents.iter())
                    .map(|content| (content.path.clone(), content.bytes.clone()))
                    .collect(),
                dependencies: Vec::new(),
                definitions: ModelLibrary::new(library.name.clone()),
                refusal: Some(refusal),
            });
        }
        let sources = library
            .source_contents
            .iter()
            .map(|content| (content.path.clone(), content.bytes.to_vec()));
        let dependencies = library
            .source_edges
            .iter()
            .map(|edge| ResolvedLibDependency {
                owner: edge.owner.clone(),
                requested_path: edge.requested_path.clone(),
                target: edge.target.clone(),
            });
        let parsed = LibParser::new(root.parent().unwrap_or_else(|| Path::new(".")))
            .parse_authenticated_closure(root, sources, dependencies)?;
        let refusal = refuse_unimportable_parse(&parsed, "The model file").err();
        let mut definitions = ModelLibrary::new(library.name.clone());
        definitions.read_definitions(&parsed, root);
        Ok(Self {
            root: root.to_path_buf(),
            edges: library.source_edges.clone(),
            sources: parsed
                .resolved_sources
                .into_iter()
                .map(|source| {
                    let kept = (library.source_contents.iter())
                        .find(|content| content.path == source.path)
                        .map(|content| content.bytes.clone());
                    let bytes = kept.unwrap_or_else(|| source.bytes.to_vec().into());
                    (source.path, bytes)
                })
                .collect(),
            dependencies: parsed.resolved_dependencies,
            definitions,
            refusal,
        })
    }

    /// Whether this is what `library`, rooted at `root`, reads as: the same
    /// paths between the same bytes. Bytes the library shares with the
    /// reading are the same without a look at them. A file keeping a source
    /// the reading never consumed is not answered for, and is read again.
    fn is_of(&self, library: &ProjectModelLibrary, root: &Path) -> bool {
        self.root == root
            && self.edges == library.source_edges
            && self.sources.len() == library.source_contents.len()
            && self.sources.iter().all(|(path, bytes)| {
                library
                    .source_contents
                    .binary_search_by(|content| content.path.cmp(path))
                    .is_ok_and(|at| library.source_contents[at].bytes == *bytes)
            })
    }
}

/// Why a source `library` keeps is none a run reads, for the first that is
/// not: it is no text, or it is written in another simulator's language.
fn refuse_unread_sources(library: &ProjectModelLibrary) -> Result<(), String> {
    for content in &library.source_contents {
        let text = content
            .bytes
            .read()
            .map_err(|error| format!("'{}' is not text: {error}", content.path.display()))?;
        ModelCatalog::validate_model_source_dialect(&content.path, text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_model_library::ModelSourceContent;

    fn kept(root: &Path, text: &str) -> ProjectModelLibrary {
        let mut library = ProjectModelLibrary::from(&ModelLibrary::new("kit"));
        library.root_path = Some(root.to_path_buf());
        library.source_contents = vec![ModelSourceContent {
            path: root.to_path_buf(),
            bytes: text.as_bytes().to_vec().into(),
        }];
        library
    }

    /// A file is read once while its bytes stand, and again when they move,
    /// whatever its name; a file the project lets go of is let go of here.
    #[test]
    fn a_kept_file_is_read_again_only_when_its_bytes_move() {
        let readings = KeptReadings(Mutex::new(Vec::new()));
        let root = Path::new("/kits/kit.lib");
        let slow = kept(root, ".lib ss\n.model nch nmos (vto=0.8)\n.endl ss\n");
        let fast = kept(root, ".lib ss\n.model nch nmos (vto=0.6)\n.endl ss\n");
        let vto = |reading: &KeptReading| {
            reading.definitions.section_models["ss"]["nch"]
                .parameters
                .get("vto")
                .copied()
        };

        let first = readings.of(&slow, root).expect("the file reads");
        assert_eq!(vto(&first), Some(0.8));
        let again = readings.of(&slow.clone(), root).expect("the file reads");
        assert!(Arc::ptr_eq(&first, &again), "the same bytes are read once");

        let moved = readings.of(&fast, root).expect("the file reads");
        assert_eq!(vto(&moved), Some(0.6));
        assert_eq!(readings.held().len(), 1, "one reading to a file");

        readings.hold_only(std::slice::from_ref(&fast));
        assert_eq!(readings.held().len(), 1);
        readings.hold_only(&[]);
        assert!(readings.held().is_empty());
    }

    /// What is read ahead of a save is not read again once the project keeps
    /// it, and until then the file the project keeps stays read.
    #[test]
    fn a_file_read_ahead_waits_beside_the_one_the_project_keeps() {
        let readings = KeptReadings(Mutex::new(Vec::new()));
        let root = Path::new("/kits/kit.lib");
        let now = kept(root, ".model nch nmos (vto=0.8)\n");
        let given_up = kept(root, ".model nch nmos (vto=0.7)\n");
        let next = kept(root, ".model nch nmos (vto=0.6)\n");
        let held = readings.of(&now, root).expect("the file reads");

        readings.read_ahead(&given_up, root);
        readings.read_ahead(&next, root);
        let ahead = Arc::clone(&readings.held()[1]);
        readings.hold_only(std::slice::from_ref(&now));
        let still = readings.of(&now, root).expect("the file reads");
        assert!(Arc::ptr_eq(&held, &still), "it is not read again");

        let taken = readings.of(&next, root).expect("the file reads");
        assert!(Arc::ptr_eq(&ahead, &taken), "it was read ahead");
        assert_eq!(readings.held().len(), 1, "the one before it is let go of");
    }
}
