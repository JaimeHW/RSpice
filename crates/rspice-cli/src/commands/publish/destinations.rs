//! Invocation-wide destination ownership, including reports written after results.
use crate::cli::CliError;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Reservations and their eventual writers share this identity. Only its
/// display name belongs in the user-facing collision diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Role(&'static str);

impl Role {
    pub(crate) const RESULT: Self = Self("result");
    pub(crate) const CHECKPOINT: Self = Self("checkpoint");
    pub(crate) const HDL_FILE: Self = Self("HDL file");
    pub(crate) const TRANSCRIPT: Self = Self("HDL transcript");
    pub(crate) const TIMINGS: Self = Self("timings");
    pub(crate) const REPORT: Self = Self("CI report");
    pub(crate) const MEASUREMENTS: Self = Self("measurement report");
    pub(crate) const SUMMARY: Self = Self("summary");
    pub(crate) const STORE: Self = Self("results store");
    pub(crate) const STORE_LOCK: Self = Self("store lock");
    pub(crate) const WAVE: Self = Self("wave");
    pub(crate) const BIAS: Self = Self("bias");
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<Destinations>>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub(crate) struct Destinations {
    state: Mutex<State>,
    pub(super) digests: std::sync::OnceLock<super::digests::Digests>,
}

#[derive(Default)]
struct State {
    stdout: Option<StreamClaim>,
    paths: HashMap<PathBuf, Role>,
    declared: HashMap<PathBuf, Role>,
    sources: HashSet<PathBuf>,
    bias_inputs: HashSet<PathBuf>,
    stores: HashSet<PathBuf>,
    directories: HashSet<PathBuf>,
    checkpoint_inputs: HashMap<PathBuf, bool>,
    collision: Option<String>,
    inventory: Option<Inventory>,
}

/// Keep the authored spelling alongside the alias key for a requested
/// receipt. A folded key need not be a readable name on every volume.
#[derive(Default)]
pub(crate) struct Inventory {
    pub sources: std::collections::BTreeMap<PathBuf, SourceStamp>,
    pub outputs: std::collections::BTreeMap<PathBuf, Role>,
}

/// Most inputs have retained, parsed text. For deferred files the registry
/// can instead check that a candidate did not change or disappear while
/// preflight was collecting the dependency graph.
#[derive(PartialEq, Eq)]
pub(crate) struct SourceStamp(Option<(u64, Option<std::time::SystemTime>)>);

impl SourceStamp {
    fn read(path: &Path) -> Result<Self, CliError> {
        match path.metadata() {
            Ok(metadata) => Ok(Self(Some((metadata.len(), metadata.modified().ok())))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self(None)),
            Err(source) => Err(CliError::InputReadError {
                path: path.to_owned(),
                source,
            }),
        }
    }
    pub fn verify(&self, path: &Path) -> Result<bool, CliError> {
        if self != &Self::read(path)? {
            return Err(CliError::InputReadError {
                path: path.to_owned(),
                source: std::io::Error::other("dependency changed during preparation"),
            });
        }
        Ok(self.0.is_some())
    }
}

impl Inventory {
    fn observe(&mut self, source: &Path) -> Result<(), CliError> {
        if !self.sources.contains_key(source) {
            self.sources
                .insert(source.to_owned(), SourceStamp::read(source)?);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum StreamClaim {
    Reserved,
    Written,
}

impl State {
    // Replacing a results store replaces the entire directory, including
    // entries whose own names differ from every published file. Index each
    // shared ancestor once instead of scanning all paths per coordinate.
    fn index(&mut self, path: &Path, store: bool) -> Result<(), CliError> {
        if store && self.directories.contains(path) {
            return self.reject(format!(
                "results store '{}' contains another input or output",
                path.display()
            ));
        }
        for parent in path.ancestors().skip(1) {
            if self.stores.contains(parent) {
                return self.reject(format!(
                    "'{}' is inside the results store '{}'",
                    path.display(),
                    parent.display()
                ));
            }
            if self.directories.contains(parent) {
                break;
            }
            self.directories.insert(parent.to_owned());
        }
        Ok(())
    }

    fn reject<T>(&mut self, message: String) -> Result<T, CliError> {
        self.collision = Some(message.clone());
        Err(conflict(message))
    }

    fn validate(&mut self, key: &Path, role: Role) -> Result<(), CliError> {
        self.index(key, role == Role::STORE)?;
        if self.sources.contains(key)
            || (role != Role::BIAS && self.bias_inputs.contains(key))
            || self
                .checkpoint_inputs
                .get(key)
                .is_some_and(|renewable| role != Role::CHECKPOINT || !renewable)
        {
            return self.reject(format!("{role} would overwrite source '{}'", key.display()));
        }
        if let Some(previous) = self
            .paths
            .get(key)
            .or_else(|| self.declared.get(key).filter(|owner| **owner != role))
        {
            return self.reject(format!(
                "{role} collides with {previous} at '{}'",
                key.display()
            ));
        }
        Ok(())
    }
}

pub(crate) struct DestinationScope {
    previous: Option<Arc<Destinations>>,
}

impl Drop for DestinationScope {
    fn drop(&mut self) {
        ACTIVE.with(|active| *active.borrow_mut() = self.previous.take());
    }
}

fn key(path: &Path) -> std::io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    // An existing Windows file can also be reached by its 8.3 basename.
    // Resolving only its parent leaves those spellings distinct and lets an
    // output replace a protected source. Resolve the existing entry first,
    // preserving leaf symlinks: atomic replacement owns the link, not its target.
    #[cfg(windows)]
    let absolute = match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) if !metadata.file_type().is_symlink() => absolute.canonicalize()?,
        Ok(_) => absolute,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => absolute,
        Err(error) => return Err(error),
    };
    // Resolve existing directory aliases without requiring a destination to
    // exist. Atomic replacement owns a directory entry, not a hard-link inode.
    // Do this before collapsing `..`: on Unix, link/../file refers to the
    // parent of the directory the link reaches, not the link's own parent.
    let mut resolved = absolute.clone();
    let mut parent = absolute.parent();
    while let Some(candidate) = parent {
        if let Ok(canonical) = candidate.canonicalize() {
            if let Ok(suffix) = absolute.strip_prefix(candidate) {
                resolved = canonical.join(suffix);
            }
            break;
        }
        parent = candidate.parent();
    }
    let mut normalized = PathBuf::new();
    for component in resolved.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    #[cfg(windows)]
    {
        normalized = PathBuf::from(normalized.to_string_lossy().to_lowercase());
    }
    #[cfg(target_os = "macos")]
    {
        // The default APFS and HFS+ namespaces ignore case and canonical
        // Unicode spelling. Fold even a missing leaf: probing the volume by
        // creating a temporary name would itself write during admission.
        use unicode_normalization::UnicodeNormalization as _;
        normalized = PathBuf::from(
            normalized
                .to_string_lossy()
                .nfd()
                .flat_map(char::to_uppercase)
                .flat_map(char::to_lowercase)
                .nfd()
                .collect::<String>(),
        );
    }
    Ok(normalized)
}

fn conflict(message: String) -> CliError {
    CliError::InvalidArgument {
        message,
        suggestion: Some(
            "choose output destinations distinct from each other and from source files".into(),
        ),
    }
}

/// Refuse to replace any source directory entry with a generated artifact.
/// Directory aliases and Windows case folding use the same rules as outputs.
pub(crate) fn protect_sources<'a>(
    output: &Path,
    sources: impl IntoIterator<Item = &'a Path>,
) -> Result<(), CliError> {
    let output_key = key(output).map_err(|error| CliError::output_error(output, error))?;
    for source in sources {
        let source_key = key(source).map_err(|error| CliError::InputReadError {
            path: source.to_path_buf(),
            source: error,
        })?;
        if output_key == source_key {
            return Err(CliError::InvalidArgument {
                message: format!(
                    "output '{}' would overwrite source '{}'",
                    output.display(),
                    source.display()
                ),
                suggestion: Some("choose an output path distinct from every source file".into()),
            });
        }
    }
    Ok(())
}

/// A result can be a file accessed through a symlink or a store directory.
/// Preserve both the named input and the bytes the reader will open. A
/// store owns its whole tree, including files it has not written yet.
pub(crate) fn protect_result_source(output: &Path, input: &Path) -> Result<(), CliError> {
    let read_error = |source| CliError::InputReadError {
        path: input.to_owned(),
        source,
    };
    let canonical = input.canonicalize().map_err(read_error)?;
    protect_sources(output, [input, &canonical])?;
    if canonical.is_dir() {
        let root = key(&canonical).map_err(read_error)?;
        let destination = key(output).map_err(|error| CliError::output_error(output, error))?;
        if destination.starts_with(root) {
            return Err(conflict(format!(
                "output '{}' is inside source results store '{}'",
                output.display(),
                input.display()
            )));
        }
        // A store member itself may be a link to a file outside the tree.
        use rspice_results_store::StoreDir;
        for member in [
            input.join(StoreDir::MANIFEST),
            input.join(StoreDir::segment_name(0)),
        ] {
            match member.canonicalize() {
                Ok(target) => protect_sources(output, [target.as_path()])?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(CliError::InputReadError {
                        path: member,
                        source,
                    });
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn begin(
    declared: &[(Role, &Path)],
    reports: &[(Role, &Path)],
) -> Result<(Arc<Destinations>, DestinationScope), CliError> {
    let registry = Arc::new(Destinations::default());
    let mut known = HashMap::new();
    for &(role, path) in declared.iter().chain(reports) {
        let key = key(path).map_err(|error| CliError::output_error(path, error))?;
        if let Some(previous) = known.insert(key, role) {
            return Err(conflict(format!(
                "{role} and {previous} share output destination '{}'",
                path.display()
            )));
        }
    }
    for &(role, path) in reports {
        registry.claim(path, role)?;
    }
    {
        let mut state = registry.lock()?;
        for (path, role) in known {
            state.index(&path, false)?;
            state.declared.insert(path, role);
        }
    }
    let scope = enter(registry.clone());
    Ok((registry, scope))
}

pub(crate) fn current() -> Option<Arc<Destinations>> {
    ACTIVE.with(|active| active.borrow().clone())
}

pub(crate) fn enter(registry: Arc<Destinations>) -> DestinationScope {
    let previous = ACTIVE.with(|active| active.borrow_mut().replace(registry));
    DestinationScope { previous }
}

impl Destinations {
    pub(crate) fn begin_inventory(&self, paths: &[(Role, &Path)]) -> Result<(), CliError> {
        let mut state = self.lock()?;
        let mut inventory = Inventory::default();
        for &(role, path) in paths {
            if role != Role::SUMMARY {
                inventory.outputs.insert(path.to_owned(), role);
            }
        }
        state.inventory = Some(inventory);
        self.record_digests();
        Ok(())
    }

    /// An index can reference hashes of its staged members without building
    /// the input inventory ordinary run receipts need.
    pub(crate) fn record_digests(&self) {
        self.digests.get_or_init(Default::default);
    }

    pub(crate) fn published_digests(&self, outputs: &[PathBuf]) -> Vec<serde_json::Value> {
        self.digests
            .get()
            .map_or_else(Vec::new, |digests| digests.published(outputs))
    }

    pub(crate) fn take_inventory(&self) -> Result<Inventory, CliError> {
        self.lock()?
            .inventory
            .take()
            .ok_or_else(|| CliError::InternalError {
                message: "missing preparation inventory".into(),
            })
    }

    pub(crate) fn reserve_stdout(&self) -> Result<(), CliError> {
        self.lock()?.stdout = Some(StreamClaim::Reserved);
        Ok(())
    }

    pub(crate) fn wrote_stdout(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| matches!(s.stdout, Some(StreamClaim::Written)))
    }

    /// Protect the root and configuration before the parser can fail. Once
    /// parsed, the engine adds the dependency graph for each coordinate.
    pub(crate) fn protect_inputs(
        &self,
        config: &crate::cli::Config,
        input: &Path,
    ) -> Result<(), CliError> {
        for path in config.source_paths() {
            self.protect(path)?;
        }
        if !crate::commands::is_stdin(input) {
            self.protect(input)?;
            match input.canonicalize() {
                Ok(canonical) => self.protect(&canonical)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(CliError::InputReadError {
                        path: input.to_owned(),
                        source,
                    });
                }
            }
        }
        Ok(())
    }

    /// Resume state may only be replaced by an explicitly requested checkpoint
    /// at the same path. Ordinary artifacts and reports never own this input.
    pub(crate) fn protect_checkpoint(
        &self,
        source: &Path,
        renewal: Option<&Path>,
    ) -> Result<(), CliError> {
        let source_key = key(source).map_err(|error| CliError::InputReadError {
            path: source.to_path_buf(),
            source: error,
        })?;
        let renewable = renewal
            .map(key)
            .transpose()
            .map_err(|error| CliError::output_error(renewal.unwrap_or(source), error))?
            .is_some_and(|path| path == source_key);
        let mut state = self.lock()?;
        state.index(&source_key, false)?;
        if let Some(inventory) = &mut state.inventory {
            inventory.observe(source)?;
        }
        let conflict_role = state.paths.get(&source_key).or_else(|| {
            state
                .declared
                .get(&source_key)
                .filter(|role| !renewable || **role != Role::CHECKPOINT)
        });
        if let Some(role) = conflict_role {
            let message = format!(
                "{role} would overwrite checkpoint source '{}'",
                source.display()
            );
            state.collision = Some(message.clone());
            return Err(conflict(message));
        }
        state
            .checkpoint_inputs
            .entry(source_key)
            .and_modify(|allowed| *allowed &= renewable)
            .or_insert(renewable);
        Ok(())
    }

    /// Reading a source more than once is valid; replacing it with output is not.
    pub(crate) fn protect(&self, source: &Path) -> Result<(), CliError> {
        self.protect_file(source, false)
    }

    fn protect_file(&self, source: &Path, bias: bool) -> Result<(), CliError> {
        let source_key = key(source).map_err(|error| CliError::InputReadError {
            path: source.to_path_buf(),
            source: error,
        })?;
        let mut state = self.lock()?;
        state.index(&source_key, false)?;
        if let Some(inventory) = &mut state.inventory {
            inventory.observe(source)?;
        }
        if let Some(role) = state.paths.get(&source_key).or_else(|| {
            state
                .declared
                .get(&source_key)
                .filter(|role| !bias || **role != Role::BIAS)
        }) {
            let message = format!("{role} would overwrite source '{}'", source.display());
            state.collision = Some(message.clone());
            return Err(conflict(message));
        }
        if bias {
            state.bias_inputs.insert(source_key);
        } else {
            state.sources.insert(source_key);
        }
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, CliError> {
        self.state.lock().map_err(|_| CliError::InternalError {
            message: "output destination registry was poisoned".into(),
        })
    }

    /// Preflight every known derivative of the paths named on the command
    /// line. Publication still claims each file exactly once.
    pub(crate) fn reserve(&self, path: &Path, role: Role) -> Result<(), CliError> {
        let key = key(path).map_err(|error| CliError::output_error(path, error))?;
        let mut state = self.lock()?;
        state.validate(&key, role)?;
        if role == Role::STORE {
            state.stores.insert(key.clone());
        }
        if let Some(inventory) = &mut state.inventory {
            inventory.outputs.insert(path.to_owned(), role);
        }
        state.declared.entry(key).or_insert(role);
        Ok(())
    }

    fn claim(&self, path: &Path, role: Role) -> Result<(), CliError> {
        let key = key(path).map_err(|error| CliError::output_error(path, error))?;
        let mut state = self.lock()?;
        state.validate(&key, role)?;
        state.paths.insert(key, role);
        Ok(())
    }

    /// A control script's file may not take a path the invocation declared,
    /// even when the run publishes its results under names tagged from it.
    fn refuse_declared(&self, path: &Path) -> Result<(), CliError> {
        let key = key(path).map_err(|error| CliError::output_error(path, error))?;
        let mut state = self.lock()?;
        if let Some(previous) = state.declared.get(&key) {
            let message = format!(
                "control file collides with {previous} at '{}'",
                path.display()
            );
            state.collision = Some(message.clone());
            return Err(conflict(message));
        }
        Ok(())
    }

    pub(crate) fn finish(&self) -> Result<(), CliError> {
        match self.lock()?.collision.clone() {
            Some(message) => Err(conflict(message)),
            None => Ok(()),
        }
    }
}

pub(crate) fn protect(source: &Path) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.protect(source))
}

pub(crate) fn refuse_declared(path: &Path) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.refuse_declared(path))
}

/// A bare dash has stream semantics only inside a run which explicitly
/// reserved stdout for its one table. A path such as ./- remains a file.
pub(super) fn claim_stdout(path: &Path) -> Result<bool, CliError> {
    if path.as_os_str() != "-" {
        return Ok(false);
    }
    let Some(registry) = current() else {
        return Ok(false);
    };
    let mut state = registry.lock()?;
    match state.stdout {
        None => Ok(false),
        Some(StreamClaim::Reserved) => {
            state.stdout = Some(StreamClaim::Written);
            Ok(true)
        }
        Some(StreamClaim::Written) => state.reject("cannot send multiple tables to stdout".into()),
    }
}

pub(crate) fn claim(path: &Path) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.claim(path, Role::RESULT))
}

pub(crate) fn protect_bias(path: &Path) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.protect_file(path, true))
}

pub(crate) fn claim_deck_output(path: &Path, role: Role) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.claim(path, role))
}

pub(crate) fn claim_checkpoint(path: &Path) -> Result<(), CliError> {
    current().map_or(Ok(()), |registry| registry.claim(path, Role::CHECKPOINT))
}

#[cfg(test)]
#[test]
fn dependency_disappearance_or_size_change_invalidates_observation() {
    let path =
        std::env::temp_dir().join(format!("rspice-inventory-{}-stamp.inc", std::process::id()));
    std::fs::write(&path, "first").unwrap();
    let stamp = SourceStamp::read(&path).unwrap();
    assert!(stamp.verify(&path).unwrap());
    std::fs::write(&path, "changed").unwrap();
    assert!(stamp.verify(&path).is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(stamp.verify(&path).is_err());
}
