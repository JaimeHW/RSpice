//! A periodic analysis refused because a source does not repeat over its
//! period, said in the project's words: the analysis as the analyses table
//! names it, the source, what drives it in the open test, and both periods.

use rspice_app_state::state::ComponentType;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::stimulus_library::test_choice::SourceDrive;
use rspice_simulation::preparation::UnrepeatedSource;

/// What the run check says of `refused`: `Periodic steady state cannot run:
/// VIN is driven by 'vin_clock', which repeats every 300 µs, and the
/// analysis's period of 1 ms is not a whole number of those.`
pub(crate) fn unrepeated_source_sentence(model: &Model, refused: &UnrepeatedSource) -> String {
    let analysis = &refused.analysis;
    let source = &refused.source;
    let period = refused.period();
    let over = seconds(period);
    let testbench = model.plan_root_reference();
    let drawn = model.workspace.schematic_of_root(
        &testbench,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    let placed = drawn.as_ref().and_then(|drawn| {
        drawn
            .design
            .document()
            .components
            .iter()
            .find(|component| component.name.eq_ignore_ascii_case(source))
            .cloned()
    });
    let Some(placed) = placed else {
        return format!(
            "{analysis} cannot run: {source} does not repeat every {over}, the analysis's period."
        );
    };
    let stimuli = model.test_stimuli();
    let driven = stimuli.driven(Some(&testbench), &placed);
    // Only a pulse train and a sine repeat by their own fields; and where the
    // period is a whole number of the source's, what is left is the source's
    // start, which this sentence does not speak to.
    let repeating = matches!(
        driven.kind,
        ComponentType::VoltageSourcePulse
            | ComponentType::CurrentSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::CurrentSourceSin
    );
    let repeats = if repeating {
        super::first_run::period(&driven)
    } else {
        None
    }
    .filter(|every| {
        let cycles = period / every;
        (cycles - cycles.round()).abs() > 1e-9 * cycles.max(1.0)
    });
    let driven_by = match stimuli.drive_of(Some(&testbench), &placed) {
        SourceDrive::Chosen(stimulus) => {
            format!("{source} is driven by '{}', which", stimulus.name())
        }
        _ => source.clone(),
    };
    match repeats {
        Some(every) => format!(
            "{analysis} cannot run: {driven_by} repeats every {}, and the analysis's period of \
             {over} is not a whole number of those.",
            seconds(every)
        ),
        None => format!(
            "{analysis} cannot run: {driven_by} does not repeat every {over}, the analysis's \
             period."
        ),
    }
}

/// `seconds` as a reader reads a time: `300 µs`, `1 ms`.
fn seconds(seconds: f64) -> String {
    use rspice_vocabulary::quantity::engineering::{
        EngineeringPrecision, format_engineering_display_with,
    };
    let text = format_engineering_display_with(seconds, EngineeringPrecision::Adaptive);
    let prefix = text.find(char::is_alphabetic).unwrap_or(text.len());
    format!("{} {}s", &text[..prefix], &text[prefix..])
}

#[cfg(test)]
mod tests {
    use super::seconds;

    #[test]
    fn a_time_reads_with_its_prefix_and_unit() {
        assert_eq!(seconds(3.0e-4), "300 \u{b5}s");
        assert_eq!(seconds(1.0e-3), "1 ms");
        assert_eq!(seconds(2.0), "2 s");
    }
}
