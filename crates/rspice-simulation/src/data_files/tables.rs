//! The tables independent sources read, `PWL FILE=` and `WAVEFILE=`, sealed
//! into a prepared run as the code models' data files are.
//!
//! Preparation finds every table a deck's sources name, in its body and in
//! every subcircuit, reads each once under the run's resource limits and
//! binds its digest into the run's identity. The bytes travel with the run,
//! and whatever solves it keeps them in memory under the path the line names
//! (`rspice_core::device::pwl_file::register_table`), so the solve reads
//! exactly what preparation read, with or without a file system.
//!
//! A table is read from the file the line names when there is one. Where
//! there is none, a table already kept in memory under that path is read: a
//! browser, which has no file system, keeps the tables its project stores so.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use base64::Engine as _;
use rspice_core::abort_signal::AbortSignal;
use rspice_core::netlist::{Element, InstanceBodies, SubcircuitDef, name_without_branches};
use rspice_core::{ResourceKind, ResourceLimitError, ResourceLimits};
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};

use crate::preparation::{PreparationError, PreparationStage};

/// One table's bytes under the path its line names.
#[derive(Clone)]
pub(super) struct SealedTable {
    /// The path exactly as the line names it, which the source's loader is
    /// handed.
    pub(super) path: String,
    pub(super) bytes: Arc<[u8]>,
    pub(super) digest: ContentDigest,
    /// The host file preparation read, when it read one. It names no part of
    /// the run, and a worker never receives it.
    pub(super) read_from: Option<PathBuf>,
}

impl SealedTable {
    /// `bytes` sealed under `path`.
    pub(super) fn new(path: impl Into<String>, bytes: Arc<[u8]>) -> Self {
        Self {
            path: path.into(),
            digest: table_digest(&bytes),
            bytes,
            read_from: None,
        }
    }
}

impl PartialEq for SealedTable {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.digest == other.digest && self.bytes == other.bytes
    }
}

impl Eq for SealedTable {}

impl std::fmt::Debug for SealedTable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SealedTable")
            .field("path", &self.path)
            .field("bytes", &self.bytes.len())
            .field("digest", &self.digest)
            .finish()
    }
}

/// A sealed table as it travels: its bytes in base64, as a recording is not
/// text.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EncodedTable {
    path: String,
    bytes: String,
    digest: ContentDigest,
}

impl Serialize for SealedTable {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        EncodedTable {
            path: self.path.clone(),
            bytes: base64::engine::general_purpose::STANDARD.encode(&self.bytes),
            digest: self.digest,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SealedTable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = EncodedTable::deserialize(deserializer)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.bytes.as_bytes())
            .map_err(|error| serde::de::Error::custom(format!("sealed table bytes: {error}")))?;
        Ok(Self {
            path: encoded.path,
            bytes: bytes.into(),
            digest: encoded.digest,
            read_from: None,
        })
    }
}

/// One table a deck names: the element that reads it and the path its line
/// names.
pub(super) struct NamedTable {
    element: String,
    /// The subcircuit whose body holds the element, when one does.
    subcircuit: Option<String>,
    pub(super) path: String,
    /// Whether the circuit reads it: not when only an `.if` branch that no
    /// instance takes names it, which another value of a swept parameter can
    /// change.
    in_use: bool,
}

impl NamedTable {
    /// How a refusal names the source and its file.
    fn describe(&self) -> String {
        match &self.subcircuit {
            Some(subcircuit) => format!(
                "Element '{}' in subcircuit '{subcircuit}' reads a PWL file, {}",
                self.element, self.path
            ),
            None => format!("Element '{}' reads a PWL file, {}", self.element, self.path),
        }
    }
}

/// Every table `deck`'s sources name, in its body and in every subcircuit,
/// in deck order.
pub(super) fn named_tables(
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<NamedTable>, PreparationError> {
    // A table is named by `PWL FILE=` or `WAVEFILE=`, so a deck that spells
    // neither needs no parse.
    if !(spells(deck, "wavefile") || (spells(deck, "pwl") && spells(deck, "file"))) {
        return Ok(Vec::new());
    }
    let netlist = rspice_core::Netlist::parse_with_options_and_abort(
        deck,
        rspice_core::netlist::NetlistParseOptions {
            resource_limits: limits,
            ..Default::default()
        },
        abort,
    )
    .map_err(|error| {
        PreparationError::from_parse(
            PreparationStage::SourceChecks,
            "The netlist could not be read to find the table files its sources read",
            error,
        )
    })?;
    let mut named = Vec::new();
    let bodies = InstanceBodies::new(&netlist);
    let elements = netlist.elements.iter().map(|element| (element, true));
    collect(elements, None, &mut named)?;
    for subcircuit in &netlist.subcircuits {
        collect_in(&bodies, subcircuit, &mut named)?;
    }
    Ok(named)
}

fn collect_in<'n>(
    bodies: &InstanceBodies<'n>,
    subcircuit: &'n SubcircuitDef,
    named: &mut Vec<NamedTable>,
) -> Result<(), PreparationError> {
    let name = name_without_branches(&subcircuit.name);
    collect(bodies.elements_and_use(subcircuit), Some(&name), named)?;
    for nested in &subcircuit.nested_subcircuits {
        collect_in(bodies, nested, named)?;
    }
    Ok(())
}

fn collect<'n>(
    elements: impl Iterator<Item = (&'n Element, bool)>,
    subcircuit: Option<&str>,
    named: &mut Vec<NamedTable>,
) -> Result<(), PreparationError> {
    for (element, in_use) in elements {
        let dependency = rspice_core::netlist::independent_source_file_dependency(&element.kind)
            .map_err(|error| {
                PreparationError::new(PreparationStage::SourceChecks, error.to_string())
            })?;
        if let Some(path) = dependency {
            named.push(NamedTable {
                element: element.name.clone(),
                subcircuit: subcircuit.map(str::to_owned),
                path: path.into_owned(),
                in_use,
            });
        }
    }
    Ok(())
}

/// Whether `deck` spells `word` in any case, copying nothing.
fn spells(deck: &str, word: &str) -> bool {
    deck.as_bytes()
        .windows(word.len())
        .any(|window| window.eq_ignore_ascii_case(word.as_bytes()))
}

/// Read every table `deck` names: from the file the line names, a relative
/// path from `root`, the root deck's directory; else from a table already
/// kept in memory under the path. `total` counts the bytes the run carries.
pub(super) fn capture(
    deck: &str,
    root: Option<&Path>,
    limits: ResourceLimits,
    total: &mut usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<SealedTable>, PreparationError> {
    let mut tables = BTreeMap::<String, SealedTable>::new();
    for named in named_tables(deck, limits, abort)? {
        PreparationError::check_abort(abort)?;
        if tables.contains_key(&named.path) {
            continue;
        }
        let table = match read(&named, root, limits) {
            Ok(table) => table,
            Err(_) if !named.in_use => continue,
            Err(error) => return Err(error),
        };
        *total = total.saturating_add(table.bytes.len());
        PreparationError::check_limit(
            ResourceKind::DependencySourceBytes,
            *total,
            limits.max_dependency_source_bytes,
        )?;
        tables.insert(named.path.clone(), table);
    }
    Ok(tables.into_values().collect())
}

/// The table `named` names, read where its line points.
fn read(
    named: &NamedTable,
    root: Option<&Path>,
    limits: ResourceLimits,
) -> Result<SealedTable, PreparationError> {
    let spelled = Path::new(&named.path);
    let host = if spelled.is_absolute() {
        Some(spelled.to_path_buf())
    } else {
        root.map(|root| root.join(spelled))
    };
    let native = host.as_ref().map(|host| {
        rspice_core::resource::read_file_bytes_limited(
            host,
            ResourceKind::ExternalDataBytes,
            limits.max_external_data_bytes,
        )
    });
    let missing = match native {
        Some(Ok(bytes)) => {
            return Ok(SealedTable {
                read_from: host,
                ..SealedTable::new(named.path.clone(), bytes.into())
            });
        }
        Some(Err(rspice_core::resource::ResourceReadError::ResourceLimit(error))) => {
            return Err(PreparationError::from_parse(
                PreparationStage::SourceChecks,
                &named.describe(),
                rspice_core::netlist::ParseError::ResourceLimit(error).into(),
            ));
        }
        Some(Err(rspice_core::resource::ResourceReadError::Io(error)))
            if !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::Unsupported
            ) =>
        {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                format!("{}, which cannot be read: {error}", named.describe()),
            ));
        }
        Some(Err(rspice_core::resource::ResourceReadError::Io(error))) => Some(error),
        None => None,
    };
    if let Some(kept) = rspice_core::device::pwl_file::registered_table(&named.path) {
        ResourceLimitError::ensure(
            ResourceKind::ExternalDataBytes,
            kept.bytes().len(),
            limits.max_external_data_bytes,
        )
        .map_err(|error| {
            PreparationError::from_parse(
                PreparationStage::SourceChecks,
                &named.describe(),
                rspice_core::netlist::ParseError::ResourceLimit(error).into(),
            )
        })?;
        return Ok(SealedTable::new(
            named.path.clone(),
            Arc::from(kept.bytes()),
        ));
    }
    let reason = if cfg!(target_arch = "wasm32") {
        format!(
            "{}, which the project does not store. A run in the browser reads only the tables \
             the project stores: import the file into a stimulus and drive the source with it.",
            named.describe()
        )
    } else if let Some(error) = missing {
        format!("{}, which cannot be read: {error}", named.describe())
    } else {
        format!(
            "{}, and this deck has no folder of its own to read it from",
            named.describe()
        )
    };
    Err(PreparationError::new(
        PreparationStage::SourceChecks,
        reason,
    ))
}

/// Refuse a deck whose sources name a table this run did not seal.
pub(super) fn cover(
    sealed: &[SealedTable],
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<(), PreparationError> {
    for named in named_tables(deck, limits, abort)? {
        if named.in_use && !sealed.iter().any(|table| table.path == named.path) {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                format!("{}, which is not kept with the run", named.describe()),
            ));
        }
    }
    Ok(())
}

/// Check carried tables against their digests and the run's limits; the
/// bytes they add to `total`.
pub(super) fn validate(
    tables: &[SealedTable],
    limits: ResourceLimits,
    total: &mut usize,
) -> Result<(), String> {
    let mut paths = std::collections::HashSet::new();
    for table in tables {
        if table.path.is_empty() {
            return Err("A table kept with the run has no path".into());
        }
        if !paths.insert(table.path.as_str()) {
            return Err(format!("Table '{}' is kept with the run twice", table.path));
        }
        if table.digest != table_digest(&table.bytes) {
            return Err(format!(
                "Table '{}' changed after the run kept it",
                table.path
            ));
        }
        ResourceLimitError::ensure(
            ResourceKind::ExternalDataBytes,
            table.bytes.len(),
            limits.max_external_data_bytes,
        )
        .map_err(|error| error.to_string())?;
        *total = total.saturating_add(table.bytes.len());
    }
    Ok(())
}

pub(super) fn table_digest(bytes: &[u8]) -> ContentDigest {
    rspice_vocabulary::canonical::content_digest("rspice.source-table/v1", bytes)
}

/// One run's hold on a path, and whether it put the table there: a table
/// something else already kept with the same bytes stays kept after the last
/// run lets it go.
struct Lease {
    digest: ContentDigest,
    holders: usize,
    kept_by_runs: bool,
}

fn leases() -> MutexGuard<'static, HashMap<String, Lease>> {
    static LEASES: OnceLock<Mutex<HashMap<String, Lease>>> = OnceLock::new();
    LEASES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Keep `tables` in memory for a run that solves until [`release`]. Runs in
/// one process share the tables kept, so a path one run holds is held again
/// by a run with the same bytes, and refused to a run with different ones.
pub(super) fn hold(tables: &[SealedTable]) -> Result<Vec<String>, String> {
    let mut leases = leases();
    let mut held = Vec::with_capacity(tables.len());
    for table in tables {
        match leases.get_mut(&table.path) {
            Some(lease) if lease.digest == table.digest => lease.holders += 1,
            Some(_) => {
                release_in(&mut leases, &held);
                return Err(format!(
                    "Table '{}' is held by another running simulation with different contents",
                    table.path
                ));
            }
            None => {
                let kept_already = rspice_core::device::pwl_file::registered_table(&table.path)
                    .is_some_and(|kept| kept.bytes() == &*table.bytes);
                if !kept_already {
                    rspice_core::device::pwl_file::register_table(
                        table.path.clone(),
                        Arc::clone(&table.bytes),
                    );
                }
                leases.insert(
                    table.path.clone(),
                    Lease {
                        digest: table.digest,
                        holders: 1,
                        kept_by_runs: !kept_already,
                    },
                );
            }
        }
        held.push(table.path.clone());
    }
    Ok(held)
}

/// Let go of the tables a [`hold`] kept.
pub(super) fn release(paths: &[String]) {
    if !paths.is_empty() {
        release_in(&mut leases(), paths);
    }
}

fn release_in(leases: &mut HashMap<String, Lease>, paths: &[String]) {
    for path in paths {
        let Some(lease) = leases.get_mut(path) else {
            continue;
        };
        lease.holders -= 1;
        if lease.holders == 0 {
            if lease.kept_by_runs {
                rspice_core::device::pwl_file::unregister_table(path);
            }
            leases.remove(path);
        }
    }
}
