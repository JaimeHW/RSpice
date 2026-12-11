//! Spectre's `port` and `iprobe` components, and the analyses that read
//! them: `sp` onto `.SP`, `stb` and `hbstb` onto `.STB`, `pstb` onto `.PSTB`, and the port list
//! of a `qpsp`.
//!
//! A Spectre `port` is a source behind its reference resistance, which is
//! RSpice's RF port element, `P<name> p n PORT=k Z0=r <source>`. Spectre
//! states each level of a port as the voltage it puts across a load equal to
//! that resistance, so the source behind the resistance is twice the level;
//! `dbm=` is the power such a load takes.
//!
//! RSpice numbers a deck's ports once, on the port elements, where Spectre
//! numbers them on each S-parameter analysis: in the order its `ports=` list
//! gives, or by each port's `num=` when it lists none. So every `sp` in a
//! deck must number the ports alike. A `qpsp` names its ports on its card by
//! number, so it may list them in any order. With no S-parameter analysis
//! the numbers mean nothing, and the port elements carry none.
//!
//! A port makes the noise of its resistance at its own noise temperature,
//! `noisetemp=` in degrees Celsius, and at 290 K when it gives none. CHECKED
//! against Cadence's port reference,
//! <https://wyz569.github.io/virtuoso/doc/spectremod/Chap1_re_Independent_Resistive_Source_port_.html>:
//! "If not specified, the noise temperature is taken to be 290 K." A port
//! with `isnoisy=no`, or at absolute zero or below, is noiseless. The port
//! element carries that temperature in kelvin as `NOISETEMP=`, so every
//! noise analysis reads the port as Spectre does.
//!
//! An `iprobe` is a 0 V source: its current is positive flowing in at its
//! first terminal, as a voltage source's is at its positive one.

use std::collections::HashMap;

#[cfg(test)]
mod tests;

use super::periodic::{describe, frequency_sweep, spectre_array, unquoted};
use super::values::card_value;
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, error,
    require_no_nodes, take_assignment,
};
use crate::netlist::lexer::parse_spice_value_complete;

/// Spectre's reference resistance for a port that does not give `r=`.
const DEFAULT_REFERENCE_RESISTANCE: &str = "50";

/// One `port` component, as the analyses that number ports read it.
#[derive(Debug)]
struct SpectrePort {
    /// The instance name as the deck writes it.
    name: String,
    /// `num=` as lowered, when given.
    number: Option<String>,
    /// The subcircuit that declares the port, if one does.
    subcircuit: Option<String>,
    /// The temperature its resistance makes its noise at, in kelvin, as a
    /// card token; `None` when the port states it as RSpice cannot read,
    /// which its own lowering refuses.
    noise_temperature: Option<String>,
}

/// One `sp` or `qpsp` statement, as the port numbering reads it.
#[derive(Debug)]
struct ScatteringStatement {
    /// How a refusal names it: `Spectre sp analysis 'sp1'`.
    description: String,
    master: String,
    line: usize,
    /// The ports `ports=` lists, in order, if it lists any.
    ports: Option<Vec<String>>,
}

/// What the deck's ports, current probes and S-parameter analyses say,
/// read before any statement lowers.
#[derive(Debug, Default)]
pub(super) struct NetworkSymbols {
    /// Every port, in deck order.
    ports: Vec<SpectrePort>,
    /// Each current probe's lowercase name with the card it lowers to.
    probes: HashMap<String, String>,
    /// Every `sp` and `qpsp`, in deck order.
    scattering: Vec<ScatteringStatement>,
    /// The number each port element carries, by lowercase port name.
    numbers: HashMap<String, usize>,
}

impl NetworkSymbols {
    /// Record a `port` or `iprobe` component.
    pub(super) fn record_component(
        &mut self,
        instance: &SpectreInstance,
        subcircuit: Option<&str>,
    ) {
        match instance.master.as_str() {
            "port" => {
                let lowered = |name: &str| {
                    instance
                        .parameters
                        .iter()
                        .find(|assignment| assignment.name.eq_ignore_ascii_case(name))
                        .map(|assignment| SpectreModelAssignment {
                            name: assignment.name.clone(),
                            value: card_value(&assignment.value).into_owned(),
                            written: assignment.written.clone(),
                        })
                };
                self.ports.push(SpectrePort {
                    name: instance.name.clone(),
                    number: instance
                        .parameters
                        .iter()
                        .find(|assignment| assignment.name.eq_ignore_ascii_case("num"))
                        .map(|assignment| assignment.value.clone()),
                    subcircuit: subcircuit.map(str::to_owned),
                    noise_temperature: port_noise_temperature(
                        &instance.name,
                        lowered("isnoisy"),
                        lowered("noisetemp"),
                        0,
                    )
                    .ok(),
                });
            }
            "iprobe" => {
                self.probes.insert(
                    instance.name.to_ascii_lowercase(),
                    format!("V{}", instance.name),
                );
            }
            _ => {}
        }
    }

    /// Record what an analysis says about the deck's ports: an `sp`'s,
    /// `qpsp`'s, `psp`'s or `hbsp`'s port list.
    pub(super) fn record_analysis(&mut self, instance: &SpectreInstance, line: usize) {
        match instance.master.as_str() {
            "sp" | "qpsp" | "psp" | "hbsp" => self.scattering.push(ScatteringStatement {
                description: describe(instance),
                master: instance.master.clone(),
                line,
                ports: instance
                    .parameters
                    .iter()
                    .find(|assignment| assignment.name.eq_ignore_ascii_case("ports"))
                    .map(|assignment| spectre_array(&assignment.value)),
            }),
            _ => {}
        }
    }

    /// The card a current probe or a voltage source named `name` lowers to,
    /// through which an analysis reads a current or breaks a loop.
    pub(super) fn current_probe<'a>(
        &'a self,
        sources: &'a HashMap<String, String>,
        name: &str,
    ) -> Option<&'a String> {
        let key = name.to_ascii_lowercase();
        self.probes
            .get(&key)
            .or_else(|| sources.get(&key).filter(|source| source.starts_with('V')))
    }

    /// Number the ports as the deck's S-parameter analyses do.
    pub(super) fn number_ports(&mut self) -> Result<(), SpectreModelAdapterError> {
        let top = self
            .ports
            .iter()
            .filter(|port| port.subcircuit.is_none())
            .collect::<Vec<_>>();
        let find = |name: &str| {
            top.iter()
                .position(|port| port.name.eq_ignore_ascii_case(unquoted(name)))
        };
        // A list names ports that exist, each once.
        for statement in &self.scattering {
            let Some(listed) = &statement.ports else {
                continue;
            };
            if listed.is_empty() {
                return Err(error(
                    statement.line,
                    format!("{} lists no port in ports=", statement.description),
                ));
            }
            for (index, name) in listed.iter().enumerate() {
                if find(name).is_none() {
                    return Err(error(
                        statement.line,
                        format!(
                            "{} lists '{name}' in ports=, which is not a port declared at the top \
                             of this file",
                            statement.description
                        ),
                    ));
                }
                if listed[..index]
                    .iter()
                    .any(|other| unquoted(other).eq_ignore_ascii_case(unquoted(name)))
                {
                    return Err(error(
                        statement.line,
                        format!(
                            "{} lists port '{name}' twice in ports=; list each port once",
                            statement.description
                        ),
                    ));
                }
            }
        }

        let sp = self
            .scattering
            .iter()
            .filter(|statement| statement.master == "sp")
            .collect::<Vec<_>>();
        let mut numbers = HashMap::new();
        if let Some(first) = sp.iter().find(|statement| statement.ports.is_some()) {
            let order = first.ports.as_deref().unwrap_or_default();
            let same = |other: &ScatteringStatement| {
                other.ports.as_deref().is_some_and(|listed| {
                    listed.len() == order.len()
                        && listed
                            .iter()
                            .zip(order)
                            .all(|(a, b)| unquoted(a).eq_ignore_ascii_case(unquoted(b)))
                })
            };
            if let Some(other) = sp.iter().find(|other| !same(other)) {
                return Err(error(
                    other.line,
                    format!(
                        "{} numbers the ports otherwise than {}; RSpice numbers a deck's ports \
                         once, on its port elements, so give every sp the same ports= list",
                        other.description, first.description
                    ),
                ));
            }
            for (index, name) in order.iter().enumerate() {
                let port = &top[find(name).expect("the list was checked above")];
                numbers.insert(port.name.to_ascii_lowercase(), index + 1);
            }
        } else if !self.scattering.is_empty() {
            // Every port by its `num=`: what an `sp` without a list reads,
            // and what a periodic one without a list reads too.
            let every = sp.first().copied().or_else(|| {
                self.scattering
                    .iter()
                    .find(|statement| statement.ports.is_none())
            });
            let declared = top
                .iter()
                .map(|port| {
                    port.number
                        .as_deref()
                        .and_then(|number| number.trim().parse::<usize>().ok())
                })
                .collect::<Vec<_>>();
            let mut sorted = declared.iter().copied().collect::<Option<Vec<_>>>();
            let dense = sorted.as_mut().is_some_and(|sorted| {
                sorted.sort_unstable();
                sorted
                    .iter()
                    .enumerate()
                    .all(|(index, number)| *number == index + 1)
            });
            match (every, dense) {
                (_, true) => {
                    for (port, number) in top.iter().zip(&declared) {
                        numbers.insert(
                            port.name.to_ascii_lowercase(),
                            number.expect("every number was read above"),
                        );
                    }
                }
                (Some(statement), false) => {
                    return Err(every_port_refusal(statement, &top));
                }
                // Only periodic analyses that list their ports: they name them by
                // number on the card, so any numbering serves.
                (None, false) => {
                    for (index, port) in top.iter().enumerate() {
                        numbers.insert(port.name.to_ascii_lowercase(), index + 1);
                    }
                }
            }
        }
        self.numbers = numbers;
        Ok(())
    }

    /// The port element numbered `number`.
    fn numbered(&self, number: usize) -> Option<&SpectrePort> {
        self.ports
            .iter()
            .find(|port| self.number(&port.name) == Some(number))
    }

    /// The number the port element named `name` carries.
    pub(super) fn number(&self, name: &str) -> Option<usize> {
        self.numbers.get(&name.to_ascii_lowercase()).copied()
    }
}

/// Why an analysis that reads every port by its `num=` cannot number them.
fn every_port_refusal(
    statement: &ScatteringStatement,
    ports: &[&SpectrePort],
) -> SpectreModelAdapterError {
    let analysis = &statement.description;
    if ports.is_empty() {
        return error(
            statement.line,
            format!(
                "{analysis} reads the ports of the circuit, and this file declares none at its top; \
                 add a port component at each port"
            ),
        );
    }
    if let Some(port) = ports.iter().find(|port| port.number.is_none()) {
        return error(
            statement.line,
            format!(
                "{analysis} lists no ports=, so it reads every port by its num=, and port '{}' gives \
                 no num=; give each port its number, or list the ports in ports=",
                port.name
            ),
        );
    }
    if let Some(port) = ports.iter().find(|port| {
        port.number
            .as_deref()
            .is_some_and(|number| number.trim().parse::<usize>().is_err())
    }) {
        return error(
            statement.line,
            format!(
                "{analysis} reads every port by its num=, and port '{}' gives num={}; RSpice reads a \
                 port number written as a whole number, so write it as one",
                port.name,
                port.number.as_deref().unwrap_or_default()
            ),
        );
    }
    error(
        statement.line,
        format!(
            "{analysis} reads every port by its num=, and they are {}; RSpice numbers ports from 1 \
             with none missed or repeated, so renumber them",
            ports
                .iter()
                .map(|port| format!("num={}", port.number.as_deref().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )
}

/// How a refusal names a component: `Spectre port 'P1'`.
fn describe_component(instance: &SpectreInstance) -> String {
    format!("Spectre {} '{}'", instance.master, instance.name)
}

/// `value` read as a number, when it is written as one.
fn number(value: &str) -> Option<f64> {
    parse_spice_value_complete(value.trim()).ok()
}

/// Whether two lowered values state the same number, or are written alike.
fn same_value(a: &str, b: &str) -> bool {
    match (number(a), number(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

/// A lowered value without the braces or single quotes that make it one
/// expression token.
fn bare(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|inner| inner.strip_suffix('\''))
        })
        .unwrap_or(value)
}

/// Twice a level, as a card token: the source behind a port's resistance
/// for a level the port puts across a matched load. Doubling a number is
/// exact, so a number stays one.
pub(super) fn doubled(value: &str) -> String {
    match number(value) {
        Some(number) => number_text(2.0 * number),
        None => format!("{{2*({})}}", bare(value)),
    }
}

/// A number as a card token that reads back as exactly it: the shorter of
/// its plain and scientific spellings.
fn number_text(value: f64) -> String {
    let plain = value.to_string();
    let scientific = format!("{value:e}");
    if plain.len() <= scientific.len() {
        plain
    } else {
        scientific
    }
}

/// The peak voltage a port puts across a load equal to its resistance `r`
/// when the load takes `dbm` dBm: the load takes `v²/(2r)`.
fn amplitude_for_power(r: &str, dbm: &str) -> String {
    match (number(r), number(dbm)) {
        (Some(r), Some(dbm)) => {
            let watts = 1e-3 * 10f64.powf(dbm / 10.0);
            number_text((2.0 * r * watts).sqrt())
        }
        _ => format!("{{sqrt(2*({})*1e-3*pow(10,({})/10))}}", bare(r), bare(dbm)),
    }
}

/// Kelvin less degrees Celsius.
const CELSIUS_ZERO_KELVIN: f64 = 273.15;

/// The temperature, in kelvin, a port makes the noise of its resistance at,
/// as a card token: 290 K unless `noisetemp=` gives one in degrees Celsius,
/// and zero, noiseless, for `isnoisy=no` or at absolute zero or below.
fn port_noise_temperature(
    port: &str,
    isnoisy: Option<SpectreModelAssignment>,
    noisetemp: Option<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    if let Some(isnoisy) = isnoisy {
        let value = unquoted(&isnoisy.value);
        if value.eq_ignore_ascii_case("no") {
            return Ok("0".to_owned());
        }
        if !value.eq_ignore_ascii_case("yes") {
            return Err(error(
                line,
                format!(
                    "{port} gives isnoisy={}; Spectre reads isnoisy= as yes or no, so give one",
                    isnoisy.written
                ),
            ));
        }
    }
    Ok(match noisetemp {
        None => "290".to_owned(),
        Some(celsius) => match number(&celsius.value) {
            Some(celsius) => number_text((celsius + CELSIUS_ZERO_KELVIN).max(0.0)),
            None => format!(
                "{{max(0,({})+{CELSIUS_ZERO_KELVIN})}}",
                bare(&celsius.value)
            ),
        },
    })
}

/// Lower `port` to RSpice's RF port element.
pub(super) fn lower_spectre_port(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let port = describe_component(instance);
    let [positive, negative] = instance.nodes.as_slice() else {
        return Err(error(
            line,
            format!(
                "{port} names {} nodes; RSpice's port has two terminals, so connect it between \
                 two nodes and bias it through components of its own",
                instance.nodes.len()
            ),
        ));
    };
    let network = &symbols.network;
    if let Some(subcircuit) = network
        .ports
        .iter()
        .find(|candidate| candidate.name == instance.name)
        .and_then(|candidate| candidate.subcircuit.as_deref())
    {
        return Err(error(
            line,
            format!(
                "{port} is declared inside subcircuit '{subcircuit}'; RSpice reads a Spectre port \
                 at the top of the deck, so move it there"
            ),
        ));
    }
    // Every value below lands on the element card itself.
    let mut parameters = instance
        .parameters
        .iter()
        .map(|assignment| SpectreModelAssignment {
            name: assignment.name.clone(),
            value: if assignment.name.eq_ignore_ascii_case("type") {
                assignment.value.clone()
            } else {
                card_value(&assignment.value).into_owned()
            },
            written: assignment.written.clone(),
        })
        .collect::<Vec<_>>();
    // The number is the deck's, read before any statement lowered.
    let _ = take_assignment(&mut parameters, "num");
    let noise_temperature = port_noise_temperature(
        &port,
        take_assignment(&mut parameters, "isnoisy"),
        take_assignment(&mut parameters, "noisetemp"),
        line,
    )?;

    let resistance = take_assignment(&mut parameters, "r");
    let r = resistance
        .as_ref()
        .map_or(DEFAULT_REFERENCE_RESISTANCE, |r| r.value.as_str())
        .to_owned();
    match take_assignment(&mut parameters, "ro") {
        Some(ro) if !same_value(&ro.value, &r) => {
            return Err(error(
                line,
                format!(
                    "{port} gives r={} and ro={}; Spectre refers the S-parameters to r= and \
                     terminates its transient, shooting and AC analyses in ro=, and RSpice's port \
                     uses one resistance for both, so give them the same value",
                    resistance
                        .as_ref()
                        .map_or(DEFAULT_REFERENCE_RESISTANCE, |r| r.written.as_str()),
                    ro.written
                ),
            ));
        }
        Some(_) => {}
        None if !same_value(&r, DEFAULT_REFERENCE_RESISTANCE) => {
            let written = resistance.as_ref().map_or("", |r| r.written.as_str());
            return Err(error(
                line,
                format!(
                    "{port} gives r={written} and no ro=; Spectre's documentation gives ro=, the \
                     resistance its transient, shooting and AC analyses terminate the port in, as \
                     50 Ohm, and RSpice's port uses r= for those too, so give ro={written} as well"
                ),
            ));
        }
        None => {}
    }
    for name in ["x", "xo"] {
        if let Some(reactance) =
            take_assignment(&mut parameters, name).filter(|value| number(&value.value) != Some(0.0))
        {
            return Err(error(
                line,
                format!(
                    "{port} gives {name}={}, a reactance in its reference impedance; RSpice's port \
                     refers to a resistance, so remove {name}=",
                    reactance.written
                ),
            ));
        }
    }
    for name in ["harmvec", "rvec", "xvec"] {
        if take_assignment(&mut parameters, name).is_some() {
            return Err(error(
                line,
                format!(
                    "{port} sets its impedance harmonic by harmonic with {name}=; RSpice's port has \
                     one resistance at every harmonic, so remove {name}="
                ),
            ));
        }
    }
    if let Some(multiplicity) =
        take_assignment(&mut parameters, "m").filter(|value| number(&value.value) != Some(1.0))
    {
        return Err(error(
            line,
            format!(
                "{port} gives m={}; RSpice's port has no multiplicity, so write each port it \
                 stands for",
                multiplicity.written
            ),
        ));
    }
    if take_assignment(&mut parameters, "pacdbm").is_some() {
        return Err(error(
            line,
            format!(
                "{port} gives its periodic AC drive as pacdbm=; RSpice reads that drive as a \
                 voltage, so give it as pacmag="
            ),
        ));
    }
    if let Some(dbm) = take_assignment(&mut parameters, "dbm") {
        if parameters
            .iter()
            .any(|assignment| assignment.name.eq_ignore_ascii_case("ampl"))
        {
            return Err(error(
                line,
                format!("{port} gives both ampl= and dbm=, which state one amplitude; give one"),
            ));
        }
        parameters.push(SpectreModelAssignment {
            name: "ampl".to_owned(),
            value: amplitude_for_power(&r, &dbm.value),
            written: dbm.written,
        });
    }
    // The second tone and the listed tones take their powers the same way.
    for (power, amplitude, listed) in [("dbm2", "ampl2", false), ("dbmvec", "amplvec", true)] {
        let Some(dbm) = take_assignment(&mut parameters, power) else {
            continue;
        };
        if parameters
            .iter()
            .any(|assignment| assignment.name.eq_ignore_ascii_case(amplitude))
        {
            return Err(error(
                line,
                format!(
                    "{port} gives both {amplitude}= and {power}=, which state one amplitude; give \
                     one"
                ),
            ));
        }
        let value = if listed {
            let amplitudes: Vec<String> = super::periodic::spectre_array(&dbm.value)
                .iter()
                .map(|dbm| amplitude_for_power(&r, dbm))
                .collect();
            format!("[{}]", amplitudes.join(" "))
        } else {
            amplitude_for_power(&r, &dbm.value)
        };
        parameters.push(SpectreModelAssignment {
            name: amplitude.to_owned(),
            value,
            written: dbm.written,
        });
    }

    let dc_type = parameters
        .iter()
        .find(|assignment| assignment.name.eq_ignore_ascii_case("type"))
        .is_none_or(|kind| unquoted(&kind.value).eq_ignore_ascii_case("dc"));
    let waveform = super::source_waveform(instance, &mut parameters, line, &doubled)?;
    let magnitude = take_assignment(&mut parameters, "mag");
    let phase = take_assignment(&mut parameters, "phase");
    super::periodic::take_source_parameters(&mut parameters);
    super::reject_remaining_parameters(&parameters, instance, line)?;

    let mut card = format!("P{} {positive} {negative}", instance.name);
    if let Some(number) = network.number(&instance.name) {
        card.push_str(&format!(" PORT={number}"));
    }
    card.push_str(&format!(
        " Z0={} NOISETEMP={noise_temperature}",
        card_value(&r)
    ));
    if dc_type {
        card.push_str(&format!(" DC {waveform}"));
    } else {
        card.push_str(&format!(" {waveform}"));
    }
    match (magnitude, phase) {
        (Some(magnitude), phase) => {
            card.push_str(&format!(" AC {}", doubled(&magnitude.value)));
            if let Some(phase) = phase {
                card.push_str(&format!(" {}", phase.value));
            }
        }
        (None, Some(_)) => {
            return Err(error(line, format!("{port} declares phase= without mag=")));
        }
        (None, None) => {}
    }
    Ok(card)
}

/// Lower `iprobe` to a 0 V source between its terminals.
pub(super) fn lower_spectre_iprobe(
    instance: &SpectreInstance,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let probe = describe_component(instance);
    let [input, output] = instance.nodes.as_slice() else {
        return Err(error(
            line,
            format!(
                "{probe} names {} nodes; a current probe sits between two",
                instance.nodes.len()
            ),
        ));
    };
    if !instance.parameters.is_empty() {
        return Err(error(
            line,
            format!(
                "{probe} gives {}; a current probe takes no parameters",
                instance
                    .parameters
                    .iter()
                    .map(|parameter| format!("{}=", parameter.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(format!("V{} {input} {output} 0", instance.name))
}

/// Take a `file=` and the settings that only shape the file, refusing the
/// file: RSpice keeps an analysis's S-parameters with the run's results.
fn refuse_output_file(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    if let Some(file) = take_assignment(parameters, "file") {
        return Err(error(
            line,
            format!(
                "{analysis} writes its S-parameters to file={}; RSpice keeps them with the run's \
                 results and writes no file from the statement, so remove file=",
                file.written
            ),
        ));
    }
    // Without a file they shape nothing.
    for name in ["datafmt", "datatype"] {
        let _ = take_assignment(parameters, name);
    }
    Ok(())
}

/// Lower `sp` to `.SP` over the deck's port elements.
pub(super) fn lower_spectre_sp(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    require_no_nodes(instance, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    // The order was read into the port elements' numbers.
    let _ = take_assignment(parameters, "ports");
    if symbols.network.numbers.is_empty() {
        return Err(error(
            line,
            format!(
                "{analysis} reads the ports of the circuit, and this file declares none at its \
                 top; add a port component at each port"
            ),
        ));
    }
    let noise = sp_noise(&analysis, symbols, parameters, line)?;
    if let Some(noisedata) = take_assignment(parameters, "noisedata")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("no"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} writes port noise to its S-parameter file with noisedata={}; RSpice \
                 keeps the port noise with the run's results, so remove noisedata=",
                noisedata.written
            ),
        ));
    }
    if let Some(mode) = take_assignment(parameters, "mode")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("ss"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} gives mode={}, the mixed-mode S-parameters; RSpice reads single-ended \
                 S-parameters from a Spectre sp, so remove mode=",
                mode.written
            ),
        ));
    }
    if let Some(kind) = take_assignment(parameters, "paramtype")
        .filter(|value| !unquoted(&value.value).eq_ignore_ascii_case("s"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} gives paramtype={}; RSpice reads S-parameters from a Spectre sp, which \
                 is Spectre's paramtype=s, so remove paramtype=",
                kind.written
            ),
        ));
    }
    refuse_output_file(&analysis, parameters, line)?;
    Ok(if noise {
        format!(".SP {sweep} DONOISE")
    } else {
        format!(".SP {sweep}")
    })
}

/// Whether an `sp` computes port noise, which `.SP DONOISE` computes as
/// Spectre does when the noise figure reads port 1 in and port 2 out.
///
/// Spectre's sp computes noise for `donoise=yes`, and for an `oprobe=`
/// that names a port; `donoise=` is `no` when unsaid. `oprobe=` names the
/// output and `iprobe=` the input; `.SP`'s two-port noise figure reads
/// port 1 as its input and port 2 as its output, with no other port.
fn sp_noise(
    analysis: &str,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<bool, SpectreModelAdapterError> {
    let donoise = take_assignment(parameters, "donoise");
    let output = take_assignment(parameters, "oprobe");
    let input = take_assignment(parameters, "iprobe");
    let asked = output.is_some()
        || donoise
            .as_ref()
            .is_some_and(|donoise| !unquoted(&donoise.value).eq_ignore_ascii_case("no"));
    if !asked {
        return Ok(false);
    }
    let network = &symbols.network;
    if network.numbers.len() != 2 {
        return Err(error(
            line,
            format!(
                "{analysis} computes port noise over {} ports; RSpice's .SP gives the noise \
                 figure of a two-port, port 1 in and port 2 out, so give the sp two ports",
                network.numbers.len()
            ),
        ));
    }
    for (probe, role, expected) in [(&input, "input", 1), (&output, "output", 2)] {
        let Some(probe) = probe else {
            continue;
        };
        let name = unquoted(&probe.value);
        match network.number(name) {
            Some(number) if number == expected => {}
            Some(number) => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives {}={}, port {number}, as its noise {role}; RSpice's \
                         .SP reads port 1 as the input of the noise figure and port 2 as its \
                         output, so number {} as port {expected}",
                        probe.name, probe.written, probe.written
                    ),
                ));
            }
            None => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives {}={}, which is not one of its ports; RSpice's .SP \
                         reads the noise {role} at a port, so name one",
                        probe.name, probe.written
                    ),
                ));
            }
        }
    }
    Ok(true)
}

/// The port numbers a `qpsp` lists, in its order, as `.QPSP PORTS=` writes
/// them; empty when it lists none and so reads every port in number order.
pub(super) fn qpsp_ports(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Vec<usize>, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let network = &symbols.network;
    let Some(listed) = take_assignment(parameters, "ports") else {
        if network.numbers.is_empty() {
            return Err(error(
                line,
                format!(
                    "{analysis} reads the ports of the circuit, and this file declares none at its \
                     top; add a port component at each port"
                ),
            ));
        }
        // An `sp`'s list leaves the ports it does not name unnumbered.
        if let Some(port) = network
            .ports
            .iter()
            .find(|port| port.subcircuit.is_none() && network.number(&port.name).is_none())
        {
            return Err(error(
                line,
                format!(
                    "{analysis} lists no ports=, so it reads every port, and port '{}' is left out \
                     of the ports= of the sp in this file, which RSpice numbers the ports by; list \
                     the ports in ports=",
                    port.name
                ),
            ));
        }
        return Ok(Vec::new());
    };
    spectre_array(&listed.value)
        .iter()
        .map(|name| {
            network.number(unquoted(name)).ok_or_else(|| {
                error(
                    line,
                    format!(
                        "{analysis} lists port '{name}', which the ports= of the sp in this file \
                         leaves out, and RSpice numbers the ports by that list; add it there"
                    ),
                )
            })
        })
        .collect()
}

/// The port numbers an analysis that lists `listed` reads, in its order:
/// every port in number order when it lists none.
pub(super) fn reported_ports(symbols: &SpectreSymbols, listed: &[usize]) -> Vec<usize> {
    if listed.is_empty() {
        (1..=symbols.network.numbers.len()).collect()
    } else {
        listed.to_vec()
    }
}

/// The `.QPSP` noise parameters for a `qpsp`'s port noise, when it computes
/// any; `reported` are the port numbers it lists, empty for every port in
/// number order. [`port_noise`] says how they state Spectre's.
pub(super) fn qpsp_noise(
    analysis: &str,
    symbols: &SpectreSymbols,
    reported: &[usize],
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Option<String>, SpectreModelAdapterError> {
    Ok(port_noise(
        analysis, "qpsp", ".QPSP", symbols, reported, parameters, line,
    )?
    .map(|noise| {
        format!(
            " DONOISE=YES NOISEIN=1 NOISEOUT={} TREF={} TUNUSED=PORTS",
            noise.output_position, noise.reference
        )
    }))
}

/// The port noise a Spectre `qpsp`, `psp` or `hbsp` computes, as the
/// card's noise keywords state it.
#[derive(Debug)]
pub(super) struct PortNoise {
    /// The report position of the noise figure's output: 2, or the
    /// `oprobe=` port's.
    pub output_position: usize,
    /// The noise temperature of port 1, the source, in kelvin as a card
    /// token: the temperature the noise figure refers to.
    pub reference: String,
}

/// The port noise a `qpsp`, `psp` or `hbsp` (`master`) asks for, when it
/// computes any; `card` is the SPICE card it lowers to, and `reported` the
/// port numbers it lists, empty for every port in number order.
///
/// Each computes noise unless `donoise=no` (CHECKED, see `scattering`), and
/// an `oprobe=` naming a port sets it yes. For its noise figure "the input
/// is considered port 1 and the output is port 2", or the `oprobe=` port,
/// and it reports F = (No^2 - Nl^2)/Ns^2, where Nl is the noise the output
/// port, the load, puts at the output, and No counts the source's noise at
/// its other sidebands (Cadence's qpsp, psp and hbsp references,
/// <https://wyz569.github.io/virtuoso/doc/spectreref/chap3_re_Quasi-Periodic_S-Parameter_Analysis_qpsp.html>,
/// CHECKED). That is the card's noise factor with `TREF=` at port 1's noise
/// temperature and `TUNUSED=PORTS`: every other channel's termination at
/// its own port's noise temperature, and the load silent on every sideband.
///
/// The cards follow the reference's Nl, "noise at the output due to the
/// output probe (the load)": the load's whole contribution at the output,
/// from every sideband. Cadence's RF analysis user guide (6.2, appendix L)
/// phrases the same numerator more narrowly, as all output noise "except
/// noise from the output load at the output harmonic"; the reference's
/// definition is the one the cards follow.
pub(super) fn port_noise(
    analysis: &str,
    master: &str,
    card: &str,
    symbols: &SpectreSymbols,
    reported: &[usize],
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Option<PortNoise>, SpectreModelAdapterError> {
    let donoise = take_assignment(parameters, "donoise");
    let output = take_assignment(parameters, "oprobe");
    if let Some(input) = take_assignment(parameters, "iprobe") {
        return Err(error(
            line,
            format!(
                "{analysis} gives iprobe={}; Spectre's {master} reference names no iprobe= and \
                 reads port 1 as the input of its noise figure, so remove iprobe=",
                input.written
            ),
        ));
    }
    let asked = output.is_some()
        || donoise
            .as_ref()
            .is_none_or(|donoise| !unquoted(&donoise.value).eq_ignore_ascii_case("no"));
    if !asked {
        return Ok(None);
    }
    let network = &symbols.network;
    let reported = reported_ports(symbols, reported);
    if reported.len() < 2 {
        return Err(error(
            line,
            format!(
                "{analysis} computes port noise over one port, and its noise figure reads port \
                 1 in and port 2 out; give it two ports, or donoise=no"
            ),
        ));
    }
    let output_position = match output {
        None => 2,
        Some(probe) => match network
            .number(unquoted(&probe.value))
            .and_then(|number| reported.iter().position(|listed| *listed == number))
        {
            Some(0) => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives oprobe={}, its port 1, which is the input of its \
                         noise figure; name another of its ports",
                        probe.written
                    ),
                ));
            }
            Some(index) => index + 1,
            None => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives oprobe={}, which is not one of its ports; RSpice's \
                         {card} reads the noise output at a port, so name one",
                        probe.written
                    ),
                ));
            }
        },
    };
    let source = network
        .numbered(reported[0])
        .expect("every reported port is numbered");
    let Some(reference) = source.noise_temperature.as_deref() else {
        // The port's own lowering says why.
        return Ok(None);
    };
    if number(reference).is_some_and(|kelvin| kelvin <= 0.0) {
        return Err(error(
            line,
            format!(
                "{analysis} reads port '{}' as the source of its noise figure, and it is \
                 noiseless; give it a noisetemp= above absolute zero, or donoise=no",
                source.name
            ),
        ));
    }
    Ok(Some(PortNoise {
        output_position,
        reference: reference.to_owned(),
    }))
}

/// Take a `qpsp`'s output-file settings, refusing the file.
pub(super) fn take_qpsp_output_file(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    refuse_output_file(analysis, parameters, line)
}

/// The steady state a loop gain is read around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoopCarrier {
    /// `stb`: the operating point.
    OperatingPoint,
    /// `hbstb`: the one-tone `hb` before it.
    HarmonicBalance,
    /// `pstb`: the driven `pss` before it.
    Shooting,
}

/// Lower `stb` to `.STB`, `hbstb` to `.STB FROM=HB`, or `pstb` to `.PSTB`,
/// which measures what `.STB FROM=PSS` does under its own name.
///
/// The loop is broken at the 0 V source `probe=` names: an `iprobe`, or a
/// voltage source in the loop.
pub(super) fn lower_spectre_stb(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: LoopCarrier,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    require_no_nodes(instance, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    if let Some(differential) = take_assignment(parameters, "diffprobe") {
        return Err(error(
            line,
            format!(
                "{analysis} breaks its loop at the differential probe diffprobe={}; RSpice reads a \
                 single probe from a Spectre deck, so place an iprobe in the loop and name it with \
                 probe=",
                differential.written
            ),
        ));
    }
    let probe = take_assignment(parameters, "probe").ok_or_else(|| {
        error(
            line,
            format!(
                "{analysis} names no probe=; it breaks its loop at a probe, so place an iprobe in \
                 the loop and name it with probe="
            ),
        )
    })?;
    if probe.value.contains(':') {
        return Err(error(
            line,
            format!(
                "{analysis} breaks its loop at the terminal probe={}; RSpice breaks a loop at a 0 V \
                 source, so place an iprobe there and name it with probe=",
                probe.written
            ),
        ));
    }
    let Some(source) = symbols
        .network
        .current_probe(&symbols.sources, &probe.value)
    else {
        return Err(error(
            line,
            format!(
                "{analysis} names probe={}, which is not an iprobe or a vsource declared in this \
                 file; RSpice breaks a loop at a 0 V source, so place an iprobe in the loop and \
                 name it",
                probe.written
            ),
        ));
    };
    if let Some(ground) =
        take_assignment(parameters, "localgnd").filter(|ground| unquoted(&ground.value) != "0")
    {
        return Err(error(
            line,
            format!(
                "{analysis} refers its probe to the local ground localgnd={}; RSpice refers it to \
                 ground, so remove localgnd=",
                ground.written
            ),
        ));
    }
    let mut card = match carrier {
        LoopCarrier::OperatingPoint => format!(".STB {sweep} PROBE={source}"),
        LoopCarrier::HarmonicBalance => {
            symbols
                .periodic
                .require_one_tone_harmonic_balance(instance, line)?;
            format!(".STB {sweep} PROBE={source} FROM=HB")
        }
        LoopCarrier::Shooting => {
            symbols.periodic.require_driven_shooting(instance, line)?;
            format!(".PSTB {sweep} PROBE={source}")
        }
    };
    // Spectre reports the loop transmission, the return ratio's negative,
    // whose phase at unity gain reads as the phase margin.
    card.push_str(" LOOPGAIN=TRANSMISSION");
    Ok(card)
}
