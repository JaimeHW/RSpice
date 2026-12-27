//! Capture the active sources of an explicitly picked native profile.
//! Selection is the only disk operation. Preview, cancellation, publication
//! and compilation all share the captured project-relative bytes.

use super::{BTreeMap, BTreeSet, Path, PathBuf, VerilogABuildProfile};
use rspice_design::project_sources::validate_logical_path;
use rspice_simulation::project_veriloga::project_virtual_compile_limits;
use rspice_veriloga::{
    Preprocessor, PreprocessorError, SourceDocument, SourceProvider, SourceProviderLimits,
    VirtualCompileLimits, preprocessor::MacroDef,
};
use std::cell::RefCell;
use std::io::Read;

pub(super) fn capture(
    folder: &Path,
    profile: &VerilogABuildProfile,
) -> Result<BTreeMap<String, String>, String> {
    let tree = Tree {
        base: folder.canonicalize().map_err(|error| error.to_string())?,
        files: RefCell::new(BTreeMap::new()),
        names: RefCell::new(BTreeSet::new()),
        limits: project_virtual_compile_limits(),
    };
    let mut scan = Preprocessor::new();
    for folder in &profile.include_paths {
        validate_logical_path(folder).map_err(|error| error.to_string())?;
        scan.add_include_path(folder);
    }
    for (name, value) in &profile.preprocessor.defines {
        scan.define(name.clone(), MacroDef::simple(value.clone()));
    }
    for name in &profile.preprocessor.undefines {
        scan.undefine(name);
    }
    let roots: Vec<_> = profile
        .unit_roots
        .iter()
        .map(|r| Path::new(&r.path))
        .collect();
    scan.collect_unit_dependencies(&tree, &roots)
        .map_err(|error| error.to_string())?;
    Ok(tree.files.into_inner())
}

struct Tree {
    base: PathBuf,
    files: RefCell<BTreeMap<String, String>>,
    names: RefCell<BTreeSet<String>>,
    limits: VirtualCompileLimits,
}

impl Tree {
    fn read(&self, name: &str) -> Result<Option<SourceDocument>, PreprocessorError> {
        let invalid = |reason: String| PreprocessorError::new(reason, Some(name.into()), 0);
        validate_logical_path(name).map_err(|error| invalid(error.to_string()))?;
        if let Some(text) = self.files.borrow().get(name) {
            return Ok(Some(SourceDocument::provided(name, text)));
        }
        let path = self.base.join(name);
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(PreprocessorError::from_io(error, name)),
        };
        if !canonical.starts_with(&self.base) || canonical != path {
            return Err(invalid(format!(
                "'{name}' leaves the profile tree or aliases another path."
            )));
        }
        if !self.names.borrow_mut().insert(name.to_lowercase()) {
            return Err(invalid(format!("Profile sources collide at '{name}'.")));
        }
        if !canonical.is_file() {
            return Err(invalid(format!("'{name}' is not a regular source file.")));
        }
        let mut text = String::new();
        std::fs::File::open(canonical)
            .and_then(|file| {
                file.take(self.limits.max_file_bytes as u64 + 1)
                    .read_to_string(&mut text)
            })
            .map_err(|error| PreprocessorError::from_io(error, name))?;
        if text.len() > self.limits.max_file_bytes {
            return Err(invalid(format!(
                "'{name}' exceeds the project file size limit."
            )));
        }
        self.files
            .borrow_mut()
            .insert(name.to_owned(), text.clone());
        Ok(Some(SourceDocument::provided(name, text)))
    }
}

impl SourceProvider for Tree {
    fn load_root(&self, requested: &Path) -> Result<SourceDocument, PreprocessorError> {
        self.read(&requested.to_string_lossy())?.ok_or_else(|| {
            PreprocessorError::new("Missing compilation root", Some(requested.into()), 0)
        })
    }

    fn resolve_include(
        &self,
        including: Option<&Path>,
        search: &[PathBuf],
        requested: &str,
    ) -> Result<Option<SourceDocument>, PreprocessorError> {
        let beside = including
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty());
        let requested = requested.replace('\\', "/");
        for folder in beside
            .into_iter()
            .chain(search.iter().map(PathBuf::as_path))
            .chain([Path::new("")])
        {
            let mut name = folder.to_owned();
            for part in requested.split('/') {
                match part {
                    "." => (),
                    ".." if name.pop() => (),
                    "" | ".." => {
                        return Err(PreprocessorError::new(
                            format!("Invalid include path '{requested}'"),
                            including.map(Path::to_owned),
                            0,
                        ));
                    }
                    part => name.push(part),
                }
            }
            if let Some(source) = self.read(&name.to_string_lossy().replace('\\', "/"))? {
                return Ok(Some(source));
            }
        }
        Ok(None)
    }

    fn limits(&self) -> SourceProviderLimits {
        SourceProviderLimits {
            max_dependencies: self.limits.max_files,
            max_total_source_bytes: self.limits.max_total_source_bytes,
            max_include_depth: self.limits.max_include_depth,
            max_expanded_bytes: self.limits.max_expanded_bytes,
        }
    }
}
