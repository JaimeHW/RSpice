//! Building an N-port from its line, its model card and its Touchstone file.

use super::SimulationError;
use super::model_resolution::find_model_def;
use crate::device::nport::{
    DcExtrapolation, HfExtrapolation, Interpolation, NPort, NPortNoise, NetworkData,
    noise::TwoPortNoise,
};
use crate::netlist::{
    Element, ElementKind, NPortParameterKind, NPortTerminals, nport_parameter, nport_word_value,
};
use crate::resource::ResourceLimits;
use crate::{CircuitData, Netlist, Value};

/// Every setting an N-port reads, at Spectre's defaults.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NPortSettings {
    pub file: Option<String>,
    pub multiplicity: Value,
    pub scale: Value,
    /// `linear`, `spline` or `rational`.
    pub interp: String,
    pub dcextrap: DcExtrapolation,
    pub hfextrap: HfExtrapolation,
    pub enforce_data_passivity: bool,
    pub pabstol: Value,
    pub relerr: Value,
    pub abserr: Value,
    pub ratorder: Option<usize>,
    pub time_domain_ac: bool,
    pub noisy: bool,
    /// `None` uses the file's noise data when it has them.
    pub noise_from_file: Option<bool>,
    pub trise: Value,
}

impl Default for NPortSettings {
    fn default() -> Self {
        Self {
            file: None,
            multiplicity: 1.0,
            scale: 1.0,
            interp: "linear".into(),
            dcextrap: DcExtrapolation::Constant,
            hfextrap: HfExtrapolation::Constant,
            enforce_data_passivity: false,
            pabstol: -1e-6,
            relerr: 0.01,
            abserr: 1e-4,
            ratorder: None,
            time_domain_ac: false,
            noisy: true,
            noise_from_file: None,
            trise: 0.0,
        }
    }
}

impl NPortSettings {
    /// Apply one setting under its canonical name.
    fn set(&mut self, canonical: &str, number: Option<Value>, word: &str) {
        match canonical {
            "file" => self.file = Some(word.to_owned()),
            "m" => self.multiplicity = number.unwrap_or(1.0),
            "scale" => self.scale = number.unwrap_or(1.0),
            "interp" => self.interp = word.to_owned(),
            "dcextrap" => {
                self.dcextrap = if word == "unwrap" {
                    DcExtrapolation::Unwrap
                } else {
                    DcExtrapolation::Constant
                }
            }
            "hfextrap" => {
                self.hfextrap = if word == "linear" {
                    HfExtrapolation::Linear
                } else {
                    HfExtrapolation::Constant
                }
            }
            "passivity" => self.enforce_data_passivity = word == "enforce",
            "pabstol" => self.pabstol = number.unwrap_or(-1e-6),
            "relerr" => self.relerr = number.unwrap_or(0.01),
            "abserr" => self.abserr = number.unwrap_or(1e-4),
            "ratorder" => self.ratorder = number.map(|n| n.max(0.0).round() as usize),
            "acmodel" => self.time_domain_ac = word == "timedomain",
            "isnoisy" => self.noisy = word != "no",
            "noisemodel" => self.noise_from_file = Some(word == "external"),
            "trise" => self.trise = number.unwrap_or(0.0),
            _ => {}
        }
    }

    /// The settings of `element`: its model card's, then its own.
    pub(crate) fn of(netlist: &Netlist, element: &Element) -> Result<Self, SimulationError> {
        let ElementKind::NPort {
            model,
            instance_params,
            deferred_params,
            string_params,
            ..
        } = &element.kind
        else {
            return Err(SimulationError::Circuit(format!(
                "'{}' is not an N-port",
                element.name
            )));
        };
        if !deferred_params.is_empty() {
            return Err(SimulationError::Circuit(format!(
                "{}: a parameter expression was left unresolved after the hierarchy was read",
                element.name
            )));
        }
        let mut settings = Self::default();
        let refuse =
            |message: String| SimulationError::Circuit(format!("{}: {message}", element.name));
        if let Some(model) = model {
            let card = find_model_def(netlist, model)
                .ok_or_else(|| refuse(format!("there is no model card '{model}'")))?;
            for (name, value) in &card.params {
                let (canonical, kind) = nport_parameter(name).map_err(refuse)?;
                match kind {
                    NPortParameterKind::Word(words) => {
                        let word = nport_word_value(canonical, name, words, &format!("{value}"))
                            .map_err(refuse)?;
                        settings.set(canonical, None, &word);
                    }
                    _ => settings.set(canonical, Some(*value), ""),
                }
            }
            for (name, value) in &card.string_params {
                let (canonical, kind) = nport_parameter(name).map_err(refuse)?;
                let word = match kind {
                    NPortParameterKind::Word(words) => {
                        nport_word_value(canonical, name, words, value).map_err(refuse)?
                    }
                    _ => value.clone(),
                };
                settings.set(canonical, None, &word);
            }
        }
        for (name, value) in instance_params {
            settings.set(name, Some(*value), "");
        }
        for (name, value) in string_params {
            settings.set(name, None, value);
        }
        if !(settings.multiplicity.is_finite() && settings.multiplicity > 0.0) {
            return Err(refuse(format!(
                "m={} is not a positive number of copies",
                settings.multiplicity
            )));
        }
        if !(settings.scale.is_finite() && settings.scale > 0.0) {
            return Err(refuse(format!(
                "scale={} is not a positive number",
                settings.scale
            )));
        }
        Ok(settings)
    }
}

/// Read `element`'s file and add it to `circuit`.
pub(crate) fn build_nport(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    limits: &ResourceLimits,
) -> Result<(), SimulationError> {
    let ElementKind::NPort { terminals, .. } = &element.kind else {
        return Ok(());
    };
    let name = &element.name;
    let refuse = |message: String| SimulationError::Circuit(format!("{name}: {message}"));
    let settings = NPortSettings::of(netlist, element)?;
    let file = settings.file.clone().ok_or_else(|| {
        refuse("no Touchstone file is named; give file= on the line or its model card".into())
    })?;
    let shown = std::path::Path::new(&file)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.clone());
    if settings.interp == "rational" || settings.time_domain_ac {
        return Err(refuse(
            "the rational model (interp=rational or acmodel=timedomain) is not available in this build"
                .into(),
        ));
    }
    let text =
        crate::xspice::read_data_file_to_string_limited(&file, limits.max_external_data_bytes)
            .map_err(|error| refuse(format!("'{shown}' could not be read: {error}")))?;
    let options = rspice_touchstone::ReadOptions {
        max_values: limits.max_external_data_values,
        max_ports: None,
        non_s_data: true,
        mixed_mode: true,
    };
    let network = rspice_touchstone::read_with(&shown, text.as_bytes(), &options)
        .map_err(|error| refuse(format!("'{shown}': {error}")))?;
    let ports = network.ports;
    let matrices: Vec<Vec<num_complex::Complex64>> = network
        .s_matrices()
        .map_err(|error| refuse(format!("'{shown}': {error}")))?
        .chunks(ports * ports)
        .map(<[num_complex::Complex64]>::to_vec)
        .collect();
    let node_count = element.nodes.len();
    let port_terminals: Vec<(String, String)> = match terminals {
        NPortTerminals::GroundOrShared if node_count == ports => element
            .nodes
            .iter()
            .map(|node| (node.clone(), "0".to_owned()))
            .collect(),
        NPortTerminals::GroundOrShared if node_count == ports + 1 => element.nodes[..ports]
            .iter()
            .map(|node| (node.clone(), element.nodes[ports].clone()))
            .collect(),
        NPortTerminals::Pairs if node_count == 2 * ports => element
            .nodes
            .chunks(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect(),
        NPortTerminals::GroundOrShared => {
            return Err(refuse(format!(
                "'{shown}' describes {ports} port{}, so {name} needs {ports} or {} nodes (ports to ground, or with a shared return); it has {node_count}",
                if ports == 1 { "" } else { "s" },
                ports + 1
            )));
        }
        NPortTerminals::Pairs => {
            return Err(refuse(format!(
                "'{shown}' describes {ports} port{}, so {name} needs {} nodes, two per port; it has {node_count}",
                if ports == 1 { "" } else { "s" },
                2 * ports
            )));
        }
    };
    let interpolation = if settings.interp == "spline" {
        Interpolation::Spline
    } else {
        Interpolation::Linear
    };
    let frequencies: Vec<f64> = network
        .frequencies_hz
        .iter()
        .map(|f| f * settings.scale)
        .collect();
    let mut data = NetworkData::new(
        ports,
        frequencies,
        matrices,
        network.reference_ohms.clone(),
        interpolation,
        settings.dcextrap,
        settings.hfextrap,
    )
    .map_err(|error| refuse(format!("'{shown}': {error}")))?;
    let (low, _) = data.band_hz();
    if data.has_dc_point() {
        if data.dc_imaginary_part() > 1e-6 {
            log::warn!(
                "{name}: '{shown}' gives an imaginary part at 0 Hz, which a real network does not have; its real part is used"
            );
        }
    } else {
        log::warn!(
            "{name}: '{shown}' starts at {}. DC and lower frequencies use {}.",
            engineering_hz(low),
            match settings.dcextrap {
                DcExtrapolation::Constant => format!("its {} values", engineering_hz(low)),
                DcExtrapolation::Unwrap =>
                    "its lowest values, with the phase carried down to DC".into(),
            }
        );
    }
    let data_passivity = data.passivity(settings.pabstol);
    if let Some(found) = data_passivity {
        if settings.enforce_data_passivity {
            data.enforce_passivity(interpolation, settings.dcextrap);
            log::warn!(
                "{name}: '{shown}' is not passive at {} frequenc{}; the worst is {:.4} at {}. Its values there were brought down to 1.",
                found.points,
                if found.points == 1 { "y" } else { "ies" },
                found.worst,
                engineering_hz(found.worst_frequency_hz)
            );
        } else {
            log::warn!(
                "{name}: '{shown}' is not passive at {} frequenc{}; the worst is {:.4} at {}.",
                found.points,
                if found.points == 1 { "y" } else { "ies" },
                found.worst,
                engineering_hz(found.worst_frequency_hz)
            );
        }
    }
    let file_noise: Vec<TwoPortNoise> = match network.noise_parameters() {
        Ok(parameters) => parameters
            .into_iter()
            .map(|p| TwoPortNoise {
                frequency_hz: p.frequency_hz * settings.scale,
                fmin: p.fmin,
                gamma_opt: p.gamma_opt,
                rn_ohms: p.rn_ohms,
                reference_ohms: p.reference_ohms,
            })
            .collect(),
        Err(error) => return Err(refuse(format!("'{shown}': {error}"))),
    };
    let noise = if !settings.noisy {
        NPortNoise::Off
    } else if !file_noise.is_empty() && settings.noise_from_file != Some(false) {
        NPortNoise::Parameters(file_noise)
    } else if data_passivity.is_some() && !settings.enforce_data_passivity {
        log::warn!("{name}: '{shown}' has gain and no noise data, so {name} adds no noise.");
        NPortNoise::Off
    } else {
        NPortNoise::Thermal {
            trise: settings.trise,
        }
    };
    let terminals = port_terminals
        .iter()
        .map(|(pos, neg)| {
            (
                circuit.get_or_create_node(pos),
                circuit.get_or_create_node(neg),
            )
        })
        .collect();
    let branches = (1..=ports)
        .map(|k| circuit.allocate_branch_named(&format!("{name}#p{k}")))
        .collect();
    circuit.nports.push(NPort {
        name: name.clone(),
        terminals,
        branches,
        multiplicity: settings.multiplicity,
        data,
        noise,
    });
    Ok(())
}

/// A frequency as a sentence writes it: `300 kHz`, `6 GHz`.
fn engineering_hz(hz: f64) -> String {
    let (value, unit) = if hz >= 1e9 {
        (hz / 1e9, "GHz")
    } else if hz >= 1e6 {
        (hz / 1e6, "MHz")
    } else if hz >= 1e3 {
        (hz / 1e3, "kHz")
    } else {
        (hz, "Hz")
    };
    let rounded = format!("{value:.3}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed} {unit}")
}
