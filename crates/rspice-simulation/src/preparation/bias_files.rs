//! The bias files an operating point starts from and saves its solved point
//! to, as LTspice's `.LOADBIAS` and `.SAVEBIAS` name them.
//!
//! Preparation reads a file the solve starts from, beside the design's root
//! sheet, and seals its text into the analysis, so the run never reopens it
//! and its identity holds what was read. A file the point is saved to lands
//! in the root sheet's folder and never outside it; the run writes it once
//! it has kept the result.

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
#[cfg(not(target_arch = "wasm32"))]
fn read(load: &mut OpBiasFile, sheet: Option<&Path>) -> Result<(), String> {
    let named = rspice_core::netlist::source_path_literal_to_host_path(&load.name);
    let deck = match sheet {
        Some(sheet) => sheet,
        None if named.is_absolute() => Path::new("."),
        None => {
            return Err(format!(
                "Save the design first: the bias file {} is read from the design's folder",
                load.name
            ));
        }
    };
    let processor = rspice_core::netlist::IncludeProcessor::new(deck);
    let (path, text) = processor
        .load_bias_file_with_abort(deck, &load.name, &rspice_core::abort_signal::NoAbort)
        .map_err(|error| format!("The bias file {} cannot be read: {error}", load.name))?;
    load.path = Some(path.display().to_string());
    load.text = Some(text.to_string());
    // The same reading the run starts from, on a deck of no nodes: a line
    // that is not a startup card is refused here, before anything solves.
    let mut probe = rspice_core::Netlist::parse("bias file\n.end\n")
        .map_err(|error| format!("The bias file {} cannot be checked: {error}", load.name))?;
    start_from(&mut probe, load, &rspice_core::abort_signal::NoAbort)
        .map_err(|error| error.to_string())
}

#[cfg(target_arch = "wasm32")]
fn read(load: &mut OpBiasFile, _sheet: Option<&Path>) -> Result<(), String> {
    Err(format!(
        "The bias file {} is read from the design's folder, which the browser cannot reach",
        load.name
    ))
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
}
