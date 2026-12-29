//! Export every displayed noise analysis without dropping typed measurements.

use crate::state::{AnalysisResult, AnalysisResultPayload};
use crate::workbench::documents::result_document::{ResultSheetCsv, export_noise_contribution_csv};
use rspice_formats::result_csv::encode_typed_result_csv;
use rspice_formats::table::CsvTableMerger;
use rspice_results::number_format::grouped_count;

pub(super) fn prepare(analyses: &[AnalysisResult]) -> Result<ResultSheetCsv, String> {
    let mut merger = CsvTableMerger::new();
    for analysis in analyses {
        analysis.validate_retained_evidence()?;
        let contents = if matches!(
            analysis.result_payload,
            Some(AnalysisResultPayload::Qpnoise { .. })
        ) {
            encode_typed_result_csv(&analysis.data)
                .ok_or("QPNOISE results cannot be exported")?
                .contents
        } else {
            export_noise_contribution_csv(std::slice::from_ref(analysis))
                .ok_or("Noise spectrum cannot be exported")?
                .contents
        };
        merger
            .push(analysis.id.to_string(), &analysis.label, &contents)
            .map_err(|error| error.to_string())?;
    }
    let (contents, count) = merger.finish().map_err(|error| error.to_string())?;
    Ok(ResultSheetCsv {
        contents,
        detail: format!(
            "{} noise rows across {} analyses",
            grouped_count(count),
            grouped_count(analyses.len())
        ),
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn qpnoise_result_noise_sheet_export_preserves_all_displayed_analyses() {
        use crate::state::{AnalysisResult, AnalysisType, RetainedTrace};
        let qpnoise = crate::simulation::results::qpnoise_retained_test_fixture();
        let mut state =
            crate::workbench::documents::result_document::test_host::ResultsTestHost::default();
        state.model.simulation.start_run().add_analysis(qpnoise);
        state.model.simulation.view.active_analysis_idx = Some(0);
        let mut ordinary = AnalysisResult::new(2, AnalysisType::Noise, "Ordinary noise");
        ordinary.success = true;
        ordinary.waveforms.push(
            RetainedTrace::new("onoise", vec![100.0, 300.0, 700.0], vec![1e-18; 3], "#fff")
                .with_unit("V²/Hz"),
        );
        state
            .model
            .simulation
            .active_run_mut()
            .unwrap()
            .add_analysis(ordinary);
        let dataset = state.model.simulation.active_run().unwrap().dataset_id;
        state.workbench.documents.activate(
            crate::workbench::state::WorkspaceDocumentId::ResultDataset(dataset),
        );
        state.results.results.session.viewer = crate::workbench::ResultViewer::NoiseContrib;
        let displayed = crate::workbench::documents::result_document::view_context::resolve_displayed_result_view(state.results_reads()).unwrap();
        assert_eq!(displayed.analysis_indices.len(), 2);
        let table = super::super::shown_table(state.results_reads(), &displayed)
            .unwrap()
            .unwrap();
        let mut export = Vec::new();
        super::super::CapturedTable::of(state.results_reads(), &displayed, table)
            .unwrap()
            .write(
                rspice_formats::result_csv::StackDelimiter::Comma,
                &mut export,
            )
            .unwrap();
        let mut reader = csv::Reader::from_reader(export.as_slice());
        let headers = reader.headers().unwrap().clone();
        let column = |name| headers.iter().position(|c| c == name).unwrap();
        let rows = reader.records().map(Result::unwrap).collect::<Vec<_>>();
        assert!(rows.iter().any(|r| &r[column("kind")] == "metadata"));
        assert!(
            rows.iter()
                .any(|r| &r[column("kind")] == "covariance" && &r[column("source")] != "total")
        );
        assert!(
            rows.iter()
                .any(|r| &r[column("status")] == "zero_input_transfer")
        );
        assert!(rows.iter().any(|r| &r[column("record")] == "spectrum"
            && &r[column("analysis_label")] == "Ordinary noise"));
        assert!(
            rows.iter()
                .all(|r| !r[column("analysis_sequence")].is_empty())
        );
    }
}
