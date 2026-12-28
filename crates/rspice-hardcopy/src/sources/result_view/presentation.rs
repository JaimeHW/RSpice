//! Validated print controls with the existing prepared-worker wire representation.

use super::*;
use rspice_results::eye_fold::{EyeFold, EyeTimebase};
use rspice_results::fft::InputFidelity;
use rspice_results::fft::settings::SpectrumSettings;
use rspice_results::histogram::HistogramDisplayMode;
use rspice_results::smith::{DEFAULT_REFERENCE_OHM, ResponseReading, SmithGrid};
use serde::{Deserialize, Serialize};

/// The spectrum as its sheet has it: how it is taken from the record and
/// drawn, and the part of it the reader zoomed to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuickSpectrum {
    /// The sheet's settings, their source the signal it transforms.
    pub settings: SpectrumSettings,
    pub fidelity: InputFidelity,
    pub window: RetainedQuickViewport,
}

impl QuickSpectrum {
    fn validate(&self) -> Result<(), HardcopySourceError> {
        validate_optional_label(
            "spectrum source",
            self.settings.source.as_deref(),
            DISPLAY_NAME_LIMIT,
        )?;
        self.window.validate()?;
        self.settings
            .validate()
            .map_err(HardcopySourceError::InvalidPreparedWorkerSnapshot)
    }
}

/// The Smith sheet as the reader set it: the grid it rules, how a response
/// lands on it and against what Z₀, the responses it lists, in order, and the
/// network terms the reader switched from how the chart opens them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuickSmithSettings {
    pub grid: SmithGrid,
    pub reading: ResponseReading,
    pub reference_ohm: f64,
    pub responses: Vec<String>,
    pub toggled: Vec<String>,
}

impl Default for QuickSmithSettings {
    fn default() -> Self {
        Self {
            grid: SmithGrid::default(),
            reading: ResponseReading::default(),
            reference_ohm: DEFAULT_REFERENCE_OHM,
            responses: Vec::new(),
            toggled: Vec::new(),
        }
    }
}

impl QuickSmithSettings {
    fn validate(&self) -> Result<(), HardcopySourceError> {
        if !(self.reference_ohm.is_finite() && self.reference_ohm > 0.0) {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                "Smith reference impedance is not a positive, finite number of ohms".to_owned(),
            ));
        }
        for text in self.responses.iter().chain(&self.toggled) {
            validate_optional_label("Smith trace", Some(text), DISPLAY_NAME_LIMIT)?;
        }
        Ok(())
    }
}

/// What the sheet showed that its page cannot read for itself, in the
/// sheet's own words: a table sheet's tables, and the figures the card
/// beside a plot shows, with the analysis they were read off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuickSheetReading {
    /// The run-local id of the analysis the words were read off; `None`
    /// where they belong to no one analysis.
    pub analysis_id: Option<u64>,
    pub tables: Vec<SemanticTable>,
    /// Each figure's name and reading.
    pub figures: Vec<(String, String)>,
}

impl QuickSheetReading {
    fn validate(&self) -> Result<(), HardcopySourceError> {
        for table in &self.tables {
            validate_label("printed table title", &table.title, DISPLAY_NAME_LIMIT)?;
            if table.columns.is_empty()
                || table
                    .rows
                    .iter()
                    .any(|row| row.len() != table.columns.len())
            {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "the rows of printed table \"{}\" do not match its heads",
                    table.title
                )));
            }
        }
        for (name, reading) in &self.figures {
            validate_label("printed figure name", name, DISPLAY_NAME_LIMIT)?;
            validate_label("printed figure", reading, DISPLAY_NAME_LIMIT)?;
        }
        Ok(())
    }

    /// The figures read off `analysis`, or none where they were read off
    /// another.
    pub(super) fn figures_of(&self, analysis: u64) -> &[(String, String)] {
        if self.analysis_id.is_none_or(|id| id == analysis) {
            &self.figures
        } else {
            &[]
        }
    }
}

/// Histogram controls in source coordinates.
#[derive(Debug, Clone)]
pub struct QuickHistogramSettings {
    pub x: Option<(f64, f64)>,
    pub y: Option<(f64, f64)>,
    pub selected: usize,
    pub measurement: Option<String>,
    pub bin_count: usize,
    pub custom_range: bool,
    pub custom_min: f64,
    pub custom_max: f64,
    pub mode: HistogramDisplayMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum PreparedHistogramMode {
    Count,
    Pdf,
    Cdf,
    Percent,
}

/// Only the persisted controls that affect quick-result semantic geometry.
/// FFT caches and every other viewer/runtime field are deliberately absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultsQuickViewPresentation {
    pub(super) viewer: ResultViewer,
    /// The reading the sheet was carrying: hidden traces, placed cursors,
    /// anchored markers. It travels with the controls because the page is
    /// resolved on the worker, and a page missing the reader's own annotation
    /// is not the page they reviewed.
    #[serde(default)]
    pub(super) overlay: RetainedQuickViewOverlays,
    /// What folds the eye, its signal named, as its sheet folds it.
    #[serde(default)]
    pub(super) eye: EyeFold,
    /// The part of the eye the reader had zoomed to.
    #[serde(default)]
    pub(super) eye_window: RetainedQuickViewport,
    /// The spectrum as its sheet has it.
    #[serde(default)]
    pub(super) spectrum: QuickSpectrum,
    /// The response the Bode card measures, as the reader chose it.
    #[serde(default)]
    pub(super) bode_signal: Option<String>,
    /// The Smith sheet's grid, reading and Z₀, as the reader set them.
    #[serde(default)]
    pub(super) smith: QuickSmithSettings,
    /// The sheet's tables and card figures, in its words.
    #[serde(default)]
    pub(super) sheet: QuickSheetReading,
    #[serde(default)]
    pub(super) histogram_x: Option<(f64, f64)>,
    #[serde(default)]
    pub(super) histogram_y: Option<(f64, f64)>,
    pub(super) histogram_selected: usize,
    #[serde(default)]
    pub(super) histogram_measurement: Option<String>,
    pub(super) histogram_bin_count: usize,
    pub(super) histogram_custom_range: bool,
    pub(super) histogram_custom_min: f64,
    pub(super) histogram_custom_max: f64,
    histogram_mode: PreparedHistogramMode,
}

impl ResultsQuickViewPresentation {
    /// Freeze and validate only the controls that affect a printed result.
    pub fn try_new(
        viewer: ResultViewer,
        overlay: RetainedQuickViewOverlays,
        histogram: QuickHistogramSettings,
    ) -> Result<Self, HardcopySourceError> {
        let captured = Self {
            viewer,
            overlay,
            eye: EyeFold::default(),
            eye_window: RetainedQuickViewport::default(),
            spectrum: QuickSpectrum::default(),
            bode_signal: None,
            smith: QuickSmithSettings::default(),
            sheet: QuickSheetReading::default(),
            histogram_x: histogram.x,
            histogram_y: histogram.y,
            histogram_selected: histogram.selected,
            histogram_measurement: histogram.measurement,
            histogram_bin_count: histogram.bin_count,
            histogram_custom_range: histogram.custom_range,
            histogram_custom_min: histogram.custom_min,
            histogram_custom_max: histogram.custom_max,
            histogram_mode: match histogram.mode {
                HistogramDisplayMode::Count => PreparedHistogramMode::Count,
                HistogramDisplayMode::Pdf => PreparedHistogramMode::Pdf,
                HistogramDisplayMode::Cdf => PreparedHistogramMode::Cdf,
                HistogramDisplayMode::Percent => PreparedHistogramMode::Percent,
            },
        };
        captured.validate()?;
        Ok(captured)
    }

    pub fn validate(&self) -> Result<(), HardcopySourceError> {
        self.overlay.validate()?;
        validate_optional_label(
            "prepared histogram measurement",
            self.histogram_measurement.as_deref(),
            DISPLAY_NAME_LIMIT,
        )?;
        for (low, high) in [self.histogram_x, self.histogram_y].into_iter().flatten() {
            if !low.is_finite() || !high.is_finite() || low >= high || !(high - low).is_finite() {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                    "prepared histogram viewport is not a finite interval".to_owned(),
                ));
            }
        }
        self.spectrum.validate()?;
        validate_optional_label(
            "Bode response",
            self.bode_signal.as_deref(),
            DISPLAY_NAME_LIMIT,
        )?;
        self.smith.validate()?;
        self.sheet.validate()?;
        validate_eye(&self.eye)?;
        self.eye_window.validate()?;
        for (field, value) in [
            ("histogram custom minimum", self.histogram_custom_min),
            ("histogram custom maximum", self.histogram_custom_max),
        ] {
            if !value.is_finite() {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "{field} is not finite"
                )));
            }
        }
        if self.histogram_bin_count == 0 {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                "histogram bin count is zero".to_owned(),
            ));
        }
        if self.histogram_custom_range && self.histogram_custom_min >= self.histogram_custom_max {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
                "custom histogram range is empty or reversed".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn viewer(&self) -> ResultViewer {
        self.viewer
    }

    /// Print the response the Bode card measures: the one the reader chose,
    /// where they chose one.
    pub fn with_bode_signal(mut self, signal: Option<String>) -> Result<Self, HardcopySourceError> {
        validate_optional_label("Bode response", signal.as_deref(), DISPLAY_NAME_LIMIT)?;
        self.bode_signal = signal;
        Ok(self)
    }

    /// Print the spectrum the sheet draws.
    pub fn with_spectrum(mut self, spectrum: QuickSpectrum) -> Result<Self, HardcopySourceError> {
        spectrum.validate()?;
        self.spectrum = spectrum;
        Ok(self)
    }

    /// Print the eye the sheet folds, over the part of it on the sheet.
    pub fn with_eye(
        mut self,
        fold: EyeFold,
        window: RetainedQuickViewport,
    ) -> Result<Self, HardcopySourceError> {
        validate_eye(&fold)?;
        window.validate()?;
        self.eye = fold;
        self.eye_window = window;
        Ok(self)
    }

    /// Print the Smith chart as the sheet reads it.
    pub fn with_smith(mut self, smith: QuickSmithSettings) -> Result<Self, HardcopySourceError> {
        smith.validate()?;
        self.smith = smith;
        Ok(self)
    }

    /// Print a table sheet's tables, and a plot's card figures, in the
    /// words the sheet showed them in.
    pub fn with_sheet_reading(
        mut self,
        sheet: QuickSheetReading,
    ) -> Result<Self, HardcopySourceError> {
        sheet.validate()?;
        self.sheet = sheet;
        Ok(self)
    }

    pub(super) fn histogram_mode(&self) -> HistogramDisplayMode {
        match self.histogram_mode {
            PreparedHistogramMode::Count => HistogramDisplayMode::Count,
            PreparedHistogramMode::Pdf => HistogramDisplayMode::Pdf,
            PreparedHistogramMode::Cdf => HistogramDisplayMode::Cdf,
            PreparedHistogramMode::Percent => HistogramDisplayMode::Percent,
        }
    }
}

fn validate_eye(fold: &EyeFold) -> Result<(), HardcopySourceError> {
    let clock = fold.clock.as_ref();
    validate_optional_label("eye signal", fold.source.as_deref(), DISPLAY_NAME_LIMIT)?;
    validate_optional_label(
        "eye clock",
        clock.map(|clock| clock.signal.as_str()),
        DISPLAY_NAME_LIMIT,
    )?;
    let period = match fold.timebase {
        EyeTimebase::Auto => None,
        EyeTimebase::Explicit { unit_interval } => Some(unit_interval),
    };
    if period.is_some_and(|period| !(period.is_finite() && period > 0.0))
        || [fold.offset, clock.map(|clock| clock.threshold)]
            .into_iter()
            .flatten()
            .any(|value| !value.is_finite())
    {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(
            "the eye is folded by a number that is not finite".to_owned(),
        ));
    }
    Ok(())
}

fn validate_optional_label(
    field: &'static str,
    value: Option<&str>,
    maximum_bytes: usize,
) -> Result<(), HardcopySourceError> {
    if let Some(value) = value {
        validate_label(field, value, maximum_bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_worker_controls_round_trip_and_validate_the_viewport() {
        for mode in HistogramDisplayMode::ALL {
            let prepared = ResultsQuickViewPresentation::try_new(
                ResultViewer::Hist,
                RetainedQuickViewOverlays::default(),
                QuickHistogramSettings {
                    x: Some((1e-15, 2e-15)),
                    y: Some((0.0, 100.0)),
                    selected: 0,
                    measurement: Some("gain".to_owned()),
                    bin_count: 20,
                    custom_range: false,
                    custom_min: 0.0,
                    custom_max: 1.0,
                    mode,
                },
            )
            .unwrap();
            let bytes = serde_json::to_vec(&prepared).unwrap();
            let restored = serde_json::from_slice::<ResultsQuickViewPresentation>(&bytes).unwrap();
            restored.validate().unwrap();
            assert_eq!(restored.histogram_mode(), mode);
            assert_eq!(restored.histogram_measurement.as_deref(), Some("gain"));
            assert_eq!(restored.histogram_x, Some((1e-15, 2e-15)));
            assert_eq!(restored.histogram_y, Some((0.0, 100.0)));

            let mut legacy = serde_json::to_value(&prepared).unwrap();
            legacy
                .as_object_mut()
                .unwrap()
                .remove("histogram_measurement");
            legacy.as_object_mut().unwrap().remove("histogram_x");
            legacy.as_object_mut().unwrap().remove("histogram_y");
            let restored = serde_json::from_value::<ResultsQuickViewPresentation>(legacy).unwrap();
            restored.validate().unwrap();
            assert_eq!(restored.histogram_measurement, None);
            assert_eq!(restored.histogram_x, None);
            assert_eq!(restored.histogram_y, None);

            for range in [
                (2.0, 1.0),
                (1.0, 1.0),
                (0.0, f64::INFINITY),
                (-f64::MAX, f64::MAX),
            ] {
                let mut invalid = prepared.clone();
                invalid.histogram_x = Some(range);
                assert!(invalid.validate().is_err());
            }
        }
    }
}
