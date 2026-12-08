//! The words the stimulus features say, read where they are written: the
//! message catalogue's stimulus block, the commands listed under Stimulus,
//! and every literal the stimulus surfaces ship.
//!
//! The product has one vocabulary for stimuli. A stimulus is a stimulus, not
//! a definition; a source uses one or follows one, it does not adopt it; the
//! line a source writes is its netlist line, not a card or a specification;
//! a type is a type, not a family or a kind. The words below were the old
//! ones, and a sentence that brings one back reads as a second product.

use std::path::{Path, PathBuf};

use crate::source_guard::{ships, test_only_roots, without_test_items};
use crate::workbench::commands::vocabulary::command_registry;
use rspice_app_workbench::workbench::localization::MessageId;

/// Words no stimulus string may say, each as one lower-case word.
const RETIRED_WORDS: &[&str] = &[
    "definition",
    "definitions",
    "adopt",
    "adopts",
    "adopted",
    "adopting",
    "adopter",
    "adopters",
    "re-adopt",
    "re-place",
    "provenance",
    "receipt",
    "receipts",
    "revision",
    "revisions",
    "behind",
    "modified",
    "card",
    "cards",
    "specification",
    "specifications",
    "realization",
    "realizations",
    "realisation",
    "realisations",
    "family",
    "families",
    "kind",
    "kinds",
    "proof",
    "program",
    "advisory",
    "advisories",
    "retained",
];

/// Phrases no stimulus string may say.
const RETIRED_PHRASES: &[&str] = &["identity band", "engine evaluator", "engine-evaluated"];

/// The retired words and phrases `text` says, in the order of the lists.
fn retired_in(text: &str) -> Vec<&'static str> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|character: char| !(character.is_alphanumeric() || character == '-'))
        .map(|word| word.trim_matches('-'))
        .collect();
    RETIRED_WORDS
        .iter()
        .copied()
        .filter(|retired| words.contains(retired))
        .chain(
            RETIRED_PHRASES
                .iter()
                .copied()
                .filter(|phrase| lower.contains(phrase)),
        )
        .collect()
}

/// `template` with its `{name}` placeholders taken out: a placeholder is
/// the name of what fills it, never text the reader sees.
fn without_placeholders(template: &str) -> String {
    let mut text = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        text.push_str(&rest[..open]);
        match rest[open..].find('}') {
            Some(close) => rest = &rest[open + close + 1..],
            None => {
                rest = &rest[open..];
                break;
            }
        }
    }
    text.push_str(rest);
    text
}

/// Whether a literal is a key rather than text: an id, a field name, a
/// format argument's name or a code, written with no space and in one case.
fn is_key(literal: &str) -> bool {
    !literal.contains(char::is_whitespace)
        && (literal
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-:/#".contains(c))
            || literal
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "_-".contains(c)))
}

/// The string literals of Rust `source`, each with the line it starts on:
/// what a comment says is for the reader of the code, not of the product.
fn string_literals(source: &str) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    let mut literals = Vec::new();
    let mut line = 1;
    let mut index = 0;
    let identifier =
        |at: usize| at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                line += 1;
                index += 1;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let mut depth = 0;
                while index < bytes.len() {
                    if bytes[index..].starts_with(b"/*") {
                        depth += 1;
                        index += 2;
                    } else if bytes[index..].starts_with(b"*/") {
                        depth -= 1;
                        index += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        line += usize::from(bytes[index] == b'\n');
                        index += 1;
                    }
                }
            }
            b'r' if !identifier(index) && matches!(bytes.get(index + 1), Some(b'"' | b'#')) => {
                let hashes = bytes[index + 1..]
                    .iter()
                    .take_while(|byte| **byte == b'#')
                    .count();
                let open = index + 1 + hashes;
                if bytes.get(open) != Some(&b'"') {
                    index += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let end = source[open + 1..]
                    .find(&close)
                    .map_or(bytes.len(), |end| open + 1 + end);
                let text = &source[open + 1..end];
                literals.push((line, text.to_owned()));
                line += text.matches('\n').count();
                index = end + close.len();
            }
            b'\'' => {
                // A character literal, or a lifetime, which has no closing
                // quote after its one character.
                if bytes.get(index + 1) == Some(&b'\\') {
                    index += 3 + source
                        .get(index + 3..)
                        .and_then(|rest| rest.find('\''))
                        .map_or(0, |end| end + 1);
                } else {
                    let next = source[index + 1..].chars().next().map_or(1, char::len_utf8);
                    index += if bytes.get(index + 1 + next) == Some(&b'\'') {
                        next + 2
                    } else {
                        1
                    };
                }
            }
            b'"' => {
                let mut text = String::new();
                let start = line;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    if bytes[index] == b'\\' {
                        index += 1;
                        match bytes.get(index) {
                            // A continued line drops the break and the
                            // indentation after it, as the compiler does.
                            Some(b'\n' | b'\r') => {
                                while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                                    line += usize::from(bytes[index] == b'\n');
                                    index += 1;
                                }
                            }
                            Some(b'u') => {
                                let end =
                                    source[index..].find('}').map_or(index, |end| index + end);
                                text.push(
                                    u32::from_str_radix(&source[index + 2..end], 16)
                                        .ok()
                                        .and_then(char::from_u32)
                                        .unwrap_or(' '),
                                );
                                index = end + 1;
                            }
                            Some(b'n' | b't' | b'r') => {
                                text.push(' ');
                                index += 1;
                            }
                            Some(_) => {
                                let character =
                                    source[index..].chars().next().expect("a character");
                                text.push(character);
                                index += character.len_utf8();
                            }
                            None => {}
                        }
                        continue;
                    }
                    line += usize::from(bytes[index] == b'\n');
                    let character = source[index..].chars().next().expect("a character");
                    text.push(character);
                    index += character.len_utf8();
                }
                literals.push((start, text));
                index += 1;
            }
            _ => index += 1,
        }
    }
    literals
}

/// Every `.rs` file under `directory`, build output left out.
fn rust_sources(directory: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// The shipped sources of the stimulus surfaces: every file a crate of the
/// workspace names after stimuli or the Stimuli page, test files and
/// test-only modules left out.
fn stimulus_sources() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("this crate sits in the workspace's crates/ directory");
    let mut every = Vec::new();
    for entry in std::fs::read_dir(crates).expect("the crates directory") {
        let root = entry.expect("directory entry").path().join("src");
        if root.is_dir() {
            rust_sources(&root, &mut every);
        }
    }
    let test_only: Vec<PathBuf> = every
        .iter()
        .flat_map(|path| {
            let source = std::fs::read_to_string(path).unwrap_or_default();
            test_only_roots(path, &source)
        })
        .collect();
    let mut sources: Vec<PathBuf> = every
        .into_iter()
        .filter(|path| {
            let relative = path.strip_prefix(crates).unwrap_or(path);
            let named = relative.to_string_lossy().to_lowercase();
            (named.contains("stimul") || named.contains("excitation"))
                && !named.contains("feature_tests")
                && ships(path, &test_only)
        })
        .collect();
    sources.sort();
    // A floor, not a tally: the library's list, its editor, the link and
    // exchange dialogs, the Stimuli page and the model each have files of
    // their own, and a walk that finds a handful has lost its roots.
    assert!(
        sources.len() >= 30,
        "the scan found only {} stimulus sources under {}",
        sources.len(),
        crates.display()
    );
    sources
}

/// No stimulus string says a word the vocabulary retired: not the message
/// catalogue's stimulus block, not a command listed under Stimulus, not a
/// literal any stimulus surface ships.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn no_stimulus_string_says_a_retired_word() {
    let mut found = Vec::new();

    for id in MessageId::ALL {
        let name = format!("{id:?}");
        if !name.starts_with("Stimulus") {
            continue;
        }
        let words = retired_in(&without_placeholders(id.template()));
        if !words.is_empty() {
            found.push(format!(
                "catalogue {name}: {words:?} in {:?}",
                id.template()
            ));
        }
    }

    for spec in command_registry().ordered() {
        if spec.group == "Stimulus" {
            let words = retired_in(spec.label);
            if !words.is_empty() {
                found.push(format!(
                    "command {:?}: {words:?} in {:?}",
                    spec.key, spec.label
                ));
            }
        }
    }

    for path in stimulus_sources() {
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        for (line, literal) in string_literals(&without_test_items(&source)) {
            if is_key(&literal) {
                continue;
            }
            let words = retired_in(&without_placeholders(&literal));
            if !words.is_empty() {
                found.push(format!(
                    "{}:{line}: {words:?} in {literal:?}",
                    path.display()
                ));
            }
        }
    }

    assert!(
        found.is_empty(),
        "{} stimulus strings say a retired word:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// The scan reads what it claims to: a literal across a continued line, a
/// raw string, a comment that is not one, and a key that is not text.
#[test]
fn the_scan_reads_literals_and_skips_comments_and_keys() {
    let source = "// a definition in a comment\nlet a = \"one \\\n    definition\";\nlet b = r#\"a \"card\"\"#;\nlet c = 'x';\nlet d = \"workbench.stimulus.proof\";\n";
    let literals = string_literals(source);
    assert_eq!(
        literals,
        vec![
            (2, "one definition".to_owned()),
            (4, "a \"card\"".to_owned()),
            (6, "workbench.stimulus.proof".to_owned()),
        ]
    );
    assert_eq!(retired_in(&literals[0].1), ["definition"]);
    assert_eq!(retired_in(&literals[1].1), ["card"]);
    assert!(is_key(&literals[2].1));
    assert_eq!(
        without_placeholders("Shape of {family} · {count}"),
        "Shape of  · "
    );
}
