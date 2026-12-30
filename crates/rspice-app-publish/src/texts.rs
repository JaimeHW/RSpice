//! The texts of the page: the netlist, and the files the circuit is made of.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rspice_app_runs::simulation::controller::prepared_run::DesignDeckRequest;
use rspice_app_runs::simulation::spice_export::spice_export;
use rspice_app_services::io::deck_bundle::{IncludedFile, bundled_files, includes_by_file_name};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::deck::{
    DeckId, DeckSource, ProjectDeck, StoredDeck, StoredDeckFile, TextEncoding,
};
use rspice_design::parameters::parse_params_string;
use rspice_design::project_sources::ProjectSourceId;
use rspice_design::schematic::nport_catalog::{nport_value, placed_file_name, setting};
use rspice_project::without_folders;
use rspice_publication::format::Language;

use crate::netlist::{self, ModelFile, Netlist};
use crate::outline::count;

/// One entry of the page's list that is text.
pub(crate) struct Text {
    pub id: String,
    pub name: String,
    pub about: String,
    pub origin: Origin,
    /// Why it cannot go on the page.
    pub refused: Option<String>,
    /// Whether the circuit does not run without it.
    pub is_needed: bool,
    /// The files it puts on the page: its own first, then the ones only it
    /// reads.
    pub files: Vec<File>,
}

#[derive(Clone)]
pub(crate) struct File {
    pub name: String,
    pub language: Language,
    pub about: String,
    pub text: String,
}

/// Where a text comes from, which says who wrote it and where the project
/// file keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    Netlist,
    /// A Verilog or Verilog-A source of the project.
    Source(ProjectSourceId),
    Deck(DeckId),
    /// A file a deck reads, by where the project file keeps it.
    DeckFile {
        deck: DeckId,
        path: String,
    },
    /// A model library of the project, by its name there.
    Library {
        name: String,
        is_own: bool,
        /// What a netlist says that its models are from.
        label: String,
    },
    /// The file of an S-parameter block that the project does not keep, by
    /// what the block calls it.
    Network {
        stored: String,
    },
}

impl Origin {
    /// Whether the author has to say that it may be published.
    pub fn is_by_someone_else(&self, about: &str) -> bool {
        match self {
            Self::Library { is_own, .. } => !is_own,
            Self::DeckFile { .. } => about == MODELS_OF_A_DECK,
            Self::Netlist | Self::Source(_) | Self::Deck(_) | Self::Network { .. } => false,
        }
    }
}

const NETLIST: &str = "Netlist";
const BY_SOMEONE_ELSE: &str = "Model, not written by you";
/// A deck names its files and not who wrote them.
const MODELS_OF_A_DECK: &str = "Models that the netlist reads";

/// What the circuit is made of, and the decks as the project file keeps
/// them.
pub(crate) struct Texts {
    pub list: Vec<Text>,
    netlist: Netlist,
    /// A model file has the marks of a netlist's models in it.
    has_marks: bool,
    pub decks: Vec<ProjectDeck>,
}

pub(crate) fn gather(model: &Model, request: Option<Result<DesignDeckRequest, String>>) -> Texts {
    let mut list = Vec::new();
    // What the netlist calls each file it reads: two files of one name in
    // two folders have two names here.
    let mut called: Vec<(PathBuf, String)> = Vec::new();
    let mut netlist = Netlist::default();
    if let Some(request) = request {
        let written = request.and_then(|request| write_netlist(model, request));
        list.push(netlist_entry(
            written.as_ref().map(|(text, _)| text.as_str()),
        ));
        if let Ok((text, reads)) = written {
            netlist = Netlist::cut(&text);
            called = reads;
        }
    }
    list.extend(sources(model));
    let decks = decks(model, &mut list);
    let has_marks = libraries(model, &netlist, &called, &mut list);
    networks(model, &mut list);
    give_each_an_id(&mut list);
    Texts {
        list,
        netlist,
        has_marks,
        decks,
    }
}

/// The entry of the netlist. What it puts on the page depends on the models
/// that go with it: [`Texts::files_of`] has it.
fn netlist_entry(text: Result<&str, &String>) -> Text {
    let extent = |text: &str| File::new(NETLIST, Language::Spice, text.to_owned()).extent();
    Text {
        id: "netlist".to_owned(),
        name: NETLIST.to_owned(),
        about: text.map(extent).unwrap_or_default(),
        origin: Origin::Netlist,
        refused: text.err().cloned(),
        is_needed: false,
        files: Vec::new(),
    }
}

impl Texts {
    /// The files that `text` puts on a page with the texts `is_ticked` is
    /// true of.
    pub fn files_of<'a>(
        &self,
        text: &'a Text,
        is_ticked: impl Fn(&Text) -> bool,
    ) -> Cow<'a, [File]> {
        if text.origin != Origin::Netlist {
            return Cow::Borrowed(&text.files);
        }
        let models: Vec<ModelFile<'_>> = (self.list.iter())
            .filter_map(|text| match &text.origin {
                Origin::Library { label, .. } => Some(ModelFile {
                    label,
                    name: &text.name,
                    is_ticked: is_ticked(text),
                }),
                _ => None,
            })
            .collect();
        let leaves_out = models.iter().any(|model| !model.is_ticked);
        let netlist = self.netlist.with(&models, self.has_marks && leaves_out);
        Cow::Owned(vec![File::new(
            NETLIST,
            Language::Spice,
            without_places(&netlist),
        )])
    }
}

/// The design as File ▸ Export ▸ Netlist writes it, and what it calls each
/// file it reads.
fn write_netlist(
    model: &Model,
    request: DesignDeckRequest,
) -> Result<(String, Vec<(PathBuf, String)>), String> {
    let has_errors = |_| "The schematic has errors".to_owned();
    let deck = request.build().map_err(has_errors)?;
    let export = spice_export(
        &deck.netlist,
        &model.workspace,
        &deck.model_library_veriloga,
        "circuit",
    )?;
    let includes: Vec<_> = deck
        .includes
        .iter()
        .map(|include| IncludedFile {
            owner: include.owner_path(),
            line: include.directive_line(),
            path: include.resolved_path(),
            text: include.source(),
        })
        .collect();
    let (text, files) = bundled_files(
        &export.netlist,
        None,
        "circuit.cir",
        &[],
        &includes,
        Vec::new(),
    )?;
    let called = files
        .into_iter()
        .map(|(path, file)| (path.to_path_buf(), file.path))
        .collect();
    Ok((text, called))
}

/// `text` with every file it names named without its folder.
fn without_places(text: &str) -> String {
    without_folders(&includes_by_file_name(text)).into_owned()
}

/// The Verilog and Verilog-A sources the author wrote.
fn sources(model: &Model) -> Vec<Text> {
    let mut texts = Vec::new();
    for bundle in model.workspace.content.project_sources.iter_bundles() {
        let root = bundle.root();
        let own = std::iter::once((root.logical_path(), root.content()));
        let read = (bundle.files().iter()).map(|file| (file.logical_path(), file.content()));
        let files: Vec<File> = own
            .chain(read)
            .filter_map(|(path, content)| {
                let name = file_name(path);
                Some(File::new(name, hdl_of(name)?, without_places(content)))
            })
            .collect();
        let Some(first) = files.first() else {
            continue;
        };
        texts.push(Text {
            id: format!("source:{}", root.logical_path()),
            name: first.name.clone(),
            about: match files.len() {
                1 => first.extent(),
                files => format!("{}, {}", first.extent(), count(files, "file")),
            },
            origin: Origin::Source(bundle.id()),
            refused: None,
            is_needed: true,
            files,
        });
    }
    texts
}

fn hdl_of(name: &str) -> Option<Language> {
    match extension(name).as_str() {
        "va" | "vams" | "vh" | "h" | "inc" | "vah" => Some(Language::VerilogA),
        "v" | "sv" | "svh" => Some(Language::Verilog),
        _ => None,
    }
}

/// The netlists the author wrote, each with the files it reads.
fn decks(model: &Model, list: &mut Vec<Text>) -> Vec<ProjectDeck> {
    let folder = model.workspace.content.project.data_root();
    let mut kept = Vec::new();
    for deck in &model.workspace.content.decks {
        let name = file_name(&deck.name()).to_owned();
        let read = match &deck.source {
            DeckSource::Stored(stored) => Ok(stored.clone()),
            DeckSource::File { .. } => deck
                .file_path(folder)
                .ok_or_else(|| "The file cannot be found".to_owned())
                .and_then(|path| read_deck(model, &name, &path)),
        };
        let id = format!("deck:{name}");
        let stored = match read {
            Ok(stored) => stored,
            Err(reason) => {
                list.push(Text {
                    id,
                    name,
                    about: String::new(),
                    origin: Origin::Deck(deck.id),
                    refused: Some(reason),
                    is_needed: false,
                    files: Vec::new(),
                });
                continue;
            }
        };
        let text = File::new(&name, Language::Spice, without_places(stored.text.as_str()));
        list.push(Text::of_file(id, text, Origin::Deck(deck.id)));
        for file in &stored.files {
            list.push(deck_file(deck.id, file));
        }
        kept.push(ProjectDeck {
            id: deck.id,
            source: DeckSource::Stored(StoredDeck {
                text: without_folders(stored.text.as_str()).into_owned().into(),
                ..stored
            }),
        });
    }
    kept
}

fn deck_file(deck: DeckId, file: &StoredDeckFile) -> Text {
    let name = file_name(&file.path);
    let text = file.text.as_str();
    let language = hdl_of(name).unwrap_or_else(|| language_of(name));
    let mut entry = Text::of_file(
        format!("file:{}", file.path),
        File::new(name, language, without_places(text)),
        Origin::DeckFile {
            deck,
            path: file.path.clone(),
        },
    );
    if holds_models(text) {
        entry.about = MODELS_OF_A_DECK.to_owned();
    }
    refuse_encrypted(&mut entry, [text]);
    entry
}

fn holds_models(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start().to_ascii_lowercase();
        [".model", ".subckt", ".lib", "simulator lang", "subckt "]
            .iter()
            .any(|card| line.starts_with(card))
    })
}

/// A deck that is a file, with the files its include lines read, as the
/// project keeps a deck without files.
#[cfg(not(target_arch = "wasm32"))]
fn read_deck(model: &Model, name: &str, path: &Path) -> Result<StoredDeck, String> {
    let bytes = std::fs::read(path).map_err(|_| "The file cannot be read".to_owned())?;
    let (text, encoding) =
        TextEncoding::decode(&bytes).map_err(|_| "The file cannot be read".to_owned())?;
    let mut processor = rspice_core_netlist::netlist::IncludeProcessor::new(path);
    model.include_search_chain().apply_to(&mut processor);
    let read = processor.expand_content(&text, path);
    if read.is_err() {
        return Err("A file that it reads cannot be read".to_owned());
    }
    let folder = path.parent();
    let includes: Vec<_> = processor
        .resolved_dependencies()
        .iter()
        .map(|include| IncludedFile {
            owner: include.owner_path(),
            line: include.directive_line(),
            path: include.resolved_path(),
            text: include.source(),
        })
        .collect();
    let folder = folder.map(|folder| folder.canonicalize().unwrap_or_else(|_| folder.into()));
    let (text, files) = bundled_files(&text, folder.as_deref(), name, &[], &includes, Vec::new())?;
    Ok(StoredDeck {
        name: name.to_owned(),
        text: text.into(),
        encoding,
        files: files
            .into_iter()
            .map(|(_, file)| {
                Ok(StoredDeckFile {
                    path: file.path,
                    text: String::from_utf8(file.bytes)
                        .map_err(|_| "The file cannot be read".to_owned())?
                        .into(),
                    encoding: TextEncoding::Utf8,
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

/// The browser keeps every deck as text.
#[cfg(target_arch = "wasm32")]
fn read_deck(_: &Model, _: &str, _: &Path) -> Result<StoredDeck, String> {
    Err("The file cannot be read".to_owned())
}

/// The model files of the project, each named as the netlist names it, and
/// whether one of them has the marks of a netlist's models in it.
fn libraries(
    model: &Model,
    netlist: &Netlist,
    called: &[(PathBuf, String)],
    list: &mut Vec<Text>,
) -> bool {
    let mut has_marks = false;
    for library in model.model_library_manager.libraries_sorted() {
        let Some(root) = library.root_path.as_deref() else {
            continue;
        };
        let is_own = library.source_authority.is_project_owned();
        let name = |path: &Path| {
            let called = called.iter().find(|(read, _)| same_file(read, path));
            match called {
                Some((_, name)) => name.clone(),
                None if is_own => format!("{}.lib", library.name),
                None => file_name(&path.to_string_lossy()).to_owned(),
            }
        };
        let mut contents: Vec<_> = library.source_contents.iter().collect();
        contents.sort_by_key(|content| content.path != root);
        let texts: Vec<&str> = contents.iter().map(|content| content.text()).collect();
        has_marks |= texts.iter().any(|text| netlist::has_marks(text));
        let label = library.provenance_label();
        let files: Vec<File> = contents
            .iter()
            .zip(&texts)
            .map(|(content, text)| {
                let name = name(&content.path);
                let language = hdl_of(&name).unwrap_or_else(|| language_of(&name));
                File::new(&name, language, includes_by_file_name(text))
            })
            .collect();
        let name = name(root);
        let is_in_netlist = netlist.is_empty() || netlist.reads(&label);
        let is_network = language_of(&name) == Language::Touchstone;
        let mut entry = Text {
            id: format!("model:{}", library.name),
            about: match (is_own, is_network) {
                (_, true) => network_words(&name, library.root_bytes().unwrap_or_default()),
                (true, false) => files.first().map(File::extent).unwrap_or_default(),
                (false, false) => BY_SOMEONE_ELSE.to_owned(),
            },
            name,
            origin: Origin::Library {
                name: library.name.clone(),
                is_own: is_own || is_network,
                label,
            },
            refused: files
                .is_empty()
                .then(|| "The file cannot be read".to_owned()),
            is_needed: is_in_netlist
                || contents.iter().any(|content| {
                    called
                        .iter()
                        .any(|(read, _)| same_file(read, &content.path))
                }),
            files,
        };
        refuse_encrypted(&mut entry, texts);
        list.push(entry);
    }
    has_marks
}

/// Whether two paths name one file: a netlist names it by the path the disk
/// gives it, which on Windows can start with `\\?\`.
fn same_file(one: &Path, other: &Path) -> bool {
    let plain = |path: &Path| {
        let path = path.to_string_lossy().replace('\\', "/");
        path.strip_prefix("//?/")
            .map_or(path.clone(), str::to_owned)
    };
    let (one, other) = (plain(one), plain(other));
    one == other || (cfg!(windows) && one.eq_ignore_ascii_case(&other))
}

fn refuse_encrypted<'a>(entry: &mut Text, texts: impl IntoIterator<Item = &'a str>) {
    let is_encrypted =
        |text: &str| !rspice_core_netlist::library::encrypted_definitions(text).is_empty();
    if texts.into_iter().any(is_encrypted) {
        entry.refused = Some("Encrypted by its maker".to_owned());
        entry.about.clear();
        entry.files.clear();
    }
}

/// The files S-parameter blocks read from beside the project.
fn networks(model: &Model, list: &mut Vec<Text>) {
    let mut known = HashSet::new();
    let content = &model.workspace.content;
    let open = model.schematic.editor_ref().design;
    let drawings = std::iter::once(open).chain(content.schematic_buffers.values());
    let placed = drawings.flat_map(|drawing| drawing.document().components.iter());
    let mut named: Vec<String> = placed
        .filter(|component| placed_file_name(component).is_some())
        .map(|component| {
            let params = parse_params_string(&component.params);
            nport_value(&params, setting::FILE).to_owned()
        })
        .collect();
    named.sort_unstable();
    for stored in &named {
        let kept = model.model_library_manager.catalog();
        if stored.is_empty()
            || kept.touchstone_file(stored).is_some()
            || !known.insert(stored.clone())
        {
            continue;
        }
        let name = file_name(stored).to_owned();
        let id = format!("file:{name}");
        let origin = Origin::Network {
            stored: stored.clone(),
        };
        list.push(match model.touchstone_bytes(stored) {
            Ok(bytes) => {
                let text = TextEncoding::decode(&bytes).map(|(text, _)| text);
                let file = File::new(&name, Language::Touchstone, text.unwrap_or_default());
                Text {
                    about: network_words(&name, &bytes),
                    ..Text::of_file(id, file, origin)
                }
            }
            Err(_) => Text {
                id,
                name,
                about: String::new(),
                origin,
                refused: Some("The file cannot be read".to_owned()),
                is_needed: true,
                files: Vec::new(),
            },
        });
    }
}

/// "2 ports, S data at 50 Ω, 401 points from 10 MHz to 6 GHz".
fn network_words(name: &str, bytes: &[u8]) -> String {
    rspice_design::schematic::nport_facts::nport_facts(name, bytes)
        .map(|facts| {
            let line = facts.line;
            line.split_once(". ")
                .map_or(line.trim_end_matches('.'), |(first, _)| first)
                .to_owned()
        })
        .unwrap_or_default()
}

/// Two entries of one id are told apart by number, in their order.
fn give_each_an_id(list: &mut [Text]) {
    let mut taken = HashSet::new();
    for entry in list {
        let base = entry.id.clone();
        let mut number = 2;
        while !taken.insert(entry.id.clone()) {
            entry.id = format!("{base}#{number}");
            number += 1;
        }
    }
}

impl Text {
    pub fn language(&self) -> Language {
        self.files
            .first()
            .map_or_else(|| language_of(&self.name), |file| file.language)
    }

    fn of_file(id: String, file: File, origin: Origin) -> Self {
        Self {
            id,
            name: file.name.clone(),
            about: file.extent(),
            origin,
            refused: file.text.is_empty().then(|| "The file is empty".to_owned()),
            is_needed: true,
            files: vec![file],
        }
    }
}

impl File {
    fn new(name: &str, language: Language, text: String) -> Self {
        let about = match language {
            Language::Touchstone => network_words(name, text.as_bytes()),
            _ => String::new(),
        };
        Self {
            name: name.to_owned(),
            language,
            about,
            text,
        }
    }

    /// "29 lines, 4 comments".
    fn extent(&self) -> String {
        let marks: &[&str] = match self.language {
            Language::VerilogA | Language::Verilog => &["//", "/*"],
            Language::Spice => &["*", "$", ";", "//"],
            Language::Touchstone => &["!"],
            Language::Plain => &[],
        };
        let lines = self.text.lines().count();
        let comments = self
            .text
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                marks.iter().any(|mark| line.starts_with(mark))
            })
            .count();
        let words = count(lines, "line");
        match comments {
            0 => words,
            comments => format!("{words}, {}", count(comments, "comment")),
        }
    }
}

fn language_of(name: &str) -> Language {
    let extension = extension(name);
    let ports = extension
        .strip_prefix('s')
        .and_then(|rest| rest.strip_suffix('p'));
    let is_network = extension == "ts"
        || ports.is_some_and(|ports| {
            !ports.is_empty() && ports.bytes().all(|digit| digit.is_ascii_digit())
        });
    if is_network {
        Language::Touchstone
    } else {
        match extension.as_str() {
            "csv" | "txt" | "dat" | "tbl" => Language::Plain,
            _ => Language::Spice,
        }
    }
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
