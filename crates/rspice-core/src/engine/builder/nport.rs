//! Building an N-port from its line, its model card and its Touchstone file.

use super::SimulationError;
use super::model_resolution::find_model_def;
use crate::abort_signal::AbortSignal;
use crate::device::nport::{
    ClosedForm, DELAY_LINE_OHMS, DcExtrapolation, DelayLine, Equations, HfExtrapolation,
    Interpolation, NPort, NPortNoise, Network, NetworkData, RationalRealisation, TimeDomain,
    closed_form::Pieces,
    noise::{InputCovariance, TwoPortNoise},
    time_domain::names,
};
use crate::netlist::{
    Element, ElementKind, NPortParameterKind, NPortTerminals, nport_parameter, nport_word_value,
};
use crate::notice::{
    EngineNotice, NPortPassivity, frequency_text, nport_below_data_message, nport_fit_message,
    nport_no_noise_message, nport_passive_message,
};
use crate::resource::ResourceLimits;
use crate::{CircuitData, Netlist, Value};
use rspice_core_base::numerics::vector_fitting::{
    self, FitError, FitOptions, FitReport, ModelPassivity, RationalModel, Samples, passive_limit,
};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

thread_local! {
    static TIME_DOMAIN_BUILD: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, the circuits this thread builds are for a time-domain
/// analysis, so their N-ports carry their rational model's realisation.
pub(crate) struct TimeDomainBuild {
    before: bool,
}

impl TimeDomainBuild {
    pub(crate) fn start() -> Self {
        Self {
            before: TIME_DOMAIN_BUILD.with(|flag| flag.replace(true)),
        }
    }

    pub(crate) fn active() -> bool {
        TIME_DOMAIN_BUILD.with(Cell::get)
    }
}

impl Drop for TimeDomainBuild {
    fn drop(&mut self) {
        TIME_DOMAIN_BUILD.with(|flag| flag.set(self.before));
    }
}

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
///
/// A circuit built for a time-domain analysis (`time_domain`) takes the
/// file's rational model and its realisation; so does any circuit whose
/// frequency-domain analyses read the model (`interp=rational` or
/// `acmodel=timedomain`), fitted by at most `threads` threads.
pub(crate) fn build_nport(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    limits: &ResourceLimits,
    time_domain: bool,
    threads: usize,
    abort: &dyn AbortSignal,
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
                "{name}: '{shown}' gives an imaginary part at 0 Hz, which a real network does not have; its real part is used."
            );
        }
    } else {
        let unwrapped = settings.dcextrap == DcExtrapolation::Unwrap;
        log::info!(
            "{name}: {}",
            nport_below_data_message(&shown, low, unwrapped)
        );
        crate::notice::record(
            EngineNotice::NPortBelowData {
                element: name.clone(),
                file: shown.clone(),
                lowest_hz: low,
                unwrapped,
            },
            crate::log_scope::LogLine::NONE,
        );
    }
    let data_passivity = data.passivity(settings.pabstol);
    if settings.enforce_data_passivity {
        // The polar interpolant can leave the passive set even when every
        // individual sample satisfies the diagnostic tolerance.
        data.enforce_passivity(interpolation, settings.dcextrap);
    }
    if let Some(found) = data_passivity {
        if settings.enforce_data_passivity {
            log::warn!(
                "{name}: '{shown}' is not passive at {} frequenc{}: its largest gain is {:.4}, at {}. Its values there were brought down to 1.",
                found.points,
                if found.points == 1 { "y" } else { "ies" },
                found.worst,
                frequency_text(found.worst_frequency_hz)
            );
        } else {
            log::warn!(
                "{name}: '{shown}' is not passive at {} frequenc{}: its largest gain is {:.4}, at {}.",
                found.points,
                if found.points == 1 { "y" } else { "ies" },
                found.worst,
                frequency_text(found.worst_frequency_hz)
            );
        }
    }
    // Data over 1 by no more than the fit tolerance are a passive network's,
    // measured or rounded: they have a thermal noise, taken where they are
    // over as if they were at 1, and one DC matrix, at 1 at most, serves the
    // operating point and the rational model.
    let has_gain =
        !settings.enforce_data_passivity && data.largest_gain() > passive_limit(settings.relerr);
    if !has_gain && !settings.enforce_data_passivity {
        data.hold_dc_passive();
    }
    let file_noise = match network.noise_parameters() {
        Ok(parameters) => parameters
            .into_iter()
            .map(|p| {
                InputCovariance::try_from(TwoPortNoise {
                    frequency_hz: p.frequency_hz * settings.scale,
                    fmin: p.fmin,
                    gamma_opt: p.gamma_opt,
                    rn_ohms: p.rn_ohms,
                    reference_ohms: p.reference_ohms,
                })
                .map_err(|why| {
                    refuse(format!(
                        "'{shown}' at {}: {why}",
                        frequency_text(p.frequency_hz * settings.scale)
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Err(error) => return Err(refuse(format!("'{shown}': {error}"))),
    };
    let noise = if !settings.noisy {
        NPortNoise::Off
    } else if !file_noise.is_empty() && settings.noise_from_file != Some(false) {
        NPortNoise::Parameters(file_noise)
    } else if has_gain {
        log::info!("{name}: {}", nport_no_noise_message(&shown, name));
        crate::notice::record(
            EngineNotice::NPortNoNoise {
                element: name.clone(),
                file: shown.clone(),
            },
            crate::log_scope::LogLine::NONE,
        );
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
    let frequency_model = settings.interp == "rational" || settings.time_domain_ac;
    if !frequency_model
        && !settings.enforce_data_passivity
        && matches!(noise, NPortNoise::Thermal { .. })
    {
        data.set_unit_s_entries(network.unit_s_entries())
            .map_err(|error| refuse(format!("'{shown}': {error}")))?;
    }
    let model = if frequency_model || time_domain {
        Some(fitted_model(
            name, &shown, &data, &settings, has_gain, threads, abort,
        )?)
    } else {
        None
    };
    let mut port = NPort {
        name: name.clone(),
        terminals,
        branches,
        multiplicity: settings.multiplicity,
        network: Network::Data(data),
        noise,
        fitted: model.clone().filter(|_| frequency_model),
        time_domain: None,
    };
    if let Some(model) = model.filter(|_| time_domain) {
        realise(circuit, &mut port, model);
    }
    circuit.nports.push(port);
    Ok(())
}

/// Add `element`, whose behaviour is `network`, to `circuit`: a translated
/// microstrip. A circuit built for a time-domain analysis takes its
/// equations in time.
pub(super) fn build_closed_form(
    circuit: &mut CircuitData,
    element: &Element,
    network: ClosedForm,
    time_domain: bool,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let name = &element.name;
    let terminals: Vec<_> = element
        .nodes
        .chunks_exact(2)
        .map(|pair| {
            (
                circuit.get_or_create_node(&pair[0]),
                circuit.get_or_create_node(&pair[1]),
            )
        })
        .collect();
    let branches: Vec<_> = (1..=network.ports())
        .map(|k| circuit.allocate_branch_named(&format!("{name}#p{k}")))
        .collect();
    let equations = if time_domain {
        let pieces = pieces(name, &network, abort)?;
        Some(solve_in_time(
            circuit, name, &network, &pieces, &terminals, &branches,
        ))
    } else {
        None
    };
    circuit.nports.push(NPort {
        name: name.clone(),
        terminals,
        branches,
        multiplicity: 1.0,
        network: Network::ClosedForm(network),
        // The losses are resistances at the circuit's temperature.
        noise: NPortNoise::Thermal { trise: 0.0 },
        fitted: None,
        time_domain: equations.map(TimeDomain::Equations),
    });
    Ok(())
}

/// The passive models of `network`'s pieces, made once per process for its
/// geometry: instances, sweep points and trials that share one share them.
fn pieces(
    name: &str,
    network: &ClosedForm,
    abort: &dyn AbortSignal,
) -> Result<Arc<Pieces>, SimulationError> {
    /// Past this many geometries, which only a run that varies them makes,
    /// the models made so far are let go.
    const KEPT: usize = 4096;
    static PIECES: OnceLock<Mutex<HashMap<String, Arc<Pieces>>>> = OnceLock::new();
    let kept = || {
        PIECES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    // Every number of the geometry prints exactly.
    let key = format!("{network:?}");
    if let Some(pieces) = kept().get(&key) {
        return Ok(Arc::clone(pieces));
    }
    let pieces = match network.pieces(abort) {
        Ok(pieces) => Arc::new(pieces),
        Err(FitError::Aborted) => return Err(SimulationError::Aborted),
        Err(error) => {
            return Err(SimulationError::Circuit(format!(
                "{name} has no model for a time-domain analysis: {error}"
            )));
        }
    };
    let mut kept = kept();
    if kept.len() >= KEPT {
        kept.clear();
    }
    kept.insert(key, Arc::clone(&pieces));
    Ok(pieces)
}

/// Add the equations of `network`, made of `pieces`, to `circuit`: its nodes,
/// their capacitors and its ideal lines.
fn solve_in_time(
    circuit: &mut CircuitData,
    name: &str,
    network: &ClosedForm,
    pieces: &Pieces,
    terminals: &[(crate::NodeId, crate::NodeId)],
    branches: &[crate::NodeId],
) -> Equations {
    let equations = Equations::new(name, network, pieces, terminals, branches, |unknown| {
        wave_node(circuit, unknown)
    });
    for (index, &state) in equations.states.iter().enumerate() {
        circuit.capacitors.add_internal(
            format!("{name}.__cx{}", index + 1),
            state,
            0,
            equations.capacitance,
        );
    }
    for line in &equations.lines {
        let [near, far] = line.ends;
        let mut ideal = crate::device::TransmissionLine::new(
            line.name.clone(),
            near,
            0,
            far,
            0,
            DELAY_LINE_OHMS,
            line.delay_s,
        );
        if line.smooth {
            ideal.set_looks_ahead();
        }
        circuit.tlines.push(ideal);
    }
    equations
}

/// A node of a realisation's own. Its states, delayed waves and launching
/// currents are not potentials, and nets of nobody's: no GMIN, shunt or
/// voltage limit reaches them, and no result lists them.
fn wave_node(circuit: &mut CircuitData, name: String) -> crate::NodeId {
    let node = circuit.get_or_create_node(&name);
    circuit.non_electrical_state_nodes.insert(node);
    circuit
        .veriloga_instance_unknowns
        .push((name, crate::solver::InstanceUnknown::Private));
    node
}

/// A fit of an N-port's data, with what it achieved.
struct Fit {
    model: Arc<RationalModel>,
    report: FitReport,
}

/// The fits made in this process, by their data and settings: instances,
/// sweep points, Monte Carlo trials and corners that read one file share
/// one fit.
fn fits() -> &'static Mutex<HashMap<[u8; 32], Arc<Fit>>> {
    static FITS: OnceLock<Mutex<HashMap<[u8; 32], Arc<Fit>>>> = OnceLock::new();
    FITS.get_or_init(Default::default)
}

/// What a fit of `data` under `options` is keyed by: all of them but the
/// number of threads, which changes no model.
fn fit_key(data: &NetworkData, options: &FitOptions) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    let mut number = |value: f64| {
        hasher.update(&value.to_bits().to_le_bytes());
    };
    let (frequencies, matrices) = data.points();
    number(data.ports() as f64);
    for (&frequency, matrix) in frequencies.iter().zip(matrices) {
        number(frequency);
        for value in matrix {
            number(value.re);
            number(value.im);
        }
    }
    data.dc().iter().copied().for_each(&mut number);
    data.reference_ohms().iter().copied().for_each(&mut number);
    number(options.relative_tolerance);
    number(options.absolute_tolerance);
    number(options.order.map_or(-1.0, |order| order as f64));
    number(f64::from(u8::from(options.extract_delay)));
    number(f64::from(u8::from(options.poles_follow_dc)));
    number(f64::from(u8::from(options.enforce_passivity)));
    *hasher.finalize().as_bytes()
}

/// The rational model of `data`, fitted once per process for its data and
/// settings, with its notes said each time a circuit takes it.
fn fitted_model(
    name: &str,
    shown: &str,
    data: &NetworkData,
    settings: &NPortSettings,
    has_gain: bool,
    threads: usize,
    abort: &dyn AbortSignal,
) -> Result<Arc<RationalModel>, SimulationError> {
    let options = FitOptions {
        relative_tolerance: settings.relerr,
        absolute_tolerance: settings.abserr,
        order: settings.ratorder,
        // A value taken from the lowest point is one that the others need not
        // lead to. Poles moved for the others alone would leave it to be met
        // by the residues, with many poles more than the data need, or not
        // within the tolerance at all.
        poles_follow_dc: !data.has_dc_point(),
        threads,
        ..FitOptions::default()
    };
    let key = fit_key(data, &options);
    let cached = fits()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned();
    let fit = match cached {
        Some(fit) => fit,
        None => {
            let (frequencies, matrices) = data.points();
            // The DC matrix is held exactly, so a 0 Hz point adds nothing.
            let first = usize::from(frequencies.first() == Some(&0.0));
            let samples = Samples {
                ports: data.ports(),
                frequencies_hz: &frequencies[first..],
                matrices: &matrices[first..],
                dc: Some(data.dc()),
            };
            let fit = match vector_fitting::fit(&samples, &options, abort) {
                Ok((model, report)) => Fit {
                    model: Arc::new(model),
                    report,
                },
                Err(FitError::NotReached { model, report }) => Fit {
                    model: Arc::new(*model),
                    report: *report,
                },
                Err(FitError::Aborted) => return Err(SimulationError::Aborted),
                Err(error) => {
                    return Err(SimulationError::Circuit(format!(
                        "{name}: '{shown}' has no rational model: {error}"
                    )));
                }
            };
            let fit = Arc::new(fit);
            fits()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, Arc::clone(&fit));
            fit
        }
    };
    say_fit(name, shown, &fit.report, settings, has_gain);
    Ok(Arc::clone(&fit.model))
}

/// Say where a block's rational model stands against its file: further from
/// it than the tolerance, changed to be passive, or, for a passive file,
/// left with gain. A file with gain has a model with gain.
fn say_fit(name: &str, shown: &str, report: &FitReport, settings: &NPortSettings, has_gain: bool) {
    // A difference is stated as the tolerance is: a share of the file's
    // value.
    let tolerance = if settings.relerr > 0.0 {
        settings.relerr
    } else {
        settings.abserr
    };
    let difference = report.worst_error * tolerance;
    let outcome = match report.passivity {
        ModelPassivity::Passive => None,
        ModelPassivity::Enforced { dc_change, .. } => Some(NPortPassivity::Made {
            difference,
            tolerance,
            frequency_hz: report.worst_frequency_hz,
            order_set: settings.ratorder.is_some(),
            dc_difference: dc_change,
        }),
        ModelPassivity::NotPassive {
            worst_singular_value,
            frequency_hz,
            ..
        } => (!has_gain).then_some(NPortPassivity::Gains {
            gain: worst_singular_value,
            frequency_hz,
        }),
    };
    let missed = report.worst_error > 1.0;
    // A model passivity took past the tolerance is told of below.
    if !missed || !matches!(outcome, Some(NPortPassivity::Made { .. })) {
        let stated = if missed {
            crate::log_scope::warn_line!(
                "{name}: {}",
                nport_fit_message(
                    shown,
                    report.order,
                    settings.ratorder.is_some(),
                    difference,
                    tolerance,
                    report.worst_frequency_hz
                )
            )
        } else {
            crate::log_scope::LogLine::NONE
        };
        crate::notice::record(
            EngineNotice::NPortFit {
                element: name.to_owned(),
                file: shown.to_owned(),
                poles: report.order,
                order_set: settings.ratorder.is_some(),
                difference,
                tolerance,
                frequency_hz: report.worst_frequency_hz,
            },
            stated,
        );
    }
    if let Some(outcome) = outcome {
        let message = nport_passive_message(shown, outcome);
        // A change within the tolerance, the DC value kept, costs nothing
        // the reader asked for.
        let stated = if outcome.within_tolerance() {
            log::info!("{name}: {message}");
            crate::log_scope::LogLine::NONE
        } else {
            crate::log_scope::warn_line!("{name}: {message}")
        };
        crate::notice::record(
            EngineNotice::NPortPassive {
                element: name.to_owned(),
                file: shown.to_owned(),
                outcome,
            },
            stated,
        );
    }
}

/// Add `port`'s realisation of `model` to `circuit`: its state nodes and their
/// capacitors, and each delayed arrival's launching current and line.
fn realise(circuit: &mut CircuitData, port: &mut NPort, model: Arc<RationalModel>) {
    let n = port.ports();
    let name = port.name.clone();
    let realisation = model.state_space();
    let order = realisation.b.len();
    let capacitance = 1.0 / realisation.time_scale;
    let mut states = Vec::with_capacity(n * order);
    for j in 1..=n {
        for state in 1..=order {
            let node = wave_node(circuit, names::state(&name, j, state));
            circuit.capacitors.add_internal(
                format!("{name}.__cx{j}_{state}"),
                node,
                0,
                capacitance,
            );
            states.push(node);
        }
    }
    let mut delayed = Vec::new();
    let mut ordinal = 0;
    for (index, arrival) in realisation.arrivals.iter().enumerate() {
        let first = index == 0 || realisation.arrivals[index - 1].entry != arrival.entry;
        ordinal = if first { 1 } else { ordinal + 1 };
        if arrival.delay_s <= 0.0 {
            continue;
        }
        let at = (arrival.entry / n + 1, arrival.entry % n + 1, ordinal);
        let launch = wave_node(circuit, names::launch(&name, at));
        let far = wave_node(circuit, names::far(&name, at));
        let launch_current = wave_node(circuit, names::launch_current(&name, at));
        let mut line = crate::device::TransmissionLine::new(
            names::line(&name, at),
            launch,
            0,
            far,
            0,
            DELAY_LINE_OHMS,
            arrival.delay_s,
        );
        if arrival.c.iter().any(|&c| c != 0.0) {
            line.set_looks_ahead();
        }
        circuit.tlines.push(line);
        delayed.push(DelayLine {
            arrival: index,
            launch,
            launch_current,
            far,
        });
    }
    port.time_domain = Some(TimeDomain::Rational(RationalRealisation {
        model,
        realisation,
        states,
        delayed,
    }));
}
