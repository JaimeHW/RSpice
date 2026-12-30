//! Writing a deck's bundle: a stored ZIP of the deck, the files it reads,
//! and a manifest that digests every member.
//!
//! The members are laid out so the unpacked folder runs anywhere: each file
//! the deck includes and each data file it reads is put in the archive, and
//! every card that names one is rewritten, in the archived copy only, to the
//! path it has there.
//! Member names are validated against traversal here rather than at read
//! time, because a bundle this code writes is one another installation will
//! trust.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rspice_design::netlist_document::{deck_includes, parse_include_directives};

#[derive(Debug)]
struct BundleEntry {
    name: String,
    bytes: Vec<u8>,
}

/// A file a bundle carries, at its path in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledFile {
    /// Relative to the archive's root, with `/` separators.
    pub path: String,
    pub bytes: Vec<u8>,
}

/// One include a deck reads, as its run resolved it: the directive on
/// `line` of `owner` names the file at `path`, which holds `text`.
#[derive(Debug, Clone, Copy)]
pub struct IncludedFile<'a> {
    pub owner: &'a Path,
    pub line: usize,
    pub path: &'a Path,
    pub text: &'a str,
}

/// One data file a deck reads: its cards, or those of the files it includes,
/// name it `named`, and it is the file at `path`, which holds `bytes`.
#[derive(Debug, Clone)]
pub struct DataFile<'a> {
    pub named: &'a str,
    pub path: &'a Path,
    pub bytes: Vec<u8>,
}

/// The name a bundle's source map is written under.
pub const BUNDLE_SOURCE_MAP: &str = "source-map.json";

/// The bundle of `deck`, at `deck_path` in the archive: each of `files` at
/// its own path, `source_map` as [`BUNDLE_SOURCE_MAP`] when there is one,
/// and `manifest.json`, which names the deck and lists every member with
/// its digest.
pub fn build_deck_bundle(
    deck_path: &str,
    deck: &str,
    files: &[BundledFile],
    source_map: Option<&serde_json::Value>,
) -> Result<Vec<u8>, String> {
    let mut members = Vec::with_capacity(files.len() + 2);
    members.push((deck_path.to_owned(), deck.as_bytes().to_vec()));
    members.extend(
        files
            .iter()
            .map(|file| (file.path.clone(), file.bytes.clone())),
    );
    if let Some(source_map) = source_map {
        members.push((
            BUNDLE_SOURCE_MAP.to_owned(),
            serde_json::to_vec_pretty(source_map).map_err(|error| error.to_string())?,
        ));
    }
    let listed = members
        .iter()
        .map(|(path, bytes)| {
            serde_json::json!({
                "path": path,
                "content_digest": rspice_design::library::folder::digest_file_bytes(bytes).to_string(),
            })
        })
        .collect::<Vec<_>>();
    let manifest = serde_json::json!({
        "schema": "rspice-deck-bundle/v1",
        "deck": deck_path,
        "members": listed,
    });
    members.push((
        "manifest.json".to_owned(),
        serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?,
    ));
    build_store_zip(
        members
            .into_iter()
            .map(|(name, bytes)| BundleEntry { name, bytes })
            .collect(),
    )
}

/// The deck as archived and the files it reads, each with the file it is.
pub type ArchivedDeck<'a> = (String, Vec<(&'a Path, BundledFile)>);

/// `deck` and the files it reads, laid out for a bundle whose deck is at
/// `deck_path`: a file inside `deck_folder` at its path relative to the
/// deck, any other beside the deck by its file name, and every
/// directive that names an include, in the deck or in another include,
/// rewritten to the path it has in the archive, relative to the file that
/// names it. A directive of the deck that already names one of `beside`, the
/// files written beside the deck, is left as it is, and so is what that file
/// includes. A card that names one of `data` names it by its path from the
/// deck, whichever file the card is in, as a run reads it from there.
pub fn bundled_files<'a>(
    deck: &str,
    deck_folder: Option<&Path>,
    deck_path: &str,
    beside: &[BundledFile],
    includes: &[IncludedFile<'a>],
    data: Vec<DataFile<'a>>,
) -> Result<ArchivedDeck<'a>, String> {
    let included = includes
        .iter()
        .map(|include| include.path)
        .collect::<HashSet<_>>();
    // What the deck's own directives name, by line.
    let deck_locators = named_by_line(Path::new(deck_path), deck, true);
    let beside_paths = beside
        .iter()
        .map(|file| file.path.as_str())
        .collect::<HashSet<_>>();
    // The names in use, in one letter case: Windows and macOS unpack two
    // names that differ only in case as one file.
    let mut taken = beside
        .iter()
        .map(|file| file.path.as_str())
        .chain([deck_path, "manifest.json", BUNDLE_SOURCE_MAP])
        .map(str::to_lowercase)
        .collect::<HashSet<_>>();
    // Each file the bundle carries once, at the path it has there: the
    // deck's own includes first, then what each carried file includes. One
    // the deck already carries beside it stays there with what it includes.
    let mut placed: HashMap<&Path, String> = HashMap::new();
    let mut order = Vec::new();
    let mut pending = includes.iter().collect::<Vec<_>>();
    loop {
        let before = order.len();
        pending.retain(|include| {
            let from_deck = !included.contains(include.owner);
            if placed.contains_key(include.path)
                || (from_deck
                    && deck_locators
                        .get(&include.line)
                        .is_some_and(|locator| beside_paths.contains(locator.as_str())))
            {
                return false;
            }
            if !from_deck && !placed.contains_key(include.owner) {
                return true;
            }
            let archived = deck_folder
                .and_then(|folder| include.path.strip_prefix(folder).ok())
                .and_then(portable_relative)
                .filter(|relative| !taken.contains(&relative.to_lowercase()))
                .unwrap_or_else(|| unique_member(deck_path, include.path, &taken));
            taken.insert(archived.to_lowercase());
            placed.insert(include.path, archived);
            order.push(**include);
            false
        });
        if order.len() == before {
            break;
        }
    }
    // What each file's directives come to name: by line, the archive path
    // of the include, relative to the folder of the file that names it.
    let mut rewrites: HashMap<Option<&Path>, BTreeMap<usize, String>> = HashMap::new();
    for include in includes {
        let Some(target) = placed.get(include.path) else {
            continue;
        };
        let (owner, from) = if included.contains(include.owner) {
            match placed.get(include.owner) {
                Some(archived) => (Some(include.owner), archived.as_str()),
                None => continue,
            }
        } else {
            (None, deck_path)
        };
        rewrites
            .entry(owner)
            .or_default()
            .insert(include.line, relative_member(from, target));
    }
    let mut files = Vec::with_capacity(order.len() + data.len());
    let mut renamed = Vec::new();
    let mut data_placed: HashMap<&Path, String> = HashMap::new();
    for file in data {
        let archived = match data_placed.get(file.path) {
            Some(archived) => archived.clone(),
            None => {
                let named = Path::new(file.named);
                let archived = portable_relative(named)
                    .or_else(|| {
                        deck_folder
                            .and_then(|folder| file.path.strip_prefix(folder).ok())
                            .and_then(portable_relative)
                    })
                    .filter(|relative| !taken.contains(&relative.to_lowercase()))
                    .unwrap_or_else(|| unique_member(deck_path, file.path, &taken));
                taken.insert(archived.to_lowercase());
                data_placed.insert(file.path, archived.clone());
                let bytes = file.bytes;
                let path = archived.clone();
                files.push((file.path, BundledFile { path, bytes }));
                archived
            }
        };
        let archived = relative_member(deck_path, &archived);
        if archived != file.named {
            renamed.push(RenamedData {
                from: file.named,
                to: archived,
                found: false,
            });
        }
    }
    let none = BTreeMap::new();
    let deck = rewrite_directives(
        deck,
        rewrites.get(&None).unwrap_or(&none),
        &deck_locators,
        deck_path,
    )?;
    let deck = rename_data(deck, &mut renamed);
    for include in &order {
        let archived = &placed[include.path];
        let text = match rewrites.get(&Some(include.path)) {
            Some(rewrites) => rewrite_directives(
                include.text,
                rewrites,
                &named_by_line(include.path, include.text, false),
                archived,
            )?,
            None => include.text.to_owned(),
        };
        files.push((
            include.path,
            BundledFile {
                path: archived.clone(),
                bytes: rename_data(text, &mut renamed).into_bytes(),
            },
        ));
    }
    if let Some(lost) = renamed.iter().find(|renamed| !renamed.found) {
        return Err(format!(
            "The deck reads the data file {}, but no line names it by that path, so a copy \
             of the deck cannot be made to read a copy of the file.",
            lost.from
        ));
    }
    files.sort_by(|(_, left), (_, right)| left.path.cmp(&right.path));
    Ok((deck, files))
}

/// `source` with every file an include, a library or a Verilog-A line names
/// named without its folder.
#[must_use]
pub fn includes_by_file_name(source: &str) -> String {
    let mut named = named_by_line(Path::new(""), source, false);
    // A Verilog-A line is no include of the engine's.
    for directive in parse_include_directives(source) {
        named
            .entry(directive.line())
            .or_insert_with(|| directive.locator().to_owned());
    }
    let rewrites = source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let named = named.get(&(index + 1))?;
            let (_, name) = named.rsplit_once(['/', '\\'])?;
            (!name.is_empty() && locator_span(line, named).is_some())
                .then(|| (index + 1, name.to_owned()))
        })
        .collect::<BTreeMap<_, _>>();
    rewrite_directives(source, &rewrites, &named, "").unwrap_or_else(|_| source.to_owned())
}

/// The file each include or library line of the file at `path` names, as the
/// engine reads the line.
fn named_by_line(path: &Path, text: &str, root: bool) -> HashMap<usize, String> {
    deck_includes(path, text, root)
        .into_iter()
        .map(|(named, line)| (line, named))
        .collect()
}

/// A data file's path as the deck names it, and as the archived copy does.
struct RenamedData<'a> {
    from: &'a str,
    to: String,
    /// Whether any line names it.
    found: bool,
}

/// `text` with each path of `renamed` that stands on its own in a line that
/// is no comment, quoted or not, replaced by its new one.
fn rename_data(text: String, renamed: &mut [RenamedData<'_>]) -> String {
    let named = renamed.iter().any(|renamed| text.contains(renamed.from));
    if !named {
        return text;
    }
    let mut output = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('*') {
            output.push_str(line);
            continue;
        }
        let mut from = 0;
        while from < line.len() {
            let next = renamed
                .iter_mut()
                .filter_map(|renamed| Some((whole_path(line, renamed.from, from)?, renamed)))
                .min_by_key(|(at, renamed)| (*at, std::cmp::Reverse(renamed.from.len())));
            let Some((at, renamed)) = next else {
                break;
            };
            output.push_str(&line[from..at]);
            output.push_str(&renamed.to);
            renamed.found = true;
            from = at + renamed.from.len();
        }
        output.push_str(&line[from..]);
    }
    output
}

/// Where `path` stands on its own in `line` from `from` on: between quotes,
/// blanks and the marks a card sets a value apart with, not as part of a
/// longer path.
fn whole_path(line: &str, path: &str, from: usize) -> Option<usize> {
    let apart = |mark: char| mark.is_whitespace() || "\"'=,;(){}[]".contains(mark);
    line[from..]
        .match_indices(path)
        .map(|(at, _)| from + at)
        .find(|at| {
            line[..*at].chars().next_back().is_none_or(apart)
                && line[at + path.len()..].chars().next().is_none_or(apart)
        })
}

/// `relative` as an archive path, `/` between its parts, when every part is
/// a plain name.
fn portable_relative(relative: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return None;
        };
        let part = part.to_str()?;
        if part.is_empty() || part.contains(['/', '\\', ':']) || part.chars().any(char::is_control)
        {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// A member beside the deck at `deck_path` named after the file at `path`,
/// unlike every name `taken`, which holds them in lower case.
fn unique_member(deck_path: &str, path: &Path, taken: &HashSet<String>) -> String {
    let folder = deck_path
        .rsplit_once('/')
        .map(|(folder, _)| format!("{folder}/"));
    let folder = folder.as_deref().unwrap_or("");
    let name = safe_bundle_file_name(&path.to_string_lossy(), taken.len());
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name.as_str(), None),
    };
    (1..)
        .map(|copy| {
            let stem = if copy == 1 {
                stem.to_owned()
            } else {
                format!("{stem}-{copy}")
            };
            match extension {
                Some(extension) => format!("{folder}{stem}.{extension}"),
                None => format!("{folder}{stem}"),
            }
        })
        .find(|member| !taken.contains(&member.to_lowercase()))
        .unwrap_or_default()
}

/// The path from the archive folder of the member `from` to the member
/// `target`.
fn relative_member(from: &str, target: &str) -> String {
    let folder = from.rsplit_once('/').map_or("", |(folder, _)| folder);
    let folder = folder
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let target = target.split('/').collect::<Vec<_>>();
    let shared = folder
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts = vec![".."; folder.len() - shared];
    parts.extend(&target[shared..]);
    parts.join("/")
}

/// Where `line` holds `named`, the path its directive names: the first thing
/// after the directive's word.
fn locator_span(line: &str, named: &str) -> Option<std::ops::Range<usize>> {
    let indent = line.len() - line.trim_start().len();
    let word = indent + line[indent..].find(char::is_whitespace)?;
    let start = word + line[word..].find(named)?;
    Some(start..start + named.len())
}

/// `source` with the path the directive on each line of `rewrites` names, as
/// `named` holds them by line, replaced by the line's new path; quoted when
/// the old path was not and the new one needs it.
fn rewrite_directives(
    source: &str,
    rewrites: &BTreeMap<usize, String>,
    named: &HashMap<usize, String>,
    name: &str,
) -> Result<String, String> {
    if rewrites.is_empty() {
        return Ok(source.to_owned());
    }
    let mut output = String::with_capacity(source.len());
    let mut lines = 0;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        lines = index + 1;
        let Some(path) = rewrites.get(&(index + 1)) else {
            output.push_str(line);
            continue;
        };
        let span = named
            .get(&(index + 1))
            .and_then(|named| locator_span(line, named))
            .ok_or_else(|| format!("line {} of {name} names no include", index + 1))?;
        let quoted = line[..span.start].ends_with(['"', '\'']);
        output.push_str(&line[..span.start]);
        if quoted || !path.contains(char::is_whitespace) {
            output.push_str(path);
        } else {
            output.push('"');
            output.push_str(path);
            output.push('"');
        }
        output.push_str(&line[span.end..]);
    }
    if let Some(last) = rewrites.keys().next_back()
        && *last > lines
    {
        return Err(format!("line {last} of {name} names no include"));
    }
    Ok(output)
}

/// The file name of `display_name` as a member's name: its letters and
/// digits in any script kept, and every other character but `.`, `_` and
/// `-` written `_`, so no separator, control character or character Windows
/// refuses in a name reaches the archive. The writer marks every name as
/// UTF-8, so a name such as `résistance.lib` unpacks as it was.
fn safe_bundle_file_name(display_name: &str, index: usize) -> String {
    // Treat both separator families as separators on every target, including
    // wasm, so an archive created in a browser cannot encode a Windows path.
    let candidate = display_name.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe = candidate
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .take(120)
        .collect::<String>();
    if safe.is_empty() || matches!(safe.as_str(), "." | "..") {
        format!("dependency-{index}.inc")
    } else {
        safe
    }
}

fn validate_bundle_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("bundle entry name is empty".to_owned());
    }
    if name.starts_with('/')
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(char::is_control)
        || name
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(format!("unsafe bundle entry name '{name}'"));
    }
    Ok(())
}

/// The bundle's members, in name order, as one deterministic stored ZIP.
///
/// The record layout is `rspice_formats::zip`'s; what a bundle adds is the
/// ordering and the refusal of an unsafe or repeated member name.
fn build_store_zip(mut entries: Vec<BundleEntry>) -> Result<Vec<u8>, String> {
    use rspice_formats::zip::{StoredZipError, deterministic_stored_zip};

    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let mut names = std::collections::HashSet::with_capacity(entries.len());
    for entry in &entries {
        validate_bundle_entry_name(&entry.name)?;
        if !names.insert(entry.name.to_lowercase()) {
            return Err(format!("duplicate bundle entry name '{}'", entry.name));
        }
    }
    let members = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.bytes.as_slice()))
        .collect::<Vec<_>>();
    let output = deterministic_stored_zip(&members).map_err(|error| match error {
        StoredZipError::EntryCount { .. } => "too many bundle entries",
        StoredZipError::EntryNameLength { .. } => "bundle entry name is too long",
        StoredZipError::EntryLength { .. } => "bundle entry exceeds 4 GiB",
        StoredZipError::ArchiveLength { .. } => "bundle exceeds classic ZIP limits",
    })?;
    // The central directory has to end inside ZIP32 as well as start there.
    const END_RECORD_BYTES: usize = 22;
    u32::try_from(output.len() - END_RECORD_BYTES)
        .map_err(|_| "bundle exceeds classic ZIP limits")?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use rspice_formats::zip::crc32;

    use super::*;

    // These assert on the archive the writer actually built.

    fn stored_zip_entries(zip: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn u16_at(bytes: &[u8], offset: usize) -> u16 {
            u16::from_le_bytes(bytes[offset..offset + 2].try_into().expect("u16 field"))
        }
        fn u32_at(bytes: &[u8], offset: usize) -> u32 {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32 field"))
        }

        let mut entries = std::collections::BTreeMap::new();
        let mut offset = 0;
        while zip.get(offset..offset + 4) == Some(&0x0403_4b50_u32.to_le_bytes()) {
            assert_eq!(u16_at(zip, offset + 8), 0, "stored compression method");
            assert_eq!(u16_at(zip, offset + 12), 0x0021, "valid 1980-01-01 date");
            let crc = u32_at(zip, offset + 14);
            let compressed_size = u32_at(zip, offset + 18) as usize;
            assert_eq!(compressed_size, u32_at(zip, offset + 22) as usize);
            let name_length = u16_at(zip, offset + 26) as usize;
            let extra_length = u16_at(zip, offset + 28) as usize;
            let name_start = offset + 30;
            let content_start = name_start + name_length + extra_length;
            let content_end = content_start + compressed_size;
            let name = std::str::from_utf8(&zip[name_start..name_start + name_length])
                .expect("UTF-8 entry name")
                .to_owned();
            let contents = zip[content_start..content_end].to_vec();
            assert_eq!(crc, crc32(&contents));
            assert!(entries.insert(name, contents).is_none());
            offset = content_end;
        }
        assert_eq!(
            zip.get(offset..offset + 4),
            Some(0x0201_4b50_u32.to_le_bytes().as_slice())
        );
        entries
    }

    #[test]
    fn store_zip_uses_standard_crc_and_exact_entry_count() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let zip = build_store_zip(vec![
            BundleEntry {
                name: "a.txt".to_owned(),
                bytes: b"alpha".to_vec(),
            },
            BundleEntry {
                name: "b.txt".to_owned(),
                bytes: b"beta".to_vec(),
            },
        ])
        .expect("valid store zip");
        assert!(zip.starts_with(&0x0403_4b50_u32.to_le_bytes()));
        assert_eq!(
            &zip[zip.len() - 22..zip.len() - 18],
            &0x0605_4b50_u32.to_le_bytes()
        );
        assert_eq!(
            u16::from_le_bytes([zip[zip.len() - 12], zip[zip.len() - 11]]),
            2
        );
        let entries = stored_zip_entries(&zip);
        assert_eq!(
            entries.get("a.txt").map(Vec::as_slice),
            Some(b"alpha".as_slice())
        );
        assert_eq!(
            entries.get("b.txt").map(Vec::as_slice),
            Some(b"beta".as_slice())
        );
    }

    #[test]
    fn store_zip_is_order_deterministic_and_rejects_unsafe_or_duplicate_paths() {
        let first = build_store_zip(vec![
            BundleEntry {
                name: "z.txt".to_owned(),
                bytes: b"z".to_vec(),
            },
            BundleEntry {
                name: "dir/a.txt".to_owned(),
                bytes: b"a".to_vec(),
            },
        ])
        .expect("archive");
        let reversed = build_store_zip(vec![
            BundleEntry {
                name: "dir/a.txt".to_owned(),
                bytes: b"a".to_vec(),
            },
            BundleEntry {
                name: "z.txt".to_owned(),
                bytes: b"z".to_vec(),
            },
        ])
        .expect("archive");
        assert_eq!(first, reversed);

        for unsafe_name in [
            "../escape",
            "/absolute",
            "C:/absolute",
            "a\\b",
            "a//b",
            "a/./b",
        ] {
            let error = build_store_zip(vec![BundleEntry {
                name: unsafe_name.to_owned(),
                bytes: Vec::new(),
            }])
            .expect_err("unsafe archive path");
            assert!(error.contains("unsafe bundle entry"), "{error}");
        }
        let error = build_store_zip(vec![
            BundleEntry {
                name: "same".to_owned(),
                bytes: vec![1],
            },
            BundleEntry {
                name: "same".to_owned(),
                bytes: vec![2],
            },
        ])
        .expect_err("duplicate path");
        assert!(error.contains("duplicate bundle entry"));
    }

    /// The manifest names the deck and lists every member with the digest
    /// of what the archive holds for it.
    #[test]
    fn a_bundle_lists_every_member_with_its_digest() {
        let zip = build_deck_bundle(
            "amp.spice",
            "title\n.end\n",
            &[BundledFile {
                path: "amp_includes/models.lib".to_owned(),
                bytes: b".model n nmos\n".to_vec(),
            }],
            Some(&serde_json::json!({ "entries": [] })),
        )
        .expect("bundle");
        let entries = stored_zip_entries(&zip);
        assert_eq!(
            entries.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "amp.spice",
                "amp_includes/models.lib",
                "manifest.json",
                BUNDLE_SOURCE_MAP
            ]
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&entries["manifest.json"]).expect("manifest");
        assert_eq!(manifest["deck"], "amp.spice");
        let members = manifest["members"].as_array().expect("members");
        assert_eq!(members.len(), 3);
        for member in members {
            let path = member["path"].as_str().expect("path");
            let text = std::str::from_utf8(&entries[path]).expect("text");
            assert_eq!(
                member["content_digest"],
                crate::state::content_digest(text).to_string()
            );
        }
    }

    /// An include inside the deck's folder keeps its path; one outside it
    /// goes beside the deck by its file name, two of one name apart; every
    /// directive that names one names it where it now is, relative to the
    /// file that names it; and a Verilog-A source already beside the deck is
    /// left where it is.
    #[test]
    fn includes_inside_the_folder_keep_their_place_and_the_rest_go_beside_the_deck() {
        let deck = "title\n.include \"models/nmos.mod\"\n.lib \"/pdk/a/corners.lib\" tt\n\
                    .include /other/corners.lib\n.veriloga \"amp_veriloga/dev/dev.va\"\n.end\n";
        let corners = ".lib tt\n.include \"inner.inc\"\n.endl\n";
        let nmos = ".model n nmos\n.include /pdk/a/inner.inc\n";
        let owner = Path::new("/work/amp/amp.sp");
        let includes = [
            IncludedFile {
                owner,
                line: 2,
                path: Path::new("/work/amp/models/nmos.mod"),
                text: nmos,
            },
            IncludedFile {
                owner: Path::new("/work/amp/models/nmos.mod"),
                line: 2,
                path: Path::new("/pdk/a/inner.inc"),
                text: "* inner\n",
            },
            IncludedFile {
                owner,
                line: 3,
                path: Path::new("/pdk/a/corners.lib"),
                text: corners,
            },
            IncludedFile {
                owner: Path::new("/pdk/a/corners.lib"),
                line: 2,
                path: Path::new("/pdk/a/inner.inc"),
                text: "* inner\n",
            },
            IncludedFile {
                owner,
                line: 4,
                path: Path::new("/other/corners.lib"),
                text: "* other\n",
            },
            IncludedFile {
                owner,
                line: 5,
                path: Path::new("/sealed/dev.va"),
                text: "module dev; endmodule\n",
            },
        ];
        let beside = [BundledFile {
            path: "amp_veriloga/dev/dev.va".to_owned(),
            bytes: b"module dev; endmodule\n".to_vec(),
        }];
        let (archived, files) = bundled_files(
            deck,
            Some(Path::new("/work/amp")),
            "amp.sp",
            &beside,
            &includes,
            Vec::new(),
        )
        .expect("laid out");
        assert_eq!(
            archived,
            "title\n.include \"models/nmos.mod\"\n.lib \"corners.lib\" tt\n\
             .include corners-2.lib\n.veriloga \"amp_veriloga/dev/dev.va\"\n.end\n"
        );
        let file = |path: &str, text: &str| BundledFile {
            path: path.to_owned(),
            bytes: text.as_bytes().to_vec(),
        };
        assert_eq!(
            files.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
            [
                "/other/corners.lib",
                "/pdk/a/corners.lib",
                "/pdk/a/inner.inc",
                "/work/amp/models/nmos.mod",
            ]
            .map(Path::new)
        );
        let files: Vec<_> = files.into_iter().map(|(_, file)| file).collect();
        assert_eq!(
            files,
            [
                file("corners-2.lib", "* other\n"),
                file("corners.lib", corners),
                file("inner.inc", "* inner\n"),
                file("models/nmos.mod", ".model n nmos\n.include ../inner.inc\n"),
            ]
        );
    }

    #[test]
    fn a_published_deck_names_its_includes_without_their_folders() {
        assert_eq!(
            includes_by_file_name(
                "C:\\title\n.lib '/pdk/my kit/n.lib' tt ; /pdk\n.include b.inc\n\
                 .incl /pdk/load.inc\n.lib D:\\kit\\opamps.lib\n.lib ff\n\
                 .veriloga \"amp_veriloga/dev/dev.va\" dev\nR1 a b 1k"
            ),
            "C:\\title\n.lib 'n.lib' tt ; /pdk\n.include b.inc\n\
             .incl load.inc\n.lib opamps.lib\n.lib ff\n\
             .veriloga \"dev.va\" dev\nR1 a b 1k"
        );
    }

    /// Every line the engine reads a file from names it where it now is, with
    /// the quotes and the comment it had: `.incl`, LTspice's library line of
    /// one name and Spectre's include among them. Two files whose names differ
    /// only in letter case are kept apart.
    #[test]
    fn every_line_that_names_a_file_is_rewritten_and_names_differ_beyond_case() {
        let deck = "title\n.lib /pdk/a/Opamps.lib\n  .INCL '/pdk/b/opamps.lib' ; mine\n\
                    .include /pdk/c.scs\n.end\n";
        let spectre = "simulator lang=spectre\ninclude \"/pdk/d.scs\" section=tt\n";
        let owner = Path::new("/work/amp.cir");
        let include = |owner, line, path, text| IncludedFile {
            owner,
            line,
            path: Path::new(path),
            text,
        };
        let includes = [
            include(owner, 2, "/pdk/a/Opamps.lib", "* upper\n"),
            include(owner, 3, "/pdk/b/opamps.lib", "* lower\n"),
            include(owner, 4, "/pdk/c.scs", spectre),
            include(Path::new("/pdk/c.scs"), 2, "/pdk/d.scs", "* inner\n"),
        ];
        let (archived, files) = bundled_files(
            deck,
            Some(Path::new("/work")),
            "amp.cir",
            &[],
            &includes,
            Vec::new(),
        )
        .expect("laid out");
        assert_eq!(
            archived,
            "title\n.lib Opamps.lib\n  .INCL 'opamps-2.lib' ; mine\n.include c.scs\n.end\n"
        );
        let text_of = |path: &str| {
            let file = files.iter().find(|(_, file)| file.path == path);
            file.map(|(_, file)| std::str::from_utf8(&file.bytes).expect("text"))
        };
        assert_eq!(text_of("Opamps.lib"), Some("* upper\n"));
        assert_eq!(text_of("opamps-2.lib"), Some("* lower\n"));
        assert_eq!(
            text_of("c.scs"),
            Some("simulator lang=spectre\ninclude \"d.scs\" section=tt\n")
        );

        let member = |name: &str| BundleEntry {
            name: name.to_owned(),
            bytes: Vec::new(),
        };
        assert!(build_store_zip(vec![member("a.lib"), member("A.lib")]).is_err());
    }

    /// A data file inside the deck's folder keeps its path and one outside it
    /// goes beside the deck, whatever its bytes; every card that names one,
    /// in the deck or in a file it includes, names it by its path from the
    /// deck; and a comment and a longer path that holds the same words stay.
    #[test]
    fn data_files_travel_with_the_deck_and_every_card_that_names_one_follows() {
        let deck = "title\n* was /meas/in.txt\nV1 a 0 PWL FILE=\"/meas/in.txt\"\n\
                    V2 b 0 wavefile=/work/amp/rec/tone.wav chan=0\n\
                    V3 c 0 PWL file='near.txt'\nV4 d 0 PWL file=/meas/in.txt.bak\n\
                    .include /pdk/block.lib\n.end\n";
        let block = ".subckt s a\nA1 a nport TSTONEFILE=\"/meas/in.txt\"\n.ends\n";
        let owner = Path::new("/work/amp/amp.sp");
        let includes = [IncludedFile {
            owner,
            line: 7,
            path: Path::new("/pdk/block.lib"),
            text: block,
        }];
        let file = |named, path: &'static str, bytes: &[u8]| DataFile {
            named,
            path: Path::new(path),
            bytes: bytes.to_vec(),
        };
        let data = vec![
            file("/meas/in.txt", "/meas/in.txt", b"0 0\n"),
            file("/meas/in.txt.bak", "/meas/in.txt.bak", b"0 1\n"),
            file(
                "/work/amp/rec/tone.wav",
                "/work/amp/rec/tone.wav",
                b"RIFF\xff",
            ),
            file("near.txt", "/work/amp/near.txt", b"0 2\n"),
        ];
        let lay_out = |data: Vec<DataFile<'static>>| {
            bundled_files(
                deck,
                Some(Path::new("/work/amp")),
                "amp.sp",
                &[],
                &includes,
                data,
            )
        };
        let (archived, files) = lay_out(data).expect("laid out");
        assert_eq!(
            archived,
            "title\n* was /meas/in.txt\nV1 a 0 PWL FILE=\"in.txt\"\n\
             V2 b 0 wavefile=rec/tone.wav chan=0\nV3 c 0 PWL file='near.txt'\n\
             V4 d 0 PWL file=in.txt.bak\n.include block.lib\n.end\n"
        );
        let held = files
            .iter()
            .map(|(_, file)| (file.path.as_str(), file.bytes.as_slice()))
            .collect::<Vec<_>>();
        assert_eq!(
            held,
            [
                (
                    "block.lib",
                    b".subckt s a\nA1 a nport TSTONEFILE=\"in.txt\"\n.ends\n".as_slice()
                ),
                ("in.txt", b"0 0\n"),
                ("in.txt.bak", b"0 1\n"),
                ("near.txt", b"0 2\n"),
                ("rec/tone.wav", b"RIFF\xff"),
            ]
        );

        let refused = lay_out(vec![file("/meas/other.txt", "/meas/other.txt", b"")])
            .expect_err("no card names the file by its path");
        assert!(refused.contains("/meas/other.txt"), "{refused}");
    }

    /// The path from one member to another climbs out of the first's folder
    /// as far as the two differ.
    #[test]
    fn a_member_names_another_relative_to_its_own_folder() {
        assert_eq!(relative_member("amp.sp", "lib/a.inc"), "lib/a.inc");
        assert_eq!(relative_member("lib/a.inc", "lib/b.inc"), "b.inc");
        assert_eq!(
            relative_member("lib/x/a.inc", "inc/b.inc"),
            "../../inc/b.inc"
        );
    }

    /// A file's name keeps its letters and digits in any script, and the
    /// archive marks it as UTF-8 so an unpacker shows it as it was; what a
    /// name must not hold, a separator, a control character or a character
    /// Windows refuses, is written `_`, and a name that is only dots is
    /// replaced.
    #[test]
    fn a_name_keeps_its_letters_in_any_script() {
        assert_eq!(
            safe_bundle_file_name("C:\\pdk\\résistance.lib", 0),
            "résistance.lib"
        );
        assert_eq!(
            safe_bundle_file_name("/pdk/抵抗モデル.lib", 0),
            "抵抗モデル.lib"
        );
        assert_eq!(
            safe_bundle_file_name("/pdk/a<b>:c|d?e*\"f\t.lib", 0),
            "a_b__c_d_e__f_.lib"
        );
        assert_eq!(safe_bundle_file_name("/pdk/..", 3), "dependency-3.inc");

        let zip = build_deck_bundle(
            "amp.spice",
            "title\n.end\n",
            &[BundledFile {
                path: "résistance.lib".to_owned(),
                bytes: b"* r\n".to_vec(),
            }],
            None,
        )
        .expect("bundle");
        // Each local header: its flags at 6, its name's length at 26, the
        // extra field's at 28, the content's size at 18, its name at 30.
        let u16_at = |at: usize| u16::from_le_bytes([zip[at], zip[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(zip[at..at + 4].try_into().expect("u32"));
        let mut at = 0;
        let mut names = Vec::new();
        while u32_at(at) == 0x0403_4b50 {
            let name_len = usize::from(u16_at(at + 26));
            let name = std::str::from_utf8(&zip[at + 30..at + 30 + name_len]).expect("UTF-8 name");
            names.push((name.to_owned(), u16_at(at + 6) & 0x0800 != 0));
            at += 30 + name_len + usize::from(u16_at(at + 28)) + u32_at(at + 18) as usize;
        }
        assert!(
            names.contains(&("résistance.lib".to_owned(), true)),
            "the name is kept and marked as UTF-8: {names:?}"
        );
    }
}
