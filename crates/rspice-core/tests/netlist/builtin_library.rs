//! The generic default cards a device with no chosen model runs, the named
//! devices of the RSpice library, and the functional parts compiled into the
//! binary.

use super::log_capture::lines_logged;
use rspice_core::builtin_lib::parts::{NAMED_PARTS, NamedPart};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::library::GenericDeviceFamily;
use rspice_core::netlist::{Netlist, unresolved_device_model_references};

/// The bias network and instance line that turn one family's device on,
/// naming `model` and carrying no `.MODEL` line of its own.
///
/// An `.op` that merely converges proves nothing, because a device biased
/// into cut-off converges trivially, so every family is biased hard on. The
/// p-channel MESFET's gate sits well below its source: the engine's own
/// MESFET default places its pinch-off at +2 V in the channel's frame.
fn probe_bias(family: GenericDeviceFamily, model: &str) -> String {
    match family {
        GenericDeviceFamily::Diode => format!("V1 a 0 5\nR1 a k 1k\nD1 k 0 {model}\n"),
        GenericDeviceFamily::NpnBjt => format!("V1 c 0 5\nV2 b 0 0.65\nQ1 c b 0 {model}\n"),
        GenericDeviceFamily::PnpBjt => format!("V1 c 0 -5\nV2 b 0 -0.65\nQ1 c b 0 {model}\n"),
        GenericDeviceFamily::Njfet => format!("V1 d 0 5\nV2 g 0 -0.5\nJ1 d g 0 {model}\n"),
        GenericDeviceFamily::Pjfet => format!("V1 d 0 -5\nV2 g 0 0.5\nJ1 d g 0 {model}\n"),
        GenericDeviceFamily::Nmesfet => format!("V1 d 0 5\nV2 g 0 -0.5\nZ1 d g 0 {model}\n"),
        GenericDeviceFamily::Pmesfet => format!("V1 d 0 -5\nV2 g 0 -3\nZ1 d g 0 {model}\n"),
        GenericDeviceFamily::Nmos => format!("V1 d 0 5\nV2 g 0 3\nM1 d g 0 0 {model}\n"),
        GenericDeviceFamily::Pmos => format!("V1 d 0 -5\nV2 g 0 -3\nM1 d g 0 0 {model}\n"),
        GenericDeviceFamily::NVdmos => format!("V1 d 0 10\nV2 g 0 6\nM1 d g 0 0 {model}\n"),
        GenericDeviceFamily::PVdmos => format!("V1 d 0 -10\nV2 g 0 -6\nM1 d g 0 0 {model}\n"),
        // The five-terminal placement the schematic generator emits, its
        // body contact tied to the source.
        GenericDeviceFamily::NmosSoi => format!("V1 d 0 3\nV2 g 0 3\nM1 d g 0 0 0 {model}\n"),
        GenericDeviceFamily::PmosSoi => {
            format!("V1 d 0 -3\nV2 g 0 -3\nM1 d g 0 0 0 {model}\n")
        }
    }
}

/// Current below which the probed device is not conducting in any useful
/// sense: an off device leaks at saturation-current scale, several decades
/// under this, while every probe here is biased hard on.
const CONDUCTION_FLOOR_AMPS: f64 = 1.0e-9;

/// Solve one probe deck and report the magnitude of the current it draws.
fn probed_current(deck: &str) -> Result<f64, String> {
    let parsed = Netlist::parse(deck).map_err(|error| format!("does not parse: {error}"))?;
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&parsed)
        .map_err(|error| format!("does not solve: {error}"))?;
    Ok(result
        .branch_current_named("v1")
        .map(f64::abs)
        .unwrap_or(0.0))
}

/// A deck that names a generic card and carries no `.MODEL` line binds the
/// empty card and conducts, drawing exactly the current the same deck draws
/// with the card written out. Equality is the real assertion: a fallback that
/// resolves the name but applies different parameters, a different polarity
/// or a different device is worse than one that refuses.
///
/// The checker is asked the same question in the same loop, because a verdict
/// that disagrees with the engine is the defect this pairing exists to catch.
#[test]
fn every_generic_card_binds_without_a_model_line_and_conducts() {
    let mut failures = Vec::new();

    for &family in GenericDeviceFamily::ALL {
        let name = family.model_name();
        let bias = probe_bias(family, name);
        let cardless = format!("* generic probe {name}\n{bias}.op\n.end\n");
        let carded = format!(
            "* generic probe {name}\n{}\n{bias}.op\n.end\n",
            family.card_source()
        );

        let parsed = Netlist::parse(&cardless).expect("card-less probe parses");
        let unresolved =
            unresolved_device_model_references(&parsed).expect("card-less probe flattens");
        if !unresolved.is_empty() {
            failures.push(format!(
                "{name}: checker reports the card-less reference unresolved: {unresolved:?}"
            ));
            continue;
        }

        let written = match probed_current(&carded) {
            Ok(written) => written,
            Err(error) => {
                failures.push(format!("{name} with the card written out {error}"));
                continue;
            }
        };
        let generic = match probed_current(&cardless) {
            Ok(generic) => generic,
            Err(error) => {
                failures.push(format!("{name} with no card {error}"));
                continue;
            }
        };
        if generic <= CONDUCTION_FLOOR_AMPS {
            failures.push(format!(
                "{name} does not conduct with no card: |I(V1)| = {generic:e} A"
            ));
        } else if written != generic {
            failures.push(format!(
                "{name}: with no card it draws {generic:e} A but the written-out card draws \
                 {written:e} A"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {} generic probes failed:\n  {}",
        failures.len(),
        GenericDeviceFamily::ALL.len(),
        failures.join("\n  ")
    );
}

/// A deck's own card of a generic name is what the name means there, as in
/// LTspice: the generic card stands in only where the deck defines none.
#[test]
fn a_deck_card_of_a_generic_name_wins() {
    let bias = probe_bias(GenericDeviceFamily::Diode, "D");
    let generic = probed_current(&format!("* generic diode\n{bias}.op\n.end\n"))
        .expect("the generic diode solves");
    let own = probed_current(&format!(
        "* own diode\n.model D D (IS=1e-9 RS=200)\n{bias}.op\n.end\n"
    ))
    .expect("the deck's own diode solves");
    assert!(
        (own - generic).abs() > 1.0e-6,
        "the deck's own card must change the current: {own:e} A against {generic:e} A"
    );
}

/// The names of the retired built-in parts are ordinary unknown names now.
#[test]
fn retired_built_in_part_names_are_unknown() {
    let netlist =
        Netlist::parse("* retired name\nV1 a 0 5\nR1 a k 1k\nQ1 k k 0 RSPICE_NPN\n.op\n.end\n")
            .expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("a retired part name names nothing");
    assert!(
        error.to_string().contains("unknown model 'RSPICE_NPN'"),
        "{error}"
    );
}

/// A deck that turns `part` on, naming it, with `cards` as its last lines.
fn named_part_deck(part: &NamedPart, cards: &str) -> String {
    // A folder can contain both polarities. Bias the device by its card,
    // keeping the three-terminal placement of the library's power MOSFETs.
    let card = part.card();
    let kind = card
        .split([' ', '\t', '('])
        .filter(|s| !s.is_empty())
        .nth(2)
        .unwrap();
    let bias = match kind.to_ascii_uppercase().as_str() {
        "VDMOS" | "NVDMOS" => format!("V1 d 0 10\nV2 g 0 4\nM1 d g 0 {}\n", part.name),
        "PVDMOS" => format!("V1 d 0 -10\nV2 g 0 -4\nM1 d g 0 {}\n", part.name),
        "RSPICE_FN_LINREG" => format!("V1 in 0 12\nX1 in 0 out {}\nR1 out 0 100\n", part.name),
        kind => probe_bias(
            GenericDeviceFamily::named(kind).unwrap_or_else(|| panic!("no bias for {card}")),
            part.name,
        ),
    };
    format!("* {}\n{bias}{cards}.op\n.end\n", part.name)
}

/// The lines about the RSpice library a run of `deck` logs, and the current
/// it draws.
fn library_lines(deck: &str) -> (f64, Vec<String>) {
    let (current, lines) = lines_logged(log::LevelFilter::Info, || probed_current(deck));
    let current = current.unwrap_or_else(|error| panic!("{deck}\n{error}"));
    let lines = (lines.into_iter())
        .filter(|line| line.contains("RSpice library"))
        .collect();
    (current, lines)
}

/// A deck that names a device of the library runs exactly what it runs with
/// the device's card written in it, at any temperature, and says where the
/// model came from.
#[test]
fn every_named_device_runs_as_its_card_written_in_the_deck_does() {
    for part in NAMED_PARTS {
        for temperature in ["", ".temp -40\n", ".temp 125\n"] {
            let named = named_part_deck(part, temperature);
            let written = named_part_deck(part, &format!("{}{temperature}", part.text));
            let (by_name, said) = library_lines(&named);
            let (by_card, silent) = library_lines(&written);
            assert!(by_name > CONDUCTION_FLOOR_AMPS, "{named}: {by_name:e} A");
            assert_eq!(by_name, by_card, "{named}");
            assert_eq!(
                said,
                [format!(
                    "Model {} comes from the RSpice library.",
                    part.name
                )]
            );
            assert_eq!(silent, [""; 0]);
        }
    }
}

/// The log speaks of what the circuit runs: not of a subcircuit no instance
/// places, and of a device another card starts from.
#[test]
fn the_log_names_the_library_models_the_circuit_runs() {
    let bias = "V1 a 0 5\nR1 a k 1k\n";
    let unused = ".subckt unused a\nD9 a 0 1N4148\n.ends\n";
    let (_, lines) = library_lines(&format!("* unused\n{bias}D1 k 0 D\n{unused}.op\n.end\n"));
    assert_eq!(lines, [""; 0]);

    let (_, lines) = library_lines(&format!(
        "* started from\n{bias}D1 k 0 mine\n.model mine AKO:1N4148 (RS=2)\n.op\n.end\n"
    ));
    assert_eq!(lines, ["Model 1N4148 comes from the RSpice library."]);
}

/// A device that runs on a functional part is placed on an `X` line and a
/// semiconductor on its own; what the deck calls LM317 goes first; and an
/// instance may set a value of the device.
#[test]
fn the_lm317_is_placed_as_a_subcircuit_is() {
    let voltage = |deck: &str| {
        let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("{deck}\n{error}"));
        let result = Engine::new(SimulationConfig::default()).run_dc_op(&netlist);
        let result = result.unwrap_or_else(|error| panic!("{deck}\n{error}"));
        result.try_voltage_named("out").expect("V(out)")
    };
    let bench = "* 5 V\nV1 in 0 12\nX1 in adj out LM317\nR1 out adj 240\nR2 adj 0 720\n";
    assert!((voltage(&format!("{bench}.op\n.end\n")) - 5.0).abs() < 0.2);
    let set = bench.replace("LM317", "LM317 VREF=1.3");
    assert!((voltage(&format!("{set}.op\n.end\n")) - 5.2).abs() < 0.2);
    let own = ".subckt lm317 a b c\nR1 a c 1\n.ends\n";
    assert!(voltage(&format!("{bench}{own}.op\n.end\n")) > 11.0);
    let (_, lines) = library_lines(&format!("{bench}{own}.op\n.end\n"));
    assert_eq!(lines, [""; 0]);

    for line in ["Q1 in adj out LM317", "X1 in adj out 2N3904"] {
        let deck =
            format!("* wrong line\nV1 in 0 12\n{line}\nR1 out 0 1k\nR2 adj 0 1k\n.op\n.end\n");
        let error = Netlist::parse(&deck)
            .map_err(|error| error.to_string())
            .and_then(|netlist| {
                Engine::new(SimulationConfig::default())
                    .run_dc_op(&netlist)
                    .map_err(|error| error.to_string())
            })
            .expect_err(line);
        let name = line.split_whitespace().last().unwrap_or_default();
        assert!(error.contains(name), "{line}: {error}");
    }
}

#[test]
fn functional_opamp_subcircuit_is_an_implicit_fallback() {
    let netlist = Netlist::parse(
        "* functional opamp follower\nVDD vdd 0 3.3\nV1 in 0 0.1\nX1 in out vdd 0 out RSPICE_FN_OPAMP\nR1 out 0 10k\n.op\n.end\n",
    )
    .expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("operating point converges");
    let output = result
        .try_voltage_named("out")
        .expect("output voltage present");
    assert!((output - 0.1).abs() < 1.0e-4, "unexpected output {output}");
}
