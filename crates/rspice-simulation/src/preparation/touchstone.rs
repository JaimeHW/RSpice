//! Captured automatic export settings authenticated with prepared execution.

use super::{PreparationError, PreparationStage};
use crate::netlist_preparation::dependencies::absolute_source_identity;
use rspice_simulation_contract::sp_draft::{SpDialogState, SpPlacedPort};
use rspice_vocabulary::canonical::{CanonicalWriter, content_digest};
use rspice_vocabulary::product::ContentDigest;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Immutable automatic Touchstone-export policy authenticated by preflight.
///
/// The output prefix is captured before execution so edits to the live
/// schematic path or S-parameter dialog cannot redirect a completed run. The
/// digest uses the platform-exact path identity; display conversion is never
/// used as persistence authority.
#[derive(Clone, PartialEq, Eq)]
pub struct TouchstoneExportPolicy(TouchstoneExport);

#[derive(Debug, Clone, PartialEq, Eq)]
enum TouchstoneExport {
    Disabled,
    Enabled {
        version: u32,
        output_directory: PathBuf,
        output_stem: OsString,
        output_identity: ContentDigest,
    },
}

impl std::fmt::Debug for TouchstoneExportPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, formatter)
    }
}

impl TouchstoneExportPolicy {
    pub const fn disabled() -> Self {
        Self(TouchstoneExport::Disabled)
    }

    pub fn enabled(
        version: u32,
        output_directory: PathBuf,
        output_stem: OsString,
    ) -> Result<Self, PreparationError> {
        if !(1..=2).contains(&version) {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("Touchstone export version must be 1 or 2, got {version}"),
            ));
        }
        if output_directory.as_os_str().is_empty() || output_stem.is_empty() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "Touchstone export requires a non-empty captured output prefix",
            ));
        }
        let stem_path = Path::new(&output_stem);
        if stem_path.file_name() != Some(output_stem.as_os_str())
            || stem_path.components().count() != 1
        {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "Touchstone export stem must be one path component",
            ));
        }
        let output_identity = exact_path_digest(&output_directory.join(&output_stem));
        Ok(Self(TouchstoneExport::Enabled {
            version,
            output_directory,
            output_stem,
            output_identity,
        }))
    }

    pub const fn version(&self) -> Option<u32> {
        match &self.0 {
            TouchstoneExport::Disabled => None,
            TouchstoneExport::Enabled { version, .. } => Some(*version),
        }
    }

    /// The file the run `run_id` writes its analysis `analysis_idx` to: in
    /// the run's own folder, so a run of many corners or trials leaves one
    /// folder beside the design and not a file for each point.
    pub fn output_path(
        &self,
        run_id: u64,
        analysis_idx: usize,
        num_ports: usize,
    ) -> Option<PathBuf> {
        let TouchstoneExport::Enabled {
            output_directory,
            output_stem,
            ..
        } = &self.0
        else {
            return None;
        };
        let run = run_folder_name(output_stem, run_id);
        let mut file_name = run.clone();
        file_name.push(format!("_sp{:02}.s{num_ports}p", analysis_idx.max(1),));
        Some(output_directory.join(run).join(file_name))
    }

    pub fn encode(&self, writer: &mut CanonicalWriter) {
        writer.domain("touchstone-export-policy");
        match &self.0 {
            TouchstoneExport::Disabled => writer.u8(0),
            TouchstoneExport::Enabled {
                version,
                output_identity,
                ..
            } => {
                writer.u8(1);
                writer.u64(u64::from(*version));
                writer.digest(*output_identity);
            }
        }
    }
}

/// The name of the folder the run `run_id` of the design `stem` writes its
/// files to.
fn run_folder_name(stem: &std::ffi::OsStr, run_id: u64) -> OsString {
    let mut name = stem.to_owned();
    name.push(format!("_run{run_id:04}"));
    name
}

fn exact_path_digest(path: &Path) -> ContentDigest {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;

        let mut bytes = Vec::new();
        for unit in path.as_os_str().encode_wide() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        content_digest("rspice.touchstone-output-prefix/windows-utf16be/v1", &bytes)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;

        content_digest(
            "rspice.touchstone-output-prefix/unix-bytes/v1",
            path.as_os_str().as_bytes(),
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        content_digest(
            "rspice.touchstone-output-prefix/utf8/v1",
            path.as_os_str().to_string_lossy().as_bytes(),
        )
    }
}

/// What a run of the design kept in `design_file` exports of the S-parameter
/// analysis `dialog` describes, and where.
///
/// # Errors
///
/// Settings that do not read, and an export of a design not saved yet, which
/// has no folder to write it to.
pub fn touchstone_export_policy_for_dialog(
    dialog: &SpDialogState,
    schematic: &impl AsRef<rspice_design::schematic::document::SchematicDocument>,
    design_file: Option<&Path>,
) -> Result<TouchstoneExportPolicy, PreparationError> {
    let ports = rspice_design::rf_ports::rf_ports(schematic);
    let placed = ports
        .iter()
        .map(|port| SpPlacedPort {
            reference: &port.reference,
            port_number: port.port_number,
            z0: &port.z0,
            nets: &port.nets,
        })
        .collect::<Vec<_>>();
    let mut dialog = dialog.clone();
    dialog.ensure_initialized();
    let config = dialog.to_config(Some(&placed)).map_err(|error| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!("Invalid Touchstone export settings: {error}"),
        )
    })?;
    if !config.touchstone_export {
        return Ok(TouchstoneExportPolicy::disabled());
    }

    let (directory, stem) = touchstone_output_prefix(design_file)?;
    TouchstoneExportPolicy::enabled(config.touchstone_version, directory, stem)
}

/// What a design with no name of its own is called in a file it writes.
const UNTITLED: &str = "untitled";

/// The folder and the name the files of a run of the design in `design_file`
/// are written under. The browser writes no folder: each file is a download,
/// known by its name.
fn touchstone_output_prefix(
    design_file: Option<&Path>,
) -> Result<(PathBuf, OsString), PreparationError> {
    if cfg!(target_arch = "wasm32") {
        let stem = design_file.map_or_else(|| OsString::from(UNTITLED), design_name);
        return Ok((PathBuf::from("."), stem));
    }
    let Some(file) = design_file else {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            NO_FOLDER,
        ));
    };
    let file = absolute_source_identity(file)?;
    let folder = file
        .parent()
        .ok_or_else(|| PreparationError::new(PreparationStage::AnalysisPlan, NO_FOLDER))?;
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.into());
    Ok((folder, design_name(&file)))
}

/// The name the design in `file` gives the files it writes.
fn design_name(file: &Path) -> OsString {
    file.file_stem()
        .filter(|stem| !stem.is_empty())
        .map_or_else(|| OsString::from(UNTITLED), OsString::from)
}

/// The name of the folder the first run of the design in `design_file` makes
/// beside it for its Touchstone files, for the form that asks for them.
/// `None` in the browser, where each file is a download.
///
/// # Errors
///
/// Why a design not saved yet writes no file, and what to do.
pub fn first_run_folder(design_file: Option<&Path>) -> Result<Option<String>, &'static str> {
    if cfg!(target_arch = "wasm32") {
        return Ok(None);
    }
    let name = design_name(design_file.ok_or(NO_FOLDER)?);
    Ok(Some(
        run_folder_name(&name, 1).to_string_lossy().into_owned(),
    ))
}

/// Why a design not saved yet exports no Touchstone file, and what to do.
const NO_FOLDER: &str = "The Touchstone files go into the design's folder, and the design is not \
                         saved yet. Save the project first.";

#[cfg(test)]
mod tests {
    use super::*;

    /// A design not saved yet has no folder, and its export is refused
    /// before the run rather than written where the program was started. The
    /// same design without the export runs.
    #[test]
    fn an_export_of_a_design_not_saved_yet_is_refused() {
        let schematic = rspice_design::schematic::document::SchematicDocument::default();
        let mut dialog = SpDialogState::default();
        assert_eq!(
            touchstone_export_policy_for_dialog(&dialog, &schematic, None).unwrap(),
            TouchstoneExportPolicy::disabled()
        );
        dialog.touchstone_export = true;
        assert_eq!(
            touchstone_export_policy_for_dialog(&dialog, &schematic, None)
                .unwrap_err()
                .message(),
            "The Touchstone files go into the design's folder, and the design is not saved yet. \
             Save the project first."
        );
    }

    #[test]
    fn an_export_is_named_for_the_design_its_run_and_its_ports() {
        let first = TouchstoneExportPolicy::enabled(
            2,
            PathBuf::from("sealed-output-a"),
            OsString::from("amp"),
        )
        .expect("first output policy");
        let second = TouchstoneExportPolicy::enabled(
            2,
            PathBuf::from("sealed-output-b"),
            OsString::from("amp"),
        )
        .expect("second output policy");
        assert_ne!(first, second);
        // A tool takes the number of ports from the file's extension.
        for (ports, name) in [(1, "amp_run0003_sp02.s1p"), (12, "amp_run0003_sp02.s12p")] {
            let path = first.output_path(3, 2, ports).expect("it is exported");
            assert_eq!(path.file_name(), Some(std::ffi::OsStr::new(name)));
        }

        assert!(
            TouchstoneExportPolicy::enabled(
                2,
                PathBuf::from("sealed-output"),
                OsString::from("../redirect"),
            )
            .is_err(),
            "a stem must not be able to redirect the captured directory"
        );
    }
}
