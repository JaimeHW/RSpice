//! HDF5 publication: the displayed analysis as one section of named columns.
//!
//! The layout is [`rspice_core::io::hdf5`]'s, which is also what the CLI's
//! `--format hdf5` writes and what RSpice's own HDF5 reader expects. A file
//! published here therefore reopens in this product with its names, units and
//! complex pairs intact, and in `h5py` or MATLAB as ordinary `f64` arrays.
//!
//! # What an HDF5 dataset carries
//!
//! One analysis, under one of the three section names the layout defines:
//! `transient`, `dc_sweep` and `ac`. A result whose domain is none of those —
//! an operating point, a noise spectrum, a pole-zero set, a stack of several
//! displayed analyses — is refused by name. Publishing it under one of those
//! headings would not lose a number, but it would make every reader, this
//! product's included, call the result something it is not.
//!
//! Digital event timelines are not carried either: they are an irregular
//! schedule rather than a table on a shared coordinate, and VCD is the format
//! that holds them.
//!
//! # Complex data
//!
//! Real and complex traces retain their original representation in every
//! sampled domain. An all-complex AC result uses the native spectral layout;
//! mixed representations use the shared typed table layout.

use super::job::ResultExportJob;
use super::members::{
    ExportFile, Members, OwnedMembers, export_members, exported_members, publish_members,
};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use crate::workbench::workflows::export_workflow::ExportWorkflowIo;
use crate::workbench::workflows::result_import_workflow::exported_waveform_limits;
use rspice_results::number_format::grouped_count;

use rspice_formats::hdf5::result::{Hdf5Facts, check_hdf5, write_hdf5};

/// Registered by The HDF Group for HDF5 files.
const HDF5_MIME_TYPE: &str = "application/x-hdf5";

const LABEL: &str = "HDF5";
const EXTENSION: &str = "h5";

/// How many column names a completion message spells before it summarises.
const MAX_STATED_COLUMNS: usize = 12;

/// The analyses an HDF5 export of `displayed` writes, or why it cannot.
pub(super) fn hdf5_members<'a>(
    reads: ResultsReads<'a>,
    displayed: &'a ResolvedResultView,
    signals: super::ExportedSignals,
) -> Result<Members<'a>, String> {
    let members = exported_members(reads, displayed, signals)?;
    check_hdf5(&export_members(&members), exported_waveform_limits())
        .map_err(|error| error.to_string())?;
    Ok(members)
}

pub(super) fn export_hdf5(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &ResolvedResultView,
    signals: super::ExportedSignals,
) -> Option<ResultExportJob> {
    // A refused export never asks the reader for a destination it cannot fill.
    let members = match hdf5_members(state.results_reads(), displayed, signals) {
        Ok(members) => members,
        Err(refusal) => {
            state.prompt_warning(refusal);
            return None;
        }
    };
    let owned = OwnedMembers::of(&members);
    publish_members(
        state,
        io,
        ExportFile {
            label: LABEL,
            title: "Export HDF5 Dataset",
            default_name: format!("waveforms.{EXTENSION}"),
            filter_name: "HDF5 Dataset",
            extension: EXTENSION,
            mime_type: HDF5_MIME_TYPE,
            text: false,
        },
        owned,
        |members, out| {
            write_hdf5(members, exported_waveform_limits(), out)
                .map(|facts| completion_detail(&facts))
                .map_err(|error| error.to_string())
        },
    )
}

/// What the reader is told they now have: where the numbers are in the file,
/// so they can open it without guessing.
fn completion_detail(export: &Hdf5Facts) -> String {
    let mut detail = if export.members > 1 {
        format!(
            "{} groups, one per member, named by its parameter values and stating them as \
             attributes; the first: {} rows x {} signals on '{}'",
            grouped_count(export.members),
            grouped_count(export.rows),
            grouped_count(export.columns),
            export.coordinate_name
        )
    } else {
        format!(
            "group /{}: {} rows x {} signals on '{}'",
            export.section,
            grouped_count(export.rows),
            grouped_count(export.columns),
            export.coordinate_name
        )
    };
    let names = export.names.iter().map(String::as_str).collect::<Vec<_>>();
    detail.push_str(" — ");
    detail.push_str(&names[..names.len().min(MAX_STATED_COLUMNS)].join(", "));
    if names.len() > MAX_STATED_COLUMNS {
        detail.push_str(&format!(", and {} more", names.len() - MAX_STATED_COLUMNS));
    }
    detail.push_str(
        ". Signal names, quantities and units travel as group attributes; complex signals are \
         real and imaginary datasets.",
    );
    detail
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};
    use crate::workbench::workflows::result_import_workflow::parse_result_dataset;

    fn waveform(name: &str, x: Vec<f64>, y: Vec<f64>) -> RetainedTrace {
        RetainedTrace::new(name.to_owned(), x, y, "#4f81bd")
    }

    fn analysis(analysis_type: AnalysisType) -> AnalysisResult {
        AnalysisResult::new(1, analysis_type, "A")
    }

    /// A written file and what it holds.
    #[derive(Debug)]
    struct Written {
        facts: Hdf5Facts,
        bytes: Vec<u8>,
    }

    impl std::ops::Deref for Written {
        type Target = Hdf5Facts;

        fn deref(&self) -> &Hdf5Facts {
            &self.facts
        }
    }

    fn prepared(
        analysis_type: AnalysisType,
        waveforms: &[RetainedTrace],
    ) -> Result<Written, String> {
        let analysis = analysis(analysis_type);
        let borrowed = waveforms.iter().collect::<Vec<_>>();
        let mut bytes = Vec::new();
        write_hdf5(
            &[rspice_formats::waveform_io::result::ExportMember::new(
                &analysis, borrowed,
            )],
            exported_waveform_limits(),
            &mut bytes,
        )
        .map(|facts| Written { facts, bytes })
        .map_err(|error| error.to_string())
    }

    fn encode_hdf5(export: &Written) -> Result<Vec<u8>, String> {
        Ok(export.bytes.clone())
    }

    #[test]
    fn saved_output_dimensions_round_trip_through_hdf5() {
        let waveforms = [
            waveform("gain", vec![0., 1.], vec![0.5; 2]).with_unit("1"),
            waveform("gain_db", vec![0., 1.], vec![-6.020599913279624; 2]).with_unit("dB"),
            waveform("power", vec![0., 1.], vec![0.125; 2]).with_unit("W"),
        ];
        let written = prepared(AnalysisType::Transient, &waveforms).unwrap();
        let parsed = parse_result_dataset("outputs.h5", &written.bytes).unwrap();
        for (original, held) in waveforms.iter().zip(&parsed.waveforms) {
            assert_eq!(original.unit, held.unit);
            assert_eq!(original.y, held.y);
        }
        assert_eq!(waveforms.len(), parsed.waveforms.len());
    }

    #[test]
    fn a_transient_round_trips_its_names_units_and_values() {
        let waveforms = [
            waveform("V(out)", vec![0.0, 1.0, 2.0], vec![10.0, 11.0, 12.0]).with_unit("V"),
            waveform("I(R1)", vec![0.0, 1.0, 2.0], vec![20.0, 21.0, 22.0]).with_unit("A"),
        ];
        let export = prepared(AnalysisType::Transient, &waveforms).expect("prepares");
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.analysis_type, AnalysisType::Transient);
        assert_eq!(parsed.coordinate_name, "time");
        assert_eq!(parsed.sample_count, 3);
        assert_eq!(parsed.waveforms.len(), 2);
        assert_eq!(parsed.waveforms[0].name, "V(out)");
        assert_eq!(
            parsed.waveforms[0].x.read_whole().unwrap().as_ref(),
            [0.0, 1.0, 2.0]
        );
        assert_eq!(
            parsed.waveforms[0].y.read_whole().unwrap().as_ref(),
            [10.0, 11.0, 12.0]
        );
        assert_eq!(parsed.waveforms[0].unit.as_deref(), Some("V"));
        assert_eq!(parsed.waveforms[1].name, "I(R1)");
        assert_eq!(
            parsed.waveforms[1].y.read_whole().unwrap().as_ref(),
            [20.0, 21.0, 22.0]
        );
        assert_eq!(parsed.waveforms[1].unit.as_deref(), Some("A"));
    }

    /// A one-point result publishes and reopens.
    ///
    /// A `.OP` is a single sample by construction, and the importer's
    /// `MIN_RESULT_ROWS` was two — so this writer published files this product
    /// then refused to read. An export the product cannot reopen is worse than
    /// a small file.
    #[test]
    fn a_single_sample_result_publishes_and_reopens() {
        let waveforms = [waveform("V(out)", vec![0.0], vec![2.5]).with_unit("V")];
        let export = prepared(AnalysisType::Transient, &waveforms).expect("prepares");
        assert_eq!(export.rows, 1);
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.sample_count, 1);
        assert_eq!(parsed.waveforms[0].x.read_whole().unwrap().as_ref(), [0.0]);
        assert_eq!(parsed.waveforms[0].y.read_whole().unwrap().as_ref(), [2.5]);
        assert_eq!(parsed.waveforms[0].unit.as_deref(), Some("V"));
    }

    #[test]
    fn an_ac_result_round_trips_its_complex_pairs() {
        let waveforms = [RetainedTrace::new(
            "V(out) magnitude".to_owned(),
            vec![1.0, 10.0, 100.0],
            vec![1.0, 0.5, 0.25],
            "#4f81bd",
        )
        .with_unit("V")
        .with_complex_components(
            "V(out)".to_owned(),
            vec![1.0, 0.5, 0.25],
            vec![0.0, -0.5, -0.25],
        )];
        let export = prepared(AnalysisType::Ac, &waveforms).expect("prepares");
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.analysis_type, AnalysisType::Ac);
        assert_eq!(parsed.coordinate_name, "frequency");
        // The importer names a complex trace by the magnitude it draws and
        // keeps the published name on the components it drew it from.
        assert_eq!(parsed.waveforms[0].name, "|V(out)|");
        assert_eq!(parsed.waveforms[0].unit.as_deref(), Some("V"));
        let complex = parsed.waveforms[0]
            .complex
            .as_ref()
            .expect("the complex components survive");
        assert_eq!(complex.source_name, "V(out)");
        assert_eq!(
            complex.real.read_whole().unwrap().as_ref(),
            [1.0, 0.5, 0.25]
        );
        assert_eq!(
            complex.imag.read_whole().unwrap().as_ref(),
            [0.0, -0.5, -0.25]
        );
    }

    #[test]
    fn a_dc_sweep_publishes_the_dc_sweep_section() {
        let waveforms = [waveform("V(out)", vec![0.0, 0.5, 1.0], vec![0.0, 1.0, 2.0])];
        let export = prepared(AnalysisType::DcSweep, &waveforms).expect("prepares");
        assert_eq!(export.section, "dc_sweep");
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.analysis_type, AnalysisType::DcSweep);
        assert_eq!(
            parsed.waveforms[0].y.read_whole().unwrap().as_ref(),
            [0.0, 1.0, 2.0]
        );
    }

    #[test]
    fn an_ac_trace_with_no_retained_phase_remains_real() {
        let waveforms = [waveform("V(out)", vec![1.0, 10.0], vec![1.0, 0.5])];
        let export = prepared(AnalysisType::Ac, &waveforms).expect("prepares");
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.waveforms[0].name, "V(out)");
        assert!(parsed.waveforms[0].complex.is_none());
        assert_eq!(
            parsed.waveforms[0].y.read_whole().unwrap().as_ref(),
            [1.0, 0.5]
        );
    }

    #[test]
    fn the_same_dataset_publishes_the_same_bytes_twice() {
        let waveforms = [waveform(
            "V(out)",
            vec![0.0, 1.0, 2.0],
            vec![10.0, 11.0, 12.0],
        )];
        let first = prepared(AnalysisType::Transient, &waveforms).expect("prepares");
        let second = prepared(AnalysisType::Transient, &waveforms).expect("prepares");
        assert_eq!(
            encode_hdf5(&first).expect("encodes"),
            encode_hdf5(&second).expect("encodes")
        );
    }

    #[test]
    fn a_ragged_result_is_refused_rather_than_padded() {
        let waveforms = [
            waveform("V(out)", vec![0.0, 1.0, 2.0], vec![10.0, 11.0, 12.0]),
            waveform("V(in)", vec![0.0, 1.0], vec![20.0, 21.0]),
        ];
        let error = prepared(AnalysisType::Transient, &waveforms)
            .expect_err("an HDF5 section is one table");
        assert!(error.contains("'V(in)'"), "{error}");
        assert!(error.contains("same coordinate samples"), "{error}");
    }

    #[test]
    fn an_unstated_unit_comes_back_unstated_rather_than_dimensionless() {
        let waveforms = [waveform("V(out)", vec![0.0, 1.0], vec![1.0, 2.0])];
        let export = prepared(AnalysisType::Transient, &waveforms).expect("prepares");
        let bytes = encode_hdf5(&export).expect("encodes");
        let parsed = parse_result_dataset("waveforms.h5", &bytes).expect("re-imports");
        assert_eq!(parsed.waveforms[0].unit, None);
    }
}
