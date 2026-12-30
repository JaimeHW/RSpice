//! Where a file-backed source's table is read from.
//!
//! A `PWL FILE=` card names a path, and the engine reads the table there. A
//! stimulus also stores the file's bytes in the project document, so a
//! project that has been zipped, mailed and opened where the original share
//! is not mounted still holds the data its run needs — but only if something
//! puts those bytes where the engine reads a path.
//!
//! This module is that something, and it is the one owner of the rule every
//! reader follows:
//!
//! 1. the file the card names, when it is there to be read;
//! 2. otherwise the stimulus's stored copy: on the desktop written once to a
//!    content-addressed file in the user's cache, and in the browser, which
//!    has no file system, kept in the engine's memory under a
//!    content-addressed path ([`KeptTables`]);
//! 3. otherwise the named file again, so the refusal names what the user typed.
//!
//! The deck writer and every preview route through [`SourceFiles`], so a
//! waveform cannot draw in the instrument and then be refused by the run, or
//! the other way round. Every generator gets its source data from
//! [`project_source_data`], so the run, the previews and the exported deck
//! read the same tables.

#[cfg(not(target_arch = "wasm32"))]
use crate::diagnostics::display_source_path;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::product::ContentDigest;
use rspice_core::device::pwl_file::{PwlWaveform, register_table, registered_table};
use rspice_core::netlist::PwlDataRule;
use rspice_design::stimulus_library::definition::StoredDataFile;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_simulation::netlist_gen::{NetlistSourceData, NetlistSourceHost, TableRoute};

/// What a reader in the browser is told about a table the project does not
/// store.
const BROWSER_READS_STORED_TABLES: &str = "the browser reads only the tables a project stores, \
     so import the file into a stimulus to store it";

/// The data-file host this platform's generation and stimulus previews read
/// tables through: the desktop's files, and in the browser [`KeptTables`].
pub struct SourceFiles;

#[cfg(not(target_arch = "wasm32"))]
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
    fn subcircuits_in(&self, path: &str) -> BTreeSet<String> {
        rspice_simulation::netlist_gen::included_subcircuits(path)
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

#[cfg(target_arch = "wasm32")]
impl NetlistSourceHost for SourceFiles {
    fn route_retaining(
        &self,
        stored: &str,
        data_root: Option<&Path>,
        table: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        KeptTables.route_retaining(stored, data_root, table)
    }
    fn is_file(&self, path: &str) -> std::io::Result<bool> {
        KeptTables.is_file(path)
    }
    fn engine_refusal(&self, path: &str, wav_channel: Option<u16>) -> Option<String> {
        KeptTables.engine_refusal(path, wav_channel)
    }
    fn named_file_matches(&self, path: &str, table: &StoredDataFile) -> Option<bool> {
        KeptTables.named_file_matches(path, table)
    }
    fn subcircuits_in(&self, path: &str) -> BTreeSet<String> {
        KeptTables.subcircuits_in(path)
    }
    fn reads_named_files(&self) -> bool {
        KeptTables.reads_named_files()
    }
}

/// The browser's data-file host. The browser has no file system, so a table
/// there is the copy a stimulus stores, kept in the engine's memory under a
/// path named by its digest ([`kept`]); the run seals it from there and
/// carries it to the worker that solves. A line naming any other file names
/// a table that is not there, and preparation refuses it in those words.
///
/// It touches no file on any platform, so the browser's rule is tested where
/// the tests run.
pub struct KeptTables;

impl NetlistSourceHost for KeptTables {
    fn route_retaining(
        &self,
        stored: &str,
        data_root: Option<&Path>,
        table: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        let route = match table {
            Some(table) => TableRoute::Retained(kept(table)),
            None => TableRoute::Named(resolved(stored, data_root)),
        };
        (route, None)
    }
    fn is_file(&self, path: &str) -> std::io::Result<bool> {
        if registered_table(path).is_some() {
            Ok(true)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                BROWSER_READS_STORED_TABLES,
            ))
        }
    }
    fn engine_refusal(&self, path: &str, wav_channel: Option<u16>) -> Option<String> {
        let kept = registered_table(path)?;
        parsed_table(
            path,
            TableStanding::Kept(kept.generation()),
            wav_channel,
            PwlDataRule::Native,
        )
        .err()
    }
    /// There is no named file to disagree with the stored bytes.
    fn named_file_matches(&self, _: &str, _: &StoredDataFile) -> Option<bool> {
        None
    }
    /// A browser reads no file a line names; preparation refuses the line.
    fn subcircuits_in(&self, _: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }
    /// The stored copy is the only table there is, so a run is not told it
    /// read one.
    fn reads_named_files(&self) -> bool {
        false
    }
}

/// The path the browser keeps `table`'s bytes under in the engine's memory,
/// kept there now if they are not yet.
///
/// The path is named by the digest of the bytes, as the desktop's cache file
/// is, so the same table always lands at the same path — the engine's source
/// cache and a deck read back later find it again — and two stimuli storing
/// different files of one name never share a path. The bytes are the
/// stimulus's own, shared, not a copy.
fn kept(table: &StoredDataFile) -> String {
    let path = format!(
        "{}/{}",
        short_digest(&table.fingerprint()),
        file_name(table.file_name(), table.is_recording())
    );
    if registered_table(&path).is_none() {
        register_table(path.clone(), table.shared_bytes());
    }
    path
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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
///
/// The desktop's alone: the browser keeps the copy in memory ([`kept`]).
#[cfg(not(target_arch = "wasm32"))]
fn materialized(table: &StoredDataFile) -> Result<PathBuf, String> {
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
                display_source_path(&path)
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
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub(crate) fn named_file_matches(named: &str, table: &StoredDataFile) -> Option<bool> {
    let bytes = std::fs::read(named).ok()?;
    Some(bytes == table.bytes())
}

/// Why the engine cannot load the table `table` stores, or `None` when it
/// can: the engine's own loader reading the stored bytes, so nothing is
/// written or opened to ask, on the desktop or in the browser. An import asks
/// this before it stores anything.
#[must_use]
pub fn stored_table_refusal(table: &StoredDataFile) -> Option<String> {
    rspice_core::device::pwl_file::load_pwl_bytes_with_limits(
        file_name(table.file_name(), table.is_recording()),
        table.bytes(),
        None,
        rspice_core::ResourceLimits::default(),
    )
    .err()
    .map(|error| error.to_string())
}

/// Why the engine cannot load the table at this path, or `None` when it can
/// or when there is no table there.
///
/// A file that is there and is not a table is the case nothing else catches:
/// the transient evaluator logs the load failure and returns the source's
/// offset, which draws as a flat line that looks like a waveform, and a run is
/// refused only after it has been dispatched. The answer is the engine's own
/// loader's, so this states no grammar of its own.
///
/// Remembered per table as it stands ([`table_standing`]), so a preview
/// asking every frame reads the table once and an edited one is read again.
#[must_use]
pub fn engine_refusal(path: &str, wav_channel: Option<u16>) -> Option<String> {
    source_table_refusal(path, wav_channel, PwlDataRule::Native)
}

pub(crate) fn source_table_refusal(
    path: &str,
    wav_channel: Option<u16>,
    data_rule: PwlDataRule,
) -> Option<String> {
    parsed_table(path, table_standing(path).ok()?, wav_channel, data_rule).err()
}

/// The table at `path` as it stands, read through `wav_channel`, as the
/// engine's loader reads it before any card scales, delays or repeats it; or
/// why the loader cannot read it.
///
/// Cards with the same table policy share the parse across scaling, delay
/// and repeat edits. A change to the table itself requires a new parse.
pub(crate) fn parsed_table(
    path: &str,
    standing: TableStanding,
    wav_channel: Option<u16>,
    data_rule: PwlDataRule,
) -> ParsedTable {
    /// More tables than this at once is not a working set; start over.
    const REMEMBERED: usize = 64;
    type ReadStamp = (TableStamp, PwlDataRule);
    static PARSED: OnceLock<Mutex<HashMap<ReadStamp, ParsedTable>>> = OnceLock::new();

    let stamp = ((PathBuf::from(path), standing, wav_channel), data_rule);
    let mut parsed = PARSED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(table) = parsed.get(&stamp) {
        return table.clone();
    }
    #[cfg(any(test, feature = "test-support"))]
    rspice_simulation_contract::cost_probe::record(
        rspice_simulation_contract::cost_probe::Derivation::TableParse,
    );
    let table = rspice_core::device::pwl_file::load_pwl_file_with_rule(
        path,
        wav_channel,
        data_rule,
        rspice_core::ResourceLimits::default(),
    )
    .map(Arc::new)
    .map_err(|error| error.to_string());
    if parsed.len() >= REMEMBERED {
        parsed.clear();
    }
    parsed.insert(stamp, table.clone());
    table
}

/// The table a file-backed source reads, by the reference the source
/// stores, with the digest of the bytes it reads: the file `stored` names
/// when it is there, else the copy its stimulus stores in `table`. `None`
/// when neither is there, which the run refuses on its own. Keyed on the
/// stored reference, not the file it resolves to, so a project moved or
/// opened from another folder reads the same table alike.
///
/// `held` says what the file at a path holds: [`named_file_digest`] for a
/// run, which reads the file, and what the last look found for a frame.
#[must_use]
pub fn table_fingerprint(
    stored: &str,
    data_root: Option<&Path>,
    table: Option<&StoredDataFile>,
    held: impl Fn(&str) -> Option<ContentDigest>,
) -> Option<(String, ContentDigest)> {
    held(&resolved(stored, data_root))
        .or_else(|| table.map(StoredDataFile::fingerprint))
        .map(|digest| (stored.trim().to_owned(), digest))
}

/// The digest of the file `named`, read once per file as it stands: a file
/// as long and as old as it was is not read again.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn named_file_digest(named: &str) -> Option<ContentDigest> {
    /// More files than this at once is not a working set; start over.
    const REMEMBERED: usize = 64;
    static READ: OnceLock<Mutex<HashMap<TableStamp, ContentDigest>>> = OnceLock::new();

    let metadata = std::fs::metadata(named)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    let stamp = (
        PathBuf::from(named),
        TableStanding::File(metadata.len(), metadata.modified().ok()),
        None,
    );
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(digest) = read.get(&stamp) {
        return Some(*digest);
    }
    let digest = StoredDataFile::new(named, std::fs::read(named).ok()?).fingerprint();
    if read.len() >= REMEMBERED {
        read.clear();
    }
    read.insert(stamp, digest);
    Some(digest)
}

/// The browser reads no file a line names: its tables are the ones its
/// stimuli store.
#[cfg(target_arch = "wasm32")]
pub(crate) fn named_file_digest(_: &str) -> Option<ContentDigest> {
    None
}

/// A table at one path as it stands now, so what was read from it is read
/// again only once it changes: the bytes kept in the engine's memory under
/// the path, by their generation, or the file there, by its length and
/// modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableStanding {
    Kept(u64),
    File(u64, Option<std::time::SystemTime>),
}

/// The table at `path` as it stands, or why there is none there. Bytes kept
/// in the engine's memory come first, as the engine's loader reads them
/// first; else the file there.
pub fn table_standing(path: &str) -> Result<TableStanding, String> {
    if let Some(kept) = registered_table(path) {
        return Ok(TableStanding::Kept(kept.generation()));
    }
    file_standing(path)
}

#[cfg(not(target_arch = "wasm32"))]
fn file_standing(path: &str) -> Result<TableStanding, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    Ok(TableStanding::File(
        metadata.len(),
        metadata.modified().ok(),
    ))
}

#[cfg(target_arch = "wasm32")]
fn file_standing(_: &str) -> Result<TableStanding, String> {
    Err(BROWSER_READS_STORED_TABLES.to_owned())
}

/// Whether there is a table to read at `path`: bytes kept in the engine's
/// memory under it, or a file.
#[must_use]
pub fn table_is_there(path: &str) -> bool {
    registered_table(path).is_some() || file_is_there(path)
}

#[cfg(not(target_arch = "wasm32"))]
fn file_is_there(path: &str) -> bool {
    Path::new(path).is_file()
}

#[cfg(target_arch = "wasm32")]
fn file_is_there(_: &str) -> bool {
    false
}

/// One table as it stood when it was checked, and the channel asked of it.
type TableStamp = (PathBuf, TableStanding, Option<u16>);

/// A table's parse, shared, or why the engine's loader cannot read it.
type ParsedTable = Result<Arc<PwlWaveform>, String>;

#[cfg(not(target_arch = "wasm32"))]
fn verified_digests() -> &'static Mutex<HashSet<ContentDigest>> {
    static VERIFIED: OnceLock<Mutex<HashSet<ContentDigest>>> = OnceLock::new();
    VERIFIED.get_or_init(Mutex::default)
}

/// The user's cache, or the system's temporary folder where there is none.
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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
        let read =
            |root: &Path| table_fingerprint("data/in.csv", Some(root), None, named_file_digest);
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

        std::fs::write(&path, "0 0\n1 one\n").expect("a table with a word for a value");
        let refusal = engine_refusal(&text, None).expect("the loader reads numbers only");
        assert!(refusal.contains("line 2"), "{refusal}");
        assert_eq!(engine_refusal(&text, None), Some(refusal), "remembered");

        std::fs::write(&path, "0 0\n200u 1\n2m 1\n").expect("a table with SPICE suffixes");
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

    /// The browser's host reads a stored table from the stimulus's own bytes,
    /// kept in the engine's memory: nothing is written, and a file of the
    /// same name on disk, holding other numbers, is never read.
    #[test]
    fn the_browser_reads_a_stored_table_from_its_bytes_and_no_file() {
        let folder = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-browser-table-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        std::fs::write(folder.join("bench.csv"), "0 7\n1e-6 9\n").expect("a decoy file");
        let stored = StoredDataFile::new("bench.csv", b"0 0.25\n1e-6 0.75\n2e-6 0.5\n".to_vec());

        let (route, failure) =
            KeptTables.route_retaining("bench.csv", Some(&folder), Some(&stored));
        assert_eq!(failure, None);
        let TableRoute::Retained(path) = route else {
            panic!("the stored copy is read: {route:?}");
        };
        assert!(path.ends_with("/bench.csv"), "{path}");
        assert!(!Path::new(&path).exists(), "nothing is written: {path}");
        assert!(!folder.join(&path).exists(), "nothing is written: {path}");
        assert_eq!(
            KeptTables
                .route_retaining("bench.csv", None, Some(&stored))
                .0,
            TableRoute::Retained(path.clone()),
            "the same bytes land at the same path"
        );
        assert!(KeptTables.is_file(&path).expect("the kept table is there"));
        assert_eq!(KeptTables.engine_refusal(&path, None), None);
        assert!(table_is_there(&path));

        let waveform = rspice_core::device::pwl_file::load_pwl_file_with_limits(
            &path,
            None,
            rspice_core::ResourceLimits::default(),
        )
        .expect("the engine reads the kept table");
        assert!((waveform.value_at(1e-6) - 0.75).abs() < 1e-12);

        // A table the project does not store is not there, whatever the disk
        // holds: the line names it, and the run refuses it.
        let named = folder.join("bench.csv").to_string_lossy().into_owned();
        assert_eq!(
            KeptTables.route_retaining("bench.csv", Some(&folder), None),
            (TableRoute::Named(named.clone()), None)
        );
        let refusal = KeptTables
            .is_file(&named)
            .expect_err("the browser opens no file");
        assert!(
            refusal
                .to_string()
                .contains("import the file into a stimulus")
        );
        assert_eq!(KeptTables.engine_refusal(&named, None), None);
        assert_eq!(KeptTables.named_file_matches(&named, &stored), None);

        // A stored table the engine would not read is refused from its bytes.
        let bad = StoredDataFile::new("bad.csv", b"0 0\n1 one\n".to_vec());
        let (TableRoute::Retained(bad_path), _) =
            KeptTables.route_retaining("bad.csv", None, Some(&bad))
        else {
            panic!("the stored copy is read");
        };
        let refusal = KeptTables
            .engine_refusal(&bad_path, None)
            .expect("the loader refuses the word");
        assert!(refusal.contains("line 2"), "{refusal}");
        assert_eq!(stored_table_refusal(&bad), Some(refusal));
        assert_eq!(stored_table_refusal(&stored), None);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
