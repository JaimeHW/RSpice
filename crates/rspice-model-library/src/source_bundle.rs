//! Authenticating a named set of in-memory sources into one model library.
//!
//! A browser upload hands RSpice a bundle rather than a path, because it has
//! no filesystem to read. It arrives as `(portable name, bytes)` pairs with
//! one executable root, and every bundle is authenticated here and nowhere
//! else — which is what makes a project built in a browser and the same
//! project built on a desktop the same document.
//!
//! # A member identity is not a location
//!
//! Retained sources are addressed under `/rspice-browser/model-sources/`
//! followed by the digest of the whole reachable bundle, composed with forward
//! slashes on every host. Nothing ever opens these paths — the bytes travel
//! with the project — so the identity has to be stable across machines rather
//! than openable on any one of them.
//!
//! # Unreachable members are dropped, not retained
//!
//! Reachability is computed from the selected root through `.include`,
//! sectioned `.lib`, and Verilog-A edges, and only what it reaches is decoded,
//! validated, or kept. A licence file or a datasheet uploaded beside the
//! models therefore contributes neither to the project nor to its digest.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::file_contents::ModelFileContents;
use crate::{
    ModelLibrary, ModelSourceAuthority, ModelSourceContent, ModelSourceEdge, ModelSourcePin,
};
use rspice_core_netlist::library::{LibParser, ResolvedLibDependency};
use rspice_vocabulary::product::ContentDigest;

/// Bounds supplied by the importing project or host. How many files an
/// import reads is not bounded: their bytes are, and an include cycle stops
/// the reader.
#[derive(Debug, Clone, Copy)]
pub struct ImportLimits {
    pub max_total_bytes: usize,
}

/// How the files of an import were handed over, and so what they are named
/// by, which says where an include in one of them points and how to hand
/// over a file an include names that was not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileNaming {
    /// Each file by its path in the folder chosen: an include points at a
    /// place in it.
    Folder,
    /// Each file by its name alone, as a file picker hands it over: an
    /// include is found by the name of its file.
    Picked,
    /// Each file by its name alone, as a drop hands it over.
    Dropped,
}

impl FileNaming {
    /// Where a file an include names was looked for, when it was not handed
    /// over.
    #[must_use]
    pub const fn looked_among(self) -> &'static str {
        match self {
            Self::Folder => "in the folder chosen",
            Self::Picked => "among the files chosen",
            Self::Dropped => "among the files dropped",
        }
    }

    /// How to hand over the files an include names that were not. Add model
    /// folder is named only where it is offered, in a browser.
    #[must_use]
    pub const fn how_to_add(self) -> &'static str {
        let browser = cfg!(target_arch = "wasm32");
        match self {
            Self::Folder => "Add the folder that holds them all.",
            Self::Picked if browser => {
                "Choose the files together, or add the folder that holds them with Add model \
                 folder\u{2026} in the File menu."
            }
            Self::Picked => "Choose the files together.",
            Self::Dropped if browser => {
                "Drop the files together, or add the folder that holds them with Add model \
                 folder\u{2026} in the File menu."
            }
            Self::Dropped => "Drop the files together.",
        }
    }
}

/// Reachable, decoded members and HDL entry points presented to the compiler adapter.
pub struct HdlSourceInputs<'a> {
    pub sources: &'a BTreeMap<String, String>,
    pub roots: &'a BTreeSet<String>,
}

/// One include edge captured while the adapter validates the HDL entry points.
pub struct HdlSourceInclude {
    pub including_path: String,
    pub requested_path: String,
    pub included_path: String,
}

/// A captured source closure ready for compiler preparation and catalog construction.
///
/// Members cannot change between the borrowed HDL inputs and consuming catalog build.
/// This is import data, not permission to execute or publish a model library.
pub struct SourceBundlePreparation<'a> {
    members: BTreeMap<String, Vec<u8>>,
    case_folded: HashMap<String, String>,
    member_paths: HashMap<String, PathBuf>,
    decoded_members: BTreeMap<String, String>,
    veriloga_roots: BTreeSet<String>,
    dependencies: Vec<ResolvedLibDependency>,
    selected_root: String,
    section: Option<&'a str>,
}

pub fn normalize_member_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("the relative path is empty".to_owned());
    }
    if path.chars().any(char::is_control) {
        return Err("the relative path contains a control character".to_owned());
    }

    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err("absolute paths are not allowed".to_owned());
    }

    let mut components = Vec::new();
    for component in normalized.split('/') {
        if component.is_empty() {
            return Err("a path with an empty part is not allowed".to_owned());
        }
        if matches!(component, "." | "..") {
            return Err("'.' and '..' are not allowed in a file's path".to_owned());
        }
        if component.contains(':') {
            return Err("':' is not allowed in a file's path".to_owned());
        }
        components.push(component);
    }
    Ok(components.join("/"))
}

fn resolve_browser_bundle_dependency(owner: &str, requested_path: &str) -> Result<String, String> {
    let requested = rspice_core_netlist::netlist::normalize_source_path_literal(requested_path)
        .map_err(|error| error.to_string())?;
    if requested.starts_with('/') {
        return Err("absolute paths are not allowed".to_owned());
    }

    let mut components = owner.split('/').collect::<Vec<_>>();
    let owner_file = components
        .pop()
        .ok_or_else(|| "the file that includes it has no name".to_owned())?;
    if owner_file.is_empty() {
        return Err("the file that includes it has no name".to_owned());
    }

    for component in requested.split('/') {
        match component {
            "" => return Err("a path with an empty part is not allowed".to_owned()),
            "." => {}
            ".." => {
                if components.pop().is_none() {
                    return Err("it is outside the folder chosen".to_owned());
                }
            }
            component if component.contains(':') => {
                return Err("':' is not allowed in an included file's path".to_owned());
            }
            component => components.push(component),
        }
    }
    if components.is_empty() {
        return Err("it names no file".to_owned());
    }
    Ok(components.join("/"))
}

fn browser_bundle_source_candidate(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            rspice_core_netlist::netlist::MODEL_SOURCE_EXTENSIONS
                .contains(&extension.to_ascii_lowercase().as_str())
        })
}

fn browser_bundle_veriloga_member(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "va" | "vams" | "vh"
            )
        })
}

fn browser_veriloga_include(line: &str) -> Option<String> {
    let remainder = line.trim().strip_prefix("`include")?.trim_start();
    let remainder = remainder.strip_prefix('"')?;
    let end = remainder.find('"')?;
    Some(remainder[..end].to_owned())
}

fn browser_bundle_direct_dependencies(
    owner: &str,
    bytes: &[u8],
) -> Result<Vec<(usize, String)>, String> {
    let source = rspice_core_netlist::netlist::decode_source_bytes(bytes)
        .map_err(|error| format!("'{owner}' is not text RSpice can read: {error}"))?;
    if browser_bundle_veriloga_member(owner) {
        return Ok(source
            .lines()
            .enumerate()
            .filter_map(|(line, source)| {
                browser_veriloga_include(source).map(|path| (line + 1, path))
            })
            .collect());
    }

    let projection =
        rspice_core_netlist::library::adapt_spectre_model_library(Path::new(owner), &source)
            .map_err(|error| {
                format!(
                    "{owner}:{} cannot be read as a model file: {}",
                    error.line, error.message
                )
            })?;
    Ok(projection
        .lines()
        .enumerate()
        .filter_map(|(line, source)| {
            rspice_core_netlist::netlist::parse_include_directive(source)
                .or_else(|| {
                    rspice_core_netlist::netlist::parse_lib_directive(source)
                        .and_then(|(path, section)| section.map(|_| path))
                })
                .or_else(|| {
                    rspice_core_netlist::netlist::parse_veriloga_source_directive(source)
                        .map(|include| include.file_path.to_string_lossy().into_owned())
                })
                .map(|path| (line + 1, path))
        })
        .collect())
}

/// Files handed over as bytes, each under its portable name, before any of
/// them is chosen to be read.
pub struct HandedFiles {
    naming: FileNaming,
    members: BTreeMap<String, Vec<u8>>,
    /// Each name by its lower case: a vendor's include need not spell the
    /// file's name as the file does.
    case_folded: HashMap<String, String>,
    /// The names in the order the files were handed over.
    order: Vec<String>,
}

/// An include whose file was not handed over: the file and line it is
/// written at, and the path it gives.
struct MissingInclude {
    owner: String,
    line: usize,
    requested: String,
}

impl HandedFiles {
    pub fn new(files: Vec<(String, Vec<u8>)>, naming: FileNaming) -> Result<Self, String> {
        if files.is_empty() {
            return Err("No files were chosen".to_owned());
        }
        let mut handed = Self {
            naming,
            members: BTreeMap::new(),
            case_folded: HashMap::new(),
            order: Vec::with_capacity(files.len()),
        };
        for (name, bytes) in files {
            let safe_name = normalize_member_path(&name)
                .map_err(|error| format!("The file '{name}' cannot be added: {error}"))?;
            if handed
                .case_folded
                .insert(safe_name.to_ascii_lowercase(), safe_name.clone())
                .is_some()
            {
                return Err(format!(
                    "Two of the files chosen have the same name, '{safe_name}', apart from capital letters; rename one of them"
                ));
            }
            handed.order.push(safe_name.clone());
            handed.members.insert(safe_name, bytes);
        }
        Ok(handed)
    }

    /// The files no other of them reads, in the order they were handed over:
    /// a file another one includes comes with it. Of files that only include
    /// each other, the first stands for them all.
    #[must_use]
    pub fn entries(&self) -> Vec<String> {
        let reads = self
            .order
            .iter()
            .map(|owner| (owner.as_str(), self.files_read_by(owner)))
            .collect::<HashMap<_, _>>();
        let read = reads
            .iter()
            .flat_map(|(owner, targets)| targets.iter().filter(move |target| *target != owner))
            .collect::<BTreeSet<_>>();
        let mut reached = BTreeSet::new();
        let mut entries = BTreeSet::new();
        for entry in self
            .order
            .iter()
            .filter(|name| !read.contains(*name))
            .chain(&self.order)
        {
            if reached.contains(entry) {
                continue;
            }
            entries.insert(entry);
            let mut pending = vec![entry];
            while let Some(name) = pending.pop() {
                if reached.insert(name) {
                    pending.extend(&reads[name.as_str()]);
                }
            }
        }
        self.order
            .iter()
            .filter(|name| entries.contains(name))
            .cloned()
            .collect()
    }

    /// The bytes handed over as `name`.
    #[must_use]
    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        self.members.get(name).map(Vec::as_slice)
    }

    /// Every file, by its name, with its bytes.
    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.members
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
    }

    #[must_use]
    pub const fn naming(&self) -> FileNaming {
        self.naming
    }

    /// The handed files `owner` includes itself; none of a file that is not
    /// text.
    fn files_read_by(&self, owner: &str) -> Vec<String> {
        browser_bundle_direct_dependencies(owner, &self.members[owner])
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(_, requested)| self.included(owner, &requested).ok().flatten())
            .map(str::to_owned)
            .collect()
    }

    /// The handed file the include of `requested` in `owner` reads: `None`
    /// when it was not handed over, and why when it is no path into the
    /// folder.
    pub fn included(&self, owner: &str, requested: &str) -> Result<Option<&str>, String> {
        let placed = match resolve_browser_bundle_dependency(owner, requested) {
            Ok(path) => self.case_folded.get(&path.to_ascii_lowercase()),
            Err(error) if self.naming == FileNaming::Folder => return Err(error),
            Err(_) => None,
        };
        let found = placed.or_else(|| match self.naming {
            FileNaming::Folder => None,
            FileNaming::Picked | FileNaming::Dropped => requested
                .rsplit(['/', '\\'])
                .next()
                .and_then(|name| self.case_folded.get(&name.to_ascii_lowercase())),
        });
        Ok(found.map(String::as_str))
    }

    /// The path `named` gives among the files, as they spell it.
    fn member(&self, named: &str) -> Option<&str> {
        self.case_folded
            .get(&named.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// `root` and every file it reads. One that was not handed over is
    /// refused with every other one missing. An include of a Verilog-A
    /// source is left to its compiler, which supplies the standard headers.
    fn closure_of(&self, root: &str) -> Result<BTreeSet<String>, String> {
        let mut reachable = BTreeSet::new();
        let mut missing = Vec::new();
        let mut pending = VecDeque::from([root.to_owned()]);
        while let Some(owner) = pending.pop_front() {
            if !reachable.insert(owner.clone()) {
                continue;
            }
            let bytes = self
                .members
                .get(&owner)
                .ok_or_else(|| format!("The model file '{owner}' is not among the files chosen"))?;
            for (line, requested) in browser_bundle_direct_dependencies(&owner, bytes)? {
                match self.included(&owner, &requested) {
                    Ok(Some(target)) => pending.push_back(target.to_owned()),
                    Ok(None) if browser_bundle_veriloga_member(&owner) => {}
                    Ok(None) => missing.push(MissingInclude {
                        owner: owner.clone(),
                        line,
                        requested,
                    }),
                    Err(error) => {
                        return Err(format!(
                            "{owner}:{line} includes '{requested}', which is not a path that can be read: {error}"
                        ));
                    }
                }
            }
        }
        if missing.is_empty() {
            Ok(reachable)
        } else {
            Err(self.missing_words(root, &missing))
        }
    }

    /// Where each of `reachable`, the files `root` reads, stands in the
    /// copy the project keeps. In a folder each stands where it is. Files
    /// handed over by their names alone stand where the include that first
    /// reaches each names it, read out from `root`, so a reader of the copy
    /// finds each file at the path its include gives, as it would in the
    /// vendor's folder. A file an include names above `root`'s folder keeps
    /// its own name.
    fn placements(&self, root: &str, reachable: &BTreeSet<String>) -> BTreeMap<String, String> {
        let mut placed = BTreeMap::new();
        if self.naming == FileNaming::Folder {
            for name in reachable {
                placed.insert(name.clone(), name.clone());
            }
            return placed;
        }
        let mut taken = HashSet::from([root.to_ascii_lowercase()]);
        placed.insert(root.to_owned(), root.to_owned());
        let mut pending = VecDeque::from([root.to_owned()]);
        while let Some(owner) = pending.pop_front() {
            let at = placed[&owner].clone();
            let includes = browser_bundle_direct_dependencies(&owner, &self.members[&owner])
                .unwrap_or_default();
            for (_, requested) in includes {
                let Ok(Some(target)) = self.included(&owner, &requested) else {
                    continue;
                };
                if placed.contains_key(target) {
                    continue;
                }
                let place = resolve_browser_bundle_dependency(&at, &requested)
                    .ok()
                    .filter(|place| !taken.contains(&place.to_ascii_lowercase()))
                    .unwrap_or_else(|| target.to_owned());
                taken.insert(place.to_ascii_lowercase());
                placed.insert(target.to_owned(), place);
                pending.push_back(target.to_owned());
            }
        }
        placed
    }

    /// Which included files were not handed over, and how to add them.
    fn missing_words(&self, root: &str, missing: &[MissingInclude]) -> String {
        let (among, how) = (self.naming.looked_among(), self.naming.how_to_add());
        if let [one] = missing {
            return format!(
                "{}:{} includes '{}', which is not {among}. {how}",
                one.owner, one.line, one.requested
            );
        }
        let listed = missing
            .iter()
            .map(|one| format!("'{}' ({}:{})", one.requested, one.owner, one.line))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{root} includes {} files that are not {among}: {listed}. {how}",
            missing.len()
        )
    }

    /// Capture and authenticate `root` and every file it reads.
    ///
    /// This owns everything an import decides once its root is chosen: which
    /// members the root can reach, and what the retained closure and its
    /// resolution edges are. It decides nothing about the catalog the library
    /// will join; publication is the caller's. The runtime service prepares
    /// every HDL entry point before building the catalog with the captured
    /// compiler include edges.
    pub fn prepare<'a>(
        &self,
        root: &str,
        section: Option<&'a str>,
        limits: ImportLimits,
    ) -> Result<SourceBundlePreparation<'a>, String> {
        let requested_root = normalize_member_path(root)
            .map_err(|error| format!("The file to start from cannot be read: {error}"))?;
        let selected_root = self
            .member(&requested_root)
            .ok_or_else(|| {
                format!("The file to start from, '{requested_root}', is not among the files chosen")
            })?
            .to_owned();
        let reachable = self.closure_of(&selected_root)?;
        let placements = self.placements(&selected_root, &reachable);
        let total_bytes = reachable
            .iter()
            .map(|name| self.members[name].len())
            .fold(0usize, usize::saturating_add);
        if total_bytes > limits.max_total_bytes {
            return Err(format!(
                "{selected_root} and the files it includes come to {total_bytes} bytes, over the project limit of {} bytes",
                limits.max_total_bytes
            ));
        }
        let members = reachable
            .into_iter()
            .map(|name| {
                let bytes = self.members[&name].clone();
                (name, bytes)
            })
            .collect::<BTreeMap<_, _>>();
        let case_folded = members
            .keys()
            .map(|name| (name.to_ascii_lowercase(), name.clone()))
            .collect::<HashMap<_, _>>();

        let mut bundle_hasher = Sha256::new();
        for (name, bytes) in &members {
            let name = &placements[name];
            bundle_hasher.update((name.len() as u64).to_be_bytes());
            bundle_hasher.update(name.as_bytes());
            bundle_hasher.update((bytes.len() as u64).to_be_bytes());
            bundle_hasher.update(bytes);
        }
        let bundle_digest = ContentDigest::from_bytes(bundle_hasher.finalize().into());
        let base = format!("/rspice-browser/model-sources/{bundle_digest}");
        // The identity is composed with forward slashes rather than joined as
        // a host path. Nothing ever opens these — they name authenticated
        // bytes the project already carries — so a host separator inside one
        // would be the single thing making the same retained source look
        // different on Windows than it does anywhere else.
        let member_paths = members
            .keys()
            .map(|name| {
                let place = &placements[name];
                (name.clone(), PathBuf::from(format!("{base}/{place}")))
            })
            .collect::<HashMap<_, _>>();
        let mut dependencies = Vec::<ResolvedLibDependency>::new();
        let mut decoded_members = BTreeMap::<String, String>::new();
        let mut veriloga_roots = BTreeSet::<String>::new();
        for (owner_name, bytes) in &members {
            let source = rspice_core_netlist::netlist::decode_source_bytes(bytes)
                .map_err(|error| format!("'{owner_name}' is not text RSpice can read: {error}"))?;
            let dependency_projection = rspice_core_netlist::library::adapt_spectre_model_library(
                Path::new(owner_name),
                &source,
            )
            .map_err(|error| {
                format!(
                    "{owner_name}:{} cannot be read as a model file: {}",
                    error.line, error.message
                )
            })?;
            decoded_members.insert(owner_name.clone(), source.clone());
            let owner = member_paths
                .get(owner_name)
                .expect("every source member has a virtual identity")
                .clone();
            for line in dependency_projection.lines() {
                let dependency = rspice_core_netlist::netlist::parse_include_directive(line)
                    .map(|path| (path, false))
                    .or_else(|| {
                        rspice_core_netlist::netlist::parse_lib_directive(line)
                            .and_then(|(path, section)| section.map(|_| (path, false)))
                    })
                    .or_else(|| {
                        rspice_core_netlist::netlist::parse_veriloga_source_directive(line)
                            .map(|include| (include.file_path.to_string_lossy().into_owned(), true))
                    });
                let Some((requested_path, is_veriloga)) = dependency else {
                    continue;
                };
                // The closure has refused an include with no file already.
                let Ok(Some(target_name)) = self.included(owner_name, &requested_path) else {
                    continue;
                };
                let target = member_paths
                    .get(target_name)
                    .expect("case-folded member identity belongs to the virtual bundle");
                if is_veriloga {
                    veriloga_roots.insert(target_name.to_owned());
                }
                dependencies.push(ResolvedLibDependency {
                    owner: owner.clone(),
                    requested_path,
                    target: target.clone(),
                });
            }
        }

        Ok(SourceBundlePreparation {
            members,
            case_folded,
            member_paths,
            decoded_members,
            veriloga_roots,
            dependencies,
            selected_root,
            section,
        })
    }
}

/// Capture one bundle of files named by their paths in a folder, read from
/// `root_member`, or from the one file `display_name` or the includes say
/// the others are read through.
pub fn prepare<'a>(
    display_name: &str,
    root_member: Option<&str>,
    files: Vec<(String, Vec<u8>)>,
    section: Option<&'a str>,
    limits: ImportLimits,
) -> Result<SourceBundlePreparation<'a>, String> {
    let handed = HandedFiles::new(files, FileNaming::Folder)?;
    let root = match root_member {
        Some(root) => root.to_owned(),
        None => normalize_member_path(display_name)
            .ok()
            .and_then(|display_member| handed.member(&display_member).map(str::to_owned))
            .or_else(|| {
                let sources = handed
                    .entries()
                    .into_iter()
                    .filter(|name| {
                        handed.members.len() == 1 || browser_bundle_source_candidate(name)
                    })
                    .collect::<Vec<_>>();
                <[String; 1]>::try_from(sources).ok().map(|[only]| only)
            })
            .ok_or_else(|| {
                "More than one of the files chosen could be the one to start from; choose it yourself"
                    .to_owned()
            })?,
    };
    handed.prepare(&root, section, limits)
}

impl SourceBundlePreparation<'_> {
    /// Borrow the exact decoded members and entry points captured during preparation.
    pub fn hdl_inputs(&self) -> HdlSourceInputs<'_> {
        HdlSourceInputs {
            sources: &self.decoded_members,
            roots: &self.veriloga_roots,
        }
    }

    /// Build retained catalog data using include edges captured by the runtime service.
    ///
    /// The returned library is not an execution permit; its caller owns publication.
    pub fn into_model_library(
        self,
        includes: Vec<HdlSourceInclude>,
    ) -> Result<(String, ModelLibrary), String> {
        self.into_read_model_file(includes)
            .map(|(library, _)| (library.name.clone(), library))
    }

    /// Build the library, as [`Self::into_model_library`] does, and say what
    /// the file holds, each file it reads under the name it was handed over
    /// by.
    pub fn into_read_model_file(
        self,
        includes: Vec<HdlSourceInclude>,
    ) -> Result<(ModelLibrary, ModelFileContents), String> {
        // The identity the closure's files are kept under names no place a
        // reader knows, so no message shows it.
        let base = self.member_paths[&self.selected_root]
            .to_string_lossy()
            .strip_suffix(&self.selected_root)
            .unwrap_or_default()
            .to_owned();
        self.build(includes, &base)
            .map_err(|error| error.replace(&base, ""))
    }

    fn build(
        self,
        includes: Vec<HdlSourceInclude>,
        base: &str,
    ) -> Result<(ModelLibrary, ModelFileContents), String> {
        let Self {
            members,
            case_folded,
            member_paths,
            mut dependencies,
            selected_root,
            section,
            ..
        } = self;
        for include in includes {
            let Some(owner_name) = case_folded.get(&include.including_path.to_ascii_lowercase())
            else {
                // Compiler-owned standard headers never become project
                // model-library artifacts.
                continue;
            };
            let Some(target_name) = case_folded.get(&include.included_path.to_ascii_lowercase())
            else {
                continue;
            };
            let owner = member_paths
                .get(owner_name)
                .expect("Verilog-A owner belongs to the selected bundle");
            let target = member_paths
                .get(target_name)
                .expect("Verilog-A dependency belongs to the selected bundle");
            dependencies.push(ResolvedLibDependency {
                owner: owner.clone(),
                requested_path: include.requested_path,
                target: target.clone(),
            });
        }
        dependencies.sort();
        dependencies.dedup();

        let sources = members
            .iter()
            .map(|(name, bytes)| (member_paths[name].clone(), bytes.clone()))
            .collect::<Vec<_>>();
        let root_name = selected_root;
        let root = member_paths[&root_name].clone();
        let root_bytes = sources
            .iter()
            .find_map(|(path, bytes)| (path == &root).then_some(bytes))
            .expect("the authenticated bundle contains its root");
        let root_digest = ContentDigest::from_bytes(Sha256::digest(root_bytes).into());
        let lib_name = Path::new(&root_name)
            .file_stem()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("uploaded-models")
            .to_owned();

        let authenticated_dependencies = dependencies.clone();
        let mut parser = LibParser::new(root.parent().unwrap_or(Path::new("/")));
        let result = parser
            .parse_authenticated_closure(root.clone(), sources.clone(), dependencies)
            .map_err(|error| format!("The files chosen could not be read together: {error}"))?;
        crate::catalog::refuse_unimportable_parse(&result, "The model file")?;
        crate::read_touchstone(&root, root_bytes)?;
        let mut contents = ModelFileContents::of(&root, &result);
        let handed_name = |path: &mut PathBuf| {
            if let Ok(name) = path.strip_prefix(base) {
                *path = name.to_path_buf();
            }
        };
        contents
            .includes
            .iter_mut()
            .for_each(|(_, path)| handed_name(path));
        contents
            .skipped
            .iter_mut()
            .filter_map(|skipped| skipped.file.as_mut())
            .for_each(handed_name);

        let mut library = ModelLibrary::new(&lib_name);
        library.root_path = Some(root.clone());
        // Imported bytes the project retained, not a definition the project
        // authored. The distinction is load-bearing: a project-owned library
        // carries a revision and typed definition metadata, and
        // `project_model_definition_identities` fails closed when a
        // project-owned model has none. An import has neither, so recording it
        // as project-owned makes that check demand metadata that cannot exist.
        library.source_authority = ModelSourceAuthority::RetainedImport {
            source_id: rspice_vocabulary::product::ModelSourceId::new(),
            digest: root_digest,
        };
        library.source_closure = sources
            .iter()
            .map(|(path, bytes)| ModelSourcePin {
                path: path.clone(),
                digest: ContentDigest::from_bytes(Sha256::digest(bytes).into()),
            })
            .collect();
        library
            .source_closure
            .sort_by(|left, right| left.path.cmp(&right.path));
        library.source_contents = sources
            .into_iter()
            .map(|(path, bytes)| ModelSourceContent { path, bytes })
            .collect();
        library
            .source_contents
            .sort_by(|left, right| left.path.cmp(&right.path));
        library.source_edges = authenticated_dependencies
            .iter()
            .map(|dependency| ModelSourceEdge {
                owner: dependency.owner.clone(),
                requested_path: dependency.requested_path.clone(),
                target: dependency.target.clone(),
            })
            .collect();
        library.source_edges.sort();
        let library = library.with_parsed_catalog(&result, &root, section, &lib_name)?;
        Ok((library, contents))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ImportLimits = ImportLimits {
        max_total_bytes: 1 << 20,
    };

    fn picked(files: &[(&str, &str)], naming: FileNaming) -> HandedFiles {
        let files = files
            .iter()
            .map(|(name, text)| ((*name).to_owned(), text.as_bytes().to_vec()))
            .collect();
        HandedFiles::new(files, naming).expect("the files are taken")
    }

    /// A picked file another one includes comes with it, wherever that one
    /// says it is: a picker gives no folders. The copy keeps it where the
    /// include names it, and a file it includes beside it, so each reader
    /// finds its file at the path it gives. The rest are read in the order
    /// they were picked.
    #[test]
    fn a_picked_file_another_one_includes_comes_with_it() {
        let handed = picked(
            &[
                (
                    "stage.inc",
                    ".include 'bias.inc'\n.subckt STAGE A B\nR1 A B 1k\n.ends\n",
                ),
                ("diode.lib", ".model DX D\n"),
                ("bias.inc", ".param ib=1u\n"),
                ("opa.lib", ".include 'parts/STAGE.inc'\n.model QX NPN\n"),
            ],
            FileNaming::Picked,
        );
        assert_eq!(handed.entries(), ["diode.lib", "opa.lib"]);
        let prepared = handed.prepare("opa.lib", None, LIMITS).expect("read");
        let at = |name: &str| prepared.member_paths[name].clone();
        assert!(at("opa.lib").ends_with("opa.lib"), "{:?}", at("opa.lib"));
        assert!(
            at("stage.inc").ends_with("parts/STAGE.inc"),
            "{:?}",
            at("stage.inc")
        );
        assert!(
            at("bias.inc").ends_with("parts/bias.inc"),
            "{:?}",
            at("bias.inc")
        );
        assert_eq!(
            at("opa.lib").parent(),
            at("stage.inc").parent().and_then(Path::parent)
        );

        let ring = picked(
            &[("a.lib", ".include b.lib\n"), ("b.lib", ".include a.lib\n")],
            FileNaming::Picked,
        );
        assert_eq!(ring.entries(), ["a.lib"]);
    }

    /// Every included file that was not handed over is named at once, with
    /// where it is included and how to add it, in the words of the way the
    /// files were handed over. In a folder a file is only where its include
    /// says.
    #[test]
    fn a_missing_include_says_which_file_and_how_to_add_it() {
        let one = picked(
            &[("opa.lib", "* op-amp\n.include 'stage.inc'\n")],
            FileNaming::Picked,
        );
        let refused = one.prepare("opa.lib", None, LIMITS).err().expect("refused");
        assert_eq!(
            refused,
            "opa.lib:2 includes 'stage.inc', which is not among the files chosen. Choose the \
             files together."
        );
        let dropped = picked(
            &[("opa.lib", "* op-amp\n.include 'stage.inc'\n")],
            FileNaming::Dropped,
        );
        let refused = dropped
            .prepare("opa.lib", None, LIMITS)
            .err()
            .expect("refused");
        assert_eq!(
            refused,
            "opa.lib:2 includes 'stage.inc', which is not among the files dropped. Drop the \
             files together."
        );

        let two = picked(
            &[("opa.lib", ".include 'stage.inc'\n.include 'bias.inc'\n")],
            FileNaming::Picked,
        );
        let refused = two.prepare("opa.lib", None, LIMITS).err().expect("refused");
        assert!(
            refused.contains("'stage.inc' (opa.lib:1), 'bias.inc' (opa.lib:2)"),
            "{refused}"
        );

        let folder = picked(
            &[
                ("opa.lib", ".include 'parts/stage.inc'\n"),
                ("stage.inc", ".model QX NPN\n"),
            ],
            FileNaming::Folder,
        );
        let refused = folder
            .prepare("opa.lib", None, LIMITS)
            .err()
            .expect("refused");
        assert!(refused.contains("'parts/stage.inc'"), "{refused}");
    }

    /// The compiler supplies a Verilog-A source's standard headers, so a
    /// model file with one needs none of them picked.
    #[test]
    fn a_verilog_a_source_behind_a_model_file_needs_no_standard_header() {
        let handed = picked(
            &[
                ("gain.lib", ".hdl 'gain.va'\n"),
                (
                    "gain.va",
                    "`include \"disciplines.vams\"\nmodule gain(a); inout a; endmodule\n",
                ),
            ],
            FileNaming::Picked,
        );
        assert_eq!(handed.entries(), ["gain.lib"]);
        assert!(handed.prepare("gain.lib", None, LIMITS).is_ok());
    }
}
