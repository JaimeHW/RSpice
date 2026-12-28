//! The parts this RSpice no longer has, under the names a project stored
//! them by, each with what does its work now.
//!
//! The engine still runs every code model on a deck's A-cards; only the
//! schematic parts that placed them are gone.

use super::component::Component;

/// One removed part: the name a file stored it under, the name it was shown
/// by, and what replaces it, written to follow "use".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovedPart {
    pub stored: &'static str,
    pub name: &'static str,
    pub replacement: &'static str,
}

const fn removed(
    stored: &'static str,
    name: &'static str,
    replacement: &'static str,
) -> RemovedPart {
    RemovedPart {
        stored,
        name,
        replacement,
    }
}

const VERILOG_VIEW: &str = "a cell with a Verilog view";
const HDL_PORT: &str = "a direct wire to the HDL port, which converts the signal itself";

const BEHAVIORAL_SOURCE: &str = "a Behavioral Source";

/// The parts that were kinds of their own, by the kind's stored name.
pub const REMOVED_KINDS: &[RemovedPart] = &[
    removed("XspiceGain", "Gain", "a VCVS (E)"),
    removed("XspiceSummer", "Summer", BEHAVIORAL_SOURCE),
    removed("XspiceMultiplier", "Multiplier", BEHAVIORAL_SOURCE),
    removed("XspiceDivider", "Divider", BEHAVIORAL_SOURCE),
    removed("XspiceLimiter", "Limiter", BEHAVIORAL_SOURCE),
    removed("XspiceIntegrator", "Integrator", BEHAVIORAL_SOURCE),
    removed("XspiceDifferentiator", "Differentiator", BEHAVIORAL_SOURCE),
    removed("XspiceInverter", "Inverter (event-driven)", "an Inverter"),
    removed("XspiceBuffer", "Buffer (event-driven)", "a Buffer"),
    removed("XspiceAndGate", "AND Gate (event-driven)", "an AND Gate"),
    removed("XspiceOrGate", "OR Gate (event-driven)", "an OR Gate"),
    removed("XspiceNandGate", "NAND Gate (event-driven)", "a NAND Gate"),
    removed("XspiceNorGate", "NOR Gate (event-driven)", "a NOR Gate"),
    removed("XspiceXorGate", "XOR Gate (event-driven)", "an XOR Gate"),
    removed(
        "XspiceTristate",
        "Tri-State Buffer (event-driven)",
        "a Tri-State Buffer",
    ),
    removed(
        "XspiceDFlipFlop",
        "D Flip-Flop (event-driven)",
        "a D Flip-Flop",
    ),
    removed(
        "XspiceJkFlipFlop",
        "JK Flip-Flop (event-driven)",
        "a JK Flip-Flop",
    ),
    removed("XspiceSrLatch", "SR Latch (event-driven)", "an SR Latch"),
    removed(
        "XspiceAdcBridge",
        "ADC Bridge",
        "an Analog-to-Digital Converter, or a direct wire to the HDL port, which converts the signal itself",
    ),
    removed(
        "XspiceDacBridge",
        "DAC Bridge",
        "a Digital-to-Analog Converter, or a direct wire to the HDL port, which converts the signal itself",
    ),
];

/// The parts placed from the code-model catalog, by model type: the cell of
/// a binding to view `xspice` of library `rspice`.
pub const REMOVED_CODE_MODELS: &[RemovedPart] = &[
    removed(
        "astate",
        "Analog State",
        "a Behavioral Source using delay()",
    ),
    removed("aswitch", "Analog Switch", "a V-Switch (S)"),
    removed("bidi_bridge", "Bidirectional Bridge", HDL_PORT),
    removed("capacitor", "XSPICE Capacitor", "a Capacitor"),
    removed(
        "capacitoric",
        "XSPICE Capacitor with IC",
        "a Capacitor with its initial condition",
    ),
    removed(
        "climit",
        "Controlled Limiter",
        "a Behavioral Source using limit()",
    ),
    removed(
        "cmeter",
        "Capacitance Meter",
        "an AC analysis with a measurement",
    ),
    removed("core", "Magnetic Core", "a Saturable Inductor"),
    removed(
        "cpline",
        "Coupled Transmission Line",
        "a Coupled Transmission Line",
    ),
    removed(
        "cpmlin",
        "Coupled Microstrip Line",
        "the new Coupled Microstrip Line in Lines & RF",
    ),
    removed("d_cosim", "Digital Co-Simulation", VERILOG_VIEW),
    removed("d_dlatch", "D Latch (event-driven)", VERILOG_VIEW),
    removed("d_fdiv", "Frequency Divider", "a Counter"),
    removed("d_lut", "Digital Lookup Table", VERILOG_VIEW),
    removed(
        "d_open_c",
        "Open-Collector Buffer",
        "a Buffer whose output is open drain",
    ),
    removed(
        "d_open_e",
        "Open-Emitter Buffer",
        "a Buffer whose output is open source",
    ),
    removed(
        "d_osc",
        "Digital Oscillator",
        "a Voltage-Controlled Oscillator",
    ),
    removed("d_process", "External Digital Process", VERILOG_VIEW),
    removed("d_pulldown", "Digital Pulldown", "a Resistor"),
    removed("d_pullup", "Digital Pullup", "a Resistor"),
    removed(
        "d_pwm",
        "PWM Oscillator",
        "a Voltage-Controlled Oscillator driving a Comparator",
    ),
    removed("d_ram", "Digital RAM", VERILOG_VIEW),
    removed(
        "d_source",
        "Digital File Source",
        "a Pattern Voltage Source",
    ),
    removed(
        "d_srff",
        "SR Flip-Flop (event-driven)",
        "a JK Flip-Flop, with J as S and K as R",
    ),
    removed("d_state", "Digital State Machine", VERILOG_VIEW),
    removed("d_tff", "T Flip-Flop (event-driven)", "a T Flip-Flop"),
    removed("d_to_real", "Digital-to-Real Bridge", HDL_PORT),
    removed("d_xnor", "XNOR Gate (event-driven)", "an XNOR Gate"),
    removed(
        "delay",
        "Analog Delay",
        "a Behavioral Source using delay(), or a Transmission Line",
    ),
    removed(
        "file_source",
        "Analog File Source",
        "a PWL File Voltage Source",
    ),
    removed("hyst", "Hysteresis", "a Schmitt Buffer"),
    removed(
        "ilimit",
        "Current-Limited Driver",
        "an Op-Amp with its output current limits",
    ),
    removed("inductor", "XSPICE Inductor", "an Inductor"),
    removed(
        "inductoric",
        "XSPICE Inductor with IC",
        "an Inductor with its initial condition",
    ),
    removed(
        "lcouple",
        "Inductor/Core Coupling",
        "a K Coupling whose core is Jiles-Atherton",
    ),
    removed(
        "lmeter",
        "Inductance Meter",
        "an AC analysis with a measurement",
    ),
    removed("memristor", "XSPICE Memristor", "a Memristor"),
    removed(
        "mlin",
        "Microstrip Line",
        "the new Microstrip Line in Lines & RF",
    ),
    removed(
        "msopen",
        "Microstrip Open",
        "the new Microstrip Open in Lines & RF",
    ),
    removed(
        "multi_input_pwl",
        "Multi-Input PWL",
        "a Behavioral Source using table()",
    ),
    removed("nco", "Numerically Controlled Oscillator", VERILOG_VIEW),
    removed("oneshot", "One Shot", "a One-Shot"),
    removed(
        "potentiometer",
        "Potentiometer",
        "the Potentiometer in Passives",
    ),
    removed(
        "pspice_d_stim",
        "PSpice Digital Stimulus",
        "a Pattern Voltage Source",
    ),
    removed("pswitch", "P-Switch", "a V-Switch (S)"),
    removed("pwl", "PWL Transfer", "a Behavioral Source using table()"),
    removed("pwlts", "PWL Time-Series Source", "a PWL Voltage Source"),
    removed("real_delay", "Real-Event Delay", HDL_PORT),
    removed("real_gain", "Real-Event Gain", HDL_PORT),
    removed("real_to_v", "Real-to-Voltage Bridge", HDL_PORT),
    removed("s_h", "Sample and Hold", "a Sample & Hold"),
    removed(
        "s_xfer",
        "S-Domain Transfer Function",
        "a VCVS (E) in Laplace mode",
    ),
    removed(
        "seegenerator",
        "Single-Event Effect Generator",
        "an Exponential Current Source",
    ),
    removed("sidiode", "Ideal Diode (code model)", "an Ideal Diode"),
    removed(
        "sine",
        "Controlled Sine Oscillator",
        "a Voltage-Controlled Oscillator",
    ),
    removed(
        "slew",
        "Slew-Rate Limiter",
        "an OTA or Op-Amp with its slew rate",
    ),
    removed(
        "spice2poly",
        "SPICE2 Polynomial Source",
        "a VCVS (E) with a polynomial",
    ),
    removed(
        "square",
        "Controlled Square Oscillator",
        "a Voltage-Controlled Oscillator",
    ),
    removed(
        "table2d",
        "2-D Lookup Table",
        "a cell with a Verilog-A view",
    ),
    removed(
        "table3d",
        "3-D Lookup Table",
        "a cell with a Verilog-A view",
    ),
    removed("tline", "XSPICE Transmission Line", "a Transmission Line"),
    removed(
        "triangle",
        "Controlled Triangle Oscillator",
        "a Voltage-Controlled Oscillator",
    ),
    removed("v_to_real", "Analog-to-Real Observer", HDL_PORT),
    removed(
        "xfer",
        "AC Transfer Table",
        "a VCVS (E) in frequency table mode",
    ),
    removed("xyce_d_add", "Full Adder", VERILOG_VIEW),
    removed("zener", "XSPICE Zener", "a Zener Diode"),
];

/// The removed part a placement of `kind` was.
pub fn removed_kind(kind: &str) -> Option<&'static RemovedPart> {
    REMOVED_KINDS.iter().find(|part| part.stored == kind)
}

/// The removed part a binding to `cell` in view `xspice` of library
/// `rspice` was.
pub fn removed_code_model(library: &str, cell: &str, view: &str) -> Option<&'static RemovedPart> {
    (library == "rspice" && view == "xspice")
        .then(|| REMOVED_CODE_MODELS.iter().find(|part| part.stored == cell))
        .flatten()
}

/// One placement of a removed part: the reference it is known by and the
/// part it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedPlacement {
    pub reference: String,
    pub part: &'static RemovedPart,
}

/// Every placement of a removed part in a file's JSON, wherever in it a
/// schematic is kept: an object naming a removed `kind`, or bound through
/// `library_cell` to a removed code model, with the `name` it is referred
/// to by. A file holding a removed kind does not read at all, so its JSON
/// is all there is to read it from.
pub fn removed_placements(file: &serde_json::Value) -> Vec<RemovedPlacement> {
    let mut found = Vec::new();
    let mut pending = vec![file];
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::Object(object) => {
                if let Some(part) = removed_part_of(object) {
                    let reference = object
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    found.push(placement(reference, part));
                }
                pending.extend(object.values());
            }
            serde_json::Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    in_reading_order(found)
}

/// Every placement of a removed code model among the components of
/// `documents`: a file that reads can still bind a catalog cell this build
/// no longer has.
pub fn removed_placements_in<'a>(
    documents: impl IntoIterator<Item = &'a super::document::SchematicDocument>,
) -> Vec<RemovedPlacement> {
    placements_of_removed_models(
        documents
            .into_iter()
            .flat_map(|document| &document.components),
    )
}

/// Every placement of a removed code model among `components`.
pub fn removed_placements_among(components: &[Component]) -> Vec<RemovedPlacement> {
    placements_of_removed_models(components)
}

fn placements_of_removed_models<'a>(
    components: impl IntoIterator<Item = &'a Component>,
) -> Vec<RemovedPlacement> {
    let found = components
        .into_iter()
        .filter_map(|component| {
            let binding = component.library_cell.as_ref()?;
            let part = removed_code_model(&binding.library, &binding.cell, &binding.view)?;
            Some(placement(&component.name, part))
        })
        .collect();
    in_reading_order(found)
}

fn placement(reference: &str, part: &'static RemovedPart) -> RemovedPlacement {
    RemovedPlacement {
        reference: reference.to_owned(),
        part,
    }
}

/// `found` in the order a reader looks references up, each once.
fn in_reading_order(mut found: Vec<RemovedPlacement>) -> Vec<RemovedPlacement> {
    found.sort_by(|left, right| {
        rspice_vocabulary::natural_order::natural_cmp(&left.reference, &right.reference)
    });
    found.dedup();
    found
}

/// The removed part the stored component `object` was, if any.
fn removed_part_of(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<&'static RemovedPart> {
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    object.get("name")?;
    if let Some(part) = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .and_then(removed_kind)
    {
        return Some(part);
    }
    let binding = object.get("library_cell")?;
    removed_code_model(
        &text(binding, "library")?,
        &text(binding, "cell")?,
        &text(binding, "view")?,
    )
}

/// What a reader is told of the stored file `contents` when it places
/// removed parts; None when it places none or is not JSON at all.
pub fn removed_parts_refusal(contents: &str) -> Option<String> {
    let file = serde_json::from_str::<serde_json::Value>(contents).ok()?;
    let placements = removed_placements(&file);
    (!placements.is_empty()).then(|| removed_parts_message(&placements))
}

/// What a reader is told of a file holding removed parts: that it was not
/// opened or changed, how to open it, and what each part was and what
/// replaces it, the placements of one part in one sentence.
pub fn removed_parts_message(placements: &[RemovedPlacement]) -> String {
    with_replacements(
        "This file was not opened because it uses parts RSpice no longer has, and it was not \
         changed. To open it, delete those parts in the earlier version of RSpice that saved \
         it and save the file, then open it here and place their replacements.",
        placements,
    )
}

/// What a reader is told of a copy holding removed parts, as
/// [`removed_parts_message`] tells it of a file.
pub fn removed_parts_in_a_copy(placements: &[RemovedPlacement]) -> String {
    with_replacements(
        "The copy uses parts this RSpice no longer has. Copy the rest without them, and place \
         their replacements here.",
        placements,
    )
}

/// `opening`, then what each part was and what replaces it, the placements
/// of one part in one sentence.
fn with_replacements(opening: &str, placements: &[RemovedPlacement]) -> String {
    let mut by_part: Vec<(&RemovedPart, Vec<&str>)> = Vec::new();
    for placement in placements {
        match by_part.iter_mut().find(|(part, _)| *part == placement.part) {
            Some((_, references)) => references.push(&placement.reference),
            None => by_part.push((placement.part, vec![&placement.reference])),
        }
    }
    let mut message = opening.to_owned();
    for (part, references) in by_part {
        let (verb, place) = if references.len() == 1 {
            ("was", "its")
        } else {
            ("were each", "their")
        };
        message.push_str(&format!(
            " {} {verb} the {}; use {} in {place} place.",
            and_list(&references),
            part.name,
            part.replacement
        ));
    }
    message
}

/// `items` joined as a sentence lists them.
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rspice_core::xspice::CodeModelRegistry;

    use super::*;
    use crate::schematic::component_type::ComponentType;

    /// The code models the removed kinds wrote, and the other names the
    /// engine registers them by.
    const REMOVED_KIND_MODELS: &[&str] = &[
        "gain",
        "summer",
        "mult",
        "divide",
        "divider",
        "limit",
        "int",
        "integrator",
        "d_dt",
        "differentiator",
        "d_inverter",
        "xyce_d_inverter",
        "d_buffer",
        "xyce_d_buffer",
        "d_and",
        "xyce_d_and",
        "d_or",
        "xyce_d_or",
        "d_nand",
        "xyce_d_nand",
        "d_nor",
        "xyce_d_nor",
        "d_xor",
        "xyce_d_xor",
        "d_tristate",
        "d_dff",
        "xyce_d_dff",
        "d_jkff",
        "xyce_d_jkff",
        "d_srlatch",
        "adc_bridge",
        "dac_bridge",
    ];

    /// The other names the engine registers a removed code model by.
    const REMOVED_ALIASES: &[&str] = &[
        "xyce_d_dlatch",
        "d_genlut",
        "xyce_d_tff",
        "xyce_d_xnor",
        "filesource",
        "r_to_v",
        "seegen",
        "icm_spice2poly",
    ];

    #[test]
    fn every_registered_code_model_has_one_reviewed_disposition() {
        let registry = CodeModelRegistry::with_builtins();
        let mut dispositions = HashMap::<&str, &str>::new();
        let mut classify = |name: &'static str, disposition: &'static str| {
            assert!(registry.contains(name), "{name} is not registered");
            assert!(
                dispositions.insert(name, disposition).is_none(),
                "duplicate disposition for {name}"
            );
        };

        // The removed kinds' code models run on a deck's A-cards.
        for name in REMOVED_KIND_MODELS {
            classify(name, "removed.kind");
        }
        // Diagnostic conformance model; useful in decks/tests, not a circuit
        // device and therefore deliberately absent from the placement UI.
        classify(
            "print_param_types",
            "non-device.diagnostic.print_param_types",
        );
        // A deck-level stimulus that replays a VCD file. The Stimulus
        // workspace's VCD import is where it reaches the UI, not a symbol.
        classify("d_vcd", "non-device.deck-stimulus.d_vcd");
        // PSpice's N and O interface devices. A PSpice deck's interface
        // subcircuits name them, and the builder puts them on U pins that
        // meet analog nodes; a schematic's digital parts convert through the
        // converter parts, so neither has a symbol.
        classify("dinput", "non-device.pspice-interface.dinput");
        classify("doutput", "non-device.pspice-interface.doutput");
        // The microstrips are functional parts over their code models.
        classify("mlin", "rspice.functional.microstrip_line");
        classify("cpmlin", "rspice.functional.coupled_microstrip");
        classify("msopen", "rspice.functional.microstrip_open");
        // The multi-bit converters are placed from their own catalog, whose
        // parts redraw their pins as their settings change.
        for descriptor in crate::schematic::converter_catalog::converter_parts() {
            classify(descriptor.model_type, descriptor.stable_id);
        }
        // The removed parts' code models run on a deck's A-cards; no part
        // places them. A file may still name one the engine has since
        // dropped, so only those it registers are classified here.
        for name in REMOVED_CODE_MODELS
            .iter()
            .map(|part| part.stored)
            .chain(REMOVED_ALIASES.iter().copied())
        {
            if registry.contains(name) && !dispositions.contains_key(name) {
                dispositions.insert(name, "removed.deck-only");
            }
        }

        let mut missing = registry
            .model_names()
            .into_iter()
            .filter(|name| !dispositions.contains_key(name))
            .collect::<Vec<_>>();
        missing.sort_unstable();
        assert!(
            missing.is_empty(),
            "unclassified XSPICE registry names: {missing:?}"
        );
        assert_eq!(dispositions.len(), registry.len());
    }

    /// No kind this build has is listed as removed, so a file is refused
    /// only for a part this build cannot open.
    /// One sentence per part, naming every reference it had, after the
    /// sentences that say the file was neither opened nor changed.
    #[test]
    fn the_message_names_each_part_once_with_every_reference_it_had() {
        let gate = removed_kind("XspiceAndGate").expect("a removed kind");
        let divider = removed_code_model("rspice", "d_fdiv", "xspice").expect("a removed model");
        let message = removed_parts_message(&[
            placement("A1", gate),
            placement("A2", divider),
            placement("A3", gate),
        ]);
        assert_eq!(
            message,
            format!(
                "This file was not opened because it uses parts RSpice no longer has, and it was \
                 not changed. To open it, delete those parts in the earlier version of RSpice that \
                 saved it and save the file, then open it here and place their replacements. \
                 A1 and A3 were each the \
                 {}; use {} in their place. A2 was the {}; use {} in its place.",
                gate.name, gate.replacement, divider.name, divider.replacement
            )
        );
    }

    /// A stored component is found by its kind or by its catalog binding,
    /// wherever in the file it is kept, and read in reference order.
    #[test]
    fn placements_are_found_by_kind_and_by_binding_in_reference_order() {
        let file = serde_json::json!({
            "workspace": {"schematic_buffers": {"user/top/schematic": {"components": [
                {"name": "A10", "kind": "XspiceSummer"},
                {"name": "R1", "kind": "Resistor"},
                {"name": "A2", "kind": "CellInstance",
                 "library_cell": {"library": "rspice", "cell": "d_fdiv", "view": "xspice"}},
                {"name": "X1", "kind": "CellInstance",
                 "library_cell": {"library": "rspice", "cell": "RSPICE_FN_POT", "view": "functional"}},
            ]}}}
        });
        let found = removed_placements(&file)
            .into_iter()
            .map(|placement| (placement.reference, placement.part.stored))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            vec![
                ("A2".to_owned(), "d_fdiv"),
                ("A10".to_owned(), "XspiceSummer")
            ]
        );
        assert_eq!(removed_parts_refusal("not json"), None);
        assert_eq!(
            removed_parts_refusal(r#"{"name": "R1", "kind": "Resistor"}"#),
            None
        );
    }

    #[test]
    fn no_kind_this_build_has_is_listed_as_removed() {
        for kind in ComponentType::ALL {
            let stored = serde_json::to_value(kind).expect("a kind is stored by name");
            let stored = stored.as_str().expect("a kind is stored as a string");
            assert!(
                removed_kind(stored).is_none(),
                "{stored} is listed as removed"
            );
        }
        let part = removed_kind("XspiceAndGate").expect("the event-driven AND gate");
        assert_eq!(part.name, "AND Gate (event-driven)");
        assert_eq!(part.replacement, "an AND Gate");
    }

    #[test]
    fn a_removed_code_model_is_found_only_under_its_catalog_binding() {
        let part = removed_code_model("rspice", "d_fdiv", "xspice").expect("the divider");
        assert_eq!(part.name, "Frequency Divider");
        assert_eq!(part.replacement, "a Counter");
        assert!(removed_code_model("rspice", "d_fdiv", "functional").is_none());
        assert!(removed_code_model("mylib", "d_fdiv", "xspice").is_none());
        assert!(removed_code_model("rspice", "resistor", "xspice").is_none());
    }
}
