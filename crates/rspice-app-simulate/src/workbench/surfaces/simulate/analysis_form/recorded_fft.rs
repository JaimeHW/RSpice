//! The recorded-FFT form: one control per field of the engine's `.fft` card.
//!
//! The two choosers exist so an unrepresentable request cannot be typed. The
//! engine's rule for `NP` is a power of two in `4 ..= 1048576`, so the lengths
//! are offered rather than parsed; the window list is the engine's own enum,
//! spelled with the card keyword, so the control and the card are the same
//! word. Gaussian and Kaiser windows expose the engine's `ALFA` parameter.

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::simulation::config::{FFT_WINDOWS, fft_point_counts, window_keyword};
use crate::simulation::plan::FftDraft;

use crate::quantity::{QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale};

use super::{FormNames, design_name_row, field_advisory, hinted_quantity_input_row, sub_header};

/// The three `FORMAT=` positions. Index 0 writes no keyword at all, which is
/// the engine's own `Option<FftFormat>`: the mode decides.
const FORMATS: [&str; 3] = ["Mode default", "NORM", "UNORM"];

fn format_index(draft: &FftDraft) -> usize {
    match draft.format.trim() {
        "NORM" => 1,
        "UNORM" => 2,
        _ => 0,
    }
}

/// Render the recorded-FFT fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut FftDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    design_name_row(
        ui,
        "Output",
        DesignNameKind::Signal,
        false,
        &mut setup.output,
        names,
    );
    hinted_quantity_input_row(
        ui,
        "From",
        "0",
        &mut setup.start,
        QuantityInputKind::Time,
        policy,
        locale,
    );
    hinted_quantity_input_row(
        ui,
        "To",
        "transient stop",
        &mut setup.stop,
        QuantityInputKind::Time,
        policy,
        locale,
    );

    let counts = fft_point_counts();
    let labels = counts
        .iter()
        .map(|points| points.to_string())
        .collect::<Vec<_>>();
    let options = labels.iter().map(String::as_str).collect::<Vec<_>>();
    let mut selected = counts
        .iter()
        .position(|points| *points == setup.points)
        .unwrap_or(0);
    // "Samples", not "Points": the product bars a bare `Points` row on a
    // form with no graded sweep (`every_graded_sweep_form_names_what_a_point_is`),
    // because in two sweep modes out of three it is a false unit. This is the
    // engine's `NP`, a count of uniform time samples, and says so.
    if super::choice_row(ui, "Samples", &options, &mut selected) {
        // The number, never the index: a chooser position is not a request.
        setup.points = counts[selected];
    }

    let window_labels = FFT_WINDOWS.map(window_keyword);
    let mut window = FFT_WINDOWS
        .iter()
        .position(|candidate| window_keyword(*candidate).eq_ignore_ascii_case(setup.window.trim()))
        .unwrap_or(0);
    if super::choice_row(ui, "Window", &window_labels, &mut window) {
        setup.window = window_keyword(FFT_WINDOWS[window]).to_owned();
    }

    if setup.uses_shape_parameter() {
        super::hinted_input_row(
            ui,
            "ALFA",
            &mut setup.alfa,
            "Gaussian or Kaiser shape, 1 to 20; empty uses 3",
        );
    }

    let mut format = format_index(setup);
    if super::choice_row(ui, "Format", &FORMATS, &mut format) {
        setup.format = match format {
            1 => "NORM".to_owned(),
            2 => "UNORM".to_owned(),
            _ => String::new(),
        };
    }

    sub_header(ui, "Metric band");
    hinted_quantity_input_row(
        ui,
        "Fundamental",
        "bin 1",
        &mut setup.fundamental,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    hinted_quantity_input_row(
        ui,
        "Band from",
        "bin 1",
        &mut setup.fmin,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    hinted_quantity_input_row(
        ui,
        "Band to",
        "Nyquist",
        &mut setup.fmax,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    // Refused in the engine's own words, where the field is typed. The card
    // it writes is the editor's Netlist line.
    if let Err(error) = setup.to_request() {
        field_advisory(ui, &error);
    }
}
