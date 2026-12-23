//! The microstrip code models: `mlin`, one strip, `cpmlin`, a coupled pair,
//! and `msopen`, the open end of a strip.
//!
//! Each becomes an N-port known by its published formulas
//! ([`crate::device::nport::ClosedForm`]). AC reads the formulas at every
//! frequency, as ngspice's AC does, and so do the other frequency-domain
//! analyses. In time the network runs a passive model of the same formulas,
//! so its losses and dispersion are there too: ngspice's own transient has a
//! lossless line, and with `TRANMODEL=0` one without a delay. The parameter
//! has nothing to choose here, and a notice says so to a deck that sets it.
//!
//! A formula set the model does not have is ngspice's 50 ohm line of the
//! substrate's own permittivity. Here the default set takes its place, and a
//! notice says so.

use super::*;
use crate::device::microstrip::{
    CoupledMicrostrip, Dispersion, Microstrip, OpenEnd, OpenEndFormulas, StaticFormulas, Substrate,
};
use crate::device::nport::{ClosedForm, closed_form::Formulas};
use crate::netlist::NPortTerminals;
use crate::notice::{
    EngineNotice, FormulaChoice, microstrip_formulas_message, microstrip_transient_model_message,
};

/// A selector's formula sets, the default first, by their numbers.
type Choices<T> = &'static [(i64, &'static str, T)];

const LINE_SUBSTRATE: Choices<StaticFormulas> = &[
    (0, "Hammerstad and Jensen", StaticFormulas::HammerstadJensen),
    (2, "Wheeler", StaticFormulas::Wheeler),
    (3, "Schneider", StaticFormulas::Schneider),
];
const PAIR_SUBSTRATE: Choices<StaticFormulas> = &[
    (0, "Hammerstad and Jensen", StaticFormulas::HammerstadJensen),
    (1, "Kirschning and Jansen", StaticFormulas::KirschningJansen),
];
const LINE_DISPERSION: Choices<Dispersion> = &[
    (0, "Kirschning and Jansen", Dispersion::KirschningJansen),
    (1, "Kobayashi", Dispersion::Kobayashi),
    (2, "Yamashita", Dispersion::Yamashita),
    (3, "Hammerstad and Jensen", Dispersion::HammerstadJensen),
    (4, "Getsinger", Dispersion::Getsinger),
    (5, "Schneider", Dispersion::Schneider),
    (6, "Pramanick and Bhartia", Dispersion::Pramanick),
];
const PAIR_DISPERSION: Choices<Dispersion> = &[
    (0, "Kirschning and Jansen", Dispersion::KirschningJansen),
    (4, "Getsinger", Dispersion::Getsinger),
];
const OPEN_END: Choices<OpenEndFormulas> = &[
    (
        0,
        "Kirschning, Jansen and Koster",
        OpenEndFormulas::Kirschning,
    ),
    (1, "Hammerstad", OpenEndFormulas::Hammerstad),
    (2, "Alexopoulos and Wu", OpenEndFormulas::Alexopoulos),
];

/// The formula set `parameter` selects, or the default with a notice where
/// `device` has none of that number.
fn chosen<T: Copy>(
    owner: &str,
    instance: &InstanceParameters,
    parameter: &str,
    device: &'static str,
    choice: &'static str,
    choices: Choices<T>,
) -> T {
    let requested = instance.param(parameter).round() as i64;
    if let Some(&(_, _, formulas)) = choices.iter().find(|(number, ..)| *number == requested) {
        return formulas;
    }
    let named = |&(number, name, _): &(i64, &'static str, T)| (number, name.to_owned());
    let choice = FormulaChoice {
        device: device.to_owned(),
        choice: choice.to_owned(),
        requested,
        available: choices.iter().map(named).collect(),
    };
    let stated = crate::log_scope::warn_line!("{}", microstrip_formulas_message(owner, &choice));
    crate::notice::record(
        EngineNotice::MicrostripFormulas {
            element: owner.to_owned(),
            choice,
        },
        stated,
    );
    choices[0].2
}

/// Tell a deck that sets `TRANMODEL` what becomes of it.
fn note_transient_model(owner: &str, instance: &InstanceParameters) {
    if instance.param_was_provided("tranmodel") {
        let stated = crate::log_scope::warn_line!("{}", microstrip_transient_model_message(owner));
        crate::notice::record(
            EngineNotice::MicrostripTransientModel {
                element: owner.to_owned(),
            },
            stated,
        );
    }
}

fn substrate(instance: &InstanceParameters) -> Substrate {
    Substrate {
        permittivity: instance.param("er"),
        height: instance.param("h"),
        loss_tangent: instance.param("tand"),
        metal_thickness: instance.param("t"),
        resistivity: instance.param("rho"),
        roughness: instance.param("d"),
    }
}

/// Refuse `model` unless each voltage-sense port of `senses` reads the
/// terminals its own port of `terminals` drives: any other is no network.
fn require_own_senses(
    owner: &str,
    model: &str,
    ports: &Ports<'_>,
    senses: &[(&str, &str)],
    terminals: &[(String, String)],
) -> Result<(), SimulationError> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    for ((sense, port), (pos, neg)) in senses.iter().zip(terminals) {
        match ports.input(sense) {
            Some(Signal::Voltage {
                pos: sense_pos,
                neg: sense_neg,
            }) if same(&sense_pos, pos) && same(&sense_neg, neg) => {}
            _ => {
                return Err(SimulationError::Circuit(format!(
                    "Code-model instance '{owner}' ({model}): its voltage-sense port {sense} must \
                     connect to the terminals of its port {port}"
                )));
            }
        }
    }
    Ok(())
}

/// The A-card's native element: a block of `formulas` between `terminals`.
fn emit(emitter: &mut Emitter<'_>, formulas: Formulas, terminals: Vec<(String, String)>) {
    emitter.network = Some(ClosedForm::new(formulas));
    emitter.push(
        emitter.owner.to_owned(),
        terminals
            .into_iter()
            .flat_map(|(pos, neg)| [pos, neg])
            .collect(),
        ElementKind::NPort {
            model: None,
            terminals: NPortTerminals::Pairs,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
            string_params: Vec::new(),
        },
        CodeModelTranslationRole::Principal,
    );
}

/// The strip an `mlin` or an `msopen` describes.
fn strip(owner: &str, instance: &InstanceParameters, device: &'static str) -> Microstrip {
    Microstrip::new(
        substrate(instance),
        instance.param("w"),
        chosen(
            owner,
            instance,
            "model",
            device,
            "substrate model",
            LINE_SUBSTRATE,
        ),
        chosen(
            owner,
            instance,
            "disp",
            device,
            "dispersion model",
            LINE_DISPERSION,
        ),
    )
}

/// `mlin`: a strip of length `l`.
pub(super) fn translate_mlin(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let terminals = vec![
        ports.require(owner, "mlin", "port1", ports.hybrid("port1"))?,
        ports.require(owner, "mlin", "port2", ports.hybrid("port2"))?,
    ];
    let senses = [("V1sens", "port1"), ("V2sens", "port2")];
    require_own_senses(owner, "mlin", ports, &senses, &terminals)?;
    note_transient_model(owner, instance);
    let formulas = Formulas::Line {
        strip: strip(owner, instance, "a single microstrip line"),
        length: instance.param("l"),
    };
    emit(emitter, formulas, terminals);
    Ok(())
}

/// `cpmlin`: two strips of length `l`, `s` apart; ports 1 and 2 end one, and
/// ports 4 and 3 the other.
pub(super) fn translate_cpmlin(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let mut terminals = Vec::with_capacity(4);
    for port in ["p1", "p2", "p3", "p4"] {
        terminals.push(ports.require(owner, "cpmlin", port, ports.hybrid(port))?);
    }
    let senses = [("p1s", "p1"), ("p2s", "p2"), ("p3s", "p3"), ("p4s", "p4")];
    require_own_senses(owner, "cpmlin", ports, &senses, &terminals)?;
    note_transient_model(owner, instance);
    let device = "a coupled microstrip line";
    let strips = CoupledMicrostrip::new(
        substrate(instance),
        instance.param("w"),
        instance.param("s"),
        chosen(
            owner,
            instance,
            "model",
            device,
            "substrate model",
            PAIR_SUBSTRATE,
        ),
        chosen(
            owner,
            instance,
            "disp",
            device,
            "dispersion model",
            PAIR_DISPERSION,
        ),
    );
    let formulas = Formulas::Pair {
        strips,
        length: instance.param("l"),
    };
    emit(emitter, formulas, terminals);
    Ok(())
}

/// `msopen`: the open end of a strip.
pub(super) fn translate_msopen(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let terminal = ports.require(owner, "msopen", "p1", ports.conductance("p1"))?;
    let device = "a microstrip open end";
    let end = OpenEnd::new(
        strip(owner, instance, device),
        chosen(
            owner,
            instance,
            "msopen_model",
            device,
            "open-end model",
            OPEN_END,
        ),
    );
    emit(emitter, Formulas::OpenEnd(end), vec![terminal]);
    Ok(())
}
