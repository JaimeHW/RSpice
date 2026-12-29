//! The SPICE deck File ▸ Export ▸ Netlist writes for use outside the
//! application, with its Verilog-A include paths resolved so the deck still
//! finds its sources.

use std::collections::{HashMap, HashSet};

use rspice_simulation::veriloga::ModelLibraryVerilogAFiles;

/// A Verilog-A file an exported deck needs beside it.
pub struct ExportedSource {
    /// Relative to the folder the deck is written to, with `/` separators.
    pub relative_path: String,
    pub content: String,
}

/// A deck for another tool and the files to write beside it.
pub struct NetlistExport {
    pub netlist: String,
    pub sources: Vec<ExportedSource>,
}

/// The deck as another tool reads it, in SPICE.
///
/// The deck the run executes names its Verilog-A by the keys of the sources
/// the run sealed, which exist nowhere outside the project. Each is copied
/// into a folder named after the deck, and the deck names it by that
/// relative path, so the folder can be moved whole. See
/// [`relocated_sources`].
pub fn spice_export(
    spice_netlist: &str,
    workspace: &crate::state::ProjectWorkspace,
    libraries: &[ModelLibraryVerilogAFiles],
    deck_stem: &str,
) -> Result<NetlistExport, String> {
    let (relocated, sources) = relocated_sources(spice_netlist, workspace, libraries, deck_stem)?;
    let mut netlist = spice_netlist
        .lines()
        .map(|line| relocated_veriloga_line(line, &relocated))
        .collect::<Vec<_>>()
        .join("\n");
    if spice_netlist.ends_with('\n') {
        netlist.push('\n');
    }
    Ok(NetlistExport { netlist, sources })
}

/// Where each Verilog-A source the deck names by deck key is written, by its
/// path relative to the deck, and the files themselves.
///
/// A project-owned source exists nowhere outside the project, and a model
/// library's source is the sealed copy the run compiled, so both are copied:
/// a project's into `<deck>_veriloga/<cell>`, a library's whole source set
/// into `<deck>_veriloga/<root>` so an `` `include `` between its files still
/// resolves. A path the deck names that is no key is a file already on disk
/// and keeps its path, as it would in a Virtuoso netlist.
fn relocated_sources(
    spice_netlist: &str,
    workspace: &crate::state::ProjectWorkspace,
    libraries: &[ModelLibraryVerilogAFiles],
    deck_stem: &str,
) -> Result<(HashMap<String, Relocated>, Vec<ExportedSource>), String> {
    let project = workspace.content.project.id();
    let registry = &workspace.content.project_sources;
    let mut relocated = HashMap::new();
    let mut folders = HashSet::new();
    let mut written_libraries = HashMap::new();
    let mut sources = Vec::new();
    for line in spice_netlist.lines() {
        let Some(key) = parse_veriloga_include_path(line) else {
            continue;
        };
        if relocated.contains_key(&key) {
            continue;
        }
        if let Some(bundle) = registry.veriloga_bundle_for_source_key(project, &key) {
            let folder = source_folder(deck_stem, bundle, &mut folders);
            let source = rspice_simulation::project_veriloga::source_profile::export_project_veriloga_source(project, bundle, line, &folder)?;
            sources.extend(source.files.into_iter().map(|file| ExportedSource {
                relative_path: file.logical_path,
                content: file.source,
            }));
            relocated.insert(key, Relocated::Project(source.directive));
            continue;
        }
        let Some((index, library)) = libraries
            .iter()
            .enumerate()
            .find(|(_, library)| key.starts_with(&library.key_prefix))
        else {
            continue;
        };
        let folder = written_libraries.entry(index).or_insert_with(|| {
            let owner = library
                .root
                .rsplit('/')
                .next()
                .and_then(|name| name.split('.').next())
                .unwrap_or("library");
            let folder = unique_folder(
                format!(
                    "{}_veriloga/{}",
                    portable_name(deck_stem),
                    portable_name(owner)
                ),
                &mut folders,
            );
            sources.extend(library.files.iter().map(|(path, content)| ExportedSource {
                relative_path: format!("{folder}/{path}"),
                content: content.clone(),
            }));
            folder
        });
        relocated.insert(
            key,
            Relocated::Library(format!("{folder}/{}", library.root)),
        );
    }
    Ok((relocated, sources))
}

enum Relocated {
    Project(String),
    Library(String),
}

fn relocated_veriloga_line(line: &str, relocated: &HashMap<String, Relocated>) -> String {
    let Some((key, target)) = parse_veriloga_include_path(line)
        .and_then(|key| relocated.get(&key).map(|target| (key, target)))
    else {
        return line.to_owned();
    };
    match target {
        Relocated::Project(directive) => directive.clone(),
        Relocated::Library(path) => {
            let quoted = quote_netlist_path(&key);
            let written = if line.contains(&quoted) {
                &quoted
            } else {
                &key
            };
            line.replacen(written, &quote_netlist_path(path), 1)
        }
    }
}
/// `<deck>_veriloga/<cell>`, the way a library keeps one folder per cell.
fn source_folder(
    deck_stem: &str,
    bundle: &crate::state::ProjectSourceBundle,
    taken: &mut HashSet<String>,
) -> String {
    let owner = match bundle.owner() {
        crate::state::ProjectSourceOwner::CellView { reference } => reference.cell.clone(),
        crate::state::ProjectSourceOwner::ProjectWide => bundle
            .root()
            .logical_path()
            .rsplit('/')
            .next()
            .and_then(|name| name.split('.').next())
            .unwrap_or("source")
            .to_owned(),
    };
    unique_folder(
        format!(
            "{}_veriloga/{}",
            portable_name(deck_stem),
            portable_name(&owner)
        ),
        taken,
    )
}

/// `base`, or `base_2`, `base_3`, ... when another source took it.
fn unique_folder(base: String, taken: &mut HashSet<String>) -> String {
    let mut folder = base.clone();
    let mut suffix = 2_usize;
    while !taken.insert(folder.clone()) {
        folder = format!("{base}_{suffix}");
        suffix += 1;
    }
    folder
}

/// `name` with every character but ASCII letters, digits, `.`, `_` and `-`
/// written `_`, so a file of that name can be written anywhere.
#[must_use]
pub fn portable_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn parse_veriloga_include_path(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let prefix = trimmed.get(..9)?;
    if !prefix.eq_ignore_ascii_case(".veriloga") {
        return None;
    }

    let rest = trimmed.get(9..)?.trim_start();
    if rest.is_empty() {
        return None;
    }

    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        return Some(quoted[..end].to_string());
    }

    rest.split_whitespace().next().map(ToString::to_string)
}

fn quote_netlist_path(path: &str) -> String {
    let escaped = path.replace('"', "\\\"");
    format!("\"{}\"", escaped)
}

#[cfg(test)]
mod tests {
    use super::{Relocated, relocated_veriloga_line};
    use std::collections::HashMap;

    /// An exported card names the copied source and carries the macros the
    /// project compiles it under, so the deck compiles it the same way.
    #[test]
    fn an_exported_card_carries_the_build_profiles_defines() {
        use rspice_design::project_sources::{
            ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
            project_veriloga_bundle_source_key,
        };
        use rspice_simulation::project_veriloga::{
            build_profile::VerilogABuildProfile, source_profile::export_project_veriloga_source,
        };
        let mut profile = VerilogABuildProfile::starter("amp");
        profile.preprocessor.undefines.push("LEGACY".to_owned());
        profile
            .preprocessor
            .defines
            .insert("FAST".to_owned(), String::new());
        profile
            .preprocessor
            .defines
            .insert("GAIN".to_owned(), "10".to_owned());
        let bundle = ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::ProjectWide,
            "amp.va",
            "module amp; endmodule\n",
            [ProjectSourceFile::try_new("build.toml", profile.to_toml().unwrap()).unwrap()],
            [ProjectSourceDependency::try_new("amp.va", "build.toml").unwrap()],
            Some("build.toml".to_owned()),
        )
        .unwrap();
        let project = rspice_vocabulary::product::ProjectId::new();
        let key = project_veriloga_bundle_source_key(project, &bundle, "amp").unwrap();
        let line = format!(".VeRiLoGa \"{key}\" AmpAlias");
        let folder = "amp_veriloga/amp";
        let card = export_project_veriloga_source(project, &bundle, &line, folder)
            .unwrap()
            .directive;
        let relocated = HashMap::from([(key, Relocated::Project(card))]);
        let exported = relocated_veriloga_line(&line, &relocated);
        let source = rspice_core::netlist::parse_veriloga_source_directive(&exported)
            .expect("the exported card parses");
        assert_eq!(
            source.file_path,
            std::path::Path::new(folder).join("amp.va")
        );
        assert!(
            source
                .model_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("AmpAlias"))
        );
        assert_eq!(source.selected_module.as_deref(), Some("amp"));
        assert_eq!(source.include_paths, [std::path::PathBuf::from(folder)]);
        assert_eq!(source.undefines, profile.preprocessor.undefines);
        assert_eq!(
            source.defines,
            [
                ("FAST".to_owned(), Some(String::new())),
                ("GAIN".to_owned(), Some("10".to_owned())),
            ]
        );
        assert_eq!(
            relocated_veriloga_line(".VERILOGA \"elsewhere.va\" amp", &relocated),
            ".VERILOGA \"elsewhere.va\" amp"
        );
    }
}
