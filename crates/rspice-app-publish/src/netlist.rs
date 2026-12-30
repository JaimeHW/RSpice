//! The netlist of the page. RSpice writes the text of every model file of the
//! project into the netlist that it exports, so a model file that the author
//! leaves out has to be taken out of the netlist too.

use rspice_model_library::SEALED_MODEL_SOURCE_MARKER;
use rspice_model_library::shipped::RSPICE_LIBRARY;
use rspice_simulation::netlist_preparation::REFERENCE_MODEL_BINDING_BEGIN;

/// A netlist, cut where the text of a model file starts.
#[derive(Debug, Default)]
pub(crate) struct Netlist(Vec<Piece>);

#[derive(Debug, PartialEq)]
enum Piece {
    Circuit(String),
    /// A model, and what the netlist says that it is from.
    Model {
        from: String,
        text: String,
    },
}

/// A model file of the project.
#[derive(Clone, Copy)]
pub(crate) struct ModelFile<'a> {
    /// What a netlist says that its models are from.
    pub label: &'a str,
    /// What the page calls it.
    pub name: &'a str,
    pub is_ticked: bool,
}

impl ModelFile<'_> {
    /// How the netlist reads the file from beside it, where `from` says that
    /// a model is from this file: whole, or one section of it.
    fn line(&self, from: &str) -> Option<String> {
        let rest = from.strip_prefix(self.label)?;
        if rest.is_empty() {
            return Some(format!(".include \"{}\"\n", self.name));
        }
        let (section, _) = rest.strip_prefix(" [")?.rsplit_once(']')?;
        Some(format!(".lib \"{}\" {section}\n", self.name))
    }
}

impl Netlist {
    pub fn cut(text: &str) -> Self {
        let mut pieces = vec![Piece::Circuit(String::new())];
        let mut lines = text.split_inclusive('\n');
        while let Some(line) = lines.next() {
            let length = line
                .trim()
                .strip_prefix(REFERENCE_MODEL_BINDING_BEGIN)
                .and_then(|length| length.trim().parse::<usize>().ok());
            let Some(length) = length else {
                push(&mut pieces, line);
                continue;
            };
            // The marks around the models are for RSpice, and stay there.
            for line in lines.by_ref().take(length) {
                if let Some(from) = line.strip_prefix(SEALED_MODEL_SOURCE_MARKER) {
                    pieces.push(Piece::Model {
                        from: from.trim().to_owned(),
                        text: String::new(),
                    });
                }
                push(&mut pieces, line);
            }
            lines.next();
            pieces.push(Piece::Circuit(String::new()));
        }
        Self(pieces)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the models of the file that is labelled `label` are in it.
    pub fn reads(&self, label: &str) -> bool {
        let file = ModelFile {
            label,
            name: "",
            is_ticked: false,
        };
        self.0.iter().any(|piece| match piece {
            Piece::Circuit(_) => false,
            Piece::Model { from, .. } => file.line(from).is_some(),
        })
    }

    /// The netlist with the models of the files that are ticked. It reads
    /// the others from their files, which the page names. With
    /// `all_from_files` it reads every one from its file.
    pub fn with(&self, files: &[ModelFile<'_>], all_from_files: bool) -> String {
        let mut netlist = String::new();
        for piece in &self.0 {
            let (from, text) = match piece {
                Piece::Circuit(text) => {
                    netlist.push_str(text);
                    continue;
                }
                Piece::Model { from, text } => (from, text),
            };
            let file = (files.iter()).find_map(|file| Some((file, file.line(from)?)));
            match file {
                Some((file, _)) if file.is_ticked && !all_from_files => netlist.push_str(text),
                Some((_, line)) => netlist.push_str(&line),
                None if from == RSPICE_LIBRARY && !all_from_files => netlist.push_str(text),
                None => netlist.push_str("* A model that is not on this page.\n"),
            }
        }
        netlist
    }
}

fn push(pieces: &mut [Piece], line: &str) {
    if let Some(Piece::Circuit(text) | Piece::Model { text, .. }) = pieces.last_mut() {
        text.push_str(line);
    }
}

/// Whether a model file has the mark of a model in it, as a netlist that
/// RSpice exported does. The netlist cannot then be cut by its marks.
pub(crate) fn has_marks(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with(SEALED_MODEL_SOURCE_MARKER))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPORTED: &str = "* circuit\nQ1 c b 0 mine\n\
        * RSPICE REFERENCE MODEL BINDING BEGIN 7\n\
        * RSpice model source: authored in this project \u{b7} mine\n.model mine NPN\n\
        * RSpice model source: C:/kit/process.lib [ff] (MOS)\n.model nch NMOS\n\
        * RSPICE REFERENCE MODEL BINDING END\n\
        * RSpice model source: RSpice library\n.model 1N4148 D\n\
        * RSPICE REFERENCE MODEL BINDING END\n.tran 1u 1m\n.end\n";

    fn files(kit_is_ticked: bool) -> [ModelFile<'static>; 2] {
        [
            ModelFile {
                label: "authored in this project \u{b7} mine",
                name: "mine.lib",
                is_ticked: true,
            },
            ModelFile {
                label: "C:/kit/process.lib",
                name: "process.lib",
                is_ticked: kit_is_ticked,
            },
        ]
    }

    #[test]
    fn a_model_file_that_is_left_out_is_read_from_beside_the_netlist() {
        let netlist = Netlist::cut(EXPORTED);
        let shown = netlist.with(&files(false), false);
        assert!(!shown.contains("nch"), "{shown}");
        assert!(shown.contains(".lib \"process.lib\" ff\n"), "{shown}");
        assert!(shown.contains(".model mine NPN\n"), "{shown}");
        assert!(shown.contains(".model 1N4148 D\n"), "{shown}");
        assert!(shown.ends_with(".tran 1u 1m\n.end\n"), "{shown}");
        assert!(netlist.with(&files(true), false).contains("nch"));
    }

    /// A model file that is not known is left out, whatever is ticked, and so
    /// is every model when the marks cannot be relied on.
    #[test]
    fn what_cannot_be_told_apart_is_left_out() {
        let netlist = Netlist::cut(EXPORTED);
        let [mine, _] = files(true);
        assert!(!netlist.with(&[mine], false).contains("nch"));
        let shown = netlist.with(&files(true), true);
        for model in ["mine NPN", "nch", "1N4148"] {
            assert!(!shown.contains(model), "{shown}");
        }
        assert!(shown.contains(".include \"mine.lib\"\n"), "{shown}");
    }
}
