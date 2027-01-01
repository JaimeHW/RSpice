//! The places in a netlist and in a Verilog source that name a file on this
//! computer, for whoever moves the file.

use std::ops::Range;

use super::library_files::{Token, executable_portion, names_a_data_file, tokens};

/// What a file is that a deck reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// Cards that a deck includes.
    Netlist,
    Verilog,
    /// Anything else. It names no other file.
    Data,
}

/// Where a file is looked for that a text names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookedFor {
    /// Beside the text, then along the search path of includes.
    AsInclude,
    /// Beside the text, then in the folder of the deck.
    BesideLibrary,
    /// In the folder of the deck or the project that runs.
    BesideDeck,
}

/// A name of a file in a text.
struct Named {
    name: String,
    /// The name as it is written, without its quotes.
    span: Range<usize>,
    quoted: bool,
    looked_for: LookedFor,
}

/// Cards whose first argument is a file that is read where the card stands.
const INCLUDES: [&str; 10] = [
    ".include",
    ".inc",
    ".incl",
    ".lib",
    ".va",
    ".veriloga",
    ".hdl",
    ".vams",
    ".verilog",
    ".ahdl_include",
];

/// The same in a Spectre file, which quotes the name.
const SPECTRE_INCLUDES: [&str; 2] = ["include", "ahdl_include"];

/// Cards whose first argument is a file in the folder of the deck.
const BESIDE_DECK: [&str; 2] = [".vec", ".loadbias"];

/// `text` with new names for the files it names. `new_name` gets each name
/// and where its file is looked for, and keeps the name by saying nothing.
pub fn rename_files(
    text: &str,
    kind: FileKind,
    mut new_name: impl FnMut(&str, LookedFor) -> Option<String>,
) -> String {
    let named = match kind {
        FileKind::Netlist => in_netlist(text),
        FileKind::Verilog => in_verilog(text),
        FileKind::Data => Vec::new(),
    };
    let mut renamed = String::with_capacity(text.len());
    let mut written = 0;
    for Named {
        name,
        span,
        quoted,
        looked_for,
    } in named
    {
        let Some(new) = new_name(&name, looked_for) else {
            continue;
        };
        renamed.push_str(&text[written..span.start]);
        let is_word =
            |character: char| character.is_alphanumeric() || "_-./\\:+~#@%&!".contains(character);
        if quoted || new.chars().all(is_word) {
            renamed.push_str(&new);
        } else {
            renamed.push('"');
            renamed.push_str(&new);
            renamed.push('"');
        }
        written = span.end;
    }
    renamed.push_str(&text[written..]);
    renamed
}

/// The files that calls in the Verilog source `text` read: `$readmemh`,
/// `$readmemb`, `$sdf_annotate`, and `$fopen` for reading. Only a name
/// written out in the call is known before the design runs.
pub fn files_in_calls(text: &str) -> Vec<String> {
    (in_verilog(text).into_iter())
        .filter(|named| named.looked_for == LookedFor::BesideDeck)
        .map(|named| named.name)
        .collect()
}

fn in_netlist(text: &str) -> Vec<Named> {
    let mut found = Vec::new();
    // Whether the card can name data in its parameters, for the lines that
    // go on with it.
    let mut has_parameters = false;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let at = start;
        start += line.len();
        let (offset, code) = executable_portion(line.trim_end_matches(['\n', '\r']));
        let card = code.trim_start();
        if card.is_empty() || card.starts_with('*') {
            continue;
        }
        let at = at + offset;
        if !card.starts_with('+') {
            let first = card.split_whitespace().next().unwrap_or_default();
            let is_one_of =
                |words: &[&str]| words.iter().any(|word| first.eq_ignore_ascii_case(word));
            has_parameters = !first.starts_with('.') || first.eq_ignore_ascii_case(".model");
            let from = code.len() - card.len() + first.len();
            let looked_for = if is_one_of(&BESIDE_DECK) {
                Some(LookedFor::BesideDeck)
            } else {
                is_one_of(&INCLUDES).then_some(LookedFor::AsInclude)
            };
            let named = match looked_for {
                Some(looked_for) => argument(code, from).map(|found| (found, looked_for)),
                None if is_one_of(&SPECTRE_INCLUDES) => argument(code, from)
                    .filter(|(_, quoted)| *quoted)
                    .map(|found| (found, LookedFor::AsInclude)),
                None => None,
            };
            if let Some(((span, quoted), looked_for)) = named {
                found.push(Named {
                    name: code[span.clone()].to_owned(),
                    span: at + span.start..at + span.end,
                    quoted,
                    looked_for,
                });
                has_parameters = false;
            }
        }
        if has_parameters {
            in_parameters(code, at, &mut found);
        }
    }
    found
}

/// The first argument of a card, from `from` on, and whether it is quoted.
fn argument(code: &str, from: usize) -> Option<(Range<usize>, bool)> {
    let rest = &code[from..];
    let start = from + rest.find(|character: char| !character.is_whitespace())?;
    let first = code[start..].chars().next()?;
    if matches!(first, '"' | '\'') {
        let inner = start + 1;
        return Some((inner..inner + code[inner..].find(first)?, true));
    }
    let end = code[start..]
        .find(char::is_whitespace)
        .map_or(code.len(), |end| start + end);
    Some((start..end, false))
}

/// The data files that the parameters in `code` name, `at` being where it
/// stands in its text.
fn in_parameters(code: &str, at: usize, found: &mut Vec<Named>) {
    let tokens = tokens(code);
    for first in 0..tokens.len() {
        let value = match &tokens[first..] {
            [Token::Word(parameter, _), Token::Equals, value, ..]
                if names_a_data_file(parameter) =>
            {
                value
            }
            // A source can go without the equals sign.
            [Token::Word(word, _), value, ..]
                if word.eq_ignore_ascii_case("file") || word.eq_ignore_ascii_case("wavefile") =>
            {
                value
            }
            _ => continue,
        };
        let (name, span, quoted) = match value {
            Token::Word(name, span) => (*name, span, false),
            Token::Quoted(name, span) => (*name, span, true),
            Token::Equals | Token::Punctuation => continue,
        };
        if !name.starts_with('{') {
            found.push(Named {
                name: name.to_owned(),
                span: at + span.start..at + span.end,
                quoted,
                looked_for: LookedFor::BesideLibrary,
            });
        }
    }
}

fn in_verilog(text: &str) -> Vec<Named> {
    let mut found = Vec::new();
    let mut rest = text;
    let at = |rest: &str| text.len() - rest.len();
    while let Some(start) = rest.find(['/', '"', '$', '`']) {
        rest = &rest[start..];
        if rest.starts_with("//") {
            rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
        } else if rest.starts_with("/*") {
            rest = rest.split_once("*/").map_or("", |(_, rest)| rest);
        } else if rest.starts_with('"') {
            rest = quoted(rest).map_or("", |string| string.after);
        } else if rest.starts_with(['$', '`']) {
            let end = rest[1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map_or(rest.len(), |end| end + 1);
            let (word, after) = rest.split_at(end);
            rest = after;
            let argument = match word {
                "`include" => Some(after),
                _ => after.trim_start().strip_prefix('('),
            };
            let Some(string) = argument.and_then(quoted) else {
                continue;
            };
            let looked_for = match word {
                "`include" => LookedFor::AsInclude,
                "$readmemh" | "$readmemb" | "$sdf_annotate" => LookedFor::BesideDeck,
                "$fopen"
                    if (string.after.trim_start().strip_prefix(','))
                        .and_then(quoted)
                        .is_some_and(|mode| mode.text.starts_with('r')) =>
                {
                    LookedFor::BesideDeck
                }
                _ => continue,
            };
            rest = string.after;
            if !string.text.is_empty() {
                let end = at(string.after) - 1;
                found.push(Named {
                    name: string.text,
                    span: end - string.written..end,
                    quoted: true,
                    looked_for,
                });
            }
        } else {
            rest = &rest[1..];
        }
    }
    found
}

/// A string of a Verilog source.
struct Quoted<'a> {
    text: String,
    /// How many bytes it takes between its quotes.
    written: usize,
    after: &'a str,
}

/// The string that `text` starts with.
fn quoted(text: &str) -> Option<Quoted<'_>> {
    let text = text.trim_start().strip_prefix('"')?;
    let mut string = String::new();
    let mut characters = text.char_indices();
    while let Some((at, character)) = characters.next() {
        match character {
            '"' => {
                return Some(Quoted {
                    text: string,
                    written: at,
                    after: &text[at + 1..],
                });
            }
            '\\' => string.push(characters.next()?.1),
            character => string.push(character),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(text: &str, kind: FileKind) -> (String, Vec<(String, LookedFor)>) {
        let mut named = Vec::new();
        let text = rename_files(text, kind, |name, looked_for| {
            named.push((name.to_owned(), looked_for));
            Some(format!("here/{}", name.rsplit('/').next().unwrap()))
        });
        (text, named)
    }

    #[test]
    fn each_file_a_netlist_names_gets_its_new_name_and_nothing_else_changes() {
        use LookedFor::{AsInclude, BesideDeck, BesideLibrary};
        let text = "* .include \"not/this.lib\"\r\n\
            .include \"D:/my models/nmos.lib\" ; or \"that.lib\"\r\n\
            .LIB models/corners.lib TT\r\n\
            .lib TT\r\n\
            .hdl adc.va\r\n\
            .loadbias start.ic\r\n\
            A1 a b net\r\n\
            + FILE = filter.s2p w=1u\r\n\
            V1 a 0 PWL file=\"in put.csv\"\r\n\
            V2 b 0 PWL FILE \"ramp.csv\"\r\n\
            .param file=3\r\n\
            .end\r\n";
        let (renamed, named) = moved(text, FileKind::Netlist);
        let expected = "* .include \"not/this.lib\"\r\n\
            .include \"here/nmos.lib\" ; or \"that.lib\"\r\n\
            .LIB here/corners.lib TT\r\n\
            .lib here/TT\r\n\
            .hdl here/adc.va\r\n\
            .loadbias here/start.ic\r\n\
            A1 a b net\r\n\
            + FILE = here/filter.s2p w=1u\r\n\
            V1 a 0 PWL file=\"here/in put.csv\"\r\n\
            V2 b 0 PWL FILE \"here/ramp.csv\"\r\n\
            .param file=3\r\n\
            .end\r\n";
        assert_eq!(renamed, expected);
        let named: Vec<_> = named
            .iter()
            .map(|(name, at)| (name.as_str(), *at))
            .collect();
        assert_eq!(
            named,
            [
                ("D:/my models/nmos.lib", AsInclude),
                ("models/corners.lib", AsInclude),
                // The head of a section is taken for a file. None has its
                // name, so whoever asks keeps it.
                ("TT", AsInclude),
                ("adc.va", AsInclude),
                ("start.ic", BesideDeck),
                ("filter.s2p", BesideLibrary),
                ("in put.csv", BesideLibrary),
                ("ramp.csv", BesideLibrary),
            ]
        );
        // A name that needs quotes gets them.
        let spaced = rename_files(".inc a.lib\n", FileKind::Netlist, |_, _| {
            Some("my models/a.lib".to_owned())
        });
        assert_eq!(spaced, ".inc \"my models/a.lib\"\n");
    }

    #[test]
    fn each_file_a_verilog_source_names_gets_its_new_name() {
        let text = "// `include \"not/this.vh\"\n\
            `include \"D:/inc/rom.vh\"\n\
            module rom; initial begin\n\
            $display(\"$readmemh(\");\n\
            $readmemh(\"data/rom.hex\", words);\n\
            log = $fopen(\"log.txt\", \"w\");\n\
            in = $fopen(\"data/in.txt\", \"r\");\n\
            end endmodule\n";
        let (renamed, named) = moved(text, FileKind::Verilog);
        assert_eq!(
            renamed,
            text.replace("D:/inc/rom.vh", "here/rom.vh")
                .replace("data/rom.hex", "here/rom.hex")
                .replace("data/in.txt", "here/in.txt")
        );
        assert_eq!(named[0].1, LookedFor::AsInclude);
        assert_eq!(files_in_calls(text), ["data/rom.hex", "data/in.txt"]);
    }
}
