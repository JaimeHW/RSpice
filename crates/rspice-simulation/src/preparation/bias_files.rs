//! The bias files an operating point starts from and saves its solved point
//! to, as LTspice's `.LOADBIAS` and `.SAVEBIAS` name them.
//!
//! Preparation reads a file the solve starts from, beside the design's root
//! sheet, and seals its text into the analysis, so the run never reopens it
//! and its identity holds what was read. A `.LOADBIAS` card in the deck is
//! read the same way, and its file's cards join the deck's own; one on a
//! block's sheet sets the block's own nodes, as LTspice reads one inside a
//! subcircuit. A deck the project keeps as text reads only the files kept
//! with it, which is all a deck in the browser reads. A file the point is
//! saved to lands in the root sheet's folder and never outside it; the run
//! writes it once it has kept the result.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_core::abort_signal::AbortSignal;
use rspice_core::netlist::NetlistSourceLocation;
use rspice_core::netlist::bias_file::{BiasCoordinate, BiasPoint, is_device_internal_node};
use rspice_core::netlist::{
    BiasFileError, BiasFileSourceProvider, BiasLoad, BiasSave, ParseError, ParseWithAbortError,
};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::OpBiasFile;

use crate::preparation::{PreparationError, PreparationStage};

/// `spec` with the bias files of an operating point bound beside `sheet`,
/// the design's root sheet: a file the solve starts from read, and the file
/// the point is saved to placed. Any other analysis comes back unchanged.
///
/// # Errors
///
/// A file that cannot be read or holds another kind of line, and a save
/// that would land outside the sheet's folder, in words that name the file.
pub fn bind(mut spec: AnalysisSpec, sheet: Option<&Path>) -> Result<AnalysisSpec, String> {
    let AnalysisSpec::DcOp { bias_files, .. } = &mut spec else {
        return Ok(spec);
    };
    if let Some(load) = &mut bias_files.load {
        read(load, sheet)?;
    }
    if let Some(save) = &mut bias_files.save {
        place(save, sheet)?;
    }
    Ok(spec)
}

/// Read the file `load` names and check it holds only startup cards.
fn read(load: &mut OpBiasFile, sheet: Option<&Path>) -> Result<(), String> {
    let (path, text) = read_beside(&load.name, sheet, "design")?;
    load.path = Some(path.display().to_string());
    load.text = Some(text.to_string());
    // The same reading the run starts from, on a deck of no nodes: a line
    // that is not a startup card is refused here, before anything solves.
    let mut probe = rspice_core::Netlist::parse("bias file\n.end\n")
        .map_err(|error| format!("The bias file {} cannot be checked: {error}", load.name))?;
    start_from(&mut probe, load, &rspice_core::abort_signal::NoAbort)
        .map_err(|error| error.to_string())
}

/// A bias file read: the file found and its text, or why it could not be
/// read, in words that name it.
pub(crate) type BiasFileText = Result<(PathBuf, Arc<str>), String>;

/// The bias file `name`, read from the folder of `file`, the saved file of
/// the design or deck (`what`) that names it, as LTspice reads a
/// `.LOADBIAS` file: the file found and its text.
///
/// # Errors
///
/// A file that cannot be read, and a name with no folder to read it from,
/// in words that name the file.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_beside(name: &str, file: Option<&Path>, what: &str) -> BiasFileText {
    let named = rspice_core::netlist::source_path_literal_to_host_path(name);
    let deck = match file {
        Some(file) => file,
        None if named.is_absolute() => Path::new("."),
        None => {
            return Err(format!(
                "Save the {what} first: the bias file {name} is read from the {what}'s folder"
            ));
        }
    };
    rspice_core::netlist::IncludeProcessor::new(deck)
        .load_bias_file_with_abort(deck, name, &rspice_core::abort_signal::NoAbort)
        .map_err(|error| format!("The bias file {name} cannot be read: {error}"))
}

/// A design or deck in the browser has no folder of its own: only a deck
/// the project keeps as text reads a bias file, among the files kept with
/// it ([`read_kept`]).
#[cfg(target_arch = "wasm32")]
pub(crate) fn read_beside(name: &str, _file: Option<&Path>, what: &str) -> BiasFileText {
    Err(format!(
        "The bias file {name} cannot be read: a {what} in the browser has no folder of its own \
         to read it from"
    ))
}

/// The bias file `name` among the files kept with `stored`, a deck the
/// project keeps as text, `text` being the deck's own: nothing is read from
/// a disk for such a deck, on the desktop or in the browser.
///
/// # Errors
///
/// A name the deck keeps no file at, which is added to the deck to be used.
pub(crate) fn read_kept(
    name: &str,
    stored: crate::execution::preparation::StoredDeckInputs<'_>,
    text: &str,
) -> BiasFileText {
    let (deck, files) = rspice_design::deck::stored_deck_sources(stored.name, text, stored.files);
    let bundle = rspice_core::netlist::SealedSourceBundle::try_new_relative(files)
        .map_err(|error| format!("The bias file {name} cannot be read: {error}"))?;
    rspice_core::netlist::IncludeProcessor::new_sealed(&deck, bundle)
        .load_bias_file_with_abort(&deck, name, &rspice_core::abort_signal::NoAbort)
        .map_err(|error| match error {
            ParseWithAbortError::Parse(ParseError::SourceNotInDeck {
                requested, outside, ..
            }) => format!(
                "The bias file {requested} is {} this deck. Add the file to the deck to use it.",
                if outside { "outside" } else { "not in" }
            ),
            error => format!("The bias file {name} cannot be read: {error}"),
        })
}

/// What `.LOADBIAS` in [`read_loads`]'s deck spells, in any case.
const LOADBIAS: &[u8] = b".loadbias";

/// A deck's `.LOADBIAS` cards, read: the lines that wrote them and the
/// startup cards of the files they name.
#[derive(Debug)]
pub(crate) struct DeckBiasLoads {
    /// Each card's physical lines, counted from 0.
    cards: Vec<std::ops::Range<usize>>,
    /// The files' startup cards, in the order the deck names the files.
    startup: String,
}

impl DeckBiasLoads {
    /// `text`, the deck the loads were read from or one line for line the
    /// same, with each card a comment.
    pub(crate) fn commented(&self, text: &str) -> String {
        let mut commented = String::with_capacity(text.len() + 2 * self.cards.len());
        for (index, line) in text.split_inclusive('\n').enumerate() {
            if self.cards.iter().any(|card| card.contains(&index)) {
                commented.push_str("* ");
            }
            commented.push_str(line);
        }
        commented
    }

    /// `deck` as its run solves it: each card a comment, and the files'
    /// startup cards after the deck's own, where the engine joins them.
    pub(crate) fn joined(&self, deck: &str) -> String {
        crate::netlist_preparation::splice_before_terminal_end_card(
            &self.commented(deck),
            &self.startup,
        )
    }
}

/// The files `deck`'s `.LOADBIAS` cards name, each read through `read`,
/// which answers a name with the file and its text or a refusal in words,
/// and checked to hold only startup cards; `None` for a deck that names
/// none.
///
/// A run solves its deck with no folder to read a file from, so the files
/// are read as the run is prepared and their cards travel in the deck
/// ([`DeckBiasLoads::joined`]), where the run's identity covers what was
/// read.
///
/// # Errors
///
/// The refusal `read` words, and a line of a file that is not a startup
/// card, by its number.
pub(crate) fn read_loads(
    deck: &str,
    read: &dyn Fn(&str) -> BiasFileText,
    limits: rspice_core::ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Option<DeckBiasLoads>, PreparationError> {
    if !spells_loadbias(deck) {
        return Ok(None);
    }
    // A deck the parse refuses is refused by the run's own parse, in its
    // words.
    let Ok(mut netlist) = crate::netlist_preparation::parse_executable(deck, limits, abort) else {
        PreparationError::check_abort(abort)?;
        return Ok(None);
    };
    if netlist.bias_files.loads.is_empty() {
        return Ok(None);
    }
    let lines = deck.lines().collect::<Vec<_>>();
    let mut cards = Vec::with_capacity(netlist.bias_files.loads.len());
    let mut files = Vec::with_capacity(netlist.bias_files.loads.len());
    for load in &netlist.bias_files.loads {
        PreparationError::check_abort(abort)?;
        let first = load.origin.line.saturating_sub(1);
        let continued = lines
            .iter()
            .skip(first + 1)
            .take_while(|line| line.trim_start().starts_with('+'))
            .count();
        cards.push(first..first + 1 + continued);
        let (path, text) = read(&load.path)
            .map_err(|refusal| PreparationError::new(PreparationStage::SourceChecks, refusal))?;
        files.push((load.path.clone(), path, text));
    }
    // The engine's own reading of each file against the deck's parameters:
    // a line that is not a startup card is refused here, by its number.
    netlist
        .resolve_bias_loads_with_abort(&ReadFiles(&files), abort)
        .map_err(|error| {
            PreparationError::check_abort(abort)
                .err()
                .unwrap_or_else(|| {
                    PreparationError::new(PreparationStage::SourceChecks, error.to_string())
                })
        })?;
    let mut startup = String::new();
    for (_, _, text) in &files {
        for card in startup_lines(text) {
            startup.push_str(card);
            startup.push('\n');
        }
    }
    Ok(Some(DeckBiasLoads { cards, startup }))
}

/// Whether `deck` spells `.LOADBIAS` anywhere, in any case.
fn spells_loadbias(deck: &str) -> bool {
    deck.as_bytes()
        .windows(LOADBIAS.len())
        .any(|word| word.eq_ignore_ascii_case(LOADBIAS))
}

/// The lines of a bias file's `text` that write its cards.
fn startup_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .filter(|line| !line.is_empty() && !line.starts_with('*'))
}

/// `deck` with each `.LOADBIAS` card written inside a `.subckt` body read
/// where it stands: the card left as a comment and the startup cards of the
/// file it names, read through `read`, following it in the body; `None` when
/// no card stands in a body.
///
/// LTspice reads such a card for the block alone: its file's cards name the
/// block's own nodes and set them at every instance of the block. A block's
/// sheet in a design is written as such a body, so a card typed on it is read
/// the same way.
///
/// # Errors
///
/// The refusal `read` words, and a line of a file that is not a startup
/// card, by its number.
pub(crate) fn read_block_loads(
    deck: &str,
    read: &dyn Fn(&str) -> BiasFileText,
    abort: &dyn AbortSignal,
) -> Result<Option<String>, PreparationError> {
    if !spells_loadbias(deck) {
        return Ok(None);
    }
    let newline = if deck.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = deck.split_inclusive('\n').collect::<Vec<_>>();
    let refuse = |words: String| PreparationError::new(PreparationStage::SourceChecks, words);
    let mut joined = String::with_capacity(deck.len());
    let mut read_any = false;
    let mut depth = 0_usize;
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        let mut words = line.split_whitespace();
        let head = words.next().unwrap_or_default();
        if head.eq_ignore_ascii_case(".subckt") {
            depth += 1;
        } else if head.eq_ignore_ascii_case(".ends") {
            depth = depth.saturating_sub(1);
        } else if depth > 0 && head.eq_ignore_ascii_case(".loadbias") {
            PreparationError::check_abort(abort)?;
            let mut name = words.collect::<Vec<_>>().join(" ");
            let mut end = index + 1;
            while let Some(more) = lines
                .get(end)
                .and_then(|line| line.trim_start().strip_prefix('+'))
            {
                name.push(' ');
                name.push_str(more.trim());
                end += 1;
            }
            let name = name.trim().trim_matches(['"', '\'']);
            let (path, text) = read(name).map_err(refuse)?;
            // The same reading the form's field gets: a line that is not a
            // startup card is refused, by its number.
            let load = OpBiasFile {
                name: name.to_owned(),
                path: Some(path.display().to_string()),
                text: Some(text.to_string()),
            };
            let mut probe = rspice_core::Netlist::parse("bias file\n.end\n")
                .map_err(|error| refuse(error.to_string()))?;
            start_from(&mut probe, &load, abort).map_err(|error| {
                PreparationError::check_abort(abort)
                    .err()
                    .unwrap_or_else(|| refuse(error.to_string()))
            })?;
            for line in &lines[index..end] {
                joined.push_str("* ");
                joined.push_str(line);
            }
            for card in startup_lines(&text) {
                joined.push_str(card);
                joined.push_str(newline);
            }
            read_any = true;
            index = end;
            continue;
        }
        joined.push_str(line);
        index += 1;
    }
    Ok(read_any.then_some(joined))
}

/// The files a deck's `.LOADBIAS` cards name, answered from what was read:
/// each by the name its card gives, the file found and its text.
struct ReadFiles<'a>(&'a [(String, PathBuf, Arc<str>)]);

impl BiasFileSourceProvider for ReadFiles<'_> {
    fn load_bias_file_with_abort(
        &self,
        _deck: &Path,
        requested_path: &str,
        _abort: &dyn AbortSignal,
    ) -> Result<(PathBuf, Arc<str>), ParseWithAbortError> {
        self.0
            .iter()
            .find(|(name, ..)| name == requested_path)
            .map(|(_, path, text)| (path.clone(), Arc::clone(text)))
            .ok_or_else(|| {
                ParseError::BiasFile(Box::new(BiasFileError::UnresolvedSource {
                    origin: NetlistSourceLocation::in_memory(0),
                    requested_path: requested_path.to_owned(),
                }))
                .into()
            })
    }
}

/// Place the file `save` names in the sheet's folder, refusing a name that
/// would land anywhere else.
fn place(save: &mut OpBiasFile, sheet: Option<&Path>) -> Result<(), String> {
    let named = rspice_core::netlist::source_path_literal_to_host_path(&save.name);
    // A deck's path reads the same on every host, so a leading separator or
    // a drive letter roots it even where the host's own reading would not.
    let literal = save.name.trim().trim_matches(['"', '\'']);
    let drive = literal.as_bytes().get(1) == Some(&b':')
        && literal
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
    if named.has_root() || named.is_absolute() || literal.starts_with(['/', '\\']) || drive {
        return Err(format!(
            "The bias file {} is named by an absolute path; it is saved in the design's \
             folder, so name a file there",
            save.name
        ));
    }
    if named
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(format!(
            "The bias file {} would be saved outside the design's folder; name a file there",
            save.name
        ));
    }
    if cfg!(target_arch = "wasm32") {
        return Err(format!(
            "The bias file {} is saved in the design's folder, which the browser cannot reach",
            save.name
        ));
    }
    let Some(folder) = sheet.and_then(Path::parent) else {
        return Err(format!(
            "Save the design first: the bias file {} is saved in the design's folder",
            save.name
        ));
    };
    save.path = Some(folder.join(named).display().to_string());
    Ok(())
}

/// The file preparation read, answered from what it read.
struct ReadBiasFile<'a> {
    path: &'a Path,
    text: &'a str,
}

impl BiasFileSourceProvider for ReadBiasFile<'_> {
    fn load_bias_file_with_abort(
        &self,
        _deck: &Path,
        _requested_path: &str,
        _abort: &dyn AbortSignal,
    ) -> Result<(PathBuf, Arc<str>), ParseWithAbortError> {
        Ok((self.path.to_path_buf(), Arc::from(self.text)))
    }
}

/// Join the startup cards of the file `load` read to `netlist`'s own, after
/// them, as a `.LOADBIAS` card's join.
///
/// # Errors
///
/// A file preparation never read, and a line of it that is not a startup
/// card, by its number.
pub fn start_from(
    netlist: &mut rspice_core::Netlist,
    load: &OpBiasFile,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let origin = NetlistSourceLocation::in_memory(0);
    let Some(text) = load.text.as_deref() else {
        return Err(
            ParseError::BiasFile(Box::new(BiasFileError::UnresolvedSource {
                origin,
                requested_path: load.name.clone(),
            }))
            .into(),
        );
    };
    let path = PathBuf::from(load.path.as_deref().unwrap_or(&load.name));
    netlist.bias_files.loads.push(BiasLoad {
        path: load.name.clone(),
        origin,
        resolved_path: None,
    });
    netlist.resolve_bias_loads_with_abort(&ReadBiasFile { path: &path, text }, abort)
}

/// The text of the bias file a solved operating point is saved as, in
/// LTspice's layout: every net's voltage in the solver's order, names in
/// lower case, without the devices' internal nodes or a net whose potential
/// is not a voltage. `circuit` names the design.
pub fn saved_text(result: &crate::results::DcOpResult, circuit: &str) -> String {
    let nodes = result
        .mna_node_names
        .iter()
        .filter(|name| !is_device_internal_node(name) && !result.node_units.contains_key(*name))
        .filter_map(|name| {
            result
                .node_voltages
                .get(name)
                .filter(|volts| volts.is_finite())
                .map(|volts| (name.to_ascii_lowercase(), *volts))
        })
        .collect::<Vec<_>>();
    let card = BiasSave {
        path: String::new(),
        internal: false,
        temperature: None,
        time: None,
        repeat: false,
        step: None,
        sweep: [None; 3],
        origin: NetlistSourceLocation::in_memory(0),
    };
    card.file_text(
        circuit,
        BiasPoint {
            coordinate: BiasCoordinate {
                temperature: result.configuration.temperature_celsius,
                step: 0,
            },
            time: None,
        },
        &nodes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::abort_signal::NoAbort;
    use rspice_simulation_contract::config::OpBiasFiles;

    fn op(load: Option<&str>, save: Option<&str>) -> AnalysisSpec {
        let mut spec = AnalysisSpec::dc_op();
        let AnalysisSpec::DcOp { bias_files, .. } = &mut spec else {
            unreachable!()
        };
        *bias_files = OpBiasFiles {
            load: load.and_then(OpBiasFile::named),
            save: save.and_then(OpBiasFile::named),
        };
        spec
    }

    fn files(spec: &AnalysisSpec) -> &OpBiasFiles {
        let AnalysisSpec::DcOp { bias_files, .. } = spec else {
            panic!("an operating point");
        };
        bias_files
    }

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rspice-op-bias-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("folder");
        dir
    }

    #[test]
    fn a_save_lands_in_the_sheets_folder_and_never_outside_it() {
        let dir = folder("save");
        let sheet = dir.join("top.rsch");
        let bound = bind(op(None, Some("bias.txt")), Some(&sheet)).expect("binds");
        assert_eq!(
            files(&bound)
                .save
                .as_ref()
                .and_then(|file| file.path.as_deref()),
            Some(dir.join("bias.txt").display().to_string().as_str())
        );
        for name in ["../bias.txt", "C:/bias.txt", "/bias.txt"] {
            let error = bind(op(None, Some(name)), Some(&sheet)).expect_err(name);
            assert!(error.contains(name), "{error}");
        }
        let error = bind(op(None, Some("bias.txt")), None).expect_err("an unsaved design");
        assert!(error.starts_with("Save the design first"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_load_is_read_and_checked_before_the_run() {
        let dir = folder("load");
        let sheet = dir.join("top.rsch");
        std::fs::write(dir.join("bias.txt"), "* saved\n\n.nodeset V(out)=0.5\n").expect("file");
        let bound = bind(op(Some("bias.txt"), None), Some(&sheet)).expect("reads");
        let load = files(&bound).load.clone().expect("the load");
        assert_eq!(
            load.text.as_deref(),
            Some("* saved\n\n.nodeset V(out)=0.5\n")
        );
        assert_eq!(load.path, Some(dir.join("bias.txt").display().to_string()));

        let missing = bind(op(Some("gone.txt"), None), Some(&sheet)).expect_err("missing");
        assert!(
            missing.starts_with("The bias file gone.txt cannot be read"),
            "{missing}"
        );

        std::fs::write(dir.join("bad.txt"), ".nodeset V(out)=0.5\nR1 a b 1k\n").expect("file");
        let bad = bind(op(Some("bad.txt"), None), Some(&sheet)).expect_err("refused");
        assert!(bad.contains("line 2"), "{bad}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_read_file_starts_the_solve_from_its_node_voltages() {
        let mut netlist =
            rspice_core::Netlist::parse("divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n")
                .expect("parses");
        let load = OpBiasFile {
            name: "bias.txt".to_owned(),
            path: Some("bias.txt".to_owned()),
            text: Some(".nodeset V(out)=0.25\n".to_owned()),
        };
        start_from(&mut netlist, &load, &NoAbort).expect("joins");
        assert!(
            netlist
                .startup_directives()
                .iter()
                .any(|record| format!("{record:?}").contains("out")),
            "{:?}",
            netlist.startup_directives()
        );
        let unread = OpBiasFile { text: None, ..load };
        let error = start_from(&mut netlist, &unread, &NoAbort).expect_err("never read");
        assert!(error.to_string().contains("bias.txt"), "{error}");
    }

    fn file(text: &str) -> BiasFileText {
        Ok((PathBuf::from("bias.txt"), Arc::from(text)))
    }

    /// A deck's card, continued or not, stays on its lines as a comment, and
    /// the cards of the file it names follow the deck's own, before `.end`,
    /// as the engine joins them.
    #[test]
    fn a_decks_card_becomes_a_comment_and_its_files_cards_follow_the_decks_own() {
        let deck = "divider\nV1 in 0 1\n.loadbias\n+ \"start bias.txt\"\nR1 in mid 1k\n\
                    R2 mid out 1k\nR3 out 0 1k\n.nodeset V(in)=1\n.op\n.end\n";
        let asked = std::cell::RefCell::new(Vec::new());
        let read = |name: &str| {
            asked.borrow_mut().push(name.to_owned());
            file("\u{feff}* saved\n\n.nodeset V(out)=0.25\n+ V(mid)=0.5\n")
        };
        let loads = read_loads(deck, &read, Default::default(), &NoAbort)
            .expect("reads")
            .expect("the deck names a file");
        assert_eq!(asked.into_inner(), ["start bias.txt"]);
        assert_eq!(
            loads.joined(deck),
            "divider\nV1 in 0 1\n* .loadbias\n* + \"start bias.txt\"\nR1 in mid 1k\n\
             R2 mid out 1k\nR3 out 0 1k\n.nodeset V(in)=1\n.op\n.nodeset V(out)=0.25\n\
             + V(mid)=0.5\n.end\n"
        );
    }

    /// A card inside a block's body is read where it stands, so its file's
    /// cards set the block's own nodes; a card at the top is left to
    /// [`read_loads`], and a file that cannot be used is refused.
    #[test]
    fn a_card_in_a_blocks_body_is_read_into_the_body() {
        let deck = "rc\r\nX1 in out filter\r\n.subckt filter a b\r\nR1 a b 1k\r\n\
                    .LOADBIAS\r\n+ 'start.txt'\r\nC1 b 0 1u\r\n.ends filter\r\n\
                    .loadbias top.txt\r\nV1 in 0 1\r\n.op\r\n.end\r\n";
        let asked = std::cell::RefCell::new(Vec::new());
        let read = |name: &str| {
            asked.borrow_mut().push(name.to_owned());
            file("* saved\n.ic V(b)=0.25\n")
        };
        let joined = read_block_loads(deck, &read, &NoAbort)
            .expect("reads")
            .expect("a card in a body");
        assert_eq!(asked.into_inner(), ["start.txt"]);
        assert_eq!(
            joined,
            "rc\r\nX1 in out filter\r\n.subckt filter a b\r\nR1 a b 1k\r\n\
             * .LOADBIAS\r\n* + 'start.txt'\r\n.ic V(b)=0.25\r\nC1 b 0 1u\r\n.ends filter\r\n\
             .loadbias top.txt\r\nV1 in 0 1\r\n.op\r\n.end\r\n"
        );

        let top = "rc\nV1 in 0 1\n.loadbias top.txt\n.op\n.end\n";
        let unread = read_block_loads(top, &|name| panic!("{name} is read"), &NoAbort);
        assert!(unread.expect("nothing to read").is_none());

        let missing = read_block_loads(deck, &|name| Err(format!("{name} is gone")), &NoAbort)
            .expect_err("refused")
            .to_string();
        assert!(missing.contains("start.txt is gone"), "{missing}");
        let bad = read_block_loads(deck, &|_| file(".ic V(b)=1\nR2 a b 1k\n"), &NoAbort)
            .expect_err("refused")
            .to_string();
        assert!(bad.contains("bias.txt") && bad.contains("line 2"), "{bad}");
    }

    /// A file that cannot be read refuses the run in the reader's words, a
    /// line of a file that is not a startup card by its number, and a deck
    /// that names no file reads none.
    #[test]
    fn a_card_whose_file_cannot_be_used_is_refused_and_a_deck_without_one_reads_nothing() {
        let deck = "divider\nV1 in 0 1\nR1 in 0 1k\n.LoadBias bias.txt\n.op\n.end\n";
        let refused = |read: &dyn Fn(&str) -> BiasFileText| {
            read_loads(deck, read, Default::default(), &NoAbort)
                .expect_err("refused")
                .to_string()
        };
        let missing = refused(&|name| Err(format!("The bias file {name} cannot be read")));
        assert!(
            missing.contains("The bias file bias.txt cannot be read"),
            "{missing}"
        );
        let bad = refused(&|_| file(".nodeset V(in)=1\nR2 a b 1k\n"));
        assert!(bad.contains("bias.txt") && bad.contains("line 2"), "{bad}");

        let unread = read_loads(
            "divider\nV1 in 0 1\n* .loadbias bias.txt\nR1 in 0 1k\n.op\n.end\n",
            &|name| panic!("{name} is read"),
            Default::default(),
            &NoAbort,
        )
        .expect("nothing to read");
        assert!(unread.is_none());
    }

    /// A deck the project keeps as text reads a bias file among the files
    /// kept with it, and a name it keeps no file at is refused, saying how
    /// to use it.
    #[test]
    fn a_kept_deck_reads_its_bias_file_among_the_files_kept_with_it() {
        use rspice_design::deck::{StoredDeckFile, TextEncoding};
        let files = [StoredDeckFile {
            path: "bias/start.txt".to_owned(),
            text: ".nodeset V(out)=0.25\n".into(),
            encoding: TextEncoding::Utf8,
        }];
        let stored = crate::execution::preparation::StoredDeckInputs {
            name: "divider.cir",
            files: &files,
        };
        let deck = "divider\n.loadbias bias/start.txt\n.end\n";
        let (_, text) = read_kept("bias/start.txt", stored, deck).expect("kept");
        assert_eq!(&*text, ".nodeset V(out)=0.25\n");
        assert_eq!(
            read_kept("gone.txt", stored, deck).expect_err("not kept"),
            "The bias file gone.txt is not in this deck. Add the file to the deck to use it."
        );
        assert_eq!(
            read_kept("C:/bias/start.txt", stored, deck).expect_err("a path on a disk"),
            "The bias file C:/bias/start.txt is outside this deck. Add the file to the deck to \
             use it."
        );
    }
}
