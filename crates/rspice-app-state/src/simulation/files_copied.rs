//! Copies of files from other folders in the folder of a project, so that the
//! project runs on a computer that has only this folder.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_design::deck::{TextEncoding, plain_path};
use rspice_design::parameters::set_parameter_value;
use rspice_design::project_sources::{ProjectSourceBundle, SourceCopy, source_text_digest};
use rspice_design::schematic::owned::FileText;
use rspice_project::ProjectFile;
use rspice_simulation::netlist_preparation::{FileKind, LookedFor, rename_files};

use super::files_named::{ChangedFile, ChangedText, CopiedFiles, Names, WrittenFiles};
use super::files_read::{OwnFolders, Reads, file_in_params, path_in_folder};
use crate::state::workspace::same_text;

/// Copy what `project`, read from `project_file`, reads from other folders
/// into the project's folder. Linked model files and libraries are only named:
/// the project takes them up itself. `None` when there is nothing to copy.
///
/// No file that is there is written over, unless it is a text of the project
/// that names a copy now. An original stays as it is. `may_be_named` says
/// whether a file in the project's folder can have a name.
pub fn copy_files(
    project: &ProjectFile,
    project_file: &Path,
    folders: &OwnFolders,
    may_be_named: &dyn Fn(&str) -> bool,
) -> Result<Option<CopiedFiles>, String> {
    let reads = Reads::of_project(project, project_file, folders);
    let mut copies = Copies {
        reads: &reads,
        may_be_named,
        files: Vec::new(),
        by_place: HashMap::new(),
    };
    let mut copied = CopiedFiles::default();
    let before = reads.names(project, folders);
    for names in &before {
        let mut itself = match names {
            Names::ModelFile { files, .. } => files.clone(),
            Names::Library { .. } => {
                let files = reads.files(names).into_iter();
                files.map(|(file, _)| file).collect()
            }
            _ => Vec::new(),
        };
        itself.retain(|file| copies.is_elsewhere(file));
        copied.names.extend(itself.iter().map(|file| name_of(file)));
        match names {
            Names::Library { name, .. } if !itself.is_empty() => {
                copied.libraries.push(name.clone());
            }
            Names::Library { .. } => {}
            _ => copies.look_at(names),
        }
    }
    let elsewhere = copies.files.iter().filter(|file| file.elsewhere);
    copied
        .names
        .extend(elsewhere.map(|file| name_of(&file.path)));
    if copied.names.is_empty() {
        return Ok(None);
    }
    copied.names.sort();
    copied.names.dedup();
    copies.find_names()?;
    for names in &before {
        if let Names::ModelFile {
            library,
            files,
            texts,
        } = names
        {
            let texts = copies.changed_texts(library, files, texts)?;
            if !texts.is_empty() || files.iter().any(|file| copies.is_elsewhere(file)) {
                copied.model_files.push((library.clone(), texts));
            }
        }
    }
    let after = before
        .iter()
        .map(|names| copies.changed(names))
        .collect::<Result<Vec<_>, _>>()?;
    copied.written = copies.write()?;
    for (before, after) in before.iter().zip(&after) {
        copies.check(before, after.as_ref().unwrap_or(before))?;
    }
    copied.changes = (before.into_iter().zip(after))
        .filter_map(|(before, after)| Some((before, after?)))
        .collect();
    Ok(Some(copied))
}

/// The files that a project reads, with the names that the copies get.
struct Copies<'a> {
    reads: &'a Reads<'a>,
    may_be_named: &'a dyn Fn(&str) -> bool,
    files: Vec<File>,
    /// Each by where it is once links are resolved.
    by_place: HashMap<PathBuf, usize>,
}

struct File {
    path: PathBuf,
    kind: FileKind,
    /// What it says, when it can name other files.
    text: Option<(String, TextEncoding)>,
    /// The folder of the netlist that reads it.
    deck: Folder,
    elsewhere: bool,
    /// Its way from the project's folder, that of the copy for a file from
    /// elsewhere.
    name: String,
    /// Whether the copy is there already.
    there: bool,
}

/// A folder in which names are looked for.
#[derive(Clone)]
struct Folder {
    path: PathBuf,
    /// Whether what is in it is copied to another one, and the way to that
    /// from the project's folder.
    moves: bool,
    way: String,
}

/// What a name stands for.
enum Found {
    /// A file that the project reads.
    Read(usize),
    /// Another one that is there.
    Other(PathBuf),
}

impl File {
    fn folder(&self) -> Folder {
        Folder {
            path: self.path.parent().unwrap_or(Path::new("")).to_owned(),
            moves: self.elsewhere,
            way: match self.name.rsplit_once('/') {
                Some((folder, _)) => folder.to_owned(),
                None => String::new(),
            },
        }
    }
}

impl Copies<'_> {
    fn is_elsewhere(&self, file: &Path) -> bool {
        file.exists() && self.way_to(file).is_none()
    }

    /// The way to a file that the project can take along as it is.
    fn way_to(&self, file: &Path) -> Option<String> {
        path_in_folder(self.reads.folder, file).filter(|way| (self.may_be_named)(way))
    }

    /// The folder of the project.
    fn project(&self) -> Folder {
        Folder {
            path: self.reads.folder.to_owned(),
            moves: false,
            way: String::new(),
        }
    }

    /// Take up the files that `names` names.
    fn look_at(&mut self, names: &Names) {
        let mut deck = self.project();
        let model_file: &[PathBuf] = match names {
            Names::ModelFile { files, .. } => files,
            _ => &[],
        };
        // The model file itself comes before its data, and is not copied.
        for (path, kind) in (self.reads.files(names).into_iter()).skip(model_file.len()) {
            let Some(place) = path.canonicalize().ok().filter(|place| place.is_file()) else {
                continue;
            };
            let index = match self.by_place.get(&place) {
                Some(index) => *index,
                None => {
                    let way = self.way_to(&path);
                    // A model file keeps the name that it has for its data.
                    let named = (model_file.iter())
                        .filter_map(|file| path_in_folder(file.parent()?, &path))
                        .filter(|name| (self.may_be_named)(name))
                        .min_by_key(String::len);
                    self.by_place.insert(place, self.files.len());
                    self.files.push(File {
                        kind: FileKind::Data,
                        text: None,
                        deck: deck.clone(),
                        elsewhere: way.is_none(),
                        name: (way.or(named)).unwrap_or_else(|| self.first_name(&path)),
                        there: false,
                        path,
                    });
                    self.files.len() - 1
                }
            };
            let file = &mut self.files[index];
            if file.kind == FileKind::Data && kind != FileKind::Data {
                file.kind = kind;
                file.text = (std::fs::read(&file.path).ok())
                    .and_then(|bytes| TextEncoding::decode(&bytes).ok());
            }
            // A netlist comes before what it reads.
            if let Names::Deck { file: netlist, .. } = names
                && *netlist == file.path
            {
                deck = file.folder();
                file.deck = deck.clone();
            }
        }
        // The project holds the texts of a source, and they are what runs.
        if let Names::Source(source) = names {
            for (path, text) in source.disk_files() {
                let index = source.disk_path(path).and_then(|file| self.at(&file));
                if let Some(file) = index.map(|index| &mut self.files[index])
                    && file.elsewhere
                {
                    file.text = Some((text.to_owned(), TextEncoding::Utf8));
                }
            }
        }
    }

    fn at(&self, path: &Path) -> Option<usize> {
        self.by_place.get(&path.canonicalize().ok()?).copied()
    }

    /// The name of a file, or one like it when it cannot have its own here.
    fn first_name(&self, path: &Path) -> String {
        let name = name_of(path);
        if (self.may_be_named)(&name) {
            return name;
        }
        let keeps = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        name.replace(|c| !keeps(c), "_")
    }

    /// Give each copy a name that no other file has.
    fn find_names(&mut self) -> Result<(), String> {
        let mut numbers = vec![1; self.files.len()];
        // The texts of the copies change with the names, and the name of a
        // copy with its text.
        loop {
            let mut all_free = true;
            let mut taken = HashSet::new();
            for (index, number) in numbers.iter_mut().enumerate() {
                if !self.files[index].elsewhere {
                    continue;
                }
                let name = self.files[index].name.clone();
                if !(self.may_be_named)(&name) {
                    return Err(self.cannot(index, &"the cloud cannot keep its name"));
                }
                if taken.insert(name.to_lowercase()) && self.is_free(index)? {
                    continue;
                }
                all_free = false;
                *number += 1;
                let first = self.first_name(&self.files[index].path);
                self.files[index].name = match first.rsplit_once('.') {
                    Some((stem, extension)) => format!("{stem}-{number}.{extension}"),
                    None => format!("{first}-{number}"),
                };
            }
            if all_free {
                return Ok(());
            }
        }
    }

    /// Whether the copy of a file can have the name it has now. A file that
    /// is there with the same content is the copy.
    fn is_free(&mut self, index: usize) -> Result<bool, String> {
        let name = self.files[index].name.clone();
        let is_same_name = |file: &File| {
            let other = file.name.rsplit('/').next().unwrap_or_default();
            !file.elsewhere && other.eq_ignore_ascii_case(&name)
        };
        let to = self.reads.folder.join(&name);
        let there = to.symlink_metadata().is_ok();
        if there {
            let same = match self.bytes(index)? {
                Some(bytes) => std::fs::read(&to).is_ok_and(|there| there == bytes),
                None => same_text(&self.files[index].path, &to),
            };
            let changes = match self.at(&to) {
                Some(there) => self.new_text(there).is_some(),
                None => false,
            };
            if !same || changes {
                return Ok(false);
            }
        } else if self.files.iter().any(is_same_name) {
            // A name without a folder would lead to the copy first.
            return Ok(false);
        }
        self.files[index].there = there;
        // A header that comes with RSpice keeps its name for itself.
        Ok(self.files[index].kind != FileKind::Verilog
            || rspice_veriloga::stdlib::builtin_include_document(&name).is_none())
    }

    /// What a file says once it names the copies, if that is anything else.
    fn new_text(&self, index: usize) -> Option<String> {
        let file = &self.files[index];
        let (text, _) = file.text.as_ref()?;
        let new = self.renamed(text, file.kind, &file.folder(), &file.deck);
        (new != *text).then_some(new)
    }

    /// The bytes of the copy of a text.
    fn bytes(&self, index: usize) -> Result<Option<Vec<u8>>, String> {
        let Some((text, encoding)) = &self.files[index].text else {
            return Ok(None);
        };
        let new = self.new_text(index);
        let bytes = encoding.encode(new.as_ref().unwrap_or(text));
        bytes.map(Some).map_err(|why| self.cannot(index, &why))
    }

    fn cannot(&self, index: usize, why: &dyn std::fmt::Display) -> String {
        format!(
            "“{}” could not be copied: {why}.",
            name_of(&self.files[index].path)
        )
    }

    /// `text`, which stands in a file of the folder `own`, with the names of
    /// the copies.
    fn renamed(&self, text: &str, kind: FileKind, own: &Folder, deck: &Folder) -> String {
        rename_files(text, kind, |name, looked_for| {
            self.new_name(name, looked_for, own, deck)
        })
    }

    fn new_name(
        &self,
        name: &str,
        looked_for: LookedFor,
        own: &Folder,
        deck: &Folder,
    ) -> Option<String> {
        let from = match looked_for {
            LookedFor::BesideDeck => deck,
            LookedFor::AsInclude | LookedFor::BesideLibrary => own,
        };
        match self.find(name, looked_for, own, deck)? {
            Found::Read(index) => {
                let file = &self.files[index];
                (file.elsewhere || own.moves || deck.moves).then(|| way(&from.way, &file.name))
            }
            // It is read in no case, or only in one that is not there now.
            Found::Other(path) => (from.moves && Path::new(name).is_relative())
                .then(|| plain_path(&path).display().to_string().replace('\\', "/")),
        }
    }

    /// The file that `name` stands for, looked for as a run does.
    fn find(
        &self,
        name: &str,
        looked_for: LookedFor,
        own: &Folder,
        deck: &Folder,
    ) -> Option<Found> {
        let name = name.trim().trim_matches(['"', '\'']).replace('\\', "/");
        if name.is_empty() {
            return None;
        }
        let mut folders = Vec::new();
        if looked_for != LookedFor::BesideDeck {
            folders.push(own.path.clone());
        }
        folders.push(deck.path.clone());
        if looked_for == LookedFor::AsInclude {
            folders.extend(std::env::current_dir());
            let search = self.reads.search.entries().iter();
            folders.extend(search.map(|entry| entry.resolved().to_owned()));
            let beside = ["lib", "models", "../lib", "../models"];
            folders.extend(beside.map(|folder| own.path.join(folder)));
        }
        let mut there = folders.iter().map(|folder| folder.join(&name));
        if let Some(path) = there.find(|path| path.is_file()) {
            return Some(self.at(&path).map_or(Found::Other(path), Found::Read));
        }
        // The build settings of a source have folders for includes too.
        let mut read = self.files.iter().enumerate();
        let ends_so = |(_, file): &(usize, &File)| file.path.ends_with(&name);
        let (index, _) = read.find(ends_so)?;
        (looked_for == LookedFor::AsInclude && !read.any(|file| ends_so(&file)))
            .then_some(Found::Read(index))
    }

    /// `names` as it names the copies, if that is anything else.
    fn changed(&self, names: &Names) -> Result<Option<Names>, String> {
        let project = self.project();
        let beside = |name: &str| self.new_name(name, LookedFor::BesideDeck, &project, &project);
        Ok(match names {
            Names::Bias {
                test,
                analysis,
                file,
            } => beside(file).map(|file| Names::Bias {
                test: *test,
                analysis: *analysis,
                file,
            }),
            Names::Stimulus { id, file } => {
                beside(file).map(|file| Names::Stimulus { id: *id, file })
            }
            Names::Deck { id, file } => {
                let read = self.at(file).map(|index| &self.files[index]);
                read.filter(|read| read.elsewhere).map(|read| Names::Deck {
                    id: *id,
                    file: self.reads.folder.join(&read.name),
                })
            }
            Names::Sheet { sheet, texts } => {
                let mut changed = texts.clone();
                let mut any = false;
                for (_, of, text) in &mut changed {
                    let new = match of {
                        FileText::Value => beside(text),
                        FileText::Params => {
                            match file_in_params(text).and_then(|name| beside(&name)) {
                                Some(name) => Some(set_parameter_value(text, "file", &name)?),
                                None => None,
                            }
                        }
                        FileText::Note => {
                            let new = self.renamed(text, FileKind::Netlist, &project, &project);
                            (new != *text).then_some(new)
                        }
                    };
                    if let Some(new) = new {
                        *text = new;
                        any = true;
                    }
                }
                any.then(|| Names::Sheet {
                    sheet: sheet.clone(),
                    texts: changed,
                })
            }
            Names::Source(source) => self.changed_source(source)?,
            Names::ModelFile { .. } | Names::Library { .. } => None,
        })
    }

    /// The texts of a model file that name copies in another way than now.
    fn changed_texts(
        &self,
        library: &str,
        files: &[PathBuf],
        texts: &[(PathBuf, Arc<str>)],
    ) -> Result<Vec<ChangedText>, String> {
        let mut changed = Vec::new();
        let mut held = None;
        for (path, text) in texts {
            let linked = (!files.is_empty()).then_some(path.as_path());
            let after = rename_files(text, FileKind::Netlist, |name, looked_for| {
                let data = self.reads.data_of_model_file(linked, name, looked_for)?;
                let index = self.at(&data).filter(|at| self.files[*at].elsewhere)?;
                if linked.is_none() {
                    held = Some(index);
                }
                Some(self.files[index].name.clone())
            });
            if after != **text {
                changed.push(ChangedText {
                    path: path.clone(),
                    before: text.clone(),
                    after,
                });
            }
        }
        match held {
            // What the project holds already has a history of its own.
            Some(index) => {
                let why = "which names it in another folder";
                let why = format!("the project holds the model file “{library}”, {why}");
                Err(self.cannot(index, &why))
            }
            None => Ok(changed),
        }
    }

    fn changed_source(&self, source: &ProjectSourceBundle) -> Result<Option<Names>, String> {
        let project = self.project();
        let texts = std::iter::once((source.root().file_name(), source.root().content()))
            .chain((source.files().iter()).map(|file| (file.logical_path(), file.content())));
        let mut copies = Vec::new();
        for (path, text) in texts {
            let copy = |text: String, kept| SourceCopy {
                logical_path: path.to_owned(),
                text,
                kept,
            };
            let Some(file) = source.disk_path(path) else {
                // What it includes is in the project as well.
                let new = rename_files(text, FileKind::Verilog, |name, looked_for| {
                    (looked_for == LookedFor::BesideDeck)
                        .then(|| self.new_name(name, looked_for, &project, &project))?
                });
                if new != text {
                    copies.push(copy(new, None));
                }
                continue;
            };
            let Some(index) = self.at(&file) else {
                continue;
            };
            let read = &self.files[index];
            let new = self.renamed(text, FileKind::Verilog, &read.folder(), &project);
            if read.elsewhere {
                let digest = source_text_digest(&new);
                let to = self.reads.folder.join(&read.name);
                copies.push(copy(new, Some((to, digest))));
            } else if let Some(on_disk) = self.new_text(index) {
                let digest = source_text_digest(&on_disk);
                copies.push(copy(new, Some((file, digest))));
            } else if new != text {
                copies.push(copy(new, None));
            }
        }
        if copies.is_empty() {
            return Ok(None);
        }
        let mut changed = source.clone();
        changed
            .take_copies(&copies, Some(self.reads.folder))
            .map_err(|why| {
                let name = source.root().file_name().rsplit('/').next();
                format!("“{}” could not be copied: {why}.", name.unwrap_or_default())
            })?;
        Ok(Some(Names::Source(Box::new(changed))))
    }

    /// Write the copies, and the texts in the project's folder that name them.
    fn write(&self) -> Result<WrittenFiles, String> {
        let mut written = WrittenFiles::default();
        for (index, file) in self.files.iter().enumerate() {
            let cannot = |error: std::io::Error| self.cannot(index, &error);
            if !file.elsewhere {
                let Some(text) = self.new_text(index) else {
                    continue;
                };
                let encoding = file.text.as_ref().map_or(TextEncoding::Utf8, |text| text.1);
                let change = ChangedFile {
                    path: file.path.clone(),
                    before: std::fs::read(&file.path).map_err(cannot)?,
                    after: (encoding.encode(&text)).map_err(|why| self.cannot(index, &why))?,
                };
                change.write(false)?;
                written.changed.push(change);
            } else if !file.there {
                let to = self.reads.folder.join(&file.name);
                std::fs::create_dir_all(to.parent().unwrap_or(&to)).map_err(cannot)?;
                let mut copy = (std::fs::OpenOptions::new().write(true).create_new(true))
                    .open(&to)
                    .map_err(cannot)?;
                written.new.push(to);
                match self.bytes(index)? {
                    Some(bytes) => copy.write_all(&bytes),
                    None => std::fs::File::open(&file.path)
                        .and_then(|mut file| std::io::copy(&mut file, &mut copy).map(|_| ())),
                }
                .and_then(|()| copy.sync_all())
                .map_err(cannot)?;
            }
        }
        Ok(written)
    }

    /// Whether `after` reads the copies of what `before` reads, and nothing
    /// else.
    fn check(&self, before: &Names, after: &Names) -> Result<(), String> {
        if matches!(before, Names::ModelFile { .. } | Names::Library { .. }) {
            return Ok(());
        }
        let place = |path: PathBuf| path.canonicalize().ok().filter(|place| place.is_file());
        let files = |names: &Names| self.reads.files(names).into_iter().map(|(file, _)| file);
        let expected: BTreeSet<PathBuf> = files(before)
            .filter_map(|file| match self.at(&file) {
                Some(index) if self.files[index].elsewhere => {
                    place(self.reads.folder.join(&self.files[index].name))
                }
                _ => place(file),
            })
            .collect();
        let read: BTreeSet<PathBuf> = files(after).filter_map(place).collect();
        match expected.symmetric_difference(&read).next() {
            None => Ok(()),
            Some(file) => Err(format!(
                "“{}” could not be copied: the project would not run as before.",
                name_of(file)
            )),
        }
    }
}

/// The name of a file without its folders.
fn name_of(path: &Path) -> String {
    (path.file_name()).map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The way from the folder `from` to the file `to`, both as they are named
/// from one folder.
fn way(from: &str, to: &str) -> String {
    let mut from: Vec<&str> = from.split('/').filter(|part| !part.is_empty()).collect();
    let mut to: Vec<&str> = to.split('/').collect();
    while to.len() > 1 && from.first() == to.first() {
        from.remove(0);
        to.remove(0);
    }
    "../".repeat(from.len()) + &to.join("/")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rspice_design::deck::ProjectDeck;
    use rspice_project::{ProjectLibraries, ProjectWorkspace};

    use super::*;
    use crate::simulation::files_read::files_beside;

    /// A project in the folder `mine` with a netlist in `away/bench` and one
    /// of its own, and what both read.
    struct Desk(PathBuf);

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Desk {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("rspice_copies_{}", uuid::Uuid::new_v4()));
            let desk = Self(root);
            for (name, text) in [
                (
                    "away/bench/amp.cir",
                    "* A stage\r\n.include ../models/nmos.lib\r\n.hdl \"../va/r.va\"\r\n\
                     .if (0)\r\n.include ../models/old.lib\r\n.endif\r\n\
                     V1 in 0 PWL FILE=step.csv\r\nR1 in 0 1k\r\n.tran 1u 1m\r\n.end\r\n",
                ),
                ("away/bench/step.csv", "0 0\n1u 5\n"),
                (
                    "away/models/nmos.lib",
                    ".model n1 nmos\n.include \"more/diode.lib\"\n",
                ),
                ("away/models/more/diode.lib", ".model d1 d\n"),
                ("away/models/old.lib", ".model n1 nmos level=2\n"),
                (
                    "away/va/r.va",
                    "`include \"disciplines.vams\"\nmodule r(a, b); electrical a, b;\n\
                     analog V(a, b) <+ 1000 * I(a, b); endmodule\n",
                ),
                ("away/va/disciplines.vams", "// The maker's own.\n"),
                (
                    "mine/sub/own.cir",
                    "* Of this project\n.include ../../away/models/nmos.lib\n.end\n",
                ),
                // One copy finds its name taken, another is there already.
                ("mine/nmos.lib", "* Somebody else's.\n"),
                ("mine/diode.lib", ".model d1 d\n"),
            ] {
                let path = desk.0.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            desk
        }

        fn project(&self, decks: &[&str]) -> (ProjectFile, PathBuf) {
            let folder = self.0.join("mine");
            let mut workspace = ProjectWorkspace::default();
            let file = folder.join("mine.rspiceproj");
            workspace.project.path = Some(file.clone());
            workspace.decks = (decks.iter())
                .map(|deck| ProjectDeck::for_file(&self.0.join(deck), Some(&folder)))
                .collect();
            (
                ProjectFile::new(workspace, ProjectLibraries::default()),
                file,
            )
        }

        fn files(&self) -> BTreeMap<String, String> {
            fn all(folder: &Path, from: &Path, files: &mut BTreeMap<String, String>) {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        all(&path, from, files);
                    } else {
                        let name = path.strip_prefix(from).unwrap().to_str().unwrap();
                        let text = std::fs::read_to_string(&path).unwrap();
                        files.insert(name.replace('\\', "/"), text);
                    }
                }
            }
            let mut files = BTreeMap::new();
            all(&self.0, &self.0, &mut files);
            files
        }
    }

    /// The copies find each other under the names they got, no file is
    /// written over, and the originals stay as they are. What is not taken up
    /// leaves nothing behind.
    #[test]
    fn a_copied_netlist_finds_what_it_includes() {
        let desk = Desk::new();
        let before = desk.files();
        let (project, file) = desk.project(&["away/bench/amp.cir", "mine/sub/own.cir"]);
        let copy = || {
            let copied = copy_files(&project, &file, &OwnFolders::default(), &|_| true);
            copied.unwrap().unwrap()
        };
        drop(copy());
        assert_eq!(desk.files(), before);

        let mut copied = copy();
        copied.written.keep();
        let after = desk.files();
        let new: BTreeMap<_, _> = (after.iter())
            .filter(|(name, text)| before.get(*name) != Some(*text))
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let amp = before["away/bench/amp.cir"]
            .replace("../models/nmos.lib", "nmos-2.lib")
            .replace("../va/r.va", "r.va")
            .replace("../models/old.lib", "old.lib");
        let expected = [
            ("mine/amp.cir", amp.as_str()),
            ("mine/disciplines-2.vams", "// The maker's own.\n"),
            (
                "mine/nmos-2.lib",
                ".model n1 nmos\n.include \"diode.lib\"\n",
            ),
            ("mine/old.lib", ".model n1 nmos level=2\n"),
            (
                "mine/r.va",
                &before["away/va/r.va"].replace("disciplines.vams", "disciplines-2.vams"),
            ),
            ("mine/step.csv", "0 0\n1u 5\n"),
            (
                "mine/sub/own.cir",
                "* Of this project\n.include ../nmos-2.lib\n.end\n",
            ),
        ];
        assert_eq!(new, BTreeMap::from(expected));

        // The folder alone has it all.
        std::fs::remove_dir_all(desk.0.join("away")).unwrap();
        let (project, file) = desk.project(&["mine/amp.cir", "mine/sub/own.cir"]);
        let read = files_beside(&project, &file, &OwnFolders::default()).files;
        let names: BTreeSet<_> = read.iter().map(|file| name_of(file)).collect();
        let expected = [
            "amp.cir",
            "diode.lib",
            "disciplines-2.vams",
            "nmos-2.lib",
            "old.lib",
            "own.cir",
            "r.va",
            "step.csv",
        ];
        assert!(names.iter().eq(expected), "{names:?}");
        let again = copy_files(&project, &file, &OwnFolders::default(), &|_| true);
        assert!(again.unwrap().is_none());
    }

    /// A file that cannot be read keeps all of them where they are.
    #[test]
    fn one_file_that_cannot_be_copied_keeps_the_others_back() {
        let desk = Desk::new();
        let before = desk.files();
        let (project, file) = desk.project(&["mine/sub/own.cir", "away/bench/amp.cir"]);
        let held = desk.0.join("away/bench/step.csv");
        #[cfg(windows)]
        let lock = {
            use std::os::windows::fs::OpenOptionsExt as _;
            (std::fs::OpenOptions::new().read(true).share_mode(0)).open(&held)
        };
        #[cfg(unix)]
        let lock = {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o000))
        };
        lock.as_ref().unwrap();
        let refused = copy_files(&project, &file, &OwnFolders::default(), &|_| true);
        let why = refused.expect_err("the file cannot be read");
        assert!(why.starts_with("“step.csv” could not be copied: "), "{why}");
        drop(lock);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(desk.files(), before);
    }
}
