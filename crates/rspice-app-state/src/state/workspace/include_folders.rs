//! How a project stores the folders its includes are searched in: one inside
//! the project by its path from where the setting is read, `/`-separated, so
//! a project that is moved, or opened on another system, keeps finding it.

use std::path::{Component, Path, PathBuf};

/// How the project stores `folder` among its include search paths: from the
/// project folder when it is inside it, whole otherwise.
#[must_use]
pub fn stored_include_path(folder: &Path, project_folder: Option<&Path>) -> PathBuf {
    project_folder
        .and_then(|project| inside(folder, project))
        .map_or_else(|| folder.to_path_buf(), |inside| path_between(&[], &inside))
}

/// How the build settings of a Verilog-A source whose main file is in
/// `source_folder` store `folder`: from that folder when the project holds
/// both, or when the folder is inside it, whole otherwise.
#[must_use]
pub fn stored_source_include_path(
    folder: &Path,
    source_folder: Option<&Path>,
    project_folder: Option<&Path>,
) -> PathBuf {
    let Some(source) = source_folder else {
        return folder.to_path_buf();
    };
    project_folder
        .and_then(|project| {
            Some(path_between(
                &inside(source, project)?,
                &inside(folder, project)?,
            ))
        })
        .or_else(|| Some(path_between(&[], &inside(folder, source)?)))
        .unwrap_or_else(|| folder.to_path_buf())
}

/// The folders from `holder` down to `folder`, or `None` when it is not
/// inside.
///
/// One folder can be spelled two ways: through a link (macOS keeps its
/// temporary folders under `/var`, which is `/private/var`) or by a short
/// name on Windows. When the spellings differ, the folders' canonical forms
/// on disk decide whether one holds the other.
fn inside(folder: &Path, holder: &Path) -> Option<Vec<String>> {
    let below = |folder: &Path, holder: &Path| {
        folder
            .strip_prefix(holder)
            .ok()?
            .components()
            .filter(|part| *part != Component::CurDir)
            .map(|part| match part {
                Component::Normal(name) => name.to_str().map(str::to_owned),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    };
    below(folder, holder).or_else(|| {
        below(
            &std::fs::canonicalize(folder).ok()?,
            &std::fs::canonicalize(holder).ok()?,
        )
    })
}

/// The way from the folder `from` to the folder `to`, each given by its
/// folders from one both are inside.
fn path_between(from: &[String], to: &[String]) -> PathBuf {
    let shared = from.iter().zip(to).take_while(|(a, b)| a == b).count();
    let way: Vec<&str> = std::iter::repeat_n("..", from.len() - shared)
        .chain(to[shared..].iter().map(String::as_str))
        .collect();
    if way.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(way.join("/"))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A project folder of its own with `main.va`'s folder and two include
    /// folders in it, and one folder beside it.
    fn project(name: &str) -> (PathBuf, PathBuf) {
        let root = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-include-folders-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["project/models/spice", "project/va/inc", "elsewhere"] {
            std::fs::create_dir_all(root.join(folder)).expect("the folders are made");
        }
        let project = root.join("project");
        (root, project)
    }

    /// A folder inside the project is stored from where it is read, with `/`
    /// on every system, and is found again once the project has moved.
    #[test]
    fn a_folder_inside_the_project_is_found_after_the_project_moves() {
        let (root, project) = project("moved");
        let spice = project.join("models").join("spice");
        let elsewhere = root.join("elsewhere");
        let stored = stored_include_path(&spice, Some(&project));
        assert_eq!(stored.to_str(), Some("models/spice"));
        assert_eq!(
            stored_include_path(&project, Some(&project)),
            PathBuf::from(".")
        );
        assert_eq!(stored_include_path(&elsewhere, Some(&project)), elsewhere);
        assert_eq!(stored_include_path(&spice, None), spice);

        let source = project.join("va");
        let from_source =
            |folder: &Path| stored_source_include_path(folder, Some(&source), Some(&project));
        assert_eq!(from_source(&spice).to_str(), Some("../models/spice"));
        assert_eq!(from_source(&source.join("inc")).to_str(), Some("inc"));
        assert_eq!(from_source(&elsewhere), elsewhere);
        assert_eq!(
            stored_source_include_path(&source.join("inc"), Some(&source), None).to_str(),
            Some("inc")
        );

        let moved = root.join("moved");
        std::fs::rename(&project, &moved).expect("the project is moved");
        for stored in ["models/spice", "models\\spice"] {
            let chain = rspice_simulation::netlist_preparation::IncludeSearchChain::resolve(
                &[PathBuf::from(stored)],
                Some(&moved),
            );
            assert!(chain.entries()[0].exists(), "{stored} is found");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// A folder picked through a link to the project folder is stored from
    /// the project folder, as one picked by the project's own spelling is.
    #[cfg(unix)]
    #[test]
    fn a_folder_spelled_through_a_link_is_stored_from_the_project_folder() {
        let (root, project) = project("link");
        let link = root.join("link");
        std::os::unix::fs::symlink(&project, &link).expect("the link is made");
        assert_eq!(
            stored_include_path(&link.join("models"), Some(&project)),
            PathBuf::from("models")
        );
        assert_eq!(
            stored_include_path(&link, Some(&project)),
            PathBuf::from(".")
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
