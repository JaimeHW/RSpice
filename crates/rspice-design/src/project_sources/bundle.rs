//! What one project-owned source closure can be asked to do.
//!
//! A bundle is a graph, not a file list: files, the build profile, and the
//! dependency edges between them move together or not at all. Every mutation
//! here re-derives the closure digest and invalidates validation, so a bundle
//! can never advertise a receipt for bytes it no longer holds.

use super::*;

/// A file of a source with its new text.
#[derive(Debug, Clone)]
pub struct SourceCopy {
    pub logical_path: String,
    pub text: String,
    /// The file it is kept in from now on, with the digest of the text there.
    /// `None` for a source that the project holds as text.
    pub kept: Option<(std::path::PathBuf, ContentDigest)>,
}

impl ProjectSourceBundle {
    pub fn try_new(
        owner: ProjectSourceOwner,
        root_path: impl Into<String>,
        root_content: impl Into<String>,
        files: impl IntoIterator<Item = ProjectSourceFile>,
        dependencies: impl IntoIterator<Item = ProjectSourceDependency>,
    ) -> Result<Self, ProjectSourceError> {
        Self::try_new_with_id_and_build_profile(
            ProjectSourceId::new(),
            owner,
            (root_path, root_content),
            files,
            dependencies,
            None,
        )
    }

    /// Construct a source bundle with an explicit persisted build profile, so
    /// a build profile never depends on path or content heuristics.
    pub fn try_new_with_build_profile(
        owner: ProjectSourceOwner,
        root_path: impl Into<String>,
        root_content: impl Into<String>,
        files: impl IntoIterator<Item = ProjectSourceFile>,
        dependencies: impl IntoIterator<Item = ProjectSourceDependency>,
        build_profile: Option<String>,
    ) -> Result<Self, ProjectSourceError> {
        Self::try_new_with_id_and_build_profile(
            ProjectSourceId::new(),
            owner,
            (root_path, root_content),
            files,
            dependencies,
            build_profile,
        )
    }

    pub fn try_new_with_id(
        id: ProjectSourceId,
        owner: ProjectSourceOwner,
        root_path: impl Into<String>,
        root_content: impl Into<String>,
        files: impl IntoIterator<Item = ProjectSourceFile>,
        dependencies: impl IntoIterator<Item = ProjectSourceDependency>,
    ) -> Result<Self, ProjectSourceError> {
        Self::try_new_with_id_and_build_profile(
            id,
            owner,
            (root_path, root_content),
            files,
            dependencies,
            None,
        )
    }

    fn try_new_with_id_and_build_profile(
        id: ProjectSourceId,
        owner: ProjectSourceOwner,
        root: (impl Into<String>, impl Into<String>),
        files: impl IntoIterator<Item = ProjectSourceFile>,
        dependencies: impl IntoIterator<Item = ProjectSourceDependency>,
        build_profile: Option<String>,
    ) -> Result<Self, ProjectSourceError> {
        let (root_path, root_content) = root;
        let root_path = root_path.into();
        let mut bundle = Self {
            id,
            owner,
            shared_with: Vec::new(),
            root: ProjectSourceDocument::try_new_with_id(
                ProjectSourceDocumentId::migrated(id, &root_path),
                root_path,
                root_content,
            )?,
            files: files.into_iter().collect(),
            dependencies: dependencies.into_iter().collect(),
            build_profile,
            file: None,
            disk: BTreeMap::new(),
            revision: ObjectRevision::INITIAL,
            validated_identity: None,
            qualifications: Vec::new(),
            library_id: None,
        };
        bundle.canonicalize();
        bundle.validate()?;
        Ok(bundle)
    }

    #[must_use]
    pub const fn id(&self) -> ProjectSourceId {
        self.id
    }

    #[must_use]
    pub fn owner(&self) -> &ProjectSourceOwner {
        &self.owner
    }

    /// The Verilog-A cell views beside the owner's that each select a module
    /// of this source.
    #[must_use]
    pub fn shared_with(&self) -> &[CellViewRef] {
        &self.shared_with
    }

    /// Every cell view this source serves: the owner's, when the owner is a
    /// cell view, then each view it is shared with.
    pub fn cell_views(&self) -> impl Iterator<Item = &CellViewRef> {
        let owner = match &self.owner {
            ProjectSourceOwner::CellView { reference } => Some(reference),
            ProjectSourceOwner::ProjectWide => None,
        };
        owner.into_iter().chain(&self.shared_with)
    }

    /// Share this source with the Verilog-A cell view `reference`, which
    /// selects a module of it the way the owner's view does. An edit through
    /// any of the views is an edit of the one source each of them compiles.
    pub fn share_with(&mut self, reference: CellViewRef) -> Result<(), ProjectSourceError> {
        let mut shared = self.clone();
        shared.shared_with.push(reference);
        shared.canonicalize();
        shared.validate()?;
        *self = shared;
        Ok(())
    }

    /// Whether this source serves the holder `key`: it is the owner, or one
    /// of the views the source is shared with.
    pub(super) fn serves(&self, key: &CanonicalProjectSourceOwnerKey) -> bool {
        self.served_keys().any(|served| &served == key)
    }

    /// The owner key of every holder this source serves.
    pub(super) fn served_keys(&self) -> impl Iterator<Item = CanonicalProjectSourceOwnerKey> + '_ {
        std::iter::once(self.owner.canonical_key()).chain(
            self.shared_with
                .iter()
                .map(|reference| ProjectSourceOwner::cell_view(reference.clone()).canonical_key()),
        )
    }

    /// Stop serving the views `matches` names. When that takes the owner's
    /// view while the source is still shared, the first view it is shared
    /// with owns it now. Returns whether the source still serves a view.
    pub(super) fn release_cell_views(&mut self, matches: impl Fn(&CellViewRef) -> bool) -> bool {
        self.shared_with.retain(|reference| !matches(reference));
        let ProjectSourceOwner::CellView { reference } = &self.owner else {
            return true;
        };
        if !matches(reference) {
            return true;
        }
        if self.shared_with.is_empty() {
            return false;
        }
        // The owner is framed into the closure digest, so evidence for the
        // old owner no longer speaks for the source. Like a move, the change
        // is a revision; a source with no revision number left keeps its last.
        self.owner = ProjectSourceOwner::cell_view(self.shared_with.remove(0));
        if let Ok(revision) = next_revision(self.revision, self.root.file_name()) {
            self.revision = revision;
        }
        self.invalidate_validation();
        true
    }

    #[must_use]
    pub fn root(&self) -> &ProjectSourceDocument {
        &self.root
    }

    #[must_use]
    pub fn files(&self) -> &[ProjectSourceFile] {
        &self.files
    }

    #[must_use]
    pub fn dependencies(&self) -> &[ProjectSourceDependency] {
        &self.dependencies
    }

    #[must_use]
    pub fn qualifications(&self) -> &[ProjectSourceQualificationRecord] {
        &self.qualifications
    }

    /// The last compile of `module` of the text this bundle holds now, if
    /// one is on record; `None` for any module the view leaves to the
    /// compiler.
    #[must_use]
    pub fn current_qualification_of(
        &self,
        module: Option<&str>,
    ) -> Option<&ProjectSourceQualificationRecord> {
        self.qualification_at(module, self.closure_digest())
    }

    /// The last compile of `module` of the text whose closure digest is
    /// `digest`, for a caller that already knows the digest.
    #[must_use]
    pub fn qualification_at(
        &self,
        module: Option<&str>,
        digest: ContentDigest,
    ) -> Option<&ProjectSourceQualificationRecord> {
        self.qualifications
            .iter()
            .rev()
            .find(|record| record.source_closure_digest == digest && record.is_of_module(module))
    }

    /// Whether `module` was ever compiled from any text of this bundle.
    #[must_use]
    pub fn ever_qualified(&self, module: Option<&str>) -> bool {
        self.qualifications
            .iter()
            .any(|record| record.is_of_module(module))
    }

    /// Append immutable qualification evidence for the exact current source
    /// identity. Evidence never rewrites or deletes prior attempts.
    pub fn append_qualification(
        &mut self,
        record: ProjectSourceQualificationAttempt,
    ) -> Result<u64, ProjectSourceError> {
        if record.source_revision != self.revision.get()
            || record.source_closure_digest != self.closure_digest()
        {
            return Err(ProjectSourceError::QualificationIdentityMismatch);
        }
        let sequence = self
            .qualifications
            .last()
            .map_or(1, |previous| previous.sequence.saturating_add(1));
        let record = ProjectSourceQualificationRecord {
            sequence,
            attempt_id: record.attempt_id,
            recorded_at_unix_ms: record.recorded_at_unix_ms,
            source_revision: record.source_revision,
            source_closure_digest: record.source_closure_digest,
            profile_digest: record.profile_digest,
            package_name: record.package_name,
            package_version: record.package_version,
            selected_module: record.selected_module,
            compiler_version: record.compiler_version,
            disposition: record.disposition,
            report_digest: record.report_digest,
            targets: record.targets,
            checks: record.checks,
            error_count: record.error_count,
            warning_count: record.warning_count,
            duration_ms: record.duration_ms,
            stages: record.stages,
            findings: record.findings,
            trigger: record.trigger,
        };
        record.validate()?;
        self.qualifications.push(record);
        if self.qualifications.len() > RETAINED_QUALIFICATION_RECORDS {
            let oldest = self.qualifications.len() - RETAINED_QUALIFICATION_RECORDS;
            self.qualifications.drain(..oldest);
        }
        Ok(sequence)
    }

    /// What the compiles made here say of this source, if it was compiled.
    #[must_use]
    pub fn compiles(&self) -> Option<ProjectSourceCompiles> {
        let compiles = ProjectSourceCompiles {
            root_validated: self.root.validated_identity,
            validated: self.validated_identity,
            qualifications: self.qualifications.clone(),
        };
        (compiles.root_validated.is_some()
            || compiles.validated.is_some()
            || !compiles.qualifications.is_empty())
        .then_some(compiles)
    }

    /// Take what the compiles of this project said of the source, unless it
    /// brings its own. A text that is not the one a compile passed is not
    /// marked as passed.
    pub(super) fn take_compiles(&mut self, compiles: ProjectSourceCompiles) {
        if self.compiles().is_some() {
            return;
        }
        self.root.validated_identity = compiles.root_validated;
        if !self.root.validation_is_current() {
            self.root.validated_identity = None;
        }
        self.validated_identity = compiles.validated;
        if !self.validation_is_current() {
            self.validated_identity = None;
        }
        self.qualifications = compiles.qualifications;
        self.qualifications
            .retain(|record| record.source_revision <= self.revision.get());
    }

    /// Take an identity of this source's own, kept from its library's file:
    /// one that follows from its cell and the identity the file gives it.
    pub(super) fn take_library_identity(&mut self) {
        let from_file = self.library_id.unwrap_or(self.id);
        self.id = ProjectSourceId(Uuid::new_v5(
            &LIBRARY_SOURCE_ID_NAMESPACE,
            format!("{}\0{}", self.owner.canonical_key(), from_file.as_uuid()).as_bytes(),
        ));
        self.library_id = Some(from_file);
    }

    /// This source as the file of its library holds it: under the identity
    /// the file gives it, and without what one project's compiles said of it.
    #[must_use]
    pub fn library_record(&self) -> Self {
        let mut record = self.clone();
        record.id = self.library_id.unwrap_or(self.id);
        record.library_id = None;
        record.without_compiles();
        record
    }

    fn without_compiles(&mut self) {
        self.root.validated_identity = None;
        self.validated_identity = None;
        self.qualifications = Vec::new();
    }

    /// This bundle as its author wrote it, without what a compile proved of
    /// it: the content whose change makes the document unsaved.
    ///
    /// A source kept in files is unsaved only where its text is not what is
    /// on disk: a file read again after a change made outside, and the
    /// revisions that reading counts, leave nothing to save.
    #[must_use]
    pub fn authored_content(&self) -> Self {
        let mut authored = self.clone();
        authored.without_compiles();
        if authored.file.is_some() {
            let on_disk = |path: &str, content: &str| {
                self.disk_text(path).known == Some(source_text_digest(content))
            };
            authored.revision = ObjectRevision::INITIAL;
            authored.root.revision = ObjectRevision::INITIAL;
            if on_disk(&self.root.file_name, &self.root.content) {
                authored.root.content = ON_DISK.to_owned();
            }
            for file in &mut authored.files {
                file.revision = ObjectRevision::INITIAL;
                if on_disk(&file.logical_path, &file.content) {
                    file.content = ON_DISK.to_owned();
                }
            }
            authored.disk.clear();
        }
        authored
    }

    /// Where the main file of a source kept in files is, as the project
    /// keeps it: see [`Self::file_path`].
    #[must_use]
    pub fn file(&self) -> Option<&std::path::Path> {
        self.file.as_deref()
    }

    /// Keep this source in the file at `path`, by its path from
    /// `project_folder` when it is under that folder, else by its whole
    /// path; `None` keeps it as text in the project.
    pub fn set_file(
        &mut self,
        path: Option<&std::path::Path>,
        project_folder: Option<&std::path::Path>,
    ) {
        self.file = path.map(|path| crate::deck::stored_deck_path(path, project_folder));
        if self.file.is_none() {
            self.disk.clear();
        }
    }

    /// The main file on disk, resolved against `project_folder` when the
    /// project keeps it by a relative path.
    #[must_use]
    pub fn file_path(
        &self,
        project_folder: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        let file = self.file.as_ref()?;
        Some(match project_folder {
            Some(folder) if file.is_relative() => folder.join(file),
            _ => file.clone(),
        })
    }

    /// Keep the main file where it is when the project moves from the
    /// folder `from` to the folder `to`.
    pub fn rebase_file(&mut self, from: Option<&std::path::Path>, to: Option<&std::path::Path>) {
        let Some(file) = &self.file else {
            return;
        };
        if from == to || (file.is_relative() && from.is_none()) {
            return;
        }
        if let Some(path) = self.file_path(from) {
            self.file = Some(crate::deck::stored_deck_path(&path, to));
        }
    }

    /// How the file at `logical_path` is named to the reader. A source kept
    /// in files names it by its path from the main file's folder when it is
    /// in that folder or under it, else by where it is on disk; a source
    /// kept in the project names it by its logical path.
    #[must_use]
    pub fn shown_path(&self, logical_path: &str) -> String {
        if self.file.is_none() {
            return logical_path.to_owned();
        }
        let folder = self
            .root
            .file_name
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);
        if let Some(inside) = logical_path
            .strip_prefix(folder)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return inside.to_owned();
        }
        self.disk_path(logical_path).map_or_else(
            || logical_path.to_owned(),
            |path| path.display().to_string(),
        )
    }

    /// Where the file at `logical_path` of a source kept in files is on
    /// disk. The build profile is the project's, never a file on disk, and a
    /// browser reaches no file by its path.
    #[must_use]
    pub fn disk_path(&self, logical_path: &str) -> Option<std::path::PathBuf> {
        if self.file.is_none()
            || cfg!(target_arch = "wasm32")
            || self.is_build_profile(logical_path)
        {
            return None;
        }
        self.retained_logical_path(logical_path)
            .map(super::logical_disk_path)
    }

    /// What is known of the text the file at `logical_path` holds on disk.
    #[must_use]
    pub fn disk_text(&self, logical_path: &str) -> ProjectSourceDiskText {
        self.disk
            .get(&path_key(logical_path))
            .copied()
            .unwrap_or_default()
    }

    /// Record that the file at `logical_path` holds the text of `digest` on
    /// disk.
    pub fn record_disk_text(&mut self, logical_path: &str, digest: ContentDigest) {
        self.set_disk_text(logical_path, ProjectSourceDiskText::holding(digest));
    }

    /// Record `disk` as what is known of the file at `logical_path`.
    pub(super) fn set_disk_text(&mut self, logical_path: &str, disk: ProjectSourceDiskText) {
        self.disk.insert(path_key(logical_path), disk);
    }

    /// Whether the file at `logical_path` changed on disk while an edit of
    /// it is not saved yet.
    #[must_use]
    pub fn changed_under_edit(&self, logical_path: &str) -> bool {
        self.disk_text(logical_path).changed.is_some() && self.has_unsaved_disk_file(logical_path)
    }

    /// Each file of a source kept in files, its main file first, with its
    /// text. The build profile is the project's, never a file on disk.
    pub fn disk_files(&self) -> impl Iterator<Item = (&str, &str)> {
        let kept = self.file.is_some();
        std::iter::once((self.root.file_name.as_str(), self.root.content.as_str()))
            .chain(
                self.files
                    .iter()
                    .map(|file| (file.logical_path.as_str(), file.content.as_str())),
            )
            .filter(move |(path, _)| kept && !self.is_build_profile(path))
    }

    /// Each file of a source kept in files whose text is not what the file
    /// is known to hold on disk: an edit not yet saved, or a text that has
    /// not been compared with the disk.
    #[must_use]
    pub fn unsaved_disk_files(&self) -> Vec<(&str, &str)> {
        self.disk_files()
            .filter(|(path, content)| {
                self.disk_text(path).known != Some(source_text_digest(content))
            })
            .collect()
    }

    /// Whether the file at `logical_path` is kept on disk and its text is
    /// not what it is known to hold there.
    #[must_use]
    pub fn has_unsaved_disk_file(&self, logical_path: &str) -> bool {
        self.disk_path(logical_path).is_some()
            && self.file_content(logical_path).is_some_and(|content| {
                self.disk_text(logical_path).known != Some(source_text_digest(content))
            })
    }

    /// Hold `content` as the text of the file at `logical_path`, with `disk`
    /// known of it, as another source that holds the same file does.
    pub(super) fn take_disk_text(
        &mut self,
        logical_path: &str,
        content: &str,
        disk: ProjectSourceDiskText,
    ) -> Result<(), ProjectSourceError> {
        if self.file_content(logical_path) != Some(content) {
            self.replace_file_content(logical_path, content.to_owned())?;
        }
        self.disk.insert(path_key(logical_path), disk);
        Ok(())
    }

    /// Make every held text an edit over what the disk holds, whatever was
    /// on disk when the text was kept: an older version a reader brings back
    /// is what they asked for, though its files hold newer text.
    pub fn hold_texts_over_disk(&mut self) {
        let unsaved = self
            .unsaved_disk_files()
            .into_iter()
            .map(|(path, _)| path_key(path))
            .collect::<BTreeSet<_>>();
        self.disk.retain(|path, _| unsaved.contains(path));
    }

    /// Name the files from `root`, where the main file is now that the
    /// project's folder has another place: every file in that folder is in
    /// the new one, and a file elsewhere stays where it is.
    pub fn follow_moved_project(&mut self, root: &std::path::Path) {
        let moved = || {
            let inside = self.file.as_ref().filter(|file| file.is_relative())?;
            let inside = super::disk_logical_path(&format!("/{}", inside.to_string_lossy()))?;
            let now = super::disk_logical_path(&root.to_string_lossy())?;
            if path_key(&now) == path_key(&self.root.file_name) {
                return None;
            }
            let from = self.root.file_name.strip_suffix(&inside)?;
            let to = now.strip_suffix(&inside)?;
            if !(from.ends_with('/') && to.ends_with('/')) {
                return None;
            }
            let mut candidate = self.clone();
            candidate
                .rename_files(|path| {
                    path.strip_prefix(from)
                        .map_or_else(|| path.to_owned(), |rest| format!("{to}{rest}"))
                })
                .ok()?;
            Some(candidate)
        };
        if let Some(moved) = moved() {
            *self = moved;
        }
    }

    /// Keep this source as text where its cell is, in no file of its own.
    /// Its files are named from the folder that holds them all, so an
    /// include still resolves between them and no name says where they were
    /// on disk; the include folders of its build settings follow.
    pub fn keep_as_text(&mut self) -> Result<(), ProjectSourceError> {
        if self.file.is_none() {
            return Ok(());
        }
        let root_folder = self.root.file_name.rsplit_once('/').map(|(root, _)| root);
        // Read as a table, so what the profile says besides is kept.
        let profile = self
            .build_profile
            .as_deref()
            .and_then(|path| self.file_content(path))
            .and_then(|text| toml::from_str::<toml::Table>(text).ok());
        let include_folders = profile
            .as_ref()
            .and_then(|profile| profile.get("include_paths")?.as_array())
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .filter_map(|folder| super::logical_include_folder(root_folder, folder))
            .collect::<Vec<_>>();
        let top = {
            let mut top = root_folder.map_or("", |folder| &self.root.file_name[..=folder.len()]);
            let holds = |top: &str| {
                self.disk_files()
                    .map(|(path, _)| path)
                    .chain(include_folders.iter().map(String::as_str))
                    .all(|path| path.len() > top.len() && path.starts_with(top))
            };
            while !holds(top) {
                top = top[..top.len() - 1].rfind('/').map_or("", |at| &top[..=at]);
            }
            top.to_owned()
        };
        let inside = |path: &str| path.strip_prefix(&top).unwrap_or(path).to_owned();
        let mut candidate = self.clone();
        if let Some(mut profile) = profile.filter(|_| !include_folders.is_empty())
            && let Some(path) = candidate.build_profile.clone()
        {
            profile.insert(
                "include_paths".to_owned(),
                include_folders
                    .iter()
                    .map(|folder| toml::Value::String(inside(folder)))
                    .collect::<Vec<_>>()
                    .into(),
            );
            if let Ok(text) = toml::to_string_pretty(&profile) {
                candidate.replace_file_content_without_bundle_revision(&path, text)?;
            }
        }
        candidate.file = None;
        candidate.disk.clear();
        candidate.rename_files(inside)?;
        *self = candidate;
        Ok(())
    }

    /// Hold the texts of `copies`, and read each from the file that it is
    /// kept in from now on. `project_folder` is where the project is.
    pub fn take_copies(
        &mut self,
        copies: &[SourceCopy],
        project_folder: Option<&std::path::Path>,
    ) -> Result<(), ProjectSourceError> {
        let mut candidate = self.clone();
        let mut names = BTreeMap::new();
        for copy in copies {
            let (path, text) = (copy.logical_path.as_str(), copy.text.clone());
            candidate.replace_file_content_without_bundle_revision(path, text)?;
            let Some((file, digest)) = &copy.kept else {
                continue;
            };
            if path_key(path) == path_key(&candidate.root.file_name) {
                candidate.set_file(Some(file), project_folder);
            }
            if let Some(name) = super::disk_logical_path(&file.to_string_lossy()) {
                names.insert(path_key(path), (name, *digest));
            }
        }
        candidate.rename_files(|path| {
            (names.get(&path_key(path))).map_or_else(|| path.to_owned(), |(name, _)| name.clone())
        })?;
        for (name, digest) in names.values() {
            candidate.record_disk_text(name, *digest);
        }
        *self = candidate;
        Ok(())
    }

    /// Hold no text of the files `paths`, which are kept on disk. They are
    /// read there the next time. It is the same source at the same revision.
    pub fn leave_out_texts(&mut self, paths: &[String]) {
        for path in paths {
            let key = path_key(path);
            if path_key(&self.root.file_name) == key {
                self.root.content.clear();
                self.root.invalidate_validation();
            }
            for file in &mut self.files {
                if path_key(&file.logical_path) == key {
                    file.content.clear();
                }
            }
            self.record_disk_text(path, super::source_text_digest(""));
        }
        self.invalidate_validation();
    }

    /// Whether `other` holds the same texts under the same names in the same
    /// files.
    #[must_use]
    pub fn reads_as(&self, other: &Self) -> bool {
        self.file == other.file && self.closure_digest_as(&other.owner) == other.closure_digest()
    }

    /// Hold the texts of `other` under its names and in its files, as a new
    /// revision of this source.
    pub(super) fn read_as(&mut self, other: &Self) -> Result<(), ProjectSourceError> {
        let mut candidate = self.clone();
        candidate.file.clone_from(&other.file);
        candidate.disk.clone_from(&other.disk);
        candidate.restore_source_graph(self.revision, other.source_graph())?;
        *self = candidate;
        Ok(())
    }

    /// Give each file the name `renamed` answers, the build profile aside.
    fn rename_files(&mut self, renamed: impl Fn(&str) -> String) -> Result<(), ProjectSourceError> {
        let profile = self.build_profile.as_deref().map(path_key);
        let renamed = |path: &str| {
            if profile.as_deref() == Some(path_key(path).as_str()) {
                path.to_owned()
            } else {
                renamed(path)
            }
        };
        self.disk = self
            .disk_files()
            .map(|(path, _)| (path_key(&renamed(path)), self.disk_text(path)))
            .collect();
        self.root.file_name = renamed(&self.root.file_name);
        for file in &mut self.files {
            file.logical_path = renamed(&file.logical_path);
        }
        for dependency in &mut self.dependencies {
            dependency.importer = renamed(&dependency.importer);
            dependency.imported = renamed(&dependency.imported);
        }
        self.advance_revision()?;
        self.invalidate_validation();
        self.canonicalize();
        self.validate()
    }

    /// The include graph by folded path.
    fn include_graph(&self) -> BTreeMap<String, Vec<String>> {
        let mut graph = BTreeMap::<String, Vec<String>>::new();
        for dependency in &self.dependencies {
            let (importer, imported) = dependency.canonical_key();
            graph.entry(importer).or_default().push(imported);
        }
        graph
    }

    /// Drop each file no include reaches, as a source kept in files holds
    /// one while it has unsaved edits.
    pub(super) fn drop_files_not_included(&mut self) {
        let reached = super::reached_files(&path_key(&self.root.file_name), &self.include_graph());
        self.files
            .retain(|file| reached.contains(&path_key(&file.logical_path)));
    }

    /// Replace a source kept in files with what was read of its files from
    /// disk: its main file `root`, every other file `files` holds, the
    /// include `edges` that reach them, and what is known of each on disk.
    /// The build profile stays as it is. A file already held keeps its
    /// identity; a file no longer reached goes, unless `disk` still names
    /// it, as it does one with unsaved edits. Returns whether the source
    /// changed.
    pub fn replace_from_disk(
        &mut self,
        root: (String, String),
        files: Vec<(String, String)>,
        edges: Vec<(String, String)>,
        disk: BTreeMap<String, ProjectSourceDiskText>,
    ) -> Result<bool, ProjectSourceError> {
        let before = self.closure_digest();
        let mut candidate = self.clone();
        let profile = candidate.build_profile.clone();
        let is_profile = |path: &str| {
            profile
                .as_deref()
                .is_some_and(|profile| path_key(profile) == path_key(path))
        };
        let mut held: BTreeMap<String, ProjectSourceFile> = candidate
            .files
            .drain(..)
            .map(|file| (path_key(&file.logical_path), file))
            .collect();
        let profile_file = profile
            .as_deref()
            .and_then(|profile| held.remove(&path_key(profile)));
        let (root_path, root_content) = root;
        candidate.root.replace_imported(root_path, root_content)?;
        for (path, content) in files {
            if is_profile(&path) || path_key(&path) == path_key(&candidate.root.file_name) {
                continue;
            }
            let file = match held.remove(&path_key(&path)) {
                Some(mut file) => {
                    if file.content != content {
                        validate_source_content(&file.logical_path, &content)?;
                        file.revision = next_revision(file.revision, &file.logical_path)?;
                        file.content = content;
                    }
                    file
                }
                None => ProjectSourceFile::try_new(path, content)?,
            };
            candidate.files.push(file);
        }
        let disk = disk
            .into_iter()
            .map(|(path, text)| (path_key(&path), text))
            .collect::<BTreeMap<_, _>>();
        candidate.files.extend(
            held.into_values()
                .filter(|file| disk.contains_key(&path_key(&file.logical_path))),
        );
        candidate.dependencies = edges
            .into_iter()
            .map(|(importer, imported)| ProjectSourceDependency::try_new(importer, imported))
            .collect::<Result<_, _>>()?;
        if let Some(profile_file) = profile_file {
            candidate
                .dependencies
                .push(ProjectSourceDependency::try_new(
                    candidate.root.logical_path(),
                    profile_file.logical_path(),
                )?);
            candidate.files.push(profile_file);
        }
        // What was known of a file no longer reached stays known: an undo
        // that brings the file back brings back no unsaved edit with it.
        candidate.disk.extend(disk);
        candidate.canonicalize();
        candidate
            .dependencies
            .dedup_by(|one, two| one.canonical_key() == two.canonical_key());
        let changed = candidate.closure_digest() != before;
        if changed {
            candidate.advance_revision()?;
            candidate.invalidate_validation();
        }
        candidate.validate()?;
        *self = candidate;
        Ok(changed)
    }

    /// The logical path of the file holding the build profile, if any.
    #[must_use]
    pub fn build_profile_path(&self) -> Option<&str> {
        self.build_profile.as_deref()
    }

    /// Whether `logical_path` names the build profile file.
    #[must_use]
    pub fn is_build_profile(&self, logical_path: &str) -> bool {
        self.build_profile
            .as_deref()
            .is_some_and(|path| path_key(path) == path_key(logical_path))
    }

    /// Return the exact retained UTF-8 source for one portable logical path.
    /// Lookups are case-insensitive because bundle validation rejects paths
    /// that would collide on a supported desktop filesystem.
    #[must_use]
    pub fn file_content(&self, logical_path: &str) -> Option<&str> {
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            return Some(self.root.content());
        }
        self.files
            .iter()
            .find(|file| path_key(file.logical_path()) == key)
            .map(ProjectSourceFile::content)
    }

    #[must_use]
    pub fn document_id(&self, logical_path: &str) -> Option<ProjectSourceDocumentId> {
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            return Some(self.root.id());
        }
        self.files
            .iter()
            .find(|file| path_key(file.logical_path()) == key)
            .map(ProjectSourceFile::id)
    }

    #[must_use]
    pub fn document_revision(&self, logical_path: &str) -> Option<ObjectRevision> {
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            return Some(self.root.revision());
        }
        self.files
            .iter()
            .find(|file| path_key(file.logical_path()) == key)
            .map(ProjectSourceFile::revision)
    }

    #[must_use]
    pub fn contains_file(&self, logical_path: &str) -> bool {
        self.file_content(logical_path).is_some()
    }

    #[must_use]
    pub const fn revision(&self) -> ObjectRevision {
        self.revision
    }

    /// The files, edges and build profile the bundle holds now.
    #[must_use]
    pub fn source_graph(&self) -> ProjectSourceGraph {
        ProjectSourceGraph {
            root: self.root.clone(),
            files: self.files.clone(),
            dependencies: self.dependencies.clone(),
            build_profile: self.build_profile.clone(),
        }
    }

    /// Put `graph` back as a new revision. The expected-current check keeps
    /// an undo step from applying to a newer bundle, and current ownership
    /// is kept. Whether anything changed.
    pub fn restore_source_graph(
        &mut self,
        expected_current: ObjectRevision,
        graph: ProjectSourceGraph,
    ) -> Result<bool, ProjectSourceError> {
        if self.revision != expected_current {
            return Err(ProjectSourceError::StaleRevisionRestore {
                expected: expected_current.get(),
                found: self.revision.get(),
            });
        }
        if self.root == graph.root
            && self.files == graph.files
            && self.dependencies == graph.dependencies
            && self.build_profile == graph.build_profile
        {
            return Ok(false);
        }
        let mut candidate = self.clone();
        candidate.root = graph.root;
        candidate.files = graph.files;
        candidate.dependencies = graph.dependencies;
        candidate.build_profile = graph.build_profile;
        candidate.advance_revision()?;
        candidate.root.revision = candidate.revision;
        for file in &mut candidate.files {
            file.revision = candidate.revision;
        }
        candidate.invalidate_validation();
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    #[must_use]
    pub const fn validated_identity(&self) -> Option<ProjectSourceValidationIdentity> {
        self.validated_identity
    }

    #[must_use]
    pub fn validation_is_current(&self) -> bool {
        self.validated_identity.is_some_and(|identity| {
            identity.revision == self.revision && identity.content_digest == self.closure_digest()
        })
    }

    /// SHA-256 over an explicitly versioned sequence of length-framed owner,
    /// path, edge, build profile, and exact UTF-8 content fields. Framing prevents
    /// concatenation ambiguity; canonical ordering makes the result independent
    /// of insertion order.
    #[must_use]
    pub fn closure_digest(&self) -> ContentDigest {
        self.closure_digest_as(&self.owner)
    }

    fn closure_digest_as(&self, owner: &ProjectSourceOwner) -> ContentDigest {
        let mut hasher = Sha256::new();
        hash_frame(&mut hasher, CLOSURE_DIGEST_DOMAIN);
        match owner {
            ProjectSourceOwner::ProjectWide => hash_frame(&mut hasher, b"project-wide"),
            ProjectSourceOwner::CellView { reference } => {
                hash_frame(&mut hasher, b"cell-view");
                hash_frame(&mut hasher, reference.library.as_bytes());
                hash_frame(&mut hasher, reference.cell.as_bytes());
                hash_frame(&mut hasher, reference.view.as_bytes());
            }
        }
        hash_frame(&mut hasher, self.root.id.as_uuid().as_bytes());
        hash_frame(&mut hasher, self.root.file_name.as_bytes());
        hash_frame(&mut hasher, self.root.content.as_bytes());
        hash_u64(&mut hasher, self.files.len() as u64);
        for file in &self.files {
            hash_frame(&mut hasher, file.id.as_uuid().as_bytes());
            hash_frame(&mut hasher, file.logical_path.as_bytes());
            hash_frame(&mut hasher, file.content.as_bytes());
        }
        hash_u64(&mut hasher, self.dependencies.len() as u64);
        for dependency in &self.dependencies {
            hash_frame(&mut hasher, dependency.importer.as_bytes());
            hash_frame(&mut hasher, dependency.imported.as_bytes());
        }
        hash_u64(&mut hasher, u64::from(self.build_profile.is_some()));
        if let Some(path) = &self.build_profile {
            hash_frame(&mut hasher, path.as_bytes());
        }
        ContentDigest::from_bytes(hasher.finalize().into())
    }

    /// Replace exact bytes for one retained logical path atomically.
    pub fn replace_file_content(
        &mut self,
        logical_path: &str,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        validate_logical_path(logical_path)?;
        let key = path_key(logical_path);
        let mut candidate = self.clone();
        let changed = if path_key(&candidate.root.file_name) == key {
            candidate.root.replace_content(content)?
        } else if let Some(file) = candidate
            .files
            .iter_mut()
            .find(|file| path_key(&file.logical_path) == key)
        {
            if file.content == content {
                false
            } else {
                validate_source_content(&file.logical_path, &content)?;
                file.revision = next_revision(file.revision, &file.logical_path)?;
                file.content = content;
                true
            }
        } else {
            return Err(ProjectSourceError::MissingFile {
                logical_path: logical_path.to_owned(),
            });
        };
        if !changed {
            return Ok(false);
        }
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    /// Replace any number of documents as one journaled source-graph
    /// revision. Per-document revisions advance for changed documents, while
    /// the owning bundle advances exactly once and retains exactly one
    /// predecessor snapshot.
    pub fn replace_files_transactionally(
        &mut self,
        replacements: impl IntoIterator<Item = (String, String)>,
    ) -> Result<usize, ProjectSourceError> {
        let replacements = replacements.into_iter().collect::<Vec<_>>();
        let mut paths = BTreeSet::new();
        for (logical_path, _) in &replacements {
            validate_logical_path(logical_path)?;
            if !paths.insert(path_key(logical_path)) {
                return Err(ProjectSourceError::DuplicateLogicalPath {
                    logical_path: logical_path.clone(),
                });
            }
        }

        let mut candidate = self.clone();
        let mut changed = 0_usize;
        for (logical_path, content) in replacements {
            let key = path_key(&logical_path);
            let file_changed = if path_key(candidate.root.logical_path()) == key {
                candidate.root.replace_content(content)?
            } else if let Some(file) = candidate
                .files
                .iter_mut()
                .find(|file| path_key(file.logical_path()) == key)
            {
                if file.content == content {
                    false
                } else {
                    validate_source_content(file.logical_path(), &content)?;
                    file.revision = next_revision(file.revision, file.logical_path())?;
                    file.content = content;
                    true
                }
            } else {
                return Err(ProjectSourceError::MissingFile { logical_path });
            };
            changed += usize::from(file_changed);
        }
        if changed == 0 {
            return Ok(0);
        }
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.validate()?;
        *self = candidate;
        Ok(changed)
    }

    /// Add one dependency document to the sealed closure and attach it to an
    /// existing importer. The corresponding include is inserted at the start
    /// of the importer, so the authenticated graph and executable source can
    /// never diverge as a side effect of the authoring command.
    pub fn add_file(
        &mut self,
        importer: &str,
        file: ProjectSourceFile,
        line: Option<usize>,
    ) -> Result<bool, ProjectSourceError> {
        validate_logical_path(importer)?;
        file.validate()?;
        if self.contains_file(file.logical_path()) {
            return Err(ProjectSourceError::DuplicateLogicalPath {
                logical_path: file.logical_path().to_owned(),
            });
        }
        if !self.contains_file(importer) {
            return Err(ProjectSourceError::MissingFile {
                logical_path: importer.to_owned(),
            });
        }

        let mut candidate = self.clone();
        let imported = file.logical_path().to_owned();
        candidate.files.push(file);
        candidate
            .dependencies
            .push(ProjectSourceDependency::try_new(
                importer.to_owned(),
                imported.clone(),
            )?);
        candidate.insert_include(importer, &imported, line)?;
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    /// Add one project document as the build profile, with its dependency
    /// edge, as one source-graph revision. Unlike ordinary Verilog-A
    /// dependencies, a build profile is configuration and is therefore never
    /// injected as an `` `include `` directive into source text.
    pub fn add_build_profile_file(
        &mut self,
        importer: &str,
        file: ProjectSourceFile,
    ) -> Result<bool, ProjectSourceError> {
        validate_logical_path(importer)?;
        file.validate()?;
        if self.contains_file(file.logical_path()) {
            return Err(ProjectSourceError::DuplicateLogicalPath {
                logical_path: file.logical_path().to_owned(),
            });
        }
        if !self.contains_file(importer) {
            return Err(ProjectSourceError::MissingFile {
                logical_path: importer.to_owned(),
            });
        }
        if let Some(first) = &self.build_profile {
            return Err(ProjectSourceError::DuplicateSingletonRole {
                first: first.clone(),
                second: file.logical_path().to_owned(),
            });
        }

        let mut candidate = self.clone();
        let imported = file.logical_path().to_owned();
        candidate.files.push(file);
        candidate
            .dependencies
            .push(ProjectSourceDependency::try_new(importer, &imported)?);
        candidate.build_profile = Some(imported);
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    /// Rename one source document atomically. Every authenticated dependency
    /// endpoint and every include that realizes an incoming dependency is
    /// rewritten in the same transaction. The root remains the explicit root;
    /// only its portable logical path changes.
    pub fn rename_file(
        &mut self,
        current_path: &str,
        new_path: &str,
    ) -> Result<bool, ProjectSourceError> {
        validate_logical_path(current_path)?;
        validate_logical_path(new_path)?;
        let current_key = path_key(current_path);
        let new_key = path_key(new_path);
        let current = self
            .logical_path_with_original_case(current_path)
            .ok_or_else(|| ProjectSourceError::MissingFile {
                logical_path: current_path.to_owned(),
            })?;
        if current == new_path {
            return Ok(false);
        }
        if current_key != new_key && self.contains_file(new_path) {
            return Err(ProjectSourceError::DuplicateLogicalPath {
                logical_path: new_path.to_owned(),
            });
        }

        let mut candidate = self.clone();
        let canonical_current = candidate
            .logical_path_with_original_case(current_path)
            .ok_or_else(|| ProjectSourceError::MissingFile {
                logical_path: current_path.to_owned(),
            })?
            .to_owned();
        let incoming = candidate
            .dependencies
            .iter()
            .filter(|edge| path_key(edge.imported()) == current_key)
            .map(|edge| edge.importer().to_owned())
            .collect::<Vec<_>>();
        for importer in incoming {
            let renamed = super::include_name(&importer, new_path);
            candidate.rewrite_include(&importer, &canonical_current, Some(&renamed))?;
        }

        if path_key(candidate.root.logical_path()) == current_key {
            candidate
                .root
                .replace_imported(new_path.to_owned(), candidate.root.content.clone())?;
        } else {
            let file = candidate
                .files
                .iter_mut()
                .find(|file| path_key(file.logical_path()) == current_key)
                .ok_or_else(|| ProjectSourceError::MissingFile {
                    logical_path: current_path.to_owned(),
                })?;
            let mut renamed =
                ProjectSourceFile::try_new_with_id(file.id, new_path, file.content.clone())?;
            renamed.revision = next_revision(file.revision, file.logical_path())?;
            *file = renamed;
        }
        for edge in &mut candidate.dependencies {
            if path_key(edge.importer()) == current_key {
                edge.importer = new_path.to_owned();
            }
            if path_key(edge.imported()) == current_key {
                edge.imported = new_path.to_owned();
            }
        }
        if let Some(path) = &mut candidate.build_profile
            && path_key(path) == current_key
        {
            new_path.clone_into(path);
        }
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    /// Delete a non-root leaf document. Includes in every importer are removed
    /// atomically. A document with its own dependencies must be emptied from
    /// the leaves upward, preventing an accidental cascade that hides source
    /// loss from the user.
    pub fn remove_file(&mut self, logical_path: &str) -> Result<bool, ProjectSourceError> {
        validate_logical_path(logical_path)?;
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            return Err(ProjectSourceError::CannotRemoveBundleRoot {
                logical_path: self.root.logical_path().to_owned(),
            });
        }
        let canonical_path = self
            .logical_path_with_original_case(logical_path)
            .ok_or_else(|| ProjectSourceError::MissingFile {
                logical_path: logical_path.to_owned(),
            })?
            .to_owned();
        if self.is_build_profile(logical_path) {
            return Err(ProjectSourceError::RoleBoundFile {
                logical_path: canonical_path,
            });
        }
        if let Some(edge) = self
            .dependencies
            .iter()
            .find(|edge| path_key(edge.importer()) == key)
        {
            return Err(ProjectSourceError::FileHasDependencies {
                logical_path: canonical_path,
                dependency: edge.imported().to_owned(),
            });
        }

        let mut candidate = self.clone();
        let importers = candidate
            .dependencies
            .iter()
            .filter(|edge| path_key(edge.imported()) == key)
            .map(|edge| edge.importer().to_owned())
            .collect::<Vec<_>>();
        for importer in importers {
            candidate.rewrite_include(&importer, &canonical_path, None)?;
        }
        candidate
            .files
            .retain(|file| path_key(file.logical_path()) != key);
        candidate
            .dependencies
            .retain(|edge| path_key(edge.importer()) != key && path_key(edge.imported()) != key);
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.canonicalize();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    fn logical_path_with_original_case(&self, logical_path: &str) -> Option<&str> {
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            return Some(self.root.logical_path());
        }
        self.files
            .iter()
            .find(|file| path_key(file.logical_path()) == key)
            .map(ProjectSourceFile::logical_path)
    }

    /// Return the retained spelling of a case-insensitively matched logical
    /// path. Callers use this to keep command/search identity canonical.
    pub fn retained_logical_path(&self, logical_path: &str) -> Option<&str> {
        self.logical_path_with_original_case(logical_path)
    }

    /// Write `` `include `` of `imported` into `importer`, naming it by its
    /// path from the importer's folder: at the start of line `line`, counted
    /// from 0, where the reader's caret is; without one, under the
    /// importer's last include, or at its top when it has none.
    fn insert_include(
        &mut self,
        importer: &str,
        imported: &str,
        line: Option<usize>,
    ) -> Result<(), ProjectSourceError> {
        let content =
            self.file_content(importer)
                .ok_or_else(|| ProjectSourceError::MissingFile {
                    logical_path: importer.to_owned(),
                })?;
        let directive = format!("`include \"{}\"\n", super::include_name(importer, imported));
        let lines: Vec<&str> = content.split_inclusive('\n').collect();
        let at = match line {
            Some(line) => line.min(lines.len()),
            None => lines
                .iter()
                .rposition(|text| text.trim_start().starts_with("`include"))
                .map_or(0, |last| last + 1),
        };
        let mut updated = lines[..at].concat();
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&directive);
        updated.push_str(&lines[at..].concat());
        self.replace_file_content_without_bundle_revision(importer, updated)
    }

    fn rewrite_include(
        &mut self,
        importer: &str,
        imported: &str,
        replacement: Option<&str>,
    ) -> Result<(), ProjectSourceError> {
        let source =
            self.file_content(importer)
                .ok_or_else(|| ProjectSourceError::MissingFile {
                    logical_path: importer.to_owned(),
                })?;
        let updated = rewrite_matching_include_lines(source, importer, imported, replacement);
        if updated != source {
            self.replace_file_content_without_bundle_revision(importer, updated)?;
        }
        Ok(())
    }

    fn replace_file_content_without_bundle_revision(
        &mut self,
        logical_path: &str,
        content: String,
    ) -> Result<(), ProjectSourceError> {
        let key = path_key(logical_path);
        if path_key(self.root.logical_path()) == key {
            self.root.replace_content(content)?;
            return Ok(());
        }
        let file = self
            .files
            .iter_mut()
            .find(|file| path_key(file.logical_path()) == key)
            .ok_or_else(|| ProjectSourceError::MissingFile {
                logical_path: logical_path.to_owned(),
            })?;
        validate_source_content(file.logical_path(), &content)?;
        file.revision = next_revision(file.revision, file.logical_path())?;
        file.content = content;
        Ok(())
    }

    pub(super) fn replace_root_imported(
        &mut self,
        root_path: String,
        content: String,
    ) -> Result<bool, ProjectSourceError> {
        let retained_profile_path = self.build_profile.clone();
        let discarded_closure = self.files.iter().any(|file| {
            retained_profile_path
                .as_deref()
                .is_none_or(|path| !file.logical_path().eq_ignore_ascii_case(path))
        }) || self.dependencies.iter().any(|edge| {
            retained_profile_path.as_deref().is_none_or(|path| {
                !edge.imported().eq_ignore_ascii_case(path)
                    || !edge
                        .importer()
                        .eq_ignore_ascii_case(self.root.logical_path())
            })
        });
        let mut candidate = self.clone();
        let root_changed = candidate.root.replace_imported(root_path, content)?;
        if !root_changed && !discarded_closure {
            return Ok(false);
        }
        if let Some(profile_path) = retained_profile_path {
            candidate
                .files
                .retain(|file| file.logical_path().eq_ignore_ascii_case(&profile_path));
            candidate.dependencies.clear();
            candidate
                .dependencies
                .push(ProjectSourceDependency::try_new(
                    candidate.root.logical_path(),
                    &profile_path,
                )?);
        } else {
            candidate.files.clear();
            candidate.dependencies.clear();
        }
        candidate.advance_revision()?;
        candidate.invalidate_validation();
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }

    pub fn mark_validated(
        &mut self,
    ) -> Result<ProjectSourceValidationIdentity, ProjectSourceError> {
        self.validate()?;
        self.root.mark_validated();
        let identity = ProjectSourceValidationIdentity {
            revision: self.revision,
            content_digest: self.closure_digest(),
        };
        self.validated_identity = Some(identity);
        Ok(identity)
    }

    pub fn validate(&self) -> Result<(), ProjectSourceError> {
        self.owner.validate()?;
        self.validate_shared_views()?;
        self.root.validate()?;
        if self.files.len().saturating_add(1) > MAX_PROJECT_SOURCE_FILES {
            return Err(ProjectSourceError::TooManyFiles {
                files: self.files.len().saturating_add(1),
                limit: MAX_PROJECT_SOURCE_FILES,
            });
        }
        if self.dependencies.len() > MAX_PROJECT_SOURCE_DEPENDENCIES {
            return Err(ProjectSourceError::TooManyDependencies {
                dependencies: self.dependencies.len(),
                limit: MAX_PROJECT_SOURCE_DEPENDENCIES,
            });
        }

        let root_key = path_key(&self.root.file_name);
        let mut paths = BTreeMap::new();
        paths.insert(root_key.clone(), self.root.file_name.as_str());
        let mut document_ids = BTreeSet::from([self.root.id]);
        let mut total_bytes = self.root.content.len();
        let mut previous_file_key: Option<String> = None;
        for file in &self.files {
            file.validate()?;
            if !document_ids.insert(file.id) {
                return Err(ProjectSourceError::DuplicateDocumentIdentity {
                    id: file.id,
                    logical_path: file.logical_path.clone(),
                });
            }
            total_bytes = total_bytes.checked_add(file.content.len()).ok_or(
                ProjectSourceError::BundleTooLarge {
                    bytes: usize::MAX,
                    limit: MAX_PROJECT_SOURCE_BUNDLE_BYTES,
                },
            )?;
            let key = path_key(&file.logical_path);
            if paths.insert(key.clone(), &file.logical_path).is_some() {
                return Err(ProjectSourceError::DuplicateLogicalPath {
                    logical_path: file.logical_path.clone(),
                });
            }
            if previous_file_key
                .as_ref()
                .is_some_and(|previous| previous >= &key)
            {
                return Err(ProjectSourceError::UnsortedFiles);
            }
            previous_file_key = Some(key);
        }
        if cfg!(target_arch = "wasm32") && total_bytes > MAX_PROJECT_SOURCE_BUNDLE_BYTES {
            return Err(ProjectSourceError::BundleTooLarge {
                bytes: total_bytes,
                limit: MAX_PROJECT_SOURCE_BUNDLE_BYTES,
            });
        }

        let mut graph: BTreeMap<String, Vec<String>> = paths
            .keys()
            .map(|path| (path.clone(), Vec::new()))
            .collect();
        let mut edge_keys = BTreeSet::new();
        let mut previous_edge_key: Option<(String, String)> = None;
        for dependency in &self.dependencies {
            validate_logical_path(&dependency.importer)?;
            validate_logical_path(&dependency.imported)?;
            let key = dependency.canonical_key();
            if !paths.contains_key(&key.0) {
                return Err(ProjectSourceError::MissingDependencyEndpoint {
                    logical_path: dependency.importer.clone(),
                });
            }
            if !paths.contains_key(&key.1) {
                return Err(ProjectSourceError::MissingDependencyEndpoint {
                    logical_path: dependency.imported.clone(),
                });
            }
            if !edge_keys.insert(key.clone()) {
                return Err(ProjectSourceError::DuplicateDependency {
                    importer: dependency.importer.clone(),
                    imported: dependency.imported.clone(),
                });
            }
            if previous_edge_key
                .as_ref()
                .is_some_and(|previous| previous >= &key)
            {
                return Err(ProjectSourceError::UnsortedDependencies);
            }
            previous_edge_key = Some(key.clone());
            graph.entry(key.0).or_default().push(key.1);
        }

        if let Some(profile) = &self.build_profile {
            validate_logical_path(profile)?;
            if !paths.contains_key(&path_key(profile)) {
                return Err(ProjectSourceError::MissingRoleEndpoint {
                    logical_path: profile.clone(),
                });
            }
        }
        // The disk decides which files a source kept in files includes, and
        // one with unsaved edits stays held when no include reaches it.
        validate_dependency_graph(&root_key, &graph, self.file.is_none())?;
        let mut previous_qualification_sequence = 0_u64;
        for record in &self.qualifications {
            record.validate()?;
            if record.sequence <= previous_qualification_sequence
                || record.source_revision > self.revision.get()
            {
                return Err(ProjectSourceError::InvalidQualificationRecord);
            }
            previous_qualification_sequence = record.sequence;
        }
        if self.validated_identity.is_some() && !self.validation_is_current() {
            return Err(ProjectSourceError::StaleBundleValidationIdentity { id: self.id });
        }
        Ok(())
    }

    /// A source is shared only by a cell view's, each view once, and never
    /// with the view that owns it.
    fn validate_shared_views(&self) -> Result<(), ProjectSourceError> {
        let Some(first) = self.shared_with.first() else {
            return Ok(());
        };
        let ProjectSourceOwner::CellView { reference } = &self.owner else {
            return Err(ProjectSourceError::InvalidCellViewOwner {
                reference: first.display_path(),
                message: "only a cell view's source can be shared".to_owned(),
            });
        };
        let mut served = BTreeSet::from([canonical_cell_view_owner_key(
            &reference.library,
            &reference.cell,
            &reference.view,
        )]);
        for shared in &self.shared_with {
            ProjectSourceOwner::cell_view(shared.clone()).validate()?;
            if !served.insert(canonical_cell_view_owner_key(
                &shared.library,
                &shared.cell,
                &shared.view,
            )) {
                return Err(ProjectSourceError::DuplicateOwner {
                    owner: shared.display_path(),
                });
            }
        }
        Ok(())
    }

    pub(super) fn canonicalize(&mut self) {
        self.shared_with.sort_by_cached_key(|reference| {
            canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view)
        });
        self.files.sort_by(|left, right| {
            path_key(&left.logical_path)
                .cmp(&path_key(&right.logical_path))
                .then_with(|| left.logical_path.cmp(&right.logical_path))
        });
        self.dependencies.sort_by(|left, right| {
            left.canonical_key()
                .cmp(&right.canonical_key())
                .then_with(|| left.cmp(right))
        });
    }

    pub(super) fn advance_revision(&mut self) -> Result<(), ProjectSourceError> {
        self.revision = next_revision(self.revision, self.root.file_name())?;
        Ok(())
    }

    pub(super) fn invalidate_validation(&mut self) {
        self.validated_identity = None;
        self.root.invalidate_validation();
    }
}
