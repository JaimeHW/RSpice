//! The compiled-module store: every Verilog-A module compiled here, filed
//! under what it was compiled from.
//!
//! Spectre and ADS keep the AHDL they compile between sessions and compile a
//! module again only when its text changes. Here a module is filed under a
//! digest of exactly what decides its artifact: the text of every file its
//! compile reads, each under the name the compile reads it by, the module,
//! and the compiler options. A path on disk, a project, a cell or a bundle
//! never enters it, so a moved project, a copied cell and a second test of
//! one design all find the module the first compile filed. The compiler
//! build and the target name the file it is kept in, so one build never
//! reads another's.
//!
//! A session memo sits in front of the disk: a Compile fills it, the Run that
//! follows reads it, and the disk is read once per module per session. What
//! is kept is what loading needs: the sealed artifact a run installs, the
//! compile's report beside it, and the names of the module's card terminals,
//! which a run checks against the instance it binds.
//!
//! A deck run from the command line names its sources by their files. Its
//! modules are filed under the name and text of the file the deck names, the
//! module, and what the deck gives the compile; every file the compile read
//! is kept beside the module by where it lies from that file's folder, and a
//! run that finds the module reads them again to check them. A deck moved
//! with its sources finds what its first run filed.
//!
//! Beside the modules the store keeps which modules each source declares, so
//! a run that finds the modules it needs does not parse the source to learn
//! their names.
//!
//! The browser keeps the memo and no disk.

use super::veriloga_record;
use rspice_veriloga::{CompilerOptions, ExternalCell, RuntimeCompileReport};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, OnceLock};

/// What a compiled module is filed under: a digest of exactly what decides
/// its artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CompiledModuleKey([u8; 32]);

fn frame(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

impl CompiledModuleKey {
    /// `module`, compiled from `root` and the files its compile reads
    /// (`closure`, each as the compile names it, with its text), searching
    /// `include_paths`, under `options`.
    ///
    /// The cells `options` offers the design are not part of it: a module
    /// whose design builds no leaf from them compiles alike against any, and
    /// one that does is filed under [`Self::with_cells`].
    pub fn new<'a>(
        root: &str,
        closure: impl IntoIterator<Item = (&'a str, &'a str)>,
        include_paths: &[String],
        module: &str,
        options: &CompilerOptions,
    ) -> Self {
        // Every option, so one added to the compiler cannot be left out.
        let CompilerOptions {
            enable_ams,
            include_paths: option_include_paths,
            defines,
            undefines,
            string_overrides,
            discard_output_tasks,
            limexp,
            discipline_resolution,
            wreal_resolution,
            external_cells: _,
            delay_select,
            equation_per_statement,
            terminal_charges,
            icarus_extensions,
            icarus_parameter_widths,
            icarus_real_wire,
            recursive_module_limit,
            default_time_scale,
        } = options;
        let mut hash = blake3::Hasher::new();
        frame(&mut hash, b"rspice.compiled-module/v1");
        if *terminal_charges {
            frame(&mut hash, b"terminal-charges");
        }
        if *icarus_extensions {
            frame(&mut hash, b"icarus-procedural-selects");
        }
        if *icarus_parameter_widths {
            frame(&mut hash, b"icarus-parameter-widths");
        }
        if *icarus_real_wire {
            frame(&mut hash, b"icarus-real-wire");
        }
        if let Some(limit) = recursive_module_limit {
            frame(&mut hash, b"recursive-module-limit");
            frame(&mut hash, &limit.to_le_bytes());
        }
        if let Some(scale) = default_time_scale {
            frame(&mut hash, b"default-time-scale");
            frame(&mut hash, &scale.unit_exponent().to_le_bytes());
            frame(&mut hash, &scale.precision_exponent().to_le_bytes());
        }
        frame(&mut hash, root.as_bytes());
        let mut files = 0_u64;
        for (name, text) in closure {
            frame(&mut hash, name.as_bytes());
            frame(&mut hash, text.as_bytes());
            files += 1;
        }
        frame(&mut hash, &files.to_le_bytes());
        frame(&mut hash, &(include_paths.len() as u64).to_le_bytes());
        for path in include_paths {
            frame(&mut hash, path.as_bytes());
        }
        frame(
            &mut hash,
            &(option_include_paths.len() as u64).to_le_bytes(),
        );
        for path in option_include_paths {
            frame(&mut hash, path.to_string_lossy().as_bytes());
        }
        frame(&mut hash, &(defines.len() as u64).to_le_bytes());
        for (name, value) in defines {
            frame(&mut hash, name.as_bytes());
            match value {
                Some(value) => {
                    frame(&mut hash, b"=");
                    frame(&mut hash, value.as_bytes());
                }
                None => frame(&mut hash, b""),
            }
        }
        frame(&mut hash, &(undefines.len() as u64).to_le_bytes());
        for name in undefines {
            frame(&mut hash, name.as_bytes());
        }
        if let Some(identity) = string_overrides.identity() {
            frame(&mut hash, b"spectrum-argument");
            frame(&mut hash, identity);
        }
        frame(
            &mut hash,
            &[
                u8::from(*enable_ams),
                u8::from(*discard_output_tasks),
                u8::from(*equation_per_statement),
            ],
        );
        frame(&mut hash, limexp.keyword().as_bytes());
        if *discipline_resolution == rspice_veriloga::connect::ResolutionMode::Detail {
            frame(&mut hash, b"discipline-resolution-detail-v1");
        }
        frame(&mut hash, format!("{wreal_resolution:?}").as_bytes());
        frame(&mut hash, format!("{delay_select:?}").as_bytes());
        frame(&mut hash, module.as_bytes());
        Self(*hash.finalize().as_bytes())
    }

    /// A key over `fields`, each framed apart, under `domain`: for a route
    /// whose compile is decided by fields of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn of_fields<'a>(domain: &str, fields: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let mut hash = blake3::Hasher::new();
        frame(&mut hash, domain.as_bytes());
        let mut count = 0_u64;
        for field in fields {
            frame(&mut hash, field);
            count += 1;
        }
        frame(&mut hash, &count.to_le_bytes());
        Self(*hash.finalize().as_bytes())
    }

    /// This key for a compile that `context`, named `label`, also decides:
    /// which files of the closure a compilation unit reads as its roots,
    /// for one.
    #[must_use]
    pub fn with_context(self, label: &str, context: &[u8]) -> Self {
        let mut hash = blake3::Hasher::new();
        frame(&mut hash, b"rspice.compiled-module.context/v1");
        frame(&mut hash, &self.0);
        frame(&mut hash, label.as_bytes());
        frame(&mut hash, context);
        Self(*hash.finalize().as_bytes())
    }

    /// This key for a design that builds leaves from `cells`.
    #[must_use]
    pub fn with_cells(self, cells: Option<&[ExternalCell]>) -> Self {
        let mut hash = blake3::Hasher::new();
        frame(&mut hash, b"rspice.compiled-module.cells/v1");
        frame(&mut hash, &self.0);
        match super::veriloga_cache::cells_table_identity(cells) {
            Some(cells) => frame(&mut hash, &cells),
            None => frame(&mut hash, b""),
        }
        Self(*hash.finalize().as_bytes())
    }

    /// The key as hexadecimal text.
    pub fn to_hex(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Input dependencies read by `$sdf_annotate`, retained at compile time so
/// preparing a run does not reopen its sealed model just to find a file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdfInputs {
    pub paths: Vec<String>,
    pub dynamic: bool,
}

impl SdfInputs {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.dynamic
    }

    pub fn of(plan: &rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan) -> Self {
        use rspice_veriloga::canonical_ir::digital::{
            DigitalSystemArgument as Arg, DigitalSystemCallKind,
        };
        let mut inputs = Self::default();
        for site in plan
            .system_calls
            .iter()
            .filter(|site| site.kind == DigitalSystemCallKind::SdfAnnotate)
        {
            // Argument 3 is an optional configuration file. The log is an output.
            for index in [0, 2] {
                match site.arguments.get(index) {
                    Some(Arg::String(path)) if !path.is_empty() => {
                        inputs.paths.push(path.to_string())
                    }
                    None | Some(Arg::Empty | Arg::String(_)) => {}
                    _ => inputs.dynamic = true,
                }
            }
        }
        inputs.paths.sort_unstable();
        inputs.paths.dedup();
        inputs
    }
}

/// What a stored module keeps beside its sealed artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredParts {
    module_name: String,
    fingerprint: [u8; 32],
    payload_hash: [u8; 32],
    abi: rspice_veriloga::RuntimeAbiSummary,
    targets: rspice_veriloga::RuntimeTargetQualifications,
    specialist: rspice_veriloga::specialist::SpecialistReport,
    diagnostics: Vec<rspice_veriloga::CompileDiagnostic>,
    card_terminals: Vec<String>,
    has_leaves: bool,
    sdf_inputs: SdfInputs,
}

/// One compiled module, as the store keeps it.
#[derive(Debug)]
pub struct StoredModule {
    /// The model and canonical IR, sealed as a run installs them
    /// ([`super::seal_veriloga_artifact`]).
    sealed: Arc<[u8]>,
    parts: StoredParts,
}

impl StoredModule {
    /// Seal `report` for the store.
    fn of_report(report: &RuntimeCompileReport) -> Result<Self, String> {
        let sealed = super::seal_veriloga_artifact(&report.model, &report.canonical_ir)?;
        Ok(Self {
            parts: StoredParts {
                module_name: report.model.name.to_string(),
                fingerprint: sealed.fingerprint,
                payload_hash: sealed_payload_hash(&sealed.bytes),
                abi: report.abi.clone(),
                targets: report.targets.clone(),
                specialist: report.specialist.clone(),
                diagnostics: report.diagnostics.clone(),
                card_terminals: card_terminal_names(&report.canonical_ir),
                has_leaves: !report.canonical_ir.hir.external_leaves.is_empty(),
                sdf_inputs: SdfInputs::of(&report.canonical_ir.digital),
            },
            sealed: sealed.bytes.into(),
        })
    }

    /// The model and canonical IR, sealed as a run installs them.
    pub fn sealed_bytes(&self) -> &Arc<[u8]> {
        &self.sealed
    }

    /// The fingerprint the artifact was sealed with.
    pub const fn fingerprint(&self) -> [u8; 32] {
        self.parts.fingerprint
    }

    /// [`sealed_payload_hash`] of the sealed artifact, taken once when it was
    /// sealed.
    pub const fn payload_hash(&self) -> [u8; 32] {
        self.parts.payload_hash
    }

    pub fn module_name(&self) -> &str {
        &self.parts.module_name
    }

    /// The nodes an instance card binds, one name per node, in card order.
    pub fn card_terminal_names(&self) -> &[String] {
        &self.parts.card_terminals
    }

    /// Whether the module's design builds leaves from the deck's cells.
    pub const fn has_external_leaves(&self) -> bool {
        self.parts.has_leaves
    }

    pub fn sdf_inputs(&self) -> &SdfInputs {
        &self.parts.sdf_inputs
    }

    /// What the compile's specialist analysis found: the instances the
    /// design binds, among the rest.
    pub const fn specialist(&self) -> &rspice_veriloga::specialist::SpecialistReport {
        &self.parts.specialist
    }

    /// The compiled module's runtime interface.
    pub const fn abi(&self) -> &rspice_veriloga::RuntimeAbiSummary {
        &self.parts.abi
    }

    /// The compile's report, with the model and canonical IR opened from the
    /// sealed artifact. The products a run never executes (generated Rust)
    /// are not kept, and a module read back took no compile time.
    pub fn report(&self) -> Result<RuntimeCompileReport, String> {
        let (model, canonical_ir) = super::open_sealed_veriloga_artifact(&self.sealed)?;
        Ok(RuntimeCompileReport {
            model,
            canonical_ir,
            abi: self.parts.abi.clone(),
            targets: self.parts.targets.clone(),
            generated_rust: None,
            specialist: self.parts.specialist.clone(),
            diagnostics: self.parts.diagnostics.clone(),
            metrics: Default::default(),
        })
    }

    fn retained_bytes(&self) -> usize {
        self.sealed
            .len()
            .saturating_add(veriloga_record::encoded_len(&self.parts).unwrap_or(0))
    }
}

/// The digest that vouches for a sealed artifact's bytes wherever they
/// travel: whoever receives them checks them against it before opening them.
pub fn sealed_payload_hash(sealed: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    frame(&mut hash, b"rspice.sealed-veriloga-artifact/v1");
    hash.update(sealed);
    *hash.finalize().as_bytes()
}

/// The nodes an instance card of the module `canonical_ir` describes binds,
/// one name per node, in card order.
///
/// Each terminal is one node, except a logic vector's: that one terminal
/// carries the whole signal, and the engine's boundary lays it out as one
/// net per bit, most significant first as declared, so it reads `mode[1]`,
/// `mode[0]` as a bus pin's members do.
pub fn card_terminal_names(
    canonical_ir: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
) -> Vec<String> {
    super::boundary_port_layout(canonical_ir)
        .into_iter()
        .flat_map(|port| match port.range {
            Some(range) if port.conductors > 1 => range
                .indices_msb_first()
                .map(|bit| format!("{}[{bit}]", port.name))
                .collect(),
            _ => vec![port.name],
        })
        .collect()
}

type Memo = crate::resource::BoundedCache<CompiledModuleKey, Arc<StoredModule>>;

fn memo() -> &'static Mutex<Memo> {
    static MEMO: OnceLock<Mutex<Memo>> = OnceLock::new();
    MEMO.get_or_init(Default::default)
}

fn remember(key: CompiledModuleKey, module: Arc<StoredModule>, memory: usize) -> Arc<StoredModule> {
    let bytes = module.retained_bytes();
    memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert_or_get(key, module, bytes, memory)
}

/// Where the store keeps its files: none in the browser.
#[cfg(not(target_arch = "wasm32"))]
fn store_root() -> Option<std::path::PathBuf> {
    Some(super::veriloga_cache::veriloga_cache_root())
}

#[cfg(target_arch = "wasm32")]
fn store_root() -> Option<std::path::PathBuf> {
    None
}

/// The module filed under `key` that this session already holds in memory,
/// and `None` when it would have to be read from the disk or compiled. Keys
/// are as for [`stored_compiled_module`].
pub fn remembered_compiled_module(
    key: CompiledModuleKey,
    cells: Option<&[ExternalCell]>,
) -> Option<Arc<StoredModule>> {
    let remembered = |key| {
        memo()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_cloned(&key)
    };
    remembered(key)
        .filter(|module: &Arc<StoredModule>| !module.has_external_leaves())
        .or_else(|| remembered(key.with_cells(cells)))
}

/// The module filed under `key`, from this session's memo, else from the disk
/// (and then remembered while `memory` bytes hold it); `None` when neither
/// has it.
///
/// A key made without cells ([`CompiledModuleKey::new`]) finds a module whose
/// design builds no leaf; one whose design does is found under
/// `key.with_cells(cells)`, which is tried next.
pub fn stored_compiled_module(
    key: CompiledModuleKey,
    cells: Option<&[ExternalCell]>,
    memory: usize,
) -> Option<Arc<StoredModule>> {
    stored_in(store_root().as_deref(), key, cells, memory)
}

fn stored_in(
    root: Option<&std::path::Path>,
    key: CompiledModuleKey,
    cells: Option<&[ExternalCell]>,
    memory: usize,
) -> Option<Arc<StoredModule>> {
    stored_under(root, key, memory)
        .filter(|module| !module.has_external_leaves())
        .or_else(|| stored_under(root, key.with_cells(cells), memory))
}

fn stored_under(
    root: Option<&std::path::Path>,
    key: CompiledModuleKey,
    memory: usize,
) -> Option<Arc<StoredModule>> {
    if let Some(module) = memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_cloned(&key)
    {
        return Some(module);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(module) = root.and_then(|root| disk::load(root, key)) {
        return Some(remember(key, Arc::new(module), memory));
    }
    // The browser keeps no disk to read from.
    let _ = (root, memory);
    None
}

/// File the module `report` holds, compiled under `key` with the design
/// offered `cells`, in the memo and on disk, and return it as filed.
///
/// A disk that cannot spare the room keeps it out of the disk; the module is
/// still returned, and remembered while `memory` bytes hold it.
pub fn store_compiled_module(
    key: CompiledModuleKey,
    cells: Option<&[ExternalCell]>,
    report: &RuntimeCompileReport,
    memory: usize,
) -> Result<Arc<StoredModule>, String> {
    store_in(store_root().as_deref(), key, cells, report, memory)
}

fn store_in(
    root: Option<&std::path::Path>,
    key: CompiledModuleKey,
    cells: Option<&[ExternalCell]>,
    report: &RuntimeCompileReport,
    memory: usize,
) -> Result<Arc<StoredModule>, String> {
    let module = StoredModule::of_report(report)?;
    let key = if module.has_external_leaves() {
        key.with_cells(cells)
    } else {
        key
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(root) = root {
        disk::save(root, key, &module);
    }
    let _ = root;
    Ok(remember(key, Arc::new(module), memory))
}

/// Forget every module, and every source's declared modules, this session
/// remembers. The disk keeps them.
pub fn forget_remembered_compiled_modules() {
    memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    declaration_memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// The modules each root of a source declares, in root order.
pub type DeclaredModules = Arc<[Vec<String>]>;

type DeclarationMemo = crate::resource::BoundedCache<CompiledModuleKey, DeclaredModules>;

fn declaration_memo() -> &'static Mutex<DeclarationMemo> {
    static MEMO: OnceLock<Mutex<DeclarationMemo>> = OnceLock::new();
    MEMO.get_or_init(Default::default)
}

/// Where the modules a source declares are filed: apart from every compile
/// of it, the one that names no module included.
fn declarations_key(key: CompiledModuleKey) -> CompiledModuleKey {
    key.with_context("declared modules", &[])
}

fn remember_declarations(
    key: CompiledModuleKey,
    modules: DeclaredModules,
    memory: usize,
) -> DeclaredModules {
    let bytes = modules
        .iter()
        .flatten()
        .map(|module| module.len() + std::mem::size_of::<String>())
        .sum::<usize>()
        + modules.len() * std::mem::size_of::<Vec<String>>();
    declaration_memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert_or_get(key, modules, bytes, memory)
}

/// The modules each root of a source declares, in root order, as
/// [`file_declared_modules`] filed them under `key`, the key a compile of
/// the source that names no module (`""`) is filed under: from this
/// session's memo, else from the disk, and then remembered while `memory`
/// bytes hold them.
pub fn declared_modules(key: CompiledModuleKey, memory: usize) -> Option<DeclaredModules> {
    declared_in(store_root().as_deref(), key, memory)
}

fn declared_in(
    root: Option<&std::path::Path>,
    key: CompiledModuleKey,
    memory: usize,
) -> Option<DeclaredModules> {
    let key = declarations_key(key);
    if let Some(modules) = declaration_memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_cloned(&key)
    {
        return Some(modules);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(modules) = root.and_then(|root| disk::load_declarations(root, key)) {
        return Some(remember_declarations(key, modules.into(), memory));
    }
    // The browser keeps no disk to read from.
    let _ = (root, memory);
    None
}

/// File `modules`, those each root of a source declares in root order,
/// under `key` as [`declared_modules`] reads them.
pub fn file_declared_modules(
    key: CompiledModuleKey,
    modules: Vec<Vec<String>>,
    memory: usize,
) -> DeclaredModules {
    file_declared_in(store_root().as_deref(), key, modules, memory)
}

fn file_declared_in(
    root: Option<&std::path::Path>,
    key: CompiledModuleKey,
    modules: Vec<Vec<String>>,
    memory: usize,
) -> DeclaredModules {
    let key = declarations_key(key);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(root) = root {
        disk::save_declarations(root, key, &modules);
    }
    let _ = root;
    remember_declarations(key, modules.into(), memory)
}

/// A file a deck's compile read from disk: its name, with its length and a
/// digest of its bytes. The name is where the file lies from the folder of
/// the file the deck names, `./` then `/`-separated, or its full path when
/// it lies outside that folder.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoredSourceFile {
    pub(super) name: String,
    /// Path as it appears in a located plan, for relocation on a disk hit.
    pub(super) origin: Option<String>,
    pub(super) byte_len: u64,
    pub(super) content_hash: [u8; 32],
}

/// What a module a deck compiled keeps beside its sealed artifact.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct DeckParts {
    pub(super) module_name: String,
    /// The fingerprint the artifact was sealed with.
    pub(super) fingerprint: [u8; 32],
    /// Every file the compile read.
    pub(super) files: Vec<StoredSourceFile>,
    /// What the compile found, each naming its file as `files` do.
    pub(super) diagnostics: Vec<rspice_veriloga::SourceCompileDiagnostic>,
}

/// A module a deck compiled from files on disk, as the store keeps it: the
/// model and canonical IR sealed as a run installs them, and its parts.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(super) struct StoredDeckModule<'a> {
    pub(super) sealed: &'a [u8],
    pub(super) parts: DeckParts,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use disk::{deck_module_path, open_deck_module, store_deck_module};

/// The disk side: one file a module, and one a source's declared modules, in
/// the directory the native images share, under the same room rule
/// ([`super::veriloga_cache::make_room`]).
#[cfg(not(target_arch = "wasm32"))]
mod disk {
    use super::super::veriloga_cache::{
        DECK_MODULE_MAGIC, DECLARATIONS_MAGIC, MODULE_MAGIC, RECORD_HEADER_BYTES,
        VERILOGA_CACHE_MODULE_EXTENSION, make_room, read_store_file, remove_cache_file,
        sealed_payload, sealing_header, touch_cache_file, veriloga_compiler_identity,
        write_cache_file_atomically,
    };
    use super::{
        CompiledModuleKey, DeckParts, StoredDeckModule, StoredModule, StoredParts,
        StoredSourceFile, veriloga_record,
    };
    use std::path::{Path, PathBuf};

    /// Where the module filed under `key` lives: the name carries the
    /// compiler build and the target, which is what keeps one build's files
    /// from another's.
    pub(super) fn path(root: &Path, key: CompiledModuleKey) -> PathBuf {
        let mut hasher = blake3::Hasher::new();
        hasher.update(veriloga_compiler_identity());
        hasher.update(b"\0module\0");
        hasher.update(key.as_bytes());
        root.join(format!(
            "{}.{VERILOGA_CACHE_MODULE_EXTENSION}",
            hasher.finalize().to_hex()
        ))
    }

    /// Where the module a deck compiled, filed under `key`, lives.
    pub(in super::super) fn deck_module_path(root: &Path, key: CompiledModuleKey) -> PathBuf {
        path(root, key)
    }

    /// The payload: the sealed artifact's length and bytes, then `parts`.
    fn payload(sealed: &[u8], parts: &impl serde::Serialize) -> Result<Vec<u8>, String> {
        let parts = veriloga_record::encode(parts)
            .map_err(|error| format!("failed to encode a stored Verilog-A module: {error}"))?;
        let mut payload = Vec::with_capacity(8 + sealed.len() + parts.len());
        payload.extend_from_slice(&(sealed.len() as u64).to_le_bytes());
        payload.extend_from_slice(sealed);
        payload.extend_from_slice(&parts);
        Ok(payload)
    }

    /// A payload's sealed artifact and parts.
    fn split<P: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<(&[u8], P), String> {
        let truncated = || "it is truncated".to_owned();
        let length = payload
            .get(..8)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map(u64::from_le_bytes)
            .and_then(|length| usize::try_from(length).ok())
            .ok_or_else(truncated)?;
        let end = length.checked_add(8).ok_or_else(truncated)?;
        let sealed = payload.get(8..end).ok_or_else(truncated)?;
        let parts =
            veriloga_record::decode::<P>(&payload[end..]).map_err(|error| error.to_string())?;
        Ok((sealed, parts))
    }

    /// Write `payload` sealed as `magic` at `path`, once the store has room
    /// for it; a store that cannot make room keeps nothing, and says why.
    fn write(root: &Path, path: &Path, magic: [u8; 8], payload: &[u8]) -> Result<(), String> {
        let header = sealing_header(magic, payload.len(), &blake3::hash(payload));
        if make_room(root, (header.len() + payload.len()) as u64)? {
            write_cache_file_atomically(path, &[&header, payload])?;
        }
        Ok(())
    }

    pub(super) fn load(root: &Path, key: CompiledModuleKey) -> Option<StoredModule> {
        let path = path(root, key);
        let file = read_store_file(&path, MODULE_MAGIC)?;
        match split::<StoredParts>(&file[RECORD_HEADER_BYTES..]) {
            Ok((sealed, parts)) => {
                touch_cache_file(&path);
                Some(StoredModule {
                    sealed: sealed.into(),
                    parts,
                })
            }
            Err(reason) => {
                log::warn!(
                    "discarding stored Verilog-A module '{}': {reason}",
                    path.display()
                );
                remove_cache_file(&path);
                None
            }
        }
    }

    pub(super) fn save(root: &Path, key: CompiledModuleKey, module: &StoredModule) {
        let path = path(root, key);
        if path.is_file() {
            touch_cache_file(&path);
            return;
        }
        let written = payload(&module.sealed, &module.parts)
            .and_then(|payload| write(root, &path, MODULE_MAGIC, &payload));
        if let Err(error) = written {
            log::debug!("{error}");
        }
    }

    /// File the module `model` and `canonical_ir` a deck compiled from
    /// `files` under `key`, with what its compile found. A file the run
    /// could not read back within `max_bytes` is not written.
    pub(in super::super) fn store_deck_module(
        root: &Path,
        key: CompiledModuleKey,
        model: &rspice_veriloga::CompiledModel,
        canonical_ir: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
        files: Vec<StoredSourceFile>,
        diagnostics: Vec<rspice_veriloga::SourceCompileDiagnostic>,
        max_bytes: usize,
    ) -> Result<(), String> {
        let sealed = super::super::seal_veriloga_artifact(model, canonical_ir)?;
        let parts = DeckParts {
            module_name: model.name.to_string(),
            fingerprint: sealed.fingerprint,
            files,
            diagnostics,
        };
        let payload = payload(&sealed.bytes, &parts)?;
        // A module the run reads back must fit the memory it reads it into.
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::SharedCacheBytes,
            RECORD_HEADER_BYTES + payload.len(),
            max_bytes,
        )
        .map_err(|error| error.to_string())?;
        write(root, &path(root, key), DECK_MODULE_MAGIC, &payload)
    }

    /// The module a deck compiled, from the whole file `bytes` it was filed
    /// in, once its seal holds.
    pub(in super::super) fn open_deck_module(bytes: &[u8]) -> Result<StoredDeckModule<'_>, String> {
        let payload = sealed_payload(DECK_MODULE_MAGIC, bytes)?;
        let (sealed, parts) = split::<DeckParts>(payload)?;
        Ok(StoredDeckModule { sealed, parts })
    }

    pub(super) fn load_declarations(
        root: &Path,
        key: CompiledModuleKey,
    ) -> Option<Vec<Vec<String>>> {
        let path = path(root, key);
        let file = read_store_file(&path, DECLARATIONS_MAGIC)?;
        match veriloga_record::decode::<Vec<Vec<String>>>(&file[RECORD_HEADER_BYTES..]) {
            Ok(modules) => {
                touch_cache_file(&path);
                Some(modules)
            }
            Err(reason) => {
                log::warn!(
                    "discarding a Verilog-A source's declared modules '{}': {reason}",
                    path.display()
                );
                remove_cache_file(&path);
                None
            }
        }
    }

    pub(super) fn save_declarations(root: &Path, key: CompiledModuleKey, modules: &[Vec<String>]) {
        let path = path(root, key);
        if path.is_file() {
            touch_cache_file(&path);
            return;
        }
        let written = veriloga_record::encode(modules)
            .map_err(|error| format!("failed to encode a source's declared modules: {error}"))
            .and_then(|payload| write(root, &path, DECLARATIONS_MAGIC, &payload));
        if let Err(error) = written {
            log::debug!("{error}");
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::super::veriloga_cache::{
        VolumeSpace, forget_volume_space_here, pretend_volume_space_here,
    };
    use super::*;
    use std::path::{Path, PathBuf};

    const MEMORY: usize = 1 << 30;

    const SOURCE: &str = r#"
`include "disciplines.vams"
module stored_resistor(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

    fn test_root(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "rspice-veriloga-store-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn key_of(source: &str, options: &CompilerOptions) -> CompiledModuleKey {
        CompiledModuleKey::new(
            "lib/stored.va",
            [("lib/stored.va", source)],
            &[],
            "stored_resistor",
            options,
        )
    }

    fn compiled(source: &str) -> RuntimeCompileReport {
        rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(source, Some("stored_resistor"))
            .expect("compile the stored module")
    }

    /// Every input that decides the artifact is in the key, and nothing else
    /// is: a change to any of them files the module apart.
    #[test]
    fn every_input_of_a_compile_moves_its_key() {
        let options = CompilerOptions::default();
        let base = key_of(SOURCE, &options);
        assert_eq!(base, key_of(SOURCE, &CompilerOptions::default()));
        let edited = SOURCE.replace("1000.0", "2000.0");
        let defined = CompilerOptions {
            defines: vec![("FAST".to_owned(), None)],
            ..CompilerOptions::default()
        };
        let valued = CompilerOptions {
            defines: vec![("FAST".to_owned(), Some("1".to_owned()))],
            ..CompilerOptions::default()
        };
        let undefined = CompilerOptions {
            undefines: vec!["FAST".to_owned()],
            ..CompilerOptions::default()
        };
        let ams = CompilerOptions {
            enable_ams: !options.enable_ams,
            ..CompilerOptions::default()
        };
        let icarus = CompilerOptions {
            icarus_extensions: true,
            ..CompilerOptions::default()
        };
        let widened = CompilerOptions {
            icarus_parameter_widths: true,
            ..CompilerOptions::default()
        };
        let real_wire = CompilerOptions {
            icarus_real_wire: true,
            ..CompilerOptions::default()
        };
        let scaled = |unit, precision| CompilerOptions {
            default_time_scale: Some(
                rspice_veriloga::time_scale::ModuleTimeScale::new(unit, precision).unwrap(),
            ),
            ..CompilerOptions::default()
        };
        let limited = |depth| CompilerOptions {
            recursive_module_limit: Some(depth),
            ..CompilerOptions::default()
        };
        let per_statement = CompilerOptions {
            equation_per_statement: !options.equation_per_statement,
            ..CompilerOptions::default()
        };
        let routed = CompilerOptions {
            terminal_charges: true,
            ..CompilerOptions::default()
        };
        let searched = CompilerOptions {
            include_paths: vec![PathBuf::from("inc")],
            ..CompilerOptions::default()
        };
        let moved = [
            key_of(&edited, &options),
            key_of(SOURCE, &defined),
            key_of(SOURCE, &valued),
            key_of(SOURCE, &undefined),
            key_of(SOURCE, &ams),
            key_of(SOURCE, &per_statement),
            key_of(SOURCE, &routed),
            key_of(SOURCE, &icarus),
            key_of(SOURCE, &widened),
            key_of(SOURCE, &real_wire),
            key_of(SOURCE, &limited(0)),
            key_of(SOURCE, &limited(5)),
            key_of(SOURCE, &scaled(0, 0)),
            key_of(SOURCE, &scaled(0, -3)),
            key_of(SOURCE, &scaled(-3, -3)),
            key_of(SOURCE, &searched),
            CompiledModuleKey::new(
                "lib/other.va",
                [("lib/other.va", SOURCE)],
                &[],
                "stored_resistor",
                &options,
            ),
            CompiledModuleKey::new(
                "lib/stored.va",
                [("lib/stored.va", SOURCE), ("lib/inc.vams", "")],
                &[],
                "stored_resistor",
                &options,
            ),
            CompiledModuleKey::new(
                "lib/stored.va",
                [("lib/stored.va", SOURCE)],
                &["inc".to_owned()],
                "stored_resistor",
                &options,
            ),
            CompiledModuleKey::new(
                "lib/stored.va",
                [("lib/stored.va", SOURCE)],
                &[],
                "other",
                &options,
            ),
            base.with_cells(None),
        ];
        let mut seen = std::collections::HashSet::from([base]);
        for key in moved {
            assert!(seen.insert(key), "two different compiles share a key");
        }
        let offered = CompilerOptions {
            external_cells: Some(Vec::new()),
            ..CompilerOptions::default()
        };
        assert_eq!(
            key_of(SOURCE, &offered),
            base,
            "the cells offered are filed by with_cells, not by the key"
        );
    }

    /// A module compiled once is read back: from the memo, from the disk
    /// once the session has forgotten it, and as the report it was filed
    /// from.
    #[test]
    fn a_stored_module_reads_back_from_the_memo_and_from_the_disk() {
        let root = test_root("read-back");
        let source = SOURCE.replace("1000.0", "1001.0");
        let key = key_of(&source, &CompilerOptions::default());
        assert!(stored_in(Some(&root), key, None, MEMORY).is_none());
        let report = compiled(&source);
        let filed = store_in(Some(&root), key, None, &report, MEMORY).expect("file the module");
        let remembered = stored_in(Some(&root), key, None, MEMORY).expect("remembered");
        assert!(Arc::ptr_eq(&filed, &remembered));

        memo()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        let read = stored_in(Some(&root), key, None, MEMORY).expect("read back from the disk");
        assert!(!Arc::ptr_eq(&filed, &read));
        assert_eq!(read.sealed_bytes(), filed.sealed_bytes());
        assert_eq!(read.fingerprint(), filed.fingerprint());
        assert_eq!(
            read.payload_hash(),
            sealed_payload_hash(read.sealed_bytes())
        );
        assert_eq!(read.card_terminal_names(), ["p", "n"]);
        let reopened = read.report().expect("open the stored report");
        assert_eq!(reopened.model.name, report.model.name);
        assert_eq!(reopened.abi.module_name, report.abi.module_name);
        assert!(reopened.generated_rust.is_none());
        std::fs::remove_dir_all(root).expect("remove the store");
    }

    /// A full disk keeps the module out of the store and says why; the run
    /// still has it, from memory.
    #[test]
    fn a_full_disk_keeps_the_module_in_memory_only() {
        let root = test_root("full");
        std::fs::create_dir_all(&root).expect("create the store");
        let source = SOURCE.replace("1000.0", "1002.0");
        let key = key_of(&source, &CompilerOptions::default());
        pretend_volume_space_here(VolumeSpace { available: 1 });
        let filed = store_in(Some(&root), key, None, &compiled(&source), MEMORY);
        forget_volume_space_here();
        assert!(filed.is_ok(), "the run keeps what it compiled");
        assert!(!disk::path(&root, key).exists(), "the disk takes nothing");
        assert!(stored_in(Some(&root), key, None, MEMORY).is_some());
        std::fs::remove_dir_all(root).expect("remove the store");
    }

    /// What a source's files declare reads back from the memo and from the
    /// disk, filed apart from every module compiled from the source.
    #[test]
    fn declared_modules_read_back_apart_from_the_modules() {
        let root = test_root("declared");
        std::fs::create_dir_all(&root).expect("create the store");
        let key = key_of(
            &SOURCE.replace("1000.0", "1004.0"),
            &CompilerOptions::default(),
        );
        assert!(declared_in(Some(&root), key, MEMORY).is_none());
        let modules = vec![vec!["one".to_owned(), "two".to_owned()], Vec::new()];
        file_declared_in(Some(&root), key, modules.clone(), MEMORY);
        assert_eq!(
            &*declared_in(Some(&root), key, MEMORY).expect("remembered"),
            modules.as_slice()
        );
        assert_eq!(
            disk::load_declarations(&root, declarations_key(key)),
            Some(modules),
            "and on disk"
        );
        assert!(
            disk::load(&root, key).is_none(),
            "no module is filed under the source's key"
        );
        std::fs::remove_dir_all(root).expect("remove the store");
    }

    /// A damaged file is refused, removed and compiled again.
    #[test]
    fn a_damaged_stored_module_is_removed() {
        let root = test_root("damaged");
        let source = SOURCE.replace("1000.0", "1003.0");
        let key = key_of(&source, &CompilerOptions::default());
        store_in(Some(&root), key, None, &compiled(&source), MEMORY).expect("file the module");
        let path: &Path = &disk::path(&root, key);
        let mut bytes = std::fs::read(path).expect("read the stored module");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(path, bytes).expect("damage the stored module");
        assert!(disk::load(&root, key).is_none());
        assert!(!path.exists());
        std::fs::remove_dir_all(root).expect("remove the store");
    }
}
