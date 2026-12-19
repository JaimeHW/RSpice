//! The parts this RSpice no longer has, under the names a project stored
//! them by, each with what does its work now.
//!
//! The engine still runs every code model on a deck's A-cards; only the
//! schematic parts that placed them are gone.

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
    removed("sidiode", "Ideal Diode", "a Diode"),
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

/// The removed part a binding to `cell` in view `xspice` of library
/// `rspice` was.
pub fn removed_code_model(library: &str, cell: &str, view: &str) -> Option<&'static RemovedPart> {
    (library == "rspice" && view == "xspice")
        .then(|| REMOVED_CODE_MODELS.iter().find(|part| part.stored == cell))
        .flatten()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rspice_core::xspice::CodeModelRegistry;

    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::device_descriptor::DeviceImplementation;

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

    const fn legacy_xspice_aliases(kind: ComponentType) -> &'static [&'static str] {
        match kind {
            ComponentType::XspiceDivider => &["divider"],
            ComponentType::XspiceIntegrator => &["integrator"],
            ComponentType::XspiceDifferentiator => &["differentiator"],
            ComponentType::XspiceBuffer => &["xyce_d_buffer"],
            ComponentType::XspiceAndGate => &["xyce_d_and"],
            ComponentType::XspiceInverter => &["xyce_d_inverter"],
            ComponentType::XspiceNandGate => &["xyce_d_nand"],
            ComponentType::XspiceNorGate => &["xyce_d_nor"],
            ComponentType::XspiceOrGate => &["xyce_d_or"],
            ComponentType::XspiceXorGate => &["xyce_d_xor"],
            ComponentType::XspiceDFlipFlop => &["xyce_d_dff"],
            ComponentType::XspiceJkFlipFlop => &["xyce_d_jkff"],
            _ => &[],
        }
    }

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

        for kind in ComponentType::ALL {
            if let DeviceImplementation::Xspice { model_type } = kind.descriptor().implementation {
                classify(model_type, kind.descriptor().stable_id);
                for alias in legacy_xspice_aliases(kind) {
                    classify(alias, kind.descriptor().stable_id);
                }
            }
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
