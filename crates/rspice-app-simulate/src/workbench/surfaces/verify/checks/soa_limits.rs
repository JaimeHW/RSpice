//! The plan's safe-operating-area limits, set up where their checks are read.
//!
//! The limits are the plan's, not an analysis's: every transient in the plan
//! is checked against them over its own window, and each check's rows come
//! back to this view. An edit commits as one plan change, by the same rule as
//! an analysis form: a typed field commits when it lets go, a switch at once,
//! and text that does not read stays in its field with the reason.

use egui::Ui;

use crate::quantity::{QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale};
use crate::simulation::dialog::SoaDialogState;
use crate::simulation::dialog::soa::{SoaEnvelopeDraft, SoaRuleDraft};
use crate::state::VerificationPage;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use crate::workbench::state::SoaLimitsDraft;
use crate::workbench::surfaces::simulate::analysis_form::{
    action_line, choice_row, field_note, input_row, input_row_enabled, quantity_input_row,
    sub_header, switch_row,
};

/// Draw the limits and commit what they hold once a field lets go.
pub(super) fn editor(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let committed = cx.model.sim_setup.soa_checks.clone();
    let held = cx.state.verification.checks_soa_draft.take();
    let mut working = held
        .as_ref()
        .map_or_else(|| committed.clone(), |draft| draft.limits.clone());
    let policy = cx.model.preferences.quantity_presentation_policy();
    let locale = cx.wb.number_locale;
    if let Some(refusal) = held.as_ref().and_then(|draft| draft.refusal.as_deref()) {
        let _ = crate::ui::widgets::problem_line(ui, crate::ui::widgets::Problem::Failure, refusal);
    }
    egui::ScrollArea::vertical()
        .id_salt("verify.checks.soa_limits")
        .auto_shrink([false, false])
        .show(ui, |ui| fields(ui, &mut working, policy, locale));

    // A field holds the keyboard: what is typed stays here until it lets go.
    if ui.ctx().memory(|memory| memory.focused().is_some()) {
        let refusal = held
            .filter(|draft| draft.limits == working)
            .and_then(|draft| draft.refusal);
        cx.state.verification.checks_soa_draft = Some(SoaLimitsDraft {
            limits: working,
            refusal,
        });
        return;
    }
    // Refused once, and not changed since: not refused again every frame.
    if let Some(draft) = held.filter(|draft| draft.refusal.is_some() && draft.limits == working) {
        cx.state.verification.checks_soa_draft = Some(draft);
        return;
    }
    if working == committed {
        return;
    }
    if let Err(refusal) = commit(cx, working.clone()) {
        cx.state.verification.checks_soa_draft = Some(SoaLimitsDraft {
            limits: working,
            refusal: Some(refusal),
        });
    }
}

/// Make `limits` the plan's SOA limits, as one plan change: one revision,
/// one receipt, one step of the setup's history. Limits that do not read are
/// refused and change nothing.
pub(crate) fn commit(
    cx: &mut Cx<'_, SimulateFeature>,
    limits: Option<SoaDialogState>,
) -> Result<(), String> {
    if let Some(problem) = limits.as_ref().and_then(SoaDialogState::limits_problem) {
        return Err(problem);
    }
    let mut candidate = cx.model.sim_setup.clone();
    let detail = if limits.is_some() {
        "Updated the SOA limits every transient is checked against."
    } else {
        "Stopped checking transients against SOA limits."
    };
    candidate.soa_checks = limits;
    let receipt = candidate
        .commit_active_plan_configuration_change(detail)
        .map_err(|error| error.to_string())?;
    let before = cx.model.setup_snapshot(SetupParts::SOA_CHECKS);
    cx.model.sim_setup = candidate;
    cx.model
        .record_setup_change(VerificationPage::Checks.label(), before);
    invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(())
}

/// The limits' fields: whether transients are checked, then the default
/// voltage limits and the scoped rules. Each bound is greyed by the check
/// that reads it, so a limit can never be typed into a check that is off.
fn fields(
    ui: &mut Ui,
    limits: &mut Option<SoaDialogState>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let mut on = limits.is_some();
    if switch_row(ui, "Check each transient", &mut on) {
        *limits = on.then(|| {
            let mut limits = SoaDialogState::default();
            limits.ensure_initialized();
            limits
        });
    }
    let Some(setup) = limits else {
        field_note(
            ui,
            "On, every transient in the plan is checked against these limits over its own window, and each check is a row of this view.",
        );
        return;
    };
    field_note(
        ui,
        "Each transient is checked over its own window. Output reporting times affect waveform plots and export; the checks and the detailed stress history retain every solver sample.",
    );
    input_row(ui, "Devices", &mut setup.devices);
    input_row(ui, "Models", &mut setup.models);
    field_note(
        ui,
        "Optional exact names separated by spaces. Empty selects all. Subcircuit devices use X1.M1 (or X1:M1); local models use CELL::NM.",
    );
    sub_header(ui, "Severity thresholds");
    input_row(ui, "Warning above (% of limit)", &mut setup.warning_percent);
    input_row(
        ui,
        "Critical above (% of limit)",
        &mut setup.critical_percent,
    );
    field_note(
        ui,
        "Leave blank to disable that severity band. Warning accepts 0–100%; critical accepts 100% or higher. Values above the actual limit produce a violation when the rule's duration policy qualifies the excursion. These thresholds apply to every rule, including imported and temperature-derated limits.",
    );
    switch_row(
        ui,
        "Import model voltage ratings",
        &mut setup.import_model_voltage_ratings,
    );
    field_note(
        ui,
        "Uses authored voltage ratings from the selected native BSIM3/4 (including BSIM3 LEVEL=9), VDMOS, Gummel–Poon or VBIC BJT, or diode model. Imported ratings replace matching default checks; scoped rules can override them. Current, power and temperature ratings require separate rules. Devices without voltage ratings keep their enabled defaults; unsupported rated models report an error.",
    );
    switch_row(ui, "Check Vgs", &mut setup.check_vgs_max);
    input_row_enabled(ui, "Max Vgs", &mut setup.max_vgs, setup.check_vgs_max);
    switch_row(ui, "Check Vds", &mut setup.check_vds_max);
    input_row_enabled(ui, "Max Vds", &mut setup.max_vds, setup.check_vds_max);
    switch_row(ui, "Check Vbe", &mut setup.check_vbe_max);
    input_row_enabled(ui, "Max Vbe", &mut setup.max_vbe, setup.check_vbe_max);
    switch_row(ui, "Check Vce", &mut setup.check_vce_max);
    input_row_enabled(ui, "Max Vce", &mut setup.max_vce, setup.check_vce_max);
    sub_header(ui, "Scoped device rules");
    field_note(
        ui,
        "Extra rules override matching defaults within their scope. Positive/negative limits use the named terminal order and replace only that side of a default magnitude limit. Empty scope selects all applicable devices; repeated explicit constraints are rejected.",
    );
    field_note(
        ui,
        "Vgs = V(g) − V(s), Vds = V(d) − V(s), Vgd = V(g) − V(d); BJT voltages follow the same named-terminal order. Id/Ig/Is and Ic/Ib/Ie are positive into drain/gate/source and collector/base/emitter, including accepted transient displacement current. With intrinsic voltage off, Vbs/Vbd/Vgb use the external bulk/body contact. Bulk current always measures that external contact. Ves/Ved/Vge and back-gate current use the SOI back gate/substrate electrode; floating internal body states are not external terminals. BJT substrate rules use an explicit electrical substrate pin, never a thermal pin. Diode Vak = V(anode) − V(cathode); Ia is positive into the anode. Enter a nonnegative magnitude for directional limits; zero forbids that polarity.",
    );
    field_note(
        ui,
        "Temperature limits are entered in °C; results use absolute kelvin. The check observes the temperature used by the model, including self-heating only where the model implements it.",
    );
    field_note(
        ui,
        "Power checks use the model's positive conductive power, including series-resistor loss. Capacitor energy storage and release are excluded. The model determines which physical losses are represented.",
    );
    let mut remove = None;
    for (index, rule) in setup.rules.iter_mut().enumerate() {
        ui.push_id(("soa-rule", index), |ui| {
            sub_header(ui, &format!("Rule {}", index + 1));
            choice_row(
                ui,
                "Parameter",
                &SoaRuleDraft::PARAMETER_LABELS,
                &mut rule.parameter,
            );
            quantity_input_row(
                ui,
                "Duration threshold",
                &mut rule.minimum_duration,
                QuantityInputKind::Time,
                policy,
                locale,
            );
            field_note(ui, "Blank reports every exceedance. With a threshold, unqualified excursions remain warnings when warnings are enabled. Crossings are linearly interpolated within the checked time window; each complete excursion is classified after the run.");
            ui.add_enabled_ui(!rule.minimum_duration.trim().is_empty(), |ui| {
                switch_row(
                    ui,
                    "Accumulate repeated excursions",
                    &mut rule.cumulative_duration,
                );
                if rule.cumulative_duration {
                    quantity_input_row(
                        ui,
                        "Recovery time constant",
                        &mut rule.recovery_time,
                        QuantityInputKind::Time,
                        policy,
                        locale,
                    );
                    field_note(ui, "Exposure starts at zero and adds time above the limit. Blank recovery retains all exposure; a time constant makes it decay exponentially between excursions. An excursion qualifies when its ending exposure reaches the threshold. Earlier excursions keep their own verdicts. This is a screening rule, not a device lifetime prediction.");
                } else {
                    field_note(ui, "Each excursion must last at least the duration threshold to qualify as a violation or critical event.");
                }
            });
            if rule.is_voltage() {
                switch_row(ui, "Observe intrinsic voltage", &mut rule.intrinsic_voltage);
                field_note(ui, "Intrinsic voltages use the model's electrical nodes behind lead resistance, including floating bodies. Polarity follows the named node order. Default checks use external pins.");
            }
            input_row(
                ui,
                if rule.is_power() {
                    "Maximum power (W)"
                } else if rule.is_temperature() {
                    "Maximum temperature (°C)"
                } else if rule.is_current() {
                    "Limit magnitude (A)"
                } else {
                    "Limit magnitude (V)"
                },
                &mut rule.max_value,
            );
            if rule.is_power() {
                switch_row(ui, "Derate power with temperature", &mut rule.derate_power);
                if rule.derate_power {
                    input_row(
                        ui,
                        "Reference temperature (°C)",
                        &mut rule.derating_temperature_celsius,
                    );
                    input_row(
                        ui,
                        "Power reduction (W/°C)",
                        &mut rule.derating_watts_per_kelvin,
                    );
                    field_note(ui, "Full rated power applies through the reference temperature. Above it, the allowed power decreases at this rate, down to zero. Uses the model's accepted device temperature, including supported self-heating.");
                }
            }
            input_row(ui, "Devices", &mut rule.devices);
            if rule.supports_current_envelope() {
                current_envelope_fields(ui, &mut rule.current_envelope);
            }
            input_row(ui, "Models", &mut rule.models);
            if action_line(ui, "Remove rule") {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        setup.rules.remove(index);
    }
    if action_line(ui, "+ Add device rule") {
        setup.rules.push(Default::default());
    }
}

fn current_envelope_fields(ui: &mut Ui, draft: &mut SoaEnvelopeDraft) {
    switch_row(ui, "Use current/voltage SOA curves", &mut draft.enabled);
    if !draft.enabled {
        return;
    }
    input_row(ui, "Curve source", &mut draft.source);
    input_row(ui, "Rated operating conditions", &mut draft.conditions);
    field_note(
        ui,
        "Enter curves already rated for your case temperature, duty and device. This checks supplied boundaries; it does not calculate thermal recovery or temperature derating. Voltage uses the magnitude across the external drain–source, collector–emitter or anode–cathode pins. The current rule retains its chosen polarity and maximum-current cap.",
    );
    input_row(ui, "Voltage columns (V)", &mut draft.voltages);
    input_row(ui, "DC current row (A)", &mut draft.dc_currents);
    input_row(ui, "Selected pulse width (s)", &mut draft.pulse_width);
    field_note(
        ui,
        "Space or comma separated values accept SI suffixes. Voltage columns must increase from zero. Each current row needs one value per column. Leave DC blank if unavailable; leave selected pulse width blank to use DC. A pulse width must cover the entire checked time window, including gaps between pulses.",
    );
    switch_row(
        ui,
        "Logarithmic voltage/current interpolation",
        &mut draft.logarithmic_voltage,
    );
    switch_row(
        ui,
        "Interpolate between pulse durations",
        &mut draft.interpolate_pulses,
    );
    field_note(
        ui,
        "Pulse interpolation is logarithmic. When off, the next longer supplied pulse is used. Voltage segments touching zero in any row use linear interpolation for all rows. Beyond the longest pulse, a supplied DC curve is required. Voltage above the final column allows zero current. No higher rating is extrapolated.",
    );
    let mut remove = None;
    for (index, pulse) in draft.pulses.iter_mut().enumerate() {
        ui.push_id(("soa-pulse-curve", index), |ui| {
            input_row(ui, "Pulse duration (s)", &mut pulse.duration);
            input_row(ui, "Current row (A)", &mut pulse.currents);
            if action_line(ui, "Remove pulse curve") {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        draft.pulses.remove(index);
    }
    if action_line(ui, "+ Add pulse curve") {
        draft.pulses.push(Default::default());
    }
    field_note(
        ui,
        "Order pulse rows from shortest to longest. Allowed current must not increase with duration; a DC row must be no greater than the longest pulse.",
    );
}
