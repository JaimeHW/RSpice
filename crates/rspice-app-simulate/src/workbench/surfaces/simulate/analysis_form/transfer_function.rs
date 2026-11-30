//! The transfer-function form: the two ports of the transfer, what the design
//! itself offers for them, and which derived quantities the run reports. Its
//! Sweep row runs it at DC (the SPICE transfer function, gain and the two
//! resistances) or over a frequency band (Spectre's `xf`: the transfer from
//! every independent source, so the band replaces the input source).
//!
//! The ports are the same two quantities the noise form asks for — one
//! independent source in, one measured expression out — so they are named the
//! same way: typed, picked from every one the design holds, or picked on the
//! schematic.

use egui::Ui;

use crate::simulation::dialog::XfDialogState;
use rspice_simulation::runner::TfRunConfig;

use rspice_simulation_contract::design_names::DesignNameKind;

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, action_line, action_line_enabled,
    choice_row, design_name_row, enabled_choice_row, field_advisory, field_note,
};

pub(super) const XF_FIELD_LABELS: [&str; 8] = [
    "Input source",
    "Output expression",
    "Sweep",
    "Transfer gain",
    "Input resistance",
    "Output resistance",
    "Normalize",
    "Accuracy",
];

/// What the Sweep row offers: one DC point, or a frequency band.
pub(super) const XF_SWEEPS: &[&str] = &["DC", "Frequency"];

/// The action that fills the two fields above it from the design's own deck.
pub(super) const XF_INFER_LABEL: &str = "Infer from deck";

pub(super) const XF_NORMALIZATION_CHOICES: &[&str] =
    &["Disabled", "Relative to nominal", "Per source unit"];

pub(super) const XF_ACCURACY_CHOICES: &[&str] = &["Fast", "Balanced", "Accurate", "Robust"];

/// The design's own answer to the transfer-function form's two ports.
///
/// A pre-fill, not a run. Pressing this writes the deck's only independent
/// source and the node that source does not connect to into the two fields
/// above, where both stay editable and the reader still presses Run — which is
/// the whole reason a positional guess at the output is acceptable here and was
/// not acceptable in the PAC, PXF and PNOISE runners that ran on one.
///
/// When the deck names no single obvious pair the action is offered and
/// refused, with the reason in its place: a button whose only answer is a
/// refusal teaches nothing, and a button that has silently vanished teaches
/// less.
///
/// The note retires itself. It says what the deck offers only while the form
/// does not already say it, so a reader who has pressed the action — or typed
/// the same two names — is not told a third time.
pub(super) fn xf_inference_action(
    ui: &mut Ui,
    setup: &mut crate::simulation::dialog::XfDialogState,
    inference: Option<&Result<TfRunConfig, String>>,
) {
    // `None` is "not measured", which only a caller that painted this form
    // without resolving a design can produce. There is nothing honest to say
    // about a deck nobody read.
    let Some(inference) = inference else {
        return;
    };
    match inference {
        Ok(config) => {
            if action_line(ui, XF_INFER_LABEL) {
                setup.input_source.clone_from(&config.input_source);
                setup
                    .output_expression
                    .clone_from(&config.output_expression);
            }
            if setup.input_source != config.input_source
                || setup.output_expression != config.output_expression
            {
                field_note(
                    ui,
                    &format!(
                        "This design offers input {} and output {}.",
                        config.input_source, config.output_expression
                    ),
                );
            }
        }
        Err(reason) => {
            action_line_enabled(ui, XF_INFER_LABEL, false);
            field_advisory(ui, reason);
        }
    }
}

/// Render the transfer-function fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut XfDialogState,
    names: FormNames<'_>,
    tf_inference: Option<&Result<TfRunConfig, String>>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    // The output is an expression, not a node: `V(node)`, `V(node,ref)` or
    // `I(element)`, so the field offers each net as the voltage measured
    // there and each part as the current through it.
    if !setup.swept {
        design_name_row(
            ui,
            XF_FIELD_LABELS[0],
            DesignNameKind::Source,
            false,
            &mut setup.input_source,
            names,
        );
    }
    design_name_row(
        ui,
        XF_FIELD_LABELS[1],
        DesignNameKind::Signal,
        false,
        &mut setup.output_expression,
        names,
    );
    if !setup.swept {
        xf_inference_action(ui, setup, tf_inference);
    }
    let mut sweep = usize::from(setup.swept);
    if choice_row(ui, XF_FIELD_LABELS[2], XF_SWEEPS, &mut sweep) {
        setup.swept = sweep == 1;
    }
    if setup.swept {
        // The AC form's own band rows: one sweep vocabulary, one look.
        super::ac::fields(ui, &mut setup.band, policy, locale);
    } else {
        enabled_choice_row(ui, XF_FIELD_LABELS[3], &mut setup.transfer_gain);
        enabled_choice_row(ui, XF_FIELD_LABELS[4], &mut setup.input_resistance);
        enabled_choice_row(ui, XF_FIELD_LABELS[5], &mut setup.output_resistance);
        choice_row(
            ui,
            XF_FIELD_LABELS[6],
            XF_NORMALIZATION_CHOICES,
            &mut setup.normalization_idx,
        );
    }
    choice_row(
        ui,
        XF_FIELD_LABELS[7],
        XF_ACCURACY_CHOICES,
        &mut setup.accuracy_idx,
    );
}
