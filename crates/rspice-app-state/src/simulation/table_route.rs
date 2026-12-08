//! Where a file-backed source's table is read from.
//!
//! A `PWL FILE=` card names a file, and the engine opens what it is given: its
//! loader takes a path, never bytes. A stimulus also stores the file's bytes
//! in the project document, so a project that has been zipped, mailed and
//! opened where the original share is not mounted still holds the data its
//! run needs — but only if something turns those bytes back into a file the
//! engine can be pointed at.
//!
//! This module is that something, and it is the one owner of the rule every
//! reader follows:
//!
//! 1. the file the card names, when it is there to be read;
//! 2. otherwise the stimulus's stored copy, written once to a
//!    content-addressed file in the user's cache;
//! 3. otherwise the named file again, so the refusal names what the user typed.
//!
//! The deck writer and every preview route through [`route`], so a waveform
//! cannot draw in the instrument and then be refused by the run, or the other
//! way round. Every generator gets its source data from [`project_source_data`],
//! so the run, the previews and the exported deck read the same files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::product::ContentDigest;
use rspice_design::stimulus_library::definition::StoredDataFile;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_simulation::netlist_gen::{NetlistSourceData, NetlistSourceHost, TableRoute};

/// Application file operations shared by generation and stimulus previews.
pub struct SourceFiles;

impl NetlistSourceHost for SourceFiles {
    fn route_retaining(
        &self,
        stored: &str,
        data_root: Option<&Path>,
        table: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        route_retaining(stored, data_root, table)
    }
    fn is_file(&self, path: &str) -> std::io::Result<bool> {
        std::fs::metadata(path).map(|metadata| metadata.is_file())
    }
    fn engine_refusal(&self, path: &str, wav_channel: Option<u16>) -> Option<String> {
        engine_refusal(path, wav_channel)
    }
    fn named_file_matches(&self, path: &str, table: &StoredDataFile) -> Option<bool> {
        named_file_matches(path, table)
    }
}

/// The project's source data: the one value every netlist generator is given.
///
/// The run, every waveform preview, the Netlist workspace, the exported deck
/// and every other generator build their deck from this, so a follower reads
/// its stimulus, a project-relative data file resolves against the project's
/// data folder, and stored data stands in for a missing file the same way
/// everywhere. A deck that would be refused by the run is refused by every
/// other reader for the same reason.
#[must_use]
pub fn project_source_data<'a>(
    data_root: Option<&'a Path>,
    stimulus_library: &'a StimulusLibrary,
) -> NetlistSourceData<'a> {
    NetlistSourceData::project(&SourceFiles, data_root, stimulus_library)
}

/// What a reader has to find a table with.
#[derive(Debug, Clone, Copy, Default)]
pub struct TableSources<'a> {
    /// The folder project-relative references resolve against, once the
    /// project has one.
    pub data_root: Option<&'a Path>,
    /// The retained copy as a file, from [`materialized`].
    pub retained: Option<&'a Path>,
}

/// A stored reference as the engine has to be given it.
///
/// A relative reference is relative to the project's data folder, which is what
/// lets a project be moved; the engine resolves nothing against the deck, so
/// the reference is made absolute here. An absolute path is the user's own
/// choice of a file outside the project and is left alone.
#[must_use]
pub fn resolved(stored: &str, data_root: Option<&Path>) -> String {
    let trimmed = stored.trim();
    match data_root {
        Some(root) if !trimmed.is_empty() && !Path::new(trimmed).is_absolute() => {
            root.join(trimmed).to_string_lossy().into_owned()
        }
        _ => trimmed.to_owned(),
    }
}

/// Which file this stored reference is read from here.
#[must_use]
pub(crate) fn route(stored: &str, sources: TableSources<'_>) -> TableRoute {
    let named = resolved(stored, sources.data_root);
    if Path::new(&named).is_file() {
        return TableRoute::Named(named);
    }
    match sources.retained {
        Some(retained) => TableRoute::Retained(retained.to_string_lossy().into_owned()),
        None => TableRoute::Named(named),
    }
}

/// [`route`] for a reader holding the retained table itself rather than a file
/// of it: the copy is written only once the named file has turned out not to
/// be there, so a project whose shares are all mounted writes nothing.
///
/// The second half is why the retained copy could not be used, when it could
/// not — a cache folder that cannot be written is the user's to hear about,
/// beside the missing file it failed to stand in for.
#[must_use]
pub(crate) fn route_retaining(
    stored: &str,
    data_root: Option<&Path>,
    table: Option<&StoredDataFile>,
) -> (TableRoute, Option<String>) {
    let named = route(
        stored,
        TableSources {
            data_root,
            retained: None,
        },
    );
    let Some(table) = table else {
        return (named, None);
    };
    if Path::new(named.path()).is_file() {
        return (named, None);
    }
    match materialized(table) {
        Ok(retained) => (
            route(
                stored,
                TableSources {
                    data_root,
                    retained: Some(&retained),
                },
            ),
            None,
        ),
        Err(failure) => (named, Some(failure)),
    }
}

/// The most bytes of a data file the engine reads, and so the most an import
/// stores in a stimulus.
#[must_use]
pub fn data_file_limit() -> usize {
    rspice_core::ResourceLimits::default().max_external_data_bytes
}

/// What a WAV recording holds, as the engine's WAV reader reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recording {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub frames: usize,
}

impl Recording {
    /// How long the recording plays, in seconds.
    #[must_use]
    pub fn seconds(self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate.max(1))
    }
}

/// The recording `bytes` hold, read by the engine's own WAV reader, or why
/// they are not one it plays.
pub fn recording(bytes: &[u8]) -> Result<Recording, String> {
    let wav = rspice_core::io::wav::read_wav(
        &mut std::io::Cursor::new(bytes),
        rspice_core::ResourceLimits::default(),
    )
    .map_err(|error| error.to_string())?;
    if wav.frames() == 0 {
        return Err("the recording holds no samples".to_owned());
    }
    let format = wav.format();
    Ok(Recording {
        channels: format.channels(),
        sample_rate: format.sample_rate(),
        bits: format.bits(),
        frames: wav.frames(),
    })
}

/// The retained copy as a file the engine can open.
///
/// The file is named by the digest of the bytes in it, so the same table always
/// lands at the same path — which is what lets the engine's waveform cache, and
/// a deck read back later, find it again — and two definitions retaining the
/// same measurement share one copy. It is written through a temporary sibling
/// and renamed into place, so a reader never opens half a table.
///
/// A digest this process has already written or verified is not checked again:
/// previews ask every frame.
pub fn materialized(table: &StoredDataFile) -> Result<PathBuf, String> {
    let fingerprint = table.fingerprint();
    let path = cache_directory()
        .join(short_digest(&fingerprint))
        .join(file_name(table.file_name(), table.is_recording()));
    let mut verified = verified_digests()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if verified.contains(&fingerprint) && path.is_file() {
        return Ok(path);
    }
    let current = std::fs::read(&path).is_ok_and(|bytes| bytes == table.bytes());
    if !current {
        write_atomically(&path, table.bytes()).map_err(|error| {
            format!(
                "the stored copy of '{}' could not be written to '{}': {error}",
                table.file_name(),
                path.display()
            )
        })?;
    }
    verified.insert(fingerprint);
    Ok(path)
}

/// Whether the file a card names still holds the bytes the stimulus stores.
///
/// `None` when the named file cannot be read, which is the route's business
/// rather than a disagreement.
#[must_use]
pub(crate) fn named_file_matches(named: &str, table: &StoredDataFile) -> Option<bool> {
    let bytes = std::fs::read(named).ok()?;
    Some(bytes == table.bytes())
}

/// Why the engine cannot load the table in this file, or `None` when it can.
///
/// A file that is there and is not a table is the case nothing else catches:
/// the transient evaluator logs the load failure and returns the source's
/// offset, which draws as a flat line that looks like a waveform, and a run is
/// refused only after it has been dispatched. The answer is the engine's own
/// loader's, so this states no grammar of its own.
///
/// Remembered per file as it stands — its length and modification time — so a
/// preview asking every frame reads the file once and an edited file is read
/// again.
#[must_use]
pub fn engine_refusal(path: &str, wav_channel: Option<u16>) -> Option<String> {
    /// More files than this at once is not a working set; start over.
    const REMEMBERED: usize = 64;
    static CHECKED: OnceLock<Mutex<HashMap<TableStamp, Option<String>>>> = OnceLock::new();

    let metadata = std::fs::metadata(path).ok()?;
    let stamp = (
        PathBuf::from(path),
        metadata.len(),
        metadata.modified().ok(),
        wav_channel,
    );
    let mut checked = CHECKED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(answer) = checked.get(&stamp) {
        return answer.clone();
    }
    let answer = rspice_core::device::pwl_file::load_pwl_file_with_limits(
        path,
        wav_channel,
        rspice_core::ResourceLimits::default(),
    )
    .err()
    .map(|error| error.to_string());
    if checked.len() >= REMEMBERED {
        checked.clear();
    }
    checked.insert(stamp, answer.clone());
    answer
}

/// The table a file-backed source reads, by the reference the source
/// stores, with the digest of the bytes it reads: the file `stored` names
/// when it is there, else the copy its stimulus stores in `table`. `None`
/// when neither is there, which the run refuses on its own. Keyed on the
/// stored reference, not the file it resolves to, so a project moved or
/// opened from another folder reads the same table alike.
///
/// Remembered per file as it stands, as [`engine_refusal`] is, so a check
/// asked every frame reads a file once and an edited file again.
#[must_use]
pub fn table_fingerprint(
    stored: &str,
    data_root: Option<&Path>,
    table: Option<&StoredDataFile>,
) -> Option<(String, ContentDigest)> {
    /// More files than this at once is not a working set; start over.
    const REMEMBERED: usize = 64;
    static READ: OnceLock<Mutex<HashMap<TableStamp, ContentDigest>>> = OnceLock::new();

    let named = resolved(stored, data_root);
    let on_disk = std::fs::metadata(&named)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .and_then(|metadata| {
            let stamp = (
                PathBuf::from(&named),
                metadata.len(),
                metadata.modified().ok(),
                None,
            );
            let mut read = READ
                .get_or_init(Mutex::default)
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(digest) = read.get(&stamp) {
                return Some(*digest);
            }
            let digest =
                StoredDataFile::new(named.as_str(), std::fs::read(&named).ok()?).fingerprint();
            if read.len() >= REMEMBERED {
                read.clear();
            }
            read.insert(stamp, digest);
            Some(digest)
        });
    on_disk
        .or_else(|| table.map(StoredDataFile::fingerprint))
        .map(|digest| (stored.trim().to_owned(), digest))
}

/// One file as it stood when it was checked, and the channel asked of it.
type TableStamp = (PathBuf, u64, Option<std::time::SystemTime>, Option<u16>);

fn verified_digests() -> &'static Mutex<HashSet<ContentDigest>> {
    static VERIFIED: OnceLock<Mutex<HashSet<ContentDigest>>> = OnceLock::new();
    VERIFIED.get_or_init(Mutex::default)
}

/// The user's cache, or the system's temporary folder where there is none.
fn cache_directory() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("rspice")
        .join("stimulus-tables")
}

/// Sixteen hex digits of the digest: enough that two tables never share a
/// folder, short enough to leave the deck line readable and the path well
/// inside what Windows will open.
fn short_digest(digest: &ContentDigest) -> String {
    let mut text = digest.to_string();
    text.truncate(16);
    text
}

/// The retained file's own name, reduced to what is safe as one path component.
///
/// The name comes out of a project document, so it is not trusted to be a bare
/// file name. The engine picks its loader by extension, so a recording is
/// given a name that selects the WAV loader and a table a name that does not.
fn file_name(retained: &str, recording: bool) -> String {
    let base = retained
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_matches('.');
    let mut name: String = base
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        name.push_str(if recording {
            "recording.wav"
        } else {
            "table.csv"
        });
    }
    let selects_wav_loader = Path::new(&name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"));
    match (recording, selects_wav_loader) {
        (true, false) => name.push_str(".wav"),
        (false, true) => name.push_str(".csv"),
        _ => {}
    }
    name
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the cache path has no parent folder"))?;
    std::fs::create_dir_all(directory)?;
    publish(path, bytes)
}

/// The copy goes through the one publication policy every native artifact
/// uses: a uniquely named sibling per writer — two windows opening the same
/// project materialize the same digest at the same moment — synchronized and
/// then renamed into place.
#[cfg(not(target_arch = "wasm32"))]
fn publish(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    rspice_output::write_atomic(path, |file| file.write_all(bytes))
        .map_err(rspice_output::AtomicArtifactError::into_io_error)
}

/// The browser has no file system for the engine to open a table from: the
/// `create_dir_all` before this has already refused, as it always did there.
#[cfg(target_arch = "wasm32")]
fn publish(_path: &Path, _bytes: &[u8]) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Source data for a test circuit that belongs to no project: no data folder
/// and no stimuli, read through the real file host.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn fixture_source_data() -> NetlistSourceData<'static> {
    project_source_data(None, StimulusLibrary::empty())
}

/// Flat generation for application integration fixtures through the real file host.
#[cfg(any(test, feature = "test-support"))]
pub fn generate_netlist(
    schematic: &impl AsRef<rspice_design::schematic::document::SchematicDocument>,
) -> rspice_simulation::netlist_gen::NetlistResult {
    use rspice_simulation::netlist_gen::NetlistGenerator;
    NetlistGenerator::new(schematic, fixture_source_data()).finish(&[], &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str, contents: &str) -> StoredDataFile {
        StoredDataFile::new(name, contents.as_bytes())
    }

    #[test]
    fn a_retained_table_becomes_a_file_holding_exactly_its_bytes() {
        let retained = table("route-bytes.csv", "0 0\n1e-9 1.25\n2e-9 0\n");
        let path = materialized(&retained).expect("the cache is writable");
        assert_eq!(
            std::fs::read(&path).expect("the copy is readable"),
            retained.bytes()
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("route-bytes.csv")
        );
        // The same bytes land at the same path, whoever asks.
        assert_eq!(materialized(&retained.clone()), Ok(path));
    }

    #[test]
    fn a_copy_someone_damaged_is_written_again() {
        // The cache is shared by every test process on the machine: a name
        // of this process's own keeps another run's removal off this copy.
        let name = format!("route-damaged-{}.csv", std::process::id());
        let retained = table(&name, "0 0\n5e-9 3.3\n");
        let path = materialized(&retained).expect("the cache is writable");
        std::fs::remove_file(&path).expect("the copy can be removed");
        let again = materialized(&retained).expect("the cache is writable");
        assert_eq!(again, path);
        assert_eq!(
            std::fs::read(&again).expect("the copy is readable"),
            retained.bytes()
        );
    }

    #[test]
    fn a_name_from_a_document_is_reduced_to_one_safe_component() {
        assert_eq!(file_name("step.csv", false), "step.csv");
        assert_eq!(
            file_name("..\\..\\windows\\step 1.csv", false),
            "step_1.csv"
        );
        assert_eq!(file_name("/etc/passwd", false), "passwd");
        assert_eq!(file_name("..", false), "table.csv");
        assert_eq!(file_name("", false), "table.csv");
        // Text is never handed to the WAV loader.
        assert_eq!(file_name("capture.WAV", false), "capture.WAV.csv");
        assert_eq!(file_name("capture.WAV", true), "capture.WAV");
        assert_eq!(file_name("capture.dat", true), "capture.dat.wav");
    }

    #[test]
    fn the_named_file_wins_while_it_is_there() {
        let folder = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-table-route-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        std::fs::write(folder.join("named.csv"), "0 0\n1 1\n").expect("a named table");
        let retained = folder.join("retained.csv");
        let sources = TableSources {
            data_root: Some(&folder),
            retained: Some(&retained),
        };
        assert_eq!(
            route("named.csv", sources),
            TableRoute::Named(folder.join("named.csv").to_string_lossy().into_owned())
        );
        assert_eq!(
            route("absent.csv", sources),
            TableRoute::Retained(retained.to_string_lossy().into_owned())
        );
        // With nothing retained the refusal names the file the card does.
        assert_eq!(
            route(
                "absent.csv",
                TableSources {
                    data_root: Some(&folder),
                    retained: None
                }
            ),
            TableRoute::Named(folder.join("absent.csv").to_string_lossy().into_owned())
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A table is fingerprinted under the reference the design stores, not
    /// the folder it is read from: the same bytes read through a project
    /// moved to another folder fingerprint alike, other bytes do not.
    #[test]
    fn a_table_read_through_a_moved_project_keeps_its_fingerprint() {
        let folder = |name: &str| {
            let folder = crate::fixture_root::canonical_temp_dir()
                .join(format!("rspice-table-{name}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
            folder
        };
        let (here, moved) = (folder("here"), folder("moved"));
        std::fs::write(here.join("data/in.csv"), "0 0\n1 1\n").expect("a table");
        std::fs::write(moved.join("data/in.csv"), "0 0\n1 1\n").expect("a table");
        let read = |root: &Path| table_fingerprint("data/in.csv", Some(root), None);
        assert!(read(&here).is_some());
        assert_eq!(read(&here), read(&moved));
        std::fs::write(moved.join("data/in.csv"), "0 0\n1 20\n").expect("a rewrite");
        assert_ne!(read(&here), read(&moved));
        let _ = std::fs::remove_dir_all(&here);
        let _ = std::fs::remove_dir_all(&moved);
    }

    /// A file that is there and is not a table is refused in the loader's own
    /// words, and the answer follows the file when it is rewritten.
    #[test]
    fn a_file_the_engine_cannot_load_is_refused_in_the_loaders_words() {
        let folder = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-table-refusal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let path = folder.join("step.csv");
        let text = path.to_string_lossy().into_owned();

        std::fs::write(&path, "0 0\n200u 1\n").expect("a table with a SPICE suffix");
        let refusal = engine_refusal(&text, None).expect("the loader reads decimal text only");
        assert!(refusal.contains("line 2"), "{refusal}");
        assert_eq!(engine_refusal(&text, None), Some(refusal), "remembered");

        std::fs::write(&path, "0 0\n200e-6 1\n2e-3 1\n").expect("a plain table");
        assert_eq!(engine_refusal(&text, None), None);
        assert_eq!(
            engine_refusal(&folder.join("absent.csv").to_string_lossy(), None),
            None,
            "a missing file is the route's to report"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_named_file_is_compared_with_the_retained_bytes() {
        let folder = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-table-match-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let named = folder.join("step.csv");
        std::fs::write(&named, "0 0\n1 1\n").expect("a named table");
        let named = named.to_string_lossy().into_owned();
        assert_eq!(
            named_file_matches(&named, &table("step.csv", "0 0\n1 1\n")),
            Some(true)
        );
        assert_eq!(
            named_file_matches(&named, &table("step.csv", "0 0\n1 2\n")),
            Some(false)
        );
        assert_eq!(
            named_file_matches(
                &folder.join("absent.csv").to_string_lossy(),
                &table("step.csv", "0 0\n")
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
