//! What the files of a project from the cloud are called on this computer.

use std::collections::HashSet;

/// The longest name that a project gets here, in bytes. It leaves room for a
/// number and for the endings of the files beside the project.
const LONGEST: usize = 180;

/// A name for a file or a folder, made from the name of a project. It is one
/// that every system can have, so that the project can move on to another.
pub(crate) fn file_name(name: &str) -> String {
    let name = allowed(name);
    let mut end = LONGEST.min(name.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let name = name[..end].trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return "Project".to_owned();
    }
    name.to_owned()
}

/// The names that the linked files of a project get here, and which of them
/// are others than in the project. Two of them never are the same file, also
/// where a system does not tell large and small letters apart.
pub(crate) fn linked<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let windows = cfg!(windows);
    let one_case = cfg!(any(windows, target_os = "macos"));
    linked_on(names, windows, one_case)
}

fn linked_on<'a>(
    names: impl IntoIterator<Item = &'a str>,
    windows: bool,
    one_case: bool,
) -> Vec<String> {
    let mut taken = HashSet::new();
    (names.into_iter())
        .map(|name| {
            let mut name = name.to_owned();
            if windows {
                let parts: Vec<String> = name.split('/').map(allowed).collect();
                name = parts.join("/");
            }
            let first = name.clone();
            let mut number = 2;
            while !taken.insert(if one_case {
                name.to_lowercase()
            } else {
                name.clone()
            }) {
                name = numbered(&first, number);
                number += 1;
            }
            name
        })
        .collect()
}

/// `name` with a number before its ending: `models/nmos 2.lib`.
pub(crate) fn numbered(name: &str, number: u32) -> String {
    before_ending(name, &format!(" {number}"))
}

/// `name` with `words` before its ending.
pub(crate) fn before_ending(name: &str, words: &str) -> String {
    let file = name.rfind('/').map_or(0, |slash| slash + 1);
    match name[file..].rfind('.') {
        Some(dot) if dot > 0 => {
            let dot = file + dot;
            format!("{}{words}{}", &name[..dot], &name[dot..])
        }
        _ => format!("{name}{words}"),
    }
}

/// `name` without what Windows does not allow in the name of a file.
fn allowed(name: &str) -> String {
    let name: String = (name.chars())
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            character if character.is_control() => '-',
            character => character,
        })
        .collect();
    let name = name.trim().trim_end_matches(['.', ' ']);
    // Windows keeps these names for its devices, whatever comes after a dot.
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_uppercase();
    let numbered = |device: &str| {
        (upper.strip_prefix(device)).is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    };
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
    {
        return format!("{stem}-{}", &name[stem.len()..]);
    }
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_can_have_the_names() {
        for (project, file) in [
            ("12 V to 3.3 V: buck", "12 V to 3.3 V- buck"),
            ("a/b\\c?", "a-b-c-"),
            ("con", "con-"),
            ("LPT1.old", "LPT1-.old"),
            ("Console", "Console"),
            (" ends in dots. . ", "ends in dots"),
            ("...", "Project"),
        ] {
            assert_eq!(file_name(project), file);
        }
        assert!(file_name(&"Ω".repeat(300)).len() <= LONGEST);
    }

    /// Two files of a project from Linux would be one on Windows, and the
    /// second would write over the first.
    #[test]
    fn no_linked_file_writes_over_another() {
        let names = [
            "models/nmos.lib",
            "models/NMOS.lib",
            "aux",
            "a?b/x",
            "a-b/x",
        ];
        assert_eq!(
            linked_on(names, true, true),
            [
                "models/nmos.lib",
                "models/NMOS 2.lib",
                "aux-",
                "a-b/x",
                "a-b/x 2"
            ]
        );
        assert_eq!(linked_on(names, false, false), names);
    }
}
