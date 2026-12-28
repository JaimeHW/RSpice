//! The spectrum sheet's bar: the signal, the window and its β and the
//! amplitude, with the record, its samples and what the figures are measured
//! over behind Display, as ViVA's spectrum assistant and Eldo's FFT set them.
//! A bar short of room narrows its selects to their values first; one too
//! narrow for every control even so folds the amplitude, then the window,
//! into the Display menu, so nothing runs under the export button.

use egui::Ui;
use rspice_results::fft::settings::{
    MAX_SPECTRUM_AVERAGES, SPECTRUM_HARMONICS, SPECTRUM_PADDING, SpectrumAmplitude, SpectrumBand,
    SpectrumResampling, SpectrumSampling, SpectrumScale, SpectrumSettings, SpectrumWindow,
};
use rspice_results::fft::window::KaiserBeta;
use rspice_results::number_format::typed::FieldUnit;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens;
use rspice_ui_kit::widgets::{Button, select_value_width, select_with_response};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::super::FftState;
use super::super::pipeline::{MAX_REFERENCE_RESAMPLE_POINTS, MIN_FFT_SAMPLES};
use crate::chrome::bars::bar_label;
use crate::quantity_field::{QuantityField, RowRefusal};

/// Width of the source, window and amplitude selects while the bar has
/// room: the longest choice of the window's, so the three stand at one
/// width.
const SELECT_WIDTH: f32 = 140.0;
/// Width of a number typed in the bar or the Display menu.
const NUMBER_WIDTH: f32 = 72.0;
/// Width of a quantity typed in the Display menu, with its unit.
const QUANTITY_WIDTH: f32 = 88.0;
/// The source select's first entry: follow the plot.
const AS_PLOTTED: &str = "As plotted";
/// The gap between two groups of the bar.
const GROUP_GAP: f32 = 8.0;
/// What the Display button is taken to need before it was first drawn.
const DISPLAY_WIDTH_GUESS: f32 = 80.0;

/// What the reader may take a record from: the A and B cursors on the
/// transient, when both are placed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecordCursors {
    pub a: Option<f64>,
    pub b: Option<f64>,
}

impl RecordCursors {
    fn record(self) -> Option<(f64, f64)> {
        let (a, b) = (self.a?, self.b?);
        (a.is_finite() && b.is_finite() && a != b).then(|| (a.min(b), a.max(b)))
    }
}

/// The sheet's controls, left in its bar. `sources` are the signals the
/// analysis saved, in the order it saved them. Returns the settings the
/// reader set, when they changed one, for the host to keep in the sheet's
/// view.
pub fn domain_bar(
    ui: &mut Ui,
    fft: &FftState,
    sources: &[String],
    cursors: RecordCursors,
    quantities: QuantityPresentationPolicy,
) -> Option<SpectrumSettings> {
    let before = fft.settings();
    let mut settings = before.clone();
    let shown = fft.source().unwrap_or(AS_PLOTTED);
    let fold = Fold::measure(ui, &settings, shown);

    bar_label(ui, "Source");
    let mut names = Vec::with_capacity(sources.len() + 1);
    names.push(AS_PLOTTED.to_owned());
    names.extend(sources.iter().cloned());
    let source = select_with_response(
        ui,
        "rspice.fft.source",
        "Source",
        shown,
        &names,
        SELECT_WIDTH,
    );
    if settings.source.is_none() {
        source.response.on_hover_text(
            "Follows the plot: the first voltage plotted, or the first signal where no voltage is.",
        );
    }
    if let Some(picked) = source.picked {
        settings.source = (picked > 0).then(|| names[picked].clone());
    }

    if !fold.window {
        ui.add_space(GROUP_GAP);
        bar_label(ui, "Window");
        window_controls(ui, &mut settings);
    }
    if !fold.amplitude {
        ui.add_space(GROUP_GAP);
        bar_label(ui, "Normalization");
        amplitude_select(ui, &mut settings);
    }

    ui.add_space(GROUP_GAP);
    let held = fft.source_cache.as_ref().map(|source| source.record);
    let frequency = FieldUnit::shown("Hz", quantities);
    display_menu(ui, &mut settings, cursors, held, fold, &frequency);
    (settings != before && settings.validate().is_ok()).then_some(settings)
}

/// Which of the bar's groups stand in the Display menu for want of room.
#[derive(Debug, Clone, Copy, Default)]
struct Fold {
    window: bool,
    amplitude: bool,
}

impl Fold {
    /// What the bar's groups need against the width it has, with each
    /// select as narrow as the bar narrows it before anything folds: the
    /// width its value `source`, window or amplitude needs. The Display
    /// button is measured as it was last drawn.
    fn measure(ui: &Ui, settings: &SpectrumSettings, source: &str) -> Self {
        let gap = ui.spacing().item_spacing.x;
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let words = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                .size()
                .x
                + gap
        };
        let select = |value: &str| select_value_width(ui, value).min(SELECT_WIDTH) + gap;
        let source = words("Source") + select(source);
        let mut window = GROUP_GAP + words("Window") + select(settings.window.label());
        if settings.window == SpectrumWindow::Kaiser {
            window += 4.0 + words("β") + NUMBER_WIDTH * 0.66 + gap;
        }
        let amplitude =
            GROUP_GAP + words("Normalization") + select(amplitude_label(settings.amplitude));
        let display = GROUP_GAP
            + ui.data(|data| data.get_temp::<f32>(display_width_id(ui)))
                .unwrap_or(DISPLAY_WIDTH_GUESS);
        let room = ui.available_width();
        let amplitude_folds = room < source + window + amplitude + display;
        Self {
            window: amplitude_folds && room < source + window + display,
            amplitude: amplitude_folds,
        }
    }
}

fn display_width_id(ui: &Ui) -> egui::Id {
    ui.id().with("rspice.fft.display-width")
}

/// The window select, and the Kaiser window's β beside it.
fn window_controls(ui: &mut Ui, settings: &mut SpectrumSettings) {
    let windows = SpectrumWindow::ALL
        .iter()
        .map(|window| window.label().to_owned())
        .collect::<Vec<_>>();
    let window = select_with_response(
        ui,
        "rspice.fft.window",
        "Window",
        settings.window.label(),
        &windows,
        SELECT_WIDTH,
    );
    if let Some(picked) = window.picked {
        settings.window = SpectrumWindow::ALL[picked];
    }
    if settings.window == SpectrumWindow::Kaiser {
        ui.add_space(4.0);
        bar_label(ui, "β");
        ui.add_sized(
            [NUMBER_WIDTH * 0.66, ui.spacing().interact_size.y],
            egui::DragValue::new(&mut settings.kaiser_beta)
                .range(0.0..=KaiserBeta::MAX)
                .speed(0.25)
                .max_decimals(2),
        )
        .on_hover_text(format!(
            "The Kaiser window's β. At {} its sidelobes sit below double-precision rounding",
            KaiserBeta::DEFAULT.get()
        ));
    }
}

/// Whether a line's level reads its peak or its rms amplitude.
fn amplitude_select(ui: &mut Ui, settings: &mut SpectrumSettings) {
    let amplitudes = [
        crate::fft::data::SpectrumNormalization::Peak,
        crate::fft::data::SpectrumNormalization::Rms,
    ];
    let amplitude_names = amplitudes
        .iter()
        .map(|amplitude| amplitude.display_name().to_owned())
        .collect::<Vec<_>>();
    let amplitude = select_with_response(
        ui,
        "rspice.fft.normalization",
        "Normalization",
        amplitude_label(settings.amplitude),
        &amplitude_names,
        SELECT_WIDTH,
    );
    if let Some(picked) = amplitude.picked {
        settings.amplitude = SpectrumAmplitude::ALL[picked];
    }
}

/// What the amplitude select reads for `amplitude`.
fn amplitude_label(amplitude: SpectrumAmplitude) -> &'static str {
    match amplitude {
        SpectrumAmplitude::Peak => crate::fft::data::SpectrumNormalization::Peak.display_name(),
        SpectrumAmplitude::Rms => crate::fft::data::SpectrumNormalization::Rms.display_name(),
    }
}

/// The record, its samples and what the figures are measured over: the
/// settings a reader sets once per measurement, behind one menu.
fn display_menu(
    ui: &mut Ui,
    settings: &mut SpectrumSettings,
    cursors: RecordCursors,
    held: Option<(f64, f64)>,
    fold: Fold,
    frequency: &FieldUnit,
) {
    let display = Button::new("Display")
        .menu()
        .accessible_label("Spectrum display options")
        .show(ui);
    let width = display.rect.width();
    ui.data_mut(|data| data.insert_temp(display_width_id(ui), width));
    rspice_ui_kit::widgets::menu_popup(&display)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            egui::Grid::new("rspice.fft.display")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    if fold.window {
                        bar_label(ui, "Window");
                        ui.horizontal(|ui| window_controls(ui, settings));
                        ui.end_row();
                    }
                    if fold.amplitude {
                        bar_label(ui, "Normalization");
                        amplitude_select(ui, settings);
                        ui.end_row();
                    }
                    record_rows(ui, settings, cursors, held);
                    sampling_rows(ui, settings);
                    measurement_rows(ui, settings, frequency);
                    drawing_rows(ui, settings);
                });
        });
}

fn record_rows(
    ui: &mut Ui,
    settings: &mut SpectrumSettings,
    cursors: RecordCursors,
    held: Option<(f64, f64)>,
) {
    bar_label(ui, "Record");
    ui.horizontal(|ui| {
        let mut whole = settings.record.is_none();
        if ui
            .checkbox(&mut whole, "Whole run")
            .on_hover_text("One period from the run's first sample to its last")
            .changed()
        {
            // Typing a record starts from the one the spectrum read.
            settings.record = if whole { None } else { held };
        }
        let from = cursors.record();
        let button = ui
            .add_enabled(from.is_some(), egui::Button::new("From A–B"))
            .on_hover_text("The record between the transient's A and B cursors")
            .on_disabled_hover_text("Place the A and B cursors on the transient first");
        if button.clicked() {
            settings.record = from;
        }
    });
    ui.end_row();
    if let Some((start, stop)) = settings.record.as_mut() {
        bar_label(ui, "Start, stop");
        let unit = FieldUnit::new("s");
        let in_order = |start: f64, stop: f64| {
            if start < stop {
                Ok(())
            } else {
                Err("The record has to start before it stops.".to_owned())
            }
        };
        let mut refused = RowRefusal::default();
        ui.horizontal(|ui| {
            let typed = quantity("record.start", "Record start", Some(*start), &unit)
                .may_be_empty("0 s")
                .show(ui, |typed| in_order(typed.unwrap_or(0.0), *stop));
            if let Some(typed) = refused.note(typed) {
                *start = typed.unwrap_or(0.0);
            }
            let typed = quantity("record.stop", "Record stop", Some(*stop), &unit)
                .show(ui, |typed| in_order(*start, typed.unwrap_or(*stop)));
            if let Some(Some(typed)) = refused.note(typed) {
                *stop = typed;
            }
        });
        ui.end_row();
        refused.in_grid(ui);
    }
}

/// A field of the Display menu for `value`.
fn quantity<'a>(
    id: &str,
    label: &'a str,
    value: Option<f64>,
    unit: &'a FieldUnit,
) -> QuantityField<'a> {
    let id = egui::Id::new("rspice.fft").with(id);
    QuantityField::new(id, label, value, unit, QUANTITY_WIDTH)
}

fn sampling_rows(ui: &mut Ui, settings: &mut SpectrumSettings) {
    let mut refused = RowRefusal::default();
    bar_label(ui, "Samples");
    ui.horizontal(|ui| {
        let mut mode = match settings.sampling {
            SpectrumSampling::Auto => 0,
            SpectrumSampling::Count(_) => 1,
            SpectrumSampling::Rate(_) => 2,
        };
        let before = mode;
        ui.radio_value(&mut mode, 0, "Auto")
            .on_hover_text("As many as the record holds, resampled onto a uniform grid");
        ui.radio_value(&mut mode, 1, "Count");
        ui.radio_value(&mut mode, 2, "Rate");
        if mode != before {
            settings.sampling = match mode {
                1 => SpectrumSampling::Count(4096),
                2 => SpectrumSampling::Rate(1.0e6),
                _ => SpectrumSampling::Auto,
            };
        }
        match &mut settings.sampling {
            SpectrumSampling::Count(count) => {
                ui.add_sized(
                    [NUMBER_WIDTH, ui.spacing().interact_size.y],
                    egui::DragValue::new(count)
                        .range(MIN_FFT_SAMPLES..=MAX_REFERENCE_RESAMPLE_POINTS)
                        .speed(16.0),
                );
            }
            SpectrumSampling::Rate(rate) => {
                let unit = FieldUnit::new("Hz");
                let typed = quantity("rate", "Sample rate", Some(*rate), &unit)
                    .show(ui, |typed| above_zero(typed, "The sample rate", &unit));
                if let Some(Some(typed)) = refused.note(typed) {
                    *rate = typed;
                }
            }
            SpectrumSampling::Auto => {}
        }
    });
    ui.end_row();
    refused.in_grid(ui);

    bar_label(ui, "Resampling");
    ui.horizontal(|ui| {
        ui.radio_value(
            &mut settings.resampling,
            SpectrumResampling::Interpolate,
            "Interpolate",
        );
        ui.radio_value(
            &mut settings.resampling,
            SpectrumResampling::SampleAndHold,
            "Sample and hold",
        );
    });
    ui.end_row();

    bar_label(ui, "Padding");
    ui.horizontal(|ui| {
        for factor in SPECTRUM_PADDING {
            ui.radio_value(&mut settings.padding, factor, format!("×{factor}"));
        }
    })
    .response
    .on_hover_text(
        "Zeros appended to draw the spectrum on a finer grid; the figures read the record",
    );
    ui.end_row();

    bar_label(ui, "Averages");
    ui.add_sized(
        [NUMBER_WIDTH, ui.spacing().interact_size.y],
        egui::DragValue::new(&mut settings.averages)
            .range(1..=MAX_SPECTRUM_AVERAGES)
            .speed(0.1),
    )
    .on_hover_text("Equal records the record is cut into, whose powers are averaged");
    ui.end_row();
}

/// Whether a field takes `typed` for `what`, which stands above zero.
fn above_zero(typed: Option<f64>, what: &str, unit: &FieldUnit) -> Result<(), String> {
    if typed.is_none_or(|typed| typed > 0.0) {
        Ok(())
    } else {
        Err(format!("{what} has to be above 0 {}.", unit.symbol()))
    }
}

fn measurement_rows(ui: &mut Ui, settings: &mut SpectrumSettings, frequency: &FieldUnit) {
    bar_label(ui, "Fundamental");
    let mut refused = RowRefusal::default();
    let typed = quantity(
        "fundamental",
        "Fundamental",
        settings.fundamental,
        frequency,
    )
    .may_be_empty("largest tone")
    .show(ui, |typed| above_zero(typed, "The fundamental", frequency));
    if let Some(typed) = refused.note(typed) {
        settings.fundamental = typed;
    }
    ui.end_row();
    refused.in_grid(ui);

    bar_label(ui, "Harmonics");
    ui.add_sized(
        [NUMBER_WIDTH, ui.spacing().interact_size.y],
        egui::DragValue::new(&mut settings.harmonics)
            .range(SPECTRUM_HARMONICS)
            .speed(0.2)
            .prefix("HD2–HD"),
    );
    ui.end_row();

    bar_label(ui, "Signal bins");
    ui.horizontal(|ui| {
        let mut auto = settings.signal_bins.is_none();
        if ui
            .checkbox(&mut auto, "Main lobe")
            .on_hover_text("The bins either side of a tone the window's main lobe spans")
            .changed()
        {
            settings.signal_bins = if auto { None } else { Some(3) };
        }
        if let Some(bins) = settings.signal_bins.as_mut() {
            ui.add_sized(
                [NUMBER_WIDTH * 0.66, ui.spacing().interact_size.y],
                egui::DragValue::new(bins).range(0..=64).speed(0.1),
            );
        }
    });
    ui.end_row();

    bar_label(ui, "Band");
    let mut refused = RowRefusal::default();
    let check = |band: SpectrumBand| {
        if band.from < 0.0 {
            Err(format!(
                "The band starts at 0 {} or above.",
                frequency.symbol()
            ))
        } else if band.is_valid() {
            Ok(())
        } else {
            Err("The band has to start below its end.".to_owned())
        }
    };
    ui.horizontal(|ui| {
        let band = &mut settings.band;
        let from = (band.from > 0.0).then_some(band.from);
        let start = |typed: Option<f64>| SpectrumBand {
            from: typed.unwrap_or(0.0),
            to: band.to,
        };
        let typed = quantity("band.low", "Band start", from, frequency)
            .may_be_empty("DC")
            .show(ui, |typed| check(start(typed)));
        if let Some(typed) = refused.note(typed) {
            *band = start(typed);
        }
        let end = |to: Option<f64>| SpectrumBand {
            from: band.from,
            to,
        };
        let typed = quantity("band.high", "Band end", band.to, frequency)
            .may_be_empty("Nyquist")
            .show(ui, |typed| check(end(typed)));
        if let Some(typed) = refused.note(typed) {
            *band = end(typed);
        }
    })
    .response
    .on_hover_text(
        "The band the noise, distortion and spurs are counted over; an empty end is open",
    );
    ui.end_row();
    refused.in_grid(ui);
}

fn drawing_rows(ui: &mut Ui, settings: &mut SpectrumSettings) {
    bar_label(ui, "Scale");
    ui.horizontal(|ui| {
        for scale in SpectrumScale::ALL {
            ui.radio_value(&mut settings.scale, scale, scale.label());
        }
    });
    ui.end_row();

    bar_label(ui, "Axes");
    ui.horizontal(|ui| {
        ui.checkbox(&mut settings.log_frequency, "Log frequency");
        ui.checkbox(&mut settings.phase, "Phase");
    });
    ui.end_row();
}
