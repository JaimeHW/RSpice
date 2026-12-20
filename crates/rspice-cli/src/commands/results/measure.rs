use super::*;
use crate::commands::run;
use rspice_core::netlist::measure::{MeasureStatement, MeasureType as M, TriggerEvent};

pub(super) fn measure(
    path: &Path,
    bodies: &[String],
    limits: ResourceLimits,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let netlist = parse(bodies, true)?;
    let mut saved = Saved::open(path, limits)?;
    let run = &mut saved.run;
    let span = run
        .reader
        .x_range()
        .ok_or_else(|| unavailable("no stored time range"))?;
    let mut units = std::collections::HashMap::new();
    for card in &netlist.measurements {
        if units
            .insert(card.name.to_ascii_lowercase(), run::measurement_unit(card))
            .is_some()
        {
            return Err(invalid(format!(
                "duplicate measurement name '{}'",
                card.name
            )));
        }
        check_window(card, span)?;
    }

    let (_, count) = run
        .reader
        .chunk_spans()
        .next()
        .ok_or_else(|| unavailable("no stored rows"))?;
    rspice_results::stored_transient::fill_rows(
        &run.reader,
        &run.targets,
        &mut run.shell,
        0,
        count,
    )
    .map_err(|e| store_input::read_error(path, e))?;
    let results = finite_evaluation(|| {
        let run = &mut saved.run;
        let streamed = run::measure_stored(
            &run.reader,
            &run.targets,
            &mut run.shell,
            &netlist,
            limits,
            path,
            |_| {},
        )
        .map_err(|e| match e {
            CliError::CoreSimulationError { source, .. } => evaluation(source),
            other => other,
        })?;
        if let Some(results) = streamed {
            Ok(results)
        } else {
            saved.materialize(path, limits)?;
            rspice_core::analysis::evaluate_tran_measurements_with_limits_and_abort(
                &netlist,
                &saved.run.shell,
                &limits,
                &ProcessAbort,
            )
            .map_err(evaluation)
        }
    })?;
    if results.len() != bodies.len() {
        return Err(unavailable(
            "the stored evidence did not yield every requested measurement",
        ));
    }
    use crate::report::MeasurementReport;
    let mut rows = Vec::with_capacity(results.len());
    let (mut measured, mut verified, mut failed, mut missing) = (0, 0, 0, 0);
    let mut retained = 0usize;
    for result in results {
        let unit = units
            .remove(&result.name.to_ascii_lowercase())
            .ok_or_else(|| unavailable(format!("unexpected measurement '{}'", result.name)))?;
        let mut row = MeasurementReport::scalar(result, unit);
        if !row.value.is_some_and(f64::is_finite) || row.raw_value.is_some_and(|v| !v.is_finite()) {
            row.passed = false;
            row.value = None;
            row.error
                .get_or_insert_with(|| "no finite value on the stored interval".to_string());
            missing += 1;
        } else if !row.passed {
            failed += 1;
        } else if row.classification() == "verified" {
            verified += 1;
        } else {
            measured += 1;
        }
        retained = retained.saturating_add(row.retained_value_count());
        budget(path, retained, limits)?;
        if !json && !quiet {
            let value = row
                .value
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unavailable".into());
            let status = if row.value.is_none() {
                "missing"
            } else {
                row.classification()
            };
            let suffix = unit.map_or(String::new(), |u| format!(" {u}"));
            crate::console::line(format_args!("{} = {value}{suffix} ({status})", row.name))?;
        }
        rows.push(row);
    }
    if json {
        let payload = json!({"input":path,"passed":failed+missing==0,
            "measured":measured,"verified":verified,"failed":failed,"missing":missing,
            "measurements":rows.iter().map(MeasurementReport::output).collect::<Vec<_>>()});
        crate::console::json(
            &crate::observability::envelope("rspice.results.measure", payload),
            true,
        )?;
    }
    if let Some(row) = rows.iter().find(|r| !r.passed) {
        let reason = if row.value.is_none() {
            "unavailable"
        } else {
            "failed verification"
        };
        return Err(unavailable(format!(
            "measurement '{}' {reason}: {}",
            row.name,
            row.error.as_deref().unwrap_or("check failed")
        )));
    }
    Ok(())
}

/// A live deck may deliberately request an interval wider than its run.
/// A post-run request must never be satisfied by clipping to saved rows.
fn check_window(card: &MeasureStatement, (first, last): (f64, f64)) -> Result<(), CliError> {
    let check = |name: &str, value: f64| {
        if !(first..=last).contains(&value) {
            return Err(unavailable(format!(
                "measurement '{}': {name}={value} lies outside the saved interval [{first}, {last}] s",
                card.name
            )));
        }
        Ok(())
    };
    if card.default_value.is_some() {
        return Err(invalid(
            "a default cannot substitute for missing stored evidence",
        ));
    }
    let (from, to, td) = match &card.measure_type {
        M::Min { from, to, td, .. }
        | M::Max { from, to, td, .. }
        | M::PeakToPeak { from, to, td, .. }
        | M::Avg { from, to, td, .. }
        | M::Rms { from, to, td, .. }
        | M::Integ { from, to, td, .. }
        | M::When { from, to, td, .. }
        | M::OnOff { from, to, td, .. } => (*from, *to, *td),
        M::Find {
            at, from, to, td, ..
        }
        | M::Derivative {
            at, from, to, td, ..
        } => {
            if let Some(at) = at {
                check("AT", *at)?;
            }
            (*from, *to, *td)
        }
        M::Delay {
            trig,
            targ,
            from,
            to,
            ..
        } => {
            for spec in [trig, targ] {
                if let TriggerEvent::At(at) = spec.event {
                    check("AT", at)?;
                }
                if let Some(td) = spec.td {
                    check("TD", td)?;
                }
            }
            (*from, *to, None)
        }
        _ => {
            return Err(invalid(format!(
                "'{}' must be a transient waveform measurement",
                card.name
            )));
        }
    };
    for (name, value) in [("FROM", from), ("TO", to), ("TD", td)] {
        if let Some(value) = value {
            check(name, value)?;
        }
    }
    if from.unwrap_or(first).max(td.unwrap_or(first)) > to.unwrap_or(last) {
        return Err(invalid(format!(
            "measurement '{}' has a reversed window",
            card.name
        )));
    }
    Ok(())
}
