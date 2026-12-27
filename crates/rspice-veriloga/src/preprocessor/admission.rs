//! Bounded filesystem reads for interactive compiler hosts.
use super::*;
use crate::PipelineControl;
use std::cell::{Cell, RefCell};
use std::io::Read;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceResource {
    RootBytes,
    RootLines,
    Dependencies,
    TotalSourceBytes,
    IncludeDepth,
    ExpandedBytes,
}

impl std::fmt::Display for SourceResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RootBytes => "Root source bytes",
            Self::RootLines => "Root source lines",
            Self::Dependencies => "Dependency count",
            Self::TotalSourceBytes => "Dependency source",
            Self::IncludeDepth => "Include depth",
            Self::ExpandedBytes => "Expanded source",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{resource} exceeds the provider limit of {limit} (requested {requested})")]
pub struct SourceResourceLimit {
    pub resource: SourceResource,
    pub requested: usize,
    pub limit: usize,
}

/// One compilation's source admission, with streaming checks in addition to
/// metadata checks so growing files cannot bypass the byte budget.
pub struct BoundedFileSystemSourceProvider<'a> {
    limits: SourceProviderLimits,
    root_bytes: usize,
    root_lines: usize,
    control: &'a dyn PipelineControl,
    admitted: RefCell<BTreeMap<PathBuf, usize>>,
    admitted_bytes: Cell<usize>,
    logical_root: Option<PathBuf>,
    protect: Option<fn(&Path) -> std::io::Result<()>>,
    missing_headers: RefCell<BTreeSet<PathBuf>>,
}

impl<'a> BoundedFileSystemSourceProvider<'a> {
    pub fn new(
        limits: SourceProviderLimits,
        root_bytes: usize,
        root_lines: usize,
        control: &'a dyn PipelineControl,
    ) -> Self {
        Self {
            limits,
            root_bytes,
            root_lines,
            control,
            admitted: RefCell::new(BTreeMap::new()),
            admitted_bytes: Cell::new(0),
            logical_root: None,
            protect: None,
            missing_headers: RefCell::new(BTreeSet::new()),
        }
    }

    /// Reserve input names for hosts that also publish outputs. The hook sees
    /// both the selected spelling and its canonical target before decoding,
    /// including inputs that turn out to be unreadable or over budget.
    pub fn with_path_guard(mut self, protect: fn(&Path) -> std::io::Result<()>) -> Self {
        self.protect = Some(protect);
        self
    }

    /// Present files under this directory by their relative names. All
    /// admission, alias checks and guards still use canonical disk paths.
    /// Files outside the root keep their absolute identities.
    pub fn with_logical_root(mut self, root: &Path) -> std::io::Result<Self> {
        self.logical_root = Some(root.canonicalize()?);
        Ok(self)
    }

    fn guard(&self, path: &Path) -> Result<(), PreprocessorError> {
        if let Some(protect) = self.protect {
            protect(path).map_err(|e| PreprocessorError::from_io(e, path))?;
        }
        Ok(())
    }

    /// Missing candidates that would take priority over the headers read
    /// by this compile. A cache hit must check that they are still absent.
    pub fn missing_headers(self) -> std::sync::Arc<[PathBuf]> {
        self.missing_headers.into_inner().into_iter().collect()
    }

    fn load(&self, path: &Path, root: bool) -> Result<SourceDocument, PreprocessorError> {
        self.checkpoint()?;
        let io_error = |error| PreprocessorError::from_io(error, path);
        let path = path.canonicalize().map_err(io_error)?;
        self.guard(&path)?;
        let (mut file, metadata) = open_regular_source(&path).map_err(io_error)?;
        let admitted = self.admitted.borrow();
        let previous = admitted.get(&path).copied().unwrap_or(0);
        // A file list can have thousands of distinct roots. Debit a reread
        // once without rescanning every previous source for every new one.
        let used = self.admitted_bytes.get().saturating_sub(previous);
        let dependencies = admitted
            .len()
            .saturating_add(usize::from(!admitted.contains_key(&path)));
        drop(admitted);
        let ensure = |resource, requested, limit| {
            if requested > limit {
                Err(PreprocessorError::resource_limit(
                    resource,
                    requested,
                    limit,
                    Some(path.clone()),
                    0,
                ))
            } else {
                Ok(())
            }
        };
        ensure(
            SourceResource::Dependencies,
            dependencies,
            self.limits.max_dependencies,
        )?;
        let ensure_bytes = |bytes| {
            if root {
                ensure(SourceResource::RootBytes, bytes, self.root_bytes)?;
            }
            ensure(
                SourceResource::TotalSourceBytes,
                used.saturating_add(bytes),
                self.limits.max_total_source_bytes,
            )
        };
        ensure_bytes(usize::try_from(metadata.len()).unwrap_or(usize::MAX))?;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        let mut newlines = 0usize;
        loop {
            self.checkpoint()?;
            let count = match file.read(&mut chunk) {
                Ok(count) => count,
                // A signal may interrupt a read without making the source
                // invalid. Retry through the cancellation checkpoint.
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(io_error(error)),
            };
            if count == 0 {
                break;
            }
            ensure_bytes(bytes.len().saturating_add(count))?;
            if root && self.root_lines != usize::MAX {
                newlines = newlines
                    .saturating_add(chunk[..count].iter().filter(|&&byte| byte == b'\n').count());
                // Match str::lines: LF terminates a line (including CRLF),
                // and a nonempty unterminated tail is one more line. Count
                // bytes before decoding so an over-budget source stops here.
                let lines = newlines.saturating_add(usize::from(chunk[count - 1] != b'\n'));
                ensure(SourceResource::RootLines, lines, self.root_lines)?;
            }
            bytes
                .try_reserve(count)
                .map_err(|error| io_error(std::io::Error::other(error)))?;
            bytes.extend_from_slice(&chunk[..count]);
        }
        let source = String::from_utf8(bytes).map_err(|error| {
            io_error(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })?;
        let source = super::release_patch::patch_shipped_file(&path, source)?;
        self.admitted_bytes.set(used.saturating_add(source.len()));
        self.admitted
            .borrow_mut()
            .insert(path.clone(), source.len());
        let logical = self
            .logical_root
            .as_deref()
            .and_then(|root| path.strip_prefix(root).ok())
            .map(Path::to_owned)
            .unwrap_or(path);
        Ok(SourceDocument::provided(logical, source))
    }
}

impl SourceProvider for BoundedFileSystemSourceProvider<'_> {
    fn load_root(&self, requested: &Path) -> Result<SourceDocument, PreprocessorError> {
        self.guard(requested)?;
        self.load(requested, true)
    }

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<SourceDocument>, PreprocessorError> {
        let parent = including_file.and_then(Path::parent);
        let physical = parent
            .filter(|path| path.is_relative())
            .and_then(|path| self.logical_root.as_ref().map(|root| root.join(path)));
        for directory in physical
            .as_deref()
            .or(parent)
            .into_iter()
            .chain(include_paths.iter().map(PathBuf::as_path))
        {
            self.checkpoint()?;
            let path = directory.join(requested);
            if include_candidate_exists(&path)? {
                self.guard(&path)?;
                return self.load(&path, false).map(Some);
            }
            self.missing_headers.borrow_mut().insert(path);
        }
        Ok(None)
    }

    fn checkpoint(&self) -> Result<(), PreprocessorError> {
        if self.control.is_cancelled() {
            Err(PreprocessorError::cancelled())
        } else {
            Ok(())
        }
    }

    fn limits(&self) -> SourceProviderLimits {
        self.limits
    }
}
