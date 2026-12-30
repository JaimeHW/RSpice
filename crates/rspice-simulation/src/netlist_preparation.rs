//! Netlist preparation for exact source composition and process/supply corners.

use rspice_core::abort_signal::AbortSignal;
#[cfg(test)]
use rspice_core::abort_signal::NoAbort;
use rspice_core::netlist::{ElementKind, SourceSpec};
use rspice_core::{SimulationConfig, SimulationConfigOverrides, Value, resolve_simulation_config};

use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted, poll_periodically};
use crate::sweeps::CornerRunConfig;

pub mod dependencies;
mod include_search;
pub mod startup_nets;
pub use include_search::{IncludeSearchChain, IncludeSearchEntry, include_folder_from};

pub mod measurements;

mod external_sources;
mod file_names;
#[cfg(not(target_arch = "wasm32"))]
mod files_read;
mod hdl_sources;
mod library_files;
pub mod wave_files;
pub(crate) use external_sources::UnreadLines;
pub use external_sources::{
    contains_external_include_directive, deferred_external_source_reason, executable_logical_lines,
    reject_deferred_external_sources_with_abort,
    reject_deferred_external_sources_with_project_runtimes,
};
pub use file_names::{FileKind, LookedFor, files_in_calls, rename_files};
#[cfg(not(target_arch = "wasm32"))]
pub use files_read::files_read;
pub(crate) use hdl_sources::included_hdl_source_refusal;
pub(crate) use hdl_sources::included_line as included_hdl_line;
pub use hdl_sources::{
    DeckHdlRefusal, SealedDeckHdl, deck_source_key, seal_deck_hdl_sources,
    seal_deck_hdl_sources_with_preprocessing_limits,
};
pub(crate) use library_files::LibraryFiles;

mod parsing;
pub use parsing::ExecutableHierarchy;
pub use parsing::{
    parse_analysis_netlist_with_abort, parse_runner_netlist_with_abort,
    parse_runner_netlist_with_options_and_abort,
    parse_runner_netlist_with_resource_limits_and_abort, validated_executable_hierarchy,
};
pub(crate) use parsing::{
    parse_executable, parse_under, unparsed_executable_source,
    validated_executable_hierarchy_with_limits_and_abort,
    validated_parsed_hierarchy_with_limits_and_abort,
};

pub const REFERENCE_MODEL_BINDING_BEGIN: &str = "* RSPICE REFERENCE MODEL BINDING BEGIN";
pub const REFERENCE_MODEL_BINDING_END: &str = "* RSPICE REFERENCE MODEL BINDING END";

/// Locate the first executable `.end` in a title-bearing SPICE deck.
/// The UI's generated and materialized execution decks use Ngspice syntax.
pub fn terminal_end_card_offset(source: &str) -> Option<usize> {
    terminal_end_card_offset_with_abort(source, &rspice_core::NoAbort)
        .expect("NoAbort source scanning cannot be cancelled")
}

fn terminal_end_card_offset_with_abort(
    source: &str,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<Option<usize>> {
    ensure_not_aborted(abort)?;
    let mut offset = 0;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        poll_periodically(abort, index)?;
        if index > 0
            && rspice_core::netlist::is_spice_end_card(
                line,
                rspice_core::config::ExpressionDialect::Ngspice,
            )
        {
            return Ok(Some(offset));
        }
        offset += line.len();
    }
    ensure_not_aborted(abort)?;
    Ok(None)
}

/// Insert generated cards before the first `.end`, or at EOF when absent.
/// Authored bytes remain unchanged. New records use the first line's newline
/// convention, and the original trailing-newline choice is retained.
pub fn splice_before_terminal_end_card(source: &str, block: &str) -> String {
    splice_before_terminal_end_card_with_abort(source, block, &rspice_core::NoAbort)
        .expect("NoAbort card insertion cannot be cancelled")
}

fn splice_before_terminal_end_card_with_abort(
    source: &str,
    block: &str,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    ensure_not_aborted(abort)?;
    if block.is_empty() {
        return Ok(source.to_owned());
    }
    let end = terminal_end_card_offset_with_abort(source, abort)?.unwrap_or(source.len());
    let newline = if source
        .find('\n')
        .is_some_and(|index| source[..index].ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    };
    let (prefix, suffix) = source.split_at(end);
    let mut result = String::with_capacity(source.len() + block.len() + 2 * newline.len());
    result.push_str(prefix);
    // An empty root still needs its blank title before executable cards.
    if !prefix.ends_with('\n') {
        result.push_str(newline);
    }
    for (index, line) in block.lines().enumerate() {
        poll_periodically(abort, index)?;
        result.push_str(line);
        result.push_str(newline);
    }
    if suffix.is_empty() && !source.ends_with('\n') {
        result.truncate(result.len() - newline.len());
    }
    result.push_str(suffix);
    ensure_not_aborted(abort)?;
    Ok(result)
}

/// Resolve run temperature before parsing so TEMP/TEMPER/VT-dependent
/// parameters and conditional source selection see the selected environment.
/// Callers retain their original source separately for request provenance.
pub fn source_with_run_temperature_with_abort(
    source: &str,
    temperature_celsius: Value,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    if !temperature_celsius.is_finite() || temperature_celsius <= -273.15 {
        return Err(ServiceRunError::Failure(
            "Run temperature must be finite and above absolute zero".into(),
        ));
    }
    splice_before_terminal_end_card_with_abort(
        source,
        &format!(".options TEMP={temperature_celsius}"),
        abort,
    )
}

/// Freeze the exact executable source for one choice of model sections.
/// This is what keeps a model file's row from being retained as metadata
/// while the solver silently uses the reference model cards.
pub fn materialize_corner_process_source(
    source: &str,
    config: &CornerRunConfig,
    sections: &rspice_vocabulary::product::ModelSections,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    ensure_not_aborted(abort)?;
    config.validate().map_err(ServiceRunError::Failure)?;
    if !config.section_sets.contains(sections) {
        return Err(ServiceRunError::Failure(format!(
            "No corner of this run reads the sections {}.",
            sections.words()
        )));
    }
    if config.model_bindings.is_empty() {
        return Ok(source.to_owned());
    }
    let stripped = strip_reference_model_binding_with_abort(source, abort)?;
    materialize_corner_process_source_from_stripped(&stripped, config, sections, abort)
}

fn materialize_corner_process_source_from_stripped(
    stripped_source: &str,
    config: &CornerRunConfig,
    sections: &rspice_vocabulary::product::ModelSections,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    let mut model_cards = Vec::new();
    for (binding_index, binding) in config.model_bindings.iter().enumerate() {
        poll_periodically(abort, binding_index)?;
        if binding.sections == *sections {
            model_cards.push(format!(
                "{}{}\n{}",
                rspice_model_library::SEALED_MODEL_SOURCE_MARKER,
                binding.source_label,
                binding.materialized_model_cards
            ));
        }
    }
    inject_model_cards_with_abort(stripped_source, &model_cards, abort)
}

#[cfg(test)]
fn strip_reference_model_binding(source: &str) -> Result<String, String> {
    strip_reference_model_binding_with_abort(source, &NoAbort).map_err(|error| error.to_string())
}

fn strip_reference_model_binding_with_abort(
    source: &str,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    ensure_not_aborted(abort)?;
    let mut lines = Vec::new();
    for (line_index, line) in source.lines().enumerate() {
        poll_periodically(abort, line_index)?;
        lines.push(line);
    }
    ensure_not_aborted(abort)?;
    let mut result = Vec::new();
    let mut saw_binding = false;
    let mut index = 0usize;
    while index < lines.len() {
        poll_periodically(abort, index)?;
        let line = lines[index];
        let trimmed = line.trim();
        if let Some(count) = trimmed.strip_prefix(REFERENCE_MODEL_BINDING_BEGIN) {
            if saw_binding {
                return Err(ServiceRunError::Failure(
                    "Malformed reference model-binding block".to_owned(),
                ));
            }
            saw_binding = true;
            let count = count.trim().parse::<usize>().map_err(|_| {
                ServiceRunError::Failure(
                    "Reference model-binding block has an invalid line count".to_string(),
                )
            })?;
            let end_index = index
                .checked_add(count)
                .and_then(|index| index.checked_add(1))
                .ok_or_else(|| {
                    ServiceRunError::Failure(
                        "Reference model-binding block line count overflows".to_string(),
                    )
                })?;
            if end_index >= lines.len() || lines[end_index].trim() != REFERENCE_MODEL_BINDING_END {
                return Err(ServiceRunError::Failure(
                    "Reference model-binding block line count does not reach its end marker"
                        .to_owned(),
                ));
            }
            index = end_index + 1;
            continue;
        }
        if trimmed == REFERENCE_MODEL_BINDING_END {
            return Err(ServiceRunError::Failure(
                "Reference model-binding block ends without a start marker".to_owned(),
            ));
        }
        result.push(line);
        index += 1;
    }
    let mut stripped = result.join("\n");
    if source.ends_with('\n') {
        stripped.push('\n');
    }
    ensure_not_aborted(abort)?;
    Ok(stripped)
}

#[cfg(test)]
fn inject_model_cards(source: &str, model_cards: &[String]) -> String {
    inject_model_cards_with_abort(source, model_cards, &NoAbort)
        .expect("NoAbort model-card injection cannot be cancelled")
}

fn inject_model_cards_with_abort(
    source: &str,
    model_cards: &[String],
    abort: &dyn AbortSignal,
) -> ServiceRunResult<String> {
    ensure_not_aborted(abort)?;
    if model_cards.is_empty() {
        return Ok(source.to_owned());
    }
    let mut block = String::new();
    for (index, card) in model_cards.iter().enumerate() {
        poll_periodically(abort, index)?;
        if index > 0 {
            block.push('\n');
        }
        block.push_str(card);
    }
    splice_before_terminal_end_card_with_abort(source, &block, abort)
}

pub fn apply_voltage_corner(
    netlist: &mut rspice_core::Netlist,
    corner_voltage: Value,
    nominal_voltage: Value,
    supply_source_names: &[String],
    abort: &dyn AbortSignal,
) -> ServiceRunResult<()> {
    rspice_core::engine::apply_supply_voltage_scale_with_abort(
        netlist,
        corner_voltage,
        nominal_voltage,
        supply_source_names,
        abort,
    )
    .map_err(|error| match error {
        rspice_core::SimulationError::Aborted => ServiceRunError::Aborted,
        error => ServiceRunError::Failure(error.to_string()),
    })
}

/// The voltage `netlist` gives the first of the supplies
/// `supply_source_names`, without its sign. A listed supply voltage is scaled
/// from it, so the first supply takes exactly the voltage listed and the
/// others keep their ratio to it.
pub(crate) fn infer_nominal_supply_voltage(
    netlist: &rspice_core::Netlist,
    supply_source_names: &[String],
    abort: &dyn AbortSignal,
) -> ServiceRunResult<Value> {
    nominal_supply_voltage(supply_source_names, abort, |name| {
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name));
        match element.map(|element| &element.kind) {
            None => SupplySource::Absent,
            Some(ElementKind::VoltageSource(spec)) => {
                SupplySource::Voltage(dc_value_from_source(spec))
            }
            Some(_) => SupplySource::NotVoltage,
        }
    })
}

/// What a deck holds under the name of a supply.
pub(crate) enum SupplySource {
    Absent,
    /// A part that is no independent voltage source.
    NotVoltage,
    /// A voltage source, and its DC value where it has one.
    Voltage(Option<Value>),
}

/// [`infer_nominal_supply_voltage`], of a deck that `supply` reads.
pub(crate) fn nominal_supply_voltage(
    supply_source_names: &[String],
    abort: &dyn AbortSignal,
    supply: impl Fn(&str) -> SupplySource,
) -> ServiceRunResult<Value> {
    ensure_not_aborted(abort)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut nominal = None;
    for (index, source_name) in supply_source_names.iter().enumerate() {
        poll_periodically(abort, index)?;
        if source_name.trim().is_empty()
            || source_name != source_name.trim()
            || source_name.chars().any(char::is_control)
            || !seen.insert(source_name.to_ascii_lowercase())
        {
            return Err(ServiceRunError::Failure(format!(
                "Supply source binding {source_name:?} is malformed or duplicated"
            )));
        }
        let dc = match supply(source_name) {
            SupplySource::Absent => {
                return Err(ServiceRunError::Failure(format!(
                    "Bound supply source {source_name:?} is absent from the executable netlist"
                )));
            }
            SupplySource::NotVoltage => {
                return Err(ServiceRunError::Failure(format!(
                    "Bound supply source {source_name:?} is not an independent voltage source"
                )));
            }
            SupplySource::Voltage(None) => {
                return Err(ServiceRunError::Failure(format!(
                    "The supply {source_name} has no DC voltage, so it cannot be set to the voltages listed for it."
                )));
            }
            SupplySource::Voltage(Some(dc)) => dc,
        };
        let abs_dc = dc.abs();
        if abs_dc <= 1e-15 {
            return Err(ServiceRunError::Failure(format!(
                "The supply {source_name} is 0 V in the design, so it cannot be scaled to the voltages listed for it. Give it a DC voltage."
            )));
        }
        nominal.get_or_insert(abs_dc);
    }
    ensure_not_aborted(abort)?;
    nominal.ok_or_else(|| {
        ServiceRunError::Failure(
            "Nominal supply resolution requires at least one explicitly bound source".to_owned(),
        )
    })
}

fn dc_value_from_source(spec: &SourceSpec) -> Option<Value> {
    match spec {
        SourceSpec::Dc(v) => Some(*v),
        SourceSpec::DcAc { dc_value, .. } => Some(*dc_value),
        _ => None,
    }
}

/// Insert one sealed Verilog-A directive before the terminal `.end` card.
/// The exact same helper is used by the retained generated artifact and the
/// immutable prepared-run source, preventing display/execution drift.
pub fn project_veriloga_directive(source_key: &str, netlist_alias: &str) -> String {
    format!(".veriloga \"{source_key}\" {netlist_alias}")
}

pub fn append_project_veriloga_directive(
    source: &mut String,
    source_key: &str,
    netlist_alias: &str,
) {
    let directive = project_veriloga_directive(source_key, netlist_alias);
    let end = terminal_end_card_offset(source).unwrap_or(source.len());
    if source[..end]
        .lines()
        .skip(1)
        .any(|line| line.trim().eq_ignore_ascii_case(&directive))
    {
        return;
    }
    *source = splice_before_terminal_end_card(source, &directive);
}

/// The one temperature of a run of `netlist`, in Celsius: the one it states,
/// else the engine's nominal one. A test that sets a temperature of its own
/// states it on the deck's `.OPTIONS` card, so this is the one route.
pub(crate) fn stated_temperature_celsius(netlist: &rspice_core::Netlist) -> f64 {
    netlist.options.temp.unwrap_or(
        rspice_simulation_contract::run_set::ReferencePoint::default().temperature_celsius,
    )
}

/// The engine configuration a deck states. A plan's options reach it on the
/// deck's own `.OPTIONS` card, so this is the one route.
pub fn build_engine_config(netlist: &rspice_core::Netlist) -> SimulationConfig {
    resolve_simulation_config(
        &SimulationConfig::default(),
        Some(&netlist.options),
        &SimulationConfigOverrides::default(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::sweeps::CornerBaseMode;
    use rspice_model_library::CornerModelBinding;
    use rspice_vocabulary::product::ModelSections;

    fn reads(section: &str) -> ModelSections {
        ModelSections::chosen().with("models", &[section.to_owned()])
    }

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortOnPoll {
        fn new(abort_on: usize) -> Self {
            Self {
                abort_on,
                polls: AtomicUsize::new(0),
            }
        }
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    #[test]
    fn corner_cards_reach_the_parser_after_an_end_title_and_before_annotations() {
        for terminal in [".end; done", ".END // done", ".end"] {
            let source = format!(".end\r\nR1 1 0 1k\r\n{terminal}\r\n");
            let bound = inject_model_cards(&source, &[".model selected D (IS=1e-12)".to_owned()]);
            let parsed = rspice_core::Netlist::parse(&bound).expect("corner deck parses");
            assert_eq!(parsed.title, ".end", "{bound}");
            assert!(
                parsed
                    .models
                    .iter()
                    .any(|model| model.name.eq_ignore_ascii_case("selected")),
                "{bound}"
            );
            assert!(bound.starts_with(".end\r\nR1 1 0 1k\r\n"), "{bound:?}");
        }
    }

    #[test]
    fn process_binding_replaces_reference_binding_block() {
        let source = format!(
            "title\nR1 in 0 1k\n{REFERENCE_MODEL_BINDING_BEGIN} 1\n.model old D\n{REFERENCE_MODEL_BINDING_END}\n.op\n.end\n"
        );

        let stripped = strip_reference_model_binding(&source).expect("marker block is valid");
        let rebound = inject_model_cards(&stripped, &[".model new D".to_owned()]);

        assert!(!rebound.contains(".model old"));
        assert!(rebound.contains(".model new D"));
        assert!(rebound.find(".model new").unwrap() < rebound.find(".end").unwrap());
    }

    #[test]
    fn process_binding_is_inserted_after_hierarchical_subcircuits() {
        let source = "hierarchical\n.subckt child in out\nR1 in out 1k\n.ends child\nX1 in out child\n.op\n.end\n";
        let rebound = inject_model_cards(source, &[".model new D".to_owned()]);

        let subckt_end = rebound.find(".ends child").expect("subcircuit end remains");
        let binding = rebound.find(".model new D").expect("model cards inserted");
        let terminal_end = rebound.rfind("\n.end\n").expect("terminal end remains");
        assert!(subckt_end < binding, "{rebound}");
        assert!(binding < terminal_end, "{rebound}");
    }

    #[test]
    fn process_binding_precedes_annotated_terminal_end_cards() {
        for terminal in [".end ; terminal comment", ".END $ terminal comment"] {
            let source = format!("annotated terminal\nR1 1 0 1k\n{terminal}\n");
            let rebound = inject_model_cards(&source, &[".model new D".to_owned()]);

            let binding = rebound.find(".model new D").expect("model cards inserted");
            let end = rebound.find(terminal).expect("terminal retained");
            assert!(binding < end, "{rebound}");
        }
    }

    #[test]
    fn reference_binding_line_count_ignores_hostile_marker_text_inside_model_cards() {
        let source = format!(
            "title\n{REFERENCE_MODEL_BINDING_BEGIN} 3\n{REFERENCE_MODEL_BINDING_END}\n{REFERENCE_MODEL_BINDING_BEGIN} 999\n.model hostile D\n{REFERENCE_MODEL_BINDING_END}\nR1 1 0 1k\n.end\n"
        );

        let stripped = strip_reference_model_binding(&source)
            .expect("payload marker text is data under the exact line-count contract");
        assert!(!stripped.contains("hostile"), "{stripped}");
        assert!(
            !stripped.contains(REFERENCE_MODEL_BINDING_BEGIN),
            "{stripped}"
        );
        assert!(stripped.contains("R1 1 0 1k"), "{stripped}");

        let malformed = format!(
            "title\n{REFERENCE_MODEL_BINDING_BEGIN} 2\n.model only_one D\n{REFERENCE_MODEL_BINDING_END}\n.end\n"
        );
        assert!(
            strip_reference_model_binding(&malformed)
                .expect_err("incorrect payload count must fail")
                .contains("line count")
        );
    }

    #[test]
    fn explicit_library_section_drives_the_point_that_names_it() {
        let config = CornerRunConfig {
            section_sets: vec![reads("FF")],
            voltages: vec![1.0],
            temperatures_c: vec![27.0],
            base_mode: CornerBaseMode::Op,
            model_bindings: vec![CornerModelBinding {
                sections: reads("FF"),
                source_label: "models.lib [FF]".to_owned(),
                section: Some("FF".to_owned()),
                materialized_model_cards: ".model DFAST D (IS=1e-12)".to_owned(),
            }],
            ..CornerRunConfig::default()
        };
        let deck = format!(
            "binding test\nV1 in 0 1\nR1 in out 1k\nD1 out 0 DFAST\n\
             {REFERENCE_MODEL_BINDING_BEGIN} 1\n.model DFAST D (IS=1e-9)\n\
             {REFERENCE_MODEL_BINDING_END}\n.op\n.end\n"
        );

        let bound = materialize_corner_process_source(&deck, &config, &reads("FF"), &NoAbort)
            .expect("the selected FF section supplies DFAST");

        assert!(bound.contains(".model DFAST D (IS=1e-12)"), "{bound}");
        assert!(!bound.contains("IS=1e-9"), "{bound}");
        assert!(
            materialize_corner_process_source(&deck, &config, &reads("TT"), &NoAbort)
                .expect_err("no corner of this run reads TT")
                .to_string()
                .contains("No corner of this run reads the sections TT.")
        );
    }

    /// A corner section is read last, so its `.param` binds every reader,
    /// even one above a nominal the deck writes itself. ngspice-46 binds the
    /// last definition: v(out) = 7.5 V and 62.5 µA in each transistor for ss,
    /// 3.333 V and 250 µA for ff, never the nominal 6.667 V and 125 µA.
    ///
    /// The resistor alone could not tell: its value is an expression the
    /// engine keeps and binds after the whole deck is read, so it took the
    /// corner's value even when the parser bound the nominal everywhere else.
    /// A transistor's length is bound when its card is read. M1, read before
    /// any definition, resolves forward to the last one either way; M2, read
    /// between the nominal and the section, binds the nominal unless the
    /// section's redefinition reaches every reader, and is the reader that
    /// fails without it.
    #[test]
    fn a_corner_section_parameter_overrides_the_nominal_the_deck_writes() {
        let binding = |section: &str, rload: &str, lval: &str| CornerModelBinding {
            sections: reads(section),
            source_label: format!("corners.lib [{section}]"),
            section: Some(section.to_owned()),
            materialized_model_cards: format!(".param rload={rload} lval={lval}"),
        };
        let config = CornerRunConfig {
            section_sets: vec![reads("SS"), reads("FF")],
            voltages: vec![1.0],
            temperatures_c: vec![27.0],
            base_mode: CornerBaseMode::Op,
            model_bindings: vec![binding("SS", "3k", "2u"), binding("FF", "500", "0.5u")],
            ..CornerRunConfig::default()
        };
        let deck = format!(
            "nominal divider and devices\nV1 in 0 10\nR1 in out 1k\nR2 out 0 {{rload}}\n\
             VD1 d1 0 1\nVD2 d2 0 1\nVG g 0 1\nM1 d1 g 0 0 nch L={{lval}} W=10u\n\
             .param rload=2k lval=1u\nM2 d2 g 0 0 nch L={{lval}} W=10u\n\
             .model nch nmos level=1 vto=0.5 kp=100u\n\
             {REFERENCE_MODEL_BINDING_BEGIN} 1\n.param rload=1k lval=1u\n\
             {REFERENCE_MODEL_BINDING_END}\n.op\n.end\n"
        );

        // Saturation at VGS = VDS = 1: Id = KP/2 * W/L * (VGS - VTO)^2.
        for (process, divided, length) in [("SS", 7.5, 2e-6), ("FF", 10.0 / 3.0, 0.5e-6)] {
            let bound =
                materialize_corner_process_source(&deck, &config, &reads(process), &NoAbort)
                    .expect("the corner section binds");
            let netlist = rspice_core::Netlist::parse(&bound).expect("corner deck parses");
            let solution = rspice_core::Engine::default()
                .run_dc_op(&netlist)
                .expect("corner deck solves");
            let out = solution.try_voltage_named("out").expect("out is solved");
            assert!((out - divided).abs() < 1e-9, "{process:?} ran {out} V");
            let drain = 50e-6 * (10e-6 / length) * 0.25;
            for (reader, supply) in [("M1, above the nominal", "VD1"), ("M2, below it", "VD2")] {
                let current = -solution
                    .branch_current_named(supply)
                    .expect("the drain supply is solved");
                // The drain-bulk junction leaks about a picoampere beside the
                // channel.
                assert!(
                    (current - drain).abs() <= 1e-6 * drain,
                    "{process:?} {reader}: {current} A, expected {drain} A"
                );
            }
        }
    }

    #[test]
    fn process_binding_honors_an_abort_raised_while_it_reads_the_deck() {
        let abort = AbortOnPoll::new(1);
        let config = CornerRunConfig {
            section_sets: vec![reads("FF")],
            model_bindings: vec![CornerModelBinding {
                sections: reads("FF"),
                source_label: "models.lib [FF]".to_owned(),
                section: Some("FF".to_owned()),
                materialized_model_cards: ".model DFAST D (IS=1e-12)".to_owned(),
            }],
            ..CornerRunConfig::default()
        };

        let result = materialize_corner_process_source(
            "abort\nR1 1 0 1k\n.op\n.end\n",
            &config,
            &reads("FF"),
            &abort,
        );

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
        assert!(abort.polls.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn generated_card_insertion_retains_body_records_and_optional_termination() {
        for source in [
            "",
            ".end",
            ".end\n",
            "μ title\r\nR1 1 0 1k",
            "μ title\r\nR1 1 0 1k\n.end; done\r\nignored tail",
        ] {
            let composed = splice_before_terminal_end_card(
                source,
                ".param selected=7\n.options reltol=0.012345",
            );
            let parsed = rspice_core::Netlist::parse(&composed).expect("inserted cards execute");
            assert_eq!(parsed.params.get("selected"), Some(7.0), "{composed:?}");
            assert_eq!(parsed.options.reltol, Some(0.012345), "{composed:?}");
            assert_eq!(parsed.title, source.lines().next().unwrap_or_default());
            assert_eq!(composed.ends_with('\n'), source.ends_with('\n'));
            let end = terminal_end_card_offset(source).unwrap_or(source.len());
            assert!(composed.starts_with(&source[..end]), "{composed:?}");
            assert!(composed.ends_with(&source[end..]), "{composed:?}");
            assert_eq!(splice_before_terminal_end_card(source, ""), source);
        }
    }

    #[test]
    fn generated_card_insertion_cancels_during_source_and_payload_scans() {
        let source = format!("title\n{}\n.end\n", "* comment\n".repeat(256));
        let source_abort = AbortOnPoll::new(5);
        assert!(matches!(
            splice_before_terminal_end_card_with_abort(&source, ".op", &source_abort),
            Err(ServiceRunError::Aborted)
        ));
        let block = "* model payload\n".repeat(256);
        let payload_abort = AbortOnPoll::new(6);
        assert!(matches!(
            splice_before_terminal_end_card_with_abort("title\n.end\n", &block, &payload_abort),
            Err(ServiceRunError::Aborted)
        ));
    }

    #[test]
    fn projected_veriloga_cards_reach_the_parser_before_commented_termination() {
        for title in [".end", ".veriloga \"sealed.va\" device", "title"] {
            for terminal in [".end; done", ".END // done", ".end"] {
                let mut source = format!("{title}\r\nR1 1 0 1k\r\n{terminal}\r\n");
                super::append_project_veriloga_directive(&mut source, "sealed.va", "device");
                super::append_project_veriloga_directive(&mut source, "sealed.va", "device");
                let parsed = rspice_core::Netlist::parse(&source).expect("projected deck parses");
                assert_eq!(parsed.title, title, "{source}");
                assert_eq!(parsed.veriloga_includes.len(), 1, "{source}");
                assert_eq!(
                    parsed.veriloga_includes[0].model_name.as_deref(),
                    Some("device")
                );
                assert!(
                    source.starts_with(&format!("{title}\r\nR1 1 0 1k\r\n")),
                    "{source:?}"
                );
            }
        }
        let mut source = "title\n.end; done\n.veriloga \"sealed.va\" device\n".to_owned();
        super::append_project_veriloga_directive(&mut source, "sealed.va", "device");
        let parsed =
            rspice_core::Netlist::parse(&source).expect("a tail directive is not executable");
        assert_eq!(parsed.veriloga_includes.len(), 1, "{source}");
    }
}
