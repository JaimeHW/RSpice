//! The files on this computer that a deck reads, for whoever takes the deck
//! to another one.

use std::path::{Path, PathBuf};

use super::{FileKind, IncludeSearchChain, LibraryFiles};

/// The files that a run of the deck `source`, which is in the file `origin`,
/// reads: what it includes, its Verilog sources with their headers, and the
/// data its sources, models, N-ports, vector cards and bias cards name. The
/// path is the one the search chose, before links resolve. A file can be
/// named twice, and one that is not there can be named too.
pub fn files_read(
    source: &str,
    origin: &Path,
    include_search: &IncludeSearchChain,
) -> Vec<(PathBuf, FileKind)> {
    let limits = rspice_core::ResourceLimits::default();
    let mut processor =
        rspice_core::netlist::IncludeProcessor::new(origin).with_resource_limits(limits);
    include_search.apply_to(&mut processor);
    // Data beside an included file is read from there.
    let mut library_files = LibraryFiles::of(origin);
    // A deck whose includes cannot all be read still names the others.
    let expanded = processor
        .expand_content_rewriting(source, origin, &mut |location, line| {
            library_files.line(location, line)
        })
        .unwrap_or_else(|error| {
            log::info!("the files of a netlist could not all be read: {error}");
            source.to_owned()
        });
    let mut files: Vec<(PathBuf, FileKind)> = processor
        .resolved_dependencies()
        .iter()
        .map(|dependency| {
            let file = dependency.resolution().resolved().to_path_buf();
            (file, FileKind::Netlist)
        })
        .collect();
    files.extend(super::hdl_sources::files_read(
        source,
        origin,
        include_search,
        limits,
    ));
    let folder = origin.parent().unwrap_or(Path::new("."));
    let data = crate::data_files::files_named(&expanded, folder, limits);
    let bias = crate::preparation::bias_files::files_read(&expanded, origin, limits);
    files.extend((data.into_iter().chain(bias)).map(|file| (file, FileKind::Data)));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_beside_an_included_library_is_read_from_there() {
        let folder = std::env::temp_dir().join(format!("rspice_read_{}", uuid::Uuid::new_v4()));
        let library = folder.join("vendor");
        std::fs::create_dir_all(&library).unwrap();
        let filter = library.join("filter.lib");
        let card = ".subckt filter a b\nV1 a b PWL file=step.csv\n.ends\n";
        std::fs::write(&filter, card).unwrap();
        std::fs::write(library.join("step.csv"), "0 0\n1n 1\n").unwrap();
        let deck = "* a deck\n.include \"vendor/filter.lib\"\n.end\n";
        let search = IncludeSearchChain::default();
        let files = files_read(deck, &folder.join("top.cir"), &search);
        let read = |file: &Path, kind| {
            let file = file.canonicalize().unwrap();
            let mut read = files.iter();
            read.any(|(path, of)| *of == kind && path.canonicalize().is_ok_and(|path| path == file))
        };
        assert!(read(&filter, FileKind::Netlist), "{files:?}");
        assert!(read(&library.join("step.csv"), FileKind::Data), "{files:?}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
