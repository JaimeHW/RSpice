//! One reviewed plan for where a deck and its includes will be saved.
//! All files are staged beside their targets. Publish the root last.

use super::*;
use sha2::Digest as _;
use std::collections::BTreeMap;
use std::io::{self, Write as _};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    Copy,
    Original,
}

/// The file and folder stay editable until Save is pressed. No files are
/// created by opening, browsing, or cancelling this form.
#[derive(Debug, Clone)]
pub struct SaveAsForm {
    pub source: PathBuf,
    pub folder: String,
    pub name: String,
    pub copy: bool,
    pub error: Option<String>,
}

impl SaveAsForm {
    pub fn at(deck: &OpenDeck, target: &Path) -> Self {
        Self {
            source: deck.root.path.clone(),
            folder: target
                .parent()
                .unwrap_or(Path::new(""))
                .display()
                .to_string(),
            name: target
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            copy: true,
            error: None,
        }
    }

    pub fn target(&self) -> Result<PathBuf, String> {
        let name = Path::new(&self.name);
        if self.name.trim().is_empty() || name.file_name() != Some(name.as_os_str()) {
            return Err("Enter a file name without a folder.".into());
        }
        let folder = Path::new(&self.folder);
        if !folder.is_absolute() || !folder.is_dir() {
            return Err("Choose an existing folder.".into());
        }
        let target = folder.join(name);
        if file_identity(&target) == file_identity(&self.source) {
            return Err("Choose a different name or folder for the copy.".into());
        }
        if target.is_dir() {
            return Err("The file name belongs to a folder.".into());
        }
        Ok(target)
    }
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub source: PathBuf,
    pub target: PathBuf,
    pub exists: bool,
    baseline: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct Review {
    pub files: Vec<Destination>,
    pub choice: Option<Links>,
    pub replace: bool,
    original: OpenDeck,
    dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
}

fn bytes_at(path: &Path) -> Result<Option<[u8; 32]>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(sha2::Sha256::digest(data).into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{} · {error}", path.display())),
    }
}

fn shown(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else {
        text.strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.to_owned())
    }
}

impl Review {
    /// A direct save is safe only if no path decision or replacement is needed.
    pub fn plan(model: &Model, deck: &OpenDeck, target: &Path) -> Result<Option<Self>, String> {
        let target = std::path::absolute(target).map_err(|e| e.to_string())?;
        if deck.is_stored() || file_identity(&deck.root.path) == file_identity(&target) {
            return Ok(None);
        }
        let old = file_identity(&deck.root.path);
        let source_dir = old.parent().ok_or("A deck must have a source folder.")?;
        let new_dir = target.parent().ok_or("Choose a destination folder.")?;
        let edges = dependencies(model, deck)?;
        let mut pairs = vec![(deck.root.path.clone(), target.clone())];
        let mut seen = HashSet::from([old.clone()]);
        for edge in &edges {
            let from = file_identity(edge.resolved_path());
            if !seen.insert(from.clone()) {
                continue;
            }
            let relative = from
                .strip_prefix(source_dir)
                .map(Path::to_owned)
                .unwrap_or_else(|_| {
                    PathBuf::from("dependencies").join(from.file_name().unwrap_or_default())
                });
            let copy_folder = if file_identity(new_dir) == source_dir {
                let mut name = target
                    .file_stem()
                    .ok_or("Choose a deck filename.")?
                    .to_owned();
                name.push("_files");
                new_dir.join(name)
            } else {
                new_dir.to_owned()
            };
            pairs.push((shown(&from), copy_folder.join(relative)));
        }
        for file in std::iter::once(&deck.root).chain(&deck.includes) {
            if file.pending_save.is_some() {
                return Err("Wait for the pending Run save before using Save As.".into());
            }
            if file.dirty && !seen.contains(&file_identity(&file.path)) {
                return Err(format!(
                    "Save the unrelated file {} first.",
                    file.path.display()
                ));
            }
        }
        if edges.is_empty() && !target.try_exists().map_err(|e| e.to_string())? {
            return Ok(None);
        }
        let mut files = Vec::new();
        for (source, target) in pairs {
            let baseline = bytes_at(&target)?;
            let exists = baseline.is_some() && file_identity(&source) != file_identity(&target);
            files.push(Destination {
                source,
                target,
                exists,
                baseline,
            });
        }
        Ok(Some(Self {
            files,
            choice: edges.is_empty().then_some(Links::Copy),
            replace: false,
            original: deck.clone(),
            dependencies: edges,
        }))
    }

    pub fn replacements(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .enumerate()
            .filter(|(i, f)| f.exists && (*i == 0 || self.choice == Some(Links::Copy)))
            .map(|(_, file)| file.target.as_path())
    }

    pub fn will_replace(&self) -> bool {
        self.replacements().next().is_some()
    }

    /// Rewrite the owner's own tokens from the last byte backwards. Keep
    /// authored quotes, comments and section selectors intact.
    fn rewrite(&self, owner: &Destination, file: &mut OpenFile) -> Result<(), String> {
        let mut changes = BTreeMap::new();
        for edge in self
            .dependencies
            .iter()
            .filter(|edge| file_identity(edge.owner_path()) == file_identity(&owner.source))
        {
            let place = self
                .files
                .iter()
                .find(|f| file_identity(&f.source) == file_identity(edge.resolved_path()))
                .ok_or("An include has no reviewed destination.")?;
            let link = if self.choice == Some(Links::Copy) {
                &place.target
            } else {
                &place.source
            };
            let base = owner.target.parent().ok_or("No destination folder.")?;
            let requested = edge.requested_path();
            if !Path::new(requested).is_absolute()
                && disk_join(base, requested).as_deref() == Some(link.as_path())
            {
                continue;
            }
            let link = link.strip_prefix(base).unwrap_or(link);
            let mut value = link
                .to_str()
                .ok_or("The include path cannot be represented as text.")?
                .replace('\\', "/");
            if value.contains(['"', '\'']) {
                return Err("Choose a path without quote characters.".into());
            }
            let span = named_path_span(
                &file.text,
                edge.directive_line().saturating_sub(1),
                requested,
            )
            .ok_or_else(|| {
                format!(
                    "Cannot safely rewrite {requested} in {}.",
                    owner.source.display()
                )
            })?;
            let quoted = file.text[..span.start].ends_with(['"', '\'']);
            if !quoted && value.contains(char::is_whitespace) {
                value = format!("\"{value}\"");
            }
            changes.insert(span.start, (span.end, value));
        }
        if !changes.is_empty() {
            let mut text = file.text.as_str().to_owned();
            for (start, (end, value)) in changes.into_iter().rev() {
                text.replace_range(start..end, &value);
            }
            file.edit(text);
        }
        Ok(())
    }

    pub fn publish(
        self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        open_documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        messages: MessageCatalog,
    ) -> Result<String, String> {
        let deck = netlist.open_deck.as_ref().ok_or("The deck was closed.")?;
        if deck.id != self.original.id
            || deck.root.path != self.original.root.path
            || deck.root.text.revision() != self.original.root.text.revision()
            || deck.root.pending_save.is_some()
            || deck.includes.len() != self.original.includes.len()
            || deck
                .includes
                .iter()
                .zip(&self.original.includes)
                .any(|(now, reviewed)| {
                    now.path != reviewed.path
                        || now.text.revision() != reviewed.text.revision()
                        || now.pending_save.is_some()
                })
            || dependencies(model, deck)? != self.dependencies
        {
            return Err("The deck or its dependencies changed. Review Save As again.".into());
        }
        if self.choice.is_none() {
            return Err("Choose whether to copy the included files first.".into());
        }
        if self.will_replace() && !self.replace {
            return Err("Review the existing files and approve replacement first.".into());
        }
        let mut outputs = Vec::new();
        let mut next = deck.clone();
        let mut paths = HashSet::new();
        let mut remap = Vec::new();
        for (index, dest) in self.files.iter().enumerate() {
            let root = index == 0;
            let old = file_identity(&dest.source);
            let new = file_identity(&dest.target);
            if !root && (self.choice == Some(Links::Original) || old == new) {
                continue;
            }
            if !paths.insert(new.clone())
                || self
                    .files
                    .iter()
                    .any(|other| file_identity(&other.source) == new)
            {
                return Err(format!(
                    "Two files would share {}. Keep original links or choose a different folder.",
                    dest.target.display()
                ));
            }
            let tab = deck
                .includes
                .iter()
                .position(|f| file_identity(&f.path) == old);
            let mut file = if root {
                deck.root.clone()
            } else if let Some(i) = tab {
                deck.includes[i].clone()
            } else {
                read_file(&dest.source, messages)?
            };
            self.rewrite(dest, &mut file)?;
            file.path.clone_from(&dest.target);
            let data = file.encoding.encode(&file.line_ending.write(&file.text))?;
            outputs.push((dest.target.clone(), data, dest.baseline));
            file.disk_change = None;
            file.dirty = false;
            if root {
                next.root = file;
            } else if let Some(i) = tab {
                remap.push((next.includes[i].key(), file.key()));
                next.includes[i] = file;
            }
        }
        stage_and_publish(&outputs)?;
        for file in std::iter::once(&mut next.root).chain(&mut next.includes) {
            if let Some((_, bytes, _)) = outputs.iter().find(|(path, _, _)| path == &file.path) {
                file.disk = Some(disk_stamp(&file.path, &file.text, bytes));
            }
        }
        let name = next.root.name();
        let tab = next.tab_id();
        for (old, new) in remap {
            if open_documents.remove(&WorkspaceDocumentId::NetlistDependency {
                root: tab,
                logical_identity: old,
            }) {
                open_documents.insert(WorkspaceDocumentId::NetlistDependency {
                    root: tab,
                    logical_identity: new,
                });
            }
        }
        relocate(model, next.id, &next.root.path);
        netlist.open_deck = Some(next);
        show_deck(model, netlist);
        runs.manual_run.edited_lines.clear();
        netlist.revision = netlist.revision.wrapping_add(1);
        model.invalidate_source_evidence();
        Ok(name)
    }
}

type Output = (PathBuf, Vec<u8>, Option<[u8; 32]>);

/// The root is first in the plan and last to publish. Keep previous
/// versions alongside their files until every rename has succeeded.
pub(super) fn stage_and_publish(outputs: &[Output]) -> Result<(), String> {
    let _guard = hold_deck_files();
    let mut staged = Vec::new();
    let mut published = Vec::new();
    let result = (|| -> Result<(), String> {
        for (path, bytes, baseline) in outputs.iter().rev() {
            if bytes_at(path)? != *baseline {
                return Err(format!("{} changed since review.", path.display()));
            }
            if let Ok(metadata) = std::fs::metadata(path)
                && metadata.permissions().readonly()
            {
                return Err(format!("{} is read-only.", path.display()));
            }
            let parent = path.parent().ok_or("The file has no folder.")?;
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let temp = path.with_file_name(format!(".{}.saving", file_name(path)));
            let mut writer = std::fs::File::create_new(&temp)
                .map_err(|e| format!("{} · {e}", temp.display()))?;
            staged.push((
                path,
                temp,
                baseline,
                <[u8; 32]>::from(sha2::Sha256::digest(bytes)),
            ));
            writer
                .write_all(bytes)
                .and_then(|_| writer.sync_all())
                .map_err(|e| e.to_string())?;
        }
        for &(path, ref temp, baseline, digest) in &staged {
            if bytes_at(path)? != *baseline {
                return Err(format!("{} changed during Save As.", path.display()));
            }
            let backup = if baseline.is_some() {
                let backup = path.with_file_name(format!(".{}.before-save-as", file_name(path)));
                let mut output = std::fs::File::create_new(&backup)
                    .map_err(|e| format!("Cannot back up {} · {e}", path.display()))?;
                let saved = std::fs::File::open(path)
                    .and_then(|mut source| io::copy(&mut source, &mut output))
                    .and_then(|_| output.sync_all());
                drop(output);
                if let Err(error) = saved {
                    let _ = std::fs::remove_file(&backup);
                    return Err(format!("Cannot back up {} · {error}", path.display()));
                }
                if bytes_at(&backup)? != *baseline || bytes_at(path)? != *baseline {
                    let _ = std::fs::remove_file(&backup);
                    return Err(format!(
                        "{} changed while creating a backup.",
                        path.display()
                    ));
                }
                Some(backup)
            } else {
                None
            };
            if let Err(error) = std::fs::rename(temp, path) {
                if let Some(backup) = backup {
                    let _ = std::fs::remove_file(backup);
                }
                return Err(format!("{} · {error}", path.display()));
            }
            ask_to_save(path);
            published.push((path, backup, digest));
        }
        Ok(())
    })();
    if let Err(mut why) = result {
        for (_, temp, _, _) in staged {
            let _ = std::fs::remove_file(temp);
        }
        for (path, backup, digest) in published.into_iter().rev() {
            // Never roll back over a third party's newer edit. Preserve
            // the pre-save copy and say exactly which file needs review.
            if bytes_at(path) != Ok(Some(digest)) {
                why.push_str(&format!(
                    "\n{} changed during rollback. Review the file before retrying.",
                    path.display()
                ));
                if let Some(backup) = backup {
                    why.push_str(&format!(
                        " Previous contents saved in {}.",
                        backup.display()
                    ));
                }
                continue;
            }
            let restore = match &backup {
                Some(backup) => std::fs::rename(backup, path),
                None => std::fs::remove_file(path),
            };
            if let Err(error) = restore {
                why.push_str(&format!(
                    "\nReview {} · {error}. Backup {backup:?}",
                    path.display()
                ));
            }
        }
        return Err(why);
    }
    for (_, backup, _) in published {
        if let Some(backup) = backup {
            let _ = std::fs::remove_file(backup);
        }
    }
    Ok(())
}
