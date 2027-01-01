//! The deck's periodic cards, `.PSS`, `.PAC`, `.PNOISE` and `.PXF`, as the analyses the Netlist
//! page runs.
//!
//! The engine's parser reads the cards. What is done here is what its parsed commands leave to
//! the run: each dependent card is bound to the deck's one `.PSS`, or to its `.HB`, and a driven
//! `.PSS` is given the sources the deck drives as its tones.
//!
//! `.PAC` alone may leave `out=` out: the run then reports every node's sideband voltages, as
//! Spectre's pac does, and a named output adds the conversion read at it.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use rspice_core::netlist::{
    AnalysisCommand, Netlist, PacCard, PeriodicSourceSelector, PnoiseCard, PssCard, PxfCard,
    SimulationOptions,
};

use super::*;
use crate::execution_options::SpecExecutionOptions;
use crate::periodic::{PacRunConfig, PnoiseReference, PnoiseRunConfig, PxfRunConfig};
use rspice_simulation_contract::analysis_spec::{AnalysisSpec, PssMethod};
// Aliased: `PeriodicCarrier` here is the solve a dependent card is bound to, and the runner's is
// the `FROM=` that says which solve that is.
use rspice_simulation_contract::periodic_carrier::PeriodicCarrier as CarrierSelector;

/// What the deck's periodic solve settles, as every card that depends on it needs it. Of a
/// harmonic-balance solve these are the numbers of its card: the run takes the fundamental
/// from the solution itself.
#[derive(Debug, Clone, Copy)]
struct PeriodicCarrier {
    fundamental_freq: f64,
    num_harmonics: usize,
    tolerance: f64,
    /// Whether the period is solved for. Never of a harmonic-balance solve.
    autonomous: bool,
    family: CarrierSelector,
}

pub(super) fn periodic_tasks(
    netlist: &Netlist,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
) -> Result<Vec<QueuedAnalysis>, ManualDeckError> {
    let commands = &netlist.analyses;
    let solves = commands
        .iter()
        .enumerate()
        .filter_map(|(at, command)| match command {
            AnalysisCommand::Pss(card) => Some((at, card.as_ref())),
            _ => None,
        })
        .collect::<Vec<_>>();
    if solves.len() > 1 {
        return Err(vec![format!(
            "The Netlist page runs one .PSS in a deck, and this deck has {}. Keep one of them.",
            solves.len()
        )]
        .into());
    }
    let pss = solves
        .first()
        .map(|&(at, card)| pss_spec(netlist, card, runtimes).map(|spec| (at, card, spec)))
        .transpose()?;
    let carriers = Carriers {
        shooting: pss.as_ref().map(|(at, card, _)| {
            (
                *at,
                PeriodicCarrier {
                    fundamental_freq: card.fundamental_freq,
                    num_harmonics: card.num_harmonics,
                    tolerance: card.tolerance,
                    autonomous: card.auto_period,
                    family: CarrierSelector::Pss,
                },
            )
        }),
        harmonic_balance: harmonic_balance_carriers(netlist),
    };
    let options = &netlist.options;

    let mut tasks = Vec::new();
    for (at, command) in commands.iter().enumerate() {
        match command {
            AnalysisCommand::Pss(card) => {
                let Some((_, _, spec)) = &pss else { continue };
                tasks.push(task(".pss", spec.clone(), SpecExecutionOptions::default()));
                tasks.push(task(
                    ".pss (spectrum)",
                    AnalysisSpec::PssSpectrum {
                        num_harmonics: card.num_harmonics,
                    },
                    SpecExecutionOptions::default(),
                ));
            }
            AnalysisCommand::Pac(card) => {
                let config = pac_config(card, carriers.of(card.source, at, ".PAC")?, options);
                // The card harmonic-balance AC writes is `.PAC FROM=HB`, so a deck that names
                // that solve reads back as that analysis.
                let spec = if config.carrier == CarrierSelector::Hb {
                    AnalysisSpec::Hbac
                } else {
                    AnalysisSpec::Pac
                };
                tasks.push(task(
                    ".pac",
                    spec,
                    SpecExecutionOptions {
                        pac: Some(config),
                        ..SpecExecutionOptions::default()
                    },
                ));
            }
            AnalysisCommand::Pnoise(card) => {
                let carrier = carriers.of(card.source, at, ".PNOISE")?;
                let config = pnoise_config(card, carrier, options).map_err(|error| vec![error])?;
                tasks.push(task(
                    ".pnoise",
                    AnalysisSpec::Pnoise,
                    SpecExecutionOptions {
                        pnoise: Some(config),
                        ..SpecExecutionOptions::default()
                    },
                ));
            }
            AnalysisCommand::Pxf(card) => {
                let config = pxf_config(card, carriers.of(card.source, at, ".PXF")?, options);
                tasks.push(task(
                    ".pxf",
                    AnalysisSpec::Pxf,
                    SpecExecutionOptions {
                        pxf: Some(config),
                        ..SpecExecutionOptions::default()
                    },
                ));
            }
            AnalysisCommand::Hbxf(_) => {
                return Err(vec![
                    "The Netlist page does not run a .PXF with SOURCES=. Name one source with \
                     INPUT=, or run the deck with `rspice run`."
                        .to_owned(),
                ]
                .into());
            }
            _ => {}
        }
    }
    Ok(tasks)
}

fn task(card: &str, spec: AnalysisSpec, spec_options: SpecExecutionOptions) -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec,
        config: None,
        spec_options,
        analysis_line: card.to_owned(),
    }
}

/// The periodic solves of the deck, each with its place among the deck's analyses.
struct Carriers {
    shooting: Option<(usize, PeriodicCarrier)>,
    harmonic_balance: Vec<(usize, PeriodicCarrier)>,
}

impl Carriers {
    /// The solve the `directive` card at `at` is bound to, with the `FROM=` that says so. Without `FROM=` it is the nearest one
    /// before it, as in the engine; where none stands before it, one after it does, because the
    /// Netlist page solves a deck's periodic operating point first wherever it is written.
    fn of(
        &self,
        selector: PeriodicSourceSelector,
        at: usize,
        directive: &str,
    ) -> Result<PeriodicCarrier, ManualDeckError> {
        let shooting = self.shooting;
        let balance = self
            .harmonic_balance
            .iter()
            .copied()
            .filter(|(solve, _)| *solve < at)
            .next_back()
            .or_else(|| self.harmonic_balance.first().copied());
        let bound = match selector {
            PeriodicSourceSelector::Pss => shooting,
            PeriodicSourceSelector::Hb => balance,
            PeriodicSourceSelector::Preceding => {
                let nearest = [balance, shooting]
                    .into_iter()
                    .flatten()
                    .max_by_key(|(solve, _)| (*solve < at).then_some(*solve));
                // Named where the deck holds both, because the run would otherwise take the
                // `.PSS`.
                if shooting.is_none() || balance.is_none() {
                    nearest.map(|(solve, carrier)| {
                        let family = CarrierSelector::Preceding;
                        (solve, PeriodicCarrier { family, ..carrier })
                    })
                } else {
                    nearest
                }
            }
        };
        bound.map(|(_, carrier)| carrier).ok_or_else(|| {
            let needed = match selector {
                PeriodicSourceSelector::Pss => "a .PSS",
                PeriodicSourceSelector::Hb => "a .HB",
                PeriodicSourceSelector::Preceding => "a .PSS or a .HB",
            };
            vec![format!(
                "{directive} is solved around a periodic operating point, so the deck needs \
                 {needed} as well."
            )]
            .into()
        })
    }
}

/// The basis of each `.HB` card, as the run of that card works it out.
fn harmonic_balance_carriers(netlist: &Netlist) -> Vec<(usize, PeriodicCarrier)> {
    netlist
        .analyses
        .iter()
        .enumerate()
        .filter_map(|(at, command)| {
            let AnalysisCommand::Hb(card) = command else {
                return None;
            };
            let config =
                rspice_core::analysis::HbConfig::from_hb_card(card, &netlist.options).ok()?;
            Some((
                at,
                PeriodicCarrier {
                    fundamental_freq: config.fundamental_freq,
                    num_harmonics: config.num_harmonics,
                    tolerance: config.tolerance,
                    autonomous: false,
                    family: CarrierSelector::Hb,
                },
            ))
        })
        .collect()
}

/// The analysis `card` asks for. The card names no tones: a driven solve is made with every
/// source the deck drives, and an oscillator's has none.
fn pss_spec(
    netlist: &Netlist,
    card: &PssCard,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
) -> Result<AnalysisSpec, ManualDeckError> {
    use rspice_core::numerics::integration::IntegrationMethod as EngineMethod;
    use rspice_simulation_contract::options::IntegrationMethod;

    let spec = AnalysisSpec::Pss {
        method: PssMethod::Shooting,
        // An oscillator's period guess is its fundamental, and the parser states each from the
        // other; a card with neither has only the guess.
        fundamental_freq: if card.fundamental_freq > 0.0 {
            card.fundamental_freq
        } else {
            1.0 / card.period_guess
        },
        tone_sources: if card.auto_period {
            Vec::new()
        } else {
            driven_tone_sources(netlist, runtimes)?
        },
        tstab_periods: card.tstab_periods,
        points_per_period: card.points_per_period,
        tolerance: card.tolerance,
        oscillator_mode: card.auto_period,
        oscillator_node: card.oscillator_node.clone(),
        num_harmonics: card.num_harmonics,
        integration_method: card.integration_method.map(|method| match method {
            EngineMethod::BackwardEuler => IntegrationMethod::Euler,
            EngineMethod::Trapezoidal => IntegrationMethod::Trap,
            EngineMethod::Gear2 => IntegrationMethod::Gear2,
            EngineMethod::TrapGear => IntegrationMethod::TrapGear,
        }),
        tstab: card.tstab,
        max_iterations: card.max_iterations,
        abstol: card.abstol,
        damping: card.damping_factor,
        max_period_change: card.max_period_change,
        verbose: card.verbose,
    };
    spec.validate()
        .map_err(|error| vec![format!("invalid .PSS: {error}")])?;
    Ok(spec)
}

fn pac_config(
    card: &PacCard,
    carrier: PeriodicCarrier,
    options: &SimulationOptions,
) -> PacRunConfig {
    PacRunConfig {
        pss_fundamental_freq: carrier.fundamental_freq,
        pss_num_harmonics: carrier.num_harmonics,
        pss_tolerance: carrier.tolerance,
        start_freq: card.sweep.start_freq,
        stop_freq: card.sweep.stop_freq,
        points_per_unit: card.sweep.points,
        sweep: frequency_sweep(card.sweep.variation),
        sideband_min: card.sideband_min,
        sideband_max: card.sideband_max,
        input_source: card.input_source.clone(),
        output_node: card.output_node.clone(),
        output_ref: card.output_ref.clone(),
        pac_magnitude: card.pac_magnitude,
        include_dc: card.include_dc,
        reltol: card
            .reltol
            .or(options.reltol)
            .unwrap_or(PacCard::DEFAULT_RELTOL),
        abstol: card
            .abstol
            .or(options.abstol)
            .unwrap_or(PacCard::DEFAULT_ABSTOL),
        carrier: carrier.family,
        relative_harmonic: card.relative_harmonic,
    }
}

/// Refuses the noise readings the solve the card is bound to cannot give, which the parser
/// cannot know.
fn pnoise_config(
    card: &PnoiseCard,
    carrier: PeriodicCarrier,
    options: &SimulationOptions,
) -> Result<PnoiseRunConfig, String> {
    let noise_ref = match card.noise_reference {
        rspice_core::netlist::PnoiseReference::Output => PnoiseReference::Output,
        rspice_core::netlist::PnoiseReference::Input => PnoiseReference::Input,
        rspice_core::netlist::PnoiseReference::Phase => PnoiseReference::Phase,
    };
    if noise_ref == PnoiseReference::Phase && !carrier.autonomous {
        return Err(
            ".PNOISE noiseref=phase needs an autonomous carrier: a driven orbit has no free \
             phase to diffuse, so author .PSS autonomous=yes"
                .to_owned(),
        );
    }
    if noise_ref == PnoiseReference::Input && carrier.autonomous && card.sampling.is_none() {
        return Err(
            ".PNOISE input= refers noise to a driving source, and an autonomous .PSS has none; \
             author noiseref=phase for an oscillator's phase noise"
                .to_owned(),
        );
    }
    let config = PnoiseRunConfig {
        sampling: card.sampling.clone(),
        input_sideband: card.input_sideband,
        output_sideband: card.output_sideband,
        pss_fundamental_freq: carrier.fundamental_freq,
        pss_num_harmonics: carrier.num_harmonics,
        pss_tolerance: carrier.tolerance,
        start_freq: card.sweep.start_freq,
        stop_freq: card.sweep.stop_freq,
        points_per_unit: card.sweep.points,
        sweep: frequency_sweep(card.sweep.variation),
        max_sideband: card.max_sideband,
        output_node: card.output_node.clone(),
        output_ref: card.reference_node.clone(),
        input_source: card.input_source.clone().unwrap_or_default(),
        noise_ref,
        integrated_noise: card.integrated_noise,
        noise_summary: card.noise_summary,
        reltol: options.reltol.unwrap_or(rspice_core::constants::RELTOL),
        abstol: options.abstol.unwrap_or(rspice_core::constants::ABSTOL),
        carrier: carrier.family,
    };
    config.validate_conversion_channels()?;
    Ok(config)
}

fn pxf_config(
    card: &PxfCard,
    carrier: PeriodicCarrier,
    options: &SimulationOptions,
) -> PxfRunConfig {
    PxfRunConfig {
        pss_fundamental_freq: carrier.fundamental_freq,
        pss_num_harmonics: carrier.num_harmonics,
        pss_tolerance: carrier.tolerance,
        start_freq: card.sweep.start_freq,
        stop_freq: card.sweep.stop_freq,
        points_per_unit: card.sweep.points,
        sweep: frequency_sweep(card.sweep.variation),
        input_source: card.input_source.clone(),
        input_sideband: card.input_sideband,
        output_node: card.output_node.clone(),
        output_ref: card.output_ref.clone(),
        output_sideband: card.output_sideband,
        max_sideband: card.max_sideband,
        reltol: card
            .reltol
            .or(options.reltol)
            .unwrap_or(PacCard::DEFAULT_RELTOL),
        abstol: card
            .abstol
            .or(options.abstol)
            .unwrap_or(PacCard::DEFAULT_ABSTOL),
        carrier: carrier.family,
    }
}

/// The complete elaborated set of time-varying sources the deck drives.
///
/// The engine's `.PSS` card carries no tone list, and it needs none:
/// [`Engine::validate_periodic_source_contract`] accepts exactly the deck's
/// complete elaborated source set and refuses any proper subset, so the deck's
/// own sources *are* the tone list.
///
/// Reading them elaborates the circuit, so the run's sealed Verilog-A and HDL
/// runtimes are installed first: a deck that names one by its sealed key
/// does not elaborate without it, and the periodic analysis would be refused
/// for a missing source rather than answered for the circuit it is.
///
/// With no analog waveform, the linked HDL instances are the drive. A
/// schedule that cannot be replayed retains a structured capability refusal.
///
/// [`Engine::validate_periodic_source_contract`]: rspice_core::Engine::validate_periodic_source_contract
/// [`Engine::driven_pss_tone_sources`]: rspice_core::Engine::driven_pss_tone_sources
fn driven_tone_sources(
    netlist: &Netlist,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
) -> Result<Vec<String>, ManualDeckError> {
    let _installed = runtimes.install().map_err(|error| {
        vec![format!(
            "the deck's Verilog-A runtimes kept with the run could not be installed: {error}"
        )]
    })?;
    rspice_core::Engine::new(rspice_core::SimulationConfig::default())
        .driven_pss_tone_sources(netlist)
        .map_err(|error| match error {
            rspice_core::SimulationError::UnsupportedCapability(_) => {
                ManualDeckError::Refused(Box::new(error.into()))
            }
            error => vec![format!(
                "the deck's periodic sources could not be read: {error}"
            )]
            .into(),
        })
}

/// Whether the deck has a `.PSS` card: the one card whose queueing elaborates the circuit, to
/// read a driven solve's tones off its sources.
pub(crate) fn has_pss_card(netlist: &Netlist) -> bool {
    netlist
        .analyses
        .iter()
        .any(|command| matches!(command, AnalysisCommand::Pss(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reader for a deck that carries no sealed runtime, which is every
    /// deck here but the one that tests carrying them.
    fn periodic_tasks(netlist: &Netlist) -> Result<Vec<QueuedAnalysis>, Vec<String>> {
        super::periodic_tasks(netlist, &Default::default()).map_err(ManualDeckError::into_messages)
    }

    /// A driven `.PSS` reads its tone list off the elaborated circuit, and a
    /// deck whose HDL is a sealed runtime elaborates only with that runtime
    /// installed. So the lowering carries the run's runtimes: with them the
    /// card lowers to the deck's one driven source, and without them it
    /// cannot read the circuit at all.
    #[test]
    fn a_driven_pss_lowers_over_a_sealed_hdl_runtime() {
        const MODEL: &str = r#"
`include "disciplines.vams"
module sealed_pss_divider(p, n, qdiv);
    inout p, n;
    electrical p, n;
    output qdiv;
    reg clk, qdiv;
    initial clk = 1'b0;
    initial qdiv = 1'b0;
    always #5 clk = ~clk;
    always @(posedge clk) qdiv <= ~qdiv;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;
        let file = "sealed_pss.vams";
        let module = "sealed_pss_divider";
        let bundle = rspice_veriloga::VirtualSourceBundle::new(
            file,
            [rspice_veriloga::VirtualSourceFile::new(file, MODEL)],
        )
        .unwrap();
        let compilation = rspice_veriloga::VerilogACompiler::new(
            crate::compilation::unified_runtime_compiler_options(),
        )
        .compile_virtual_runtime(
            &bundle,
            module,
            rspice_veriloga::VirtualCompileLimits::default(),
        )
        .unwrap();
        let runtime = crate::veriloga::PreparedVerilogARuntime::try_from_virtual_compilation(
            format!("__rspice_project__/sealed-pss/{file}"),
            rspice_vocabulary::canonical::content_digest("sealed-pss-source/v1", MODEL.as_bytes()),
            module.into(),
            &compilation,
        )
        .unwrap();
        let mut deck = format!(
            "sealed periodic\nV1 in 0 SIN(0 1 1Meg)\nX1 in 0 qdiv {module}\nR1 qdiv out 1k\n\
             C1 out 0 10p\n.pss fund=1Meg\n.end\n"
        );
        crate::netlist_preparation::append_project_veriloga_directive(
            &mut deck,
            runtime.source_key(),
            runtime.module_name(),
        );
        let runtimes = crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime]).unwrap();

        // First without them: installing is what makes the key resolve, and
        // it lasts for the session.
        let errors = crate::manual_deck::build_manual_deck_queue(&deck)
            .expect_err("without its runtime the deck's circuit does not elaborate");
        assert!(
            errors
                .iter()
                .any(|error| error.contains("periodic sources could not be read")),
            "{errors:?}"
        );

        let tasks = crate::manual_deck::build_manual_deck_queue_with_runtimes(
            &deck,
            &runtimes,
            rspice_core::ResourceLimits::default(),
        )
        .expect("the deck lowers over its sealed runtime");
        let pss = tasks
            .iter()
            .find_map(|task| match &task.spec {
                AnalysisSpec::Pss { tone_sources, .. } => Some(tone_sources),
                _ => None,
            })
            .expect("the .PSS card lowers to a PSS task");
        assert_eq!(pss, &["V1".to_owned()]);

        // With only DC bias the linked HDL clock itself drives shooting.
        let clocked = deck.replace("SIN(0 1 1Meg)", "DC 1");
        let tasks = crate::manual_deck::build_manual_deck_queue_with_runtimes(
            &clocked,
            &runtimes,
            rspice_core::ResourceLimits::default(),
        )
        .expect("a linked HDL drive can supply the PSS tone");
        let tones = tasks
            .iter()
            .find_map(|task| match &task.spec {
                AnalysisSpec::Pss { tone_sources, .. } => Some(tone_sources),
                _ => None,
            })
            .expect("a driven PSS task");
        assert_eq!(tones.len(), 1);
        assert!(tones[0].eq_ignore_ascii_case("x1"), "{tones:?}");
    }

    /// Every solver control the form can author survives the deck.
    ///
    /// The card is written by the dialog's own emitter and read back by this
    /// reader, so what is proved is the round trip a saved project takes: the
    /// studio writes the deck, a reader hands it back as a typed request, and
    /// the two requests are the same run.
    #[test]
    fn pss_solver_controls_round_trip_through_the_deck_reader() {
        use rspice_simulation_contract::{options::IntegrationMethod, pss_draft::PssConfig};

        const CIRCUIT: &str =
            "pss solver controls\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";
        let authored = PssConfig {
            integration_method: Some(IntegrationMethod::Gear2),
            fund_freq: 1.0e6,
            tone_sources: vec!["V1".to_owned()],
            tstab_periods: 7,
            tstab: 3.0e-9,
            max_iterations: 250,
            abstol: 1.0e-15,
            damping: 0.75,
            max_period_change: 0.25,
            points_per_period: 1024,
            tolerance: 1.0e-8,
            osc_mode: false,
            osc_node: String::new(),
            num_harmonics: 15,
            verbose: true,
        };
        authored.validate().expect("the authored request is valid");
        let directive = authored.to_spice();
        let deck = format!("{CIRCUIT}{directive}\n.end\n");

        // The engine reads the card first, exactly as a run would.
        let netlist = Netlist::parse(&deck)
            .unwrap_or_else(|error| panic!("the engine reads `{directive}`: {error}"));
        let tasks = periodic_tasks(&netlist)
            .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
        let AnalysisSpec::Pss {
            fundamental_freq,
            tstab_periods,
            points_per_period,
            tolerance,
            num_harmonics,
            integration_method,
            tstab,
            max_iterations,
            abstol,
            damping,
            max_period_change,
            verbose,
            ..
        } = tasks
            .iter()
            .map(|task| &task.spec)
            .find(|spec| matches!(spec, AnalysisSpec::Pss { .. }))
            .expect("the deck reader recovers the PSS")
            .clone()
        else {
            unreachable!("filtered to the PSS spec");
        };
        assert_eq!(fundamental_freq, 1.0e6);
        assert_eq!(tstab_periods, 7);
        assert_eq!(points_per_period, 1024);
        assert_eq!(tolerance, 1.0e-8);
        assert_eq!(num_harmonics, 15);
        assert_eq!(integration_method, Some(IntegrationMethod::Gear2));
        assert_eq!(tstab, 3.0e-9);
        assert_eq!(max_iterations, 250);
        assert_eq!(abstol, 1.0e-15);
        assert_eq!(damping, 0.75);
        assert_eq!(max_period_change, 0.25);
        assert!(verbose, "the form's solver log survives the deck");
    }

    /// `VERBOSE=` reaches the engine from a hand-written deck too.
    #[test]
    fn a_deck_authors_the_solver_log_the_form_now_also_offers() {
        const CIRCUIT: &str = "pss verbose\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";
        let deck = format!("{CIRCUIT}.pss fund=1Meg verbose=yes\n.end\n");
        let netlist = Netlist::parse(&deck).expect("the engine reads verbose=");
        let tasks = periodic_tasks(&netlist)
            .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
        assert!(matches!(
            tasks.first().map(|task| &task.spec),
            Some(AnalysisSpec::Pss { verbose: true, .. })
        ));
    }

    /// `TSTABPERIODS=0` runs here as it runs in the CLI: the engine's card
    /// reads it, and so does this reader.
    #[test]
    fn a_deck_may_start_the_search_with_no_stabilization() {
        const CIRCUIT: &str = "pss rested\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";
        let deck = format!("{CIRCUIT}.pss fund=1Meg tstabperiods=0\n.end\n");
        let netlist = Netlist::parse(&deck).expect("the engine reads tstabperiods=0");
        let tasks = periodic_tasks(&netlist)
            .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
        let Some(AnalysisSpec::Pss {
            tstab_periods,
            tstab,
            ..
        }) = tasks.first().map(|task| &task.spec)
        else {
            panic!("the deck reader recovers the PSS");
        };
        assert_eq!((*tstab_periods, *tstab), (0, 0.0));
    }

    /// A deck may spell the autonomous period estimate either way, and not
    /// both.
    #[test]
    fn an_autonomous_period_estimate_is_one_quantity_in_two_spellings() {
        const CIRCUIT: &str =
            "pss period guess\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";

        let deck = format!("{CIRCUIT}.pss autonomous=yes oscnode=out periodguess=1n\n.end\n");
        let netlist = Netlist::parse(&deck).expect("the engine reads periodguess=");
        let tasks = periodic_tasks(&netlist)
            .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
        assert!(matches!(
            tasks.first().map(|task| &task.spec),
            Some(AnalysisSpec::Pss {
                oscillator_mode: true,
                fundamental_freq,
                ..
            }) if (*fundamental_freq - 1.0e9).abs() <= 1.0
        ));

        // Both spellings on one card is the engine's own refusal, so the
        // reader must refuse the deck the engine will not read either.
        let conflicting =
            format!("{CIRCUIT}.pss autonomous=yes oscnode=out fund=1Meg periodguess=1n\n.end\n");
        assert!(
            Netlist::parse(&conflicting).is_err(),
            "the premise is that the engine refuses one card stating both"
        );
    }

    /// Every card here is written in the engine's grammar, and the engine
    /// parses this exact source first: `Netlist::parse` is not a fixture step,
    /// it is the same parse the run makes, so a card spelled in any other
    /// dialect would fail before this reader saw it.
    #[test]
    fn periodic_cards_accept_continuations_and_freeze_exact_options() {
        let source = "periodic\n.param F0=1Meg NH=12 NPTS=20\nV1 in 0 SIN(0 1 {F0})\nR1 in out 1k\nC1 out 0 1n\n\
.pss fund={F0} tstabperiods=8 points=128 tol=1e-6 harms={NH}\n\
.pac dec {NPTS} 1k 100Meg maxsideband=7 input=V1 out=V(out,0)\n\
.pnoise dec 10 1 1Meg out=out maxsideband=9\n+ input=V1 from=pss inputsideband=-2 outsideband=1\n\
.pxf dec 15 1k 10Meg input=V1 out=out inputsideband=-1 outsideband=2 maxsideband=5\n.end\n";
        let netlist = Netlist::parse(source).unwrap();

        let tasks = periodic_tasks(&netlist).unwrap();

        assert_eq!(tasks.len(), 5);
        let AnalysisSpec::Pss {
            ref tone_sources,
            tstab_periods,
            points_per_period,
            ..
        } = tasks[0].spec
        else {
            panic!("the first task is the PSS: {:?}", tasks[0].spec);
        };
        assert_eq!(tstab_periods, 8);
        assert_eq!(points_per_period, 128);
        // The card names no tones because the engine's card has no tone field.
        // The deck's own one driven source is the complete set, which is
        // exactly what the periodic source contract will demand at preflight.
        assert_eq!(tone_sources, &["V1".to_owned()]);
        assert!(matches!(
            tasks[1].spec,
            AnalysisSpec::PssSpectrum { num_harmonics: 12 }
        ));
        let pac = tasks[2].spec_options.pac.as_ref().unwrap();
        assert_eq!(pac.points_per_unit, 20);
        assert_eq!((pac.sideband_min, pac.sideband_max), (-7, 7));
        assert_eq!(pac.output_ref.as_deref(), Some("0"));
        let pnoise = tasks[3].spec_options.pnoise.as_ref().unwrap();
        assert_eq!(pnoise.max_sideband, 9);
        assert_eq!((pnoise.input_sideband, pnoise.output_sideband), (-2, 1));
        // `INPUT=` is the card's one noise-reference field, and naming a source
        // is what asks for input-referred noise.
        assert_eq!(pnoise.noise_ref, PnoiseReference::Input);
        assert_eq!(pnoise.input_source, "V1");
        let pxf = tasks[4].spec_options.pxf.as_ref().unwrap();
        assert_eq!(pxf.input_sideband, -1);
        assert_eq!(pxf.output_sideband, 2);
    }

    /// The five options that used to reach a run only through the Studio's
    /// typed request now reach it from the deck, and mean the same thing.
    #[test]
    fn periodic_cards_carry_the_drive_amplitude_and_the_noise_reporting_options() {
        let source = "periodic\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n\
.pss fund=1Meg\n\
.pac dec 10 1k 100Meg maxsideband=7 input=V1 out=out pacmag=25m includedc=no\n\
.pnoise dec 10 1 1Meg out=out maxsideband=9 integratednoise=yes noisesummary=no\n.end\n";
        let netlist = Netlist::parse(source).unwrap();

        let tasks = periodic_tasks(&netlist).unwrap();

        let pac = tasks
            .iter()
            .find_map(|task| task.spec_options.pac.as_ref())
            .expect("the .PAC card is queued");
        assert!(
            (pac.pac_magnitude - 25e-3).abs() <= 1e-18,
            "pacmag was {}",
            pac.pac_magnitude
        );
        assert!(!pac.include_dc);
        let pnoise = tasks
            .iter()
            .find_map(|task| task.spec_options.pnoise.as_ref())
            .expect("the .PNOISE card is queued");
        assert!(pnoise.integrated_noise);
        assert!(!pnoise.noise_summary);
        assert_eq!(pnoise.noise_ref, PnoiseReference::Output);
    }

    /// Phase noise is authorable in a deck, and only around the carrier that
    /// has a phase to diffuse.
    #[test]
    fn a_deck_authors_phase_noise_only_around_an_autonomous_carrier() {
        const CIRCUIT: &str = "periodic\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";
        let source = format!(
            "{CIRCUIT}.pss fund=1Meg autonomous=yes oscnode=out\n\
             .pnoise dec 10 1 1Meg out=out noiseref=phase\n.end\n"
        );
        let netlist = Netlist::parse(&source).expect("the autonomous deck parses");
        let tasks = periodic_tasks(&netlist).expect("the deck queues");
        let pnoise = tasks
            .iter()
            .find_map(|task| task.spec_options.pnoise.as_ref())
            .expect("the .PNOISE card is queued");
        assert_eq!(pnoise.noise_ref, PnoiseReference::Phase);

        let driven = format!(
            "{CIRCUIT}.pss fund=1Meg\n.pnoise dec 10 1 1Meg out=out noiseref=phase\n.end\n"
        );
        let netlist = Netlist::parse(&driven).expect("the driven deck parses");
        let errors =
            periodic_tasks(&netlist).expect_err("phase noise around a driven carrier is refused");
        assert!(
            errors.iter().any(|error| error.contains("autonomous")),
            "unexpected refusal: {errors:?}"
        );
    }

    #[test]
    fn periodic_dependents_fail_closed_without_pss() {
        let source =
            "periodic\nV1 in 0 0 AC 1\nR1 in out 1k\n.pac dec 10 1k 1Meg input=V1 out=out\n.end\n";
        let netlist = Netlist::parse(source).unwrap();

        let errors = periodic_tasks(&netlist).unwrap_err();

        assert!(
            errors
                .iter()
                .any(|error| error.contains("needs a .PSS or a .HB"))
        );
    }

    /// A `.PAC` that names no output is taken, as Spectre's
    /// pac names none: the run reports every node's sidebands.
    #[test]
    fn a_pac_without_an_output_reports_every_node() {
        const SOURCE: &str = "periodic\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n\
                              .pss fund=1Meg\n.pac dec 10 1k 1Meg input=V1\n.end\n";

        let netlist = Netlist::parse(SOURCE)
            .unwrap_or_else(|error| panic!("the engine reads the card: {error}"));
        rspice_core::execution::DeckPlan::from_netlist(
            &netlist,
            &rspice_core::resource::ResourceLimits::default(),
        )
        .unwrap_or_else(|error| panic!("the engine binds the card: {error}"));

        let tasks = periodic_tasks(&netlist)
            .unwrap_or_else(|errors| panic!("the studio reads the card: {errors:?}"));
        let config = tasks
            .iter()
            .find_map(|task| task.spec_options.pac.as_ref())
            .unwrap_or_else(|| panic!("the deck queues a .PAC configuration"));
        assert_eq!(config.output_node, None);
        assert_eq!(config.output_ref, None);
        assert_eq!(config.input_source, "V1");
        config
            .validate()
            .unwrap_or_else(|error| panic!("the request is runnable: {error}"));
    }

    /// A card without `FROM=` follows the deck, exactly as the engine does.
    ///
    /// `resolve_periodic_source` binds such a card to the nearest preceding
    /// `.PSS` **or** `.HB`. A deck holding only an `.HB` therefore carries its
    /// dependents on that `.HB`, and a deck that writes a `.PSS` after it
    /// carries them on the `.PSS`.
    #[test]
    fn a_hand_written_hb_then_pac_deck_runs_around_the_harmonic_balance_solution() {
        const CIRCUIT: &str =
            "periodic\nV1 in 0 SIN(0 0.001 1Meg) AC 1\nR1 in out 1k\nC1 out 0 1n\n";
        const PAC: &str = ".pac dec 10 1k 1Meg input=V1 out=out";

        // Where the deck holds both solves the card names the one it is bound to, because the
        // run would otherwise take the `.PSS`.
        for (solves, expected_fundamental, carrier) in [
            (".hb 2Meg\n", 2.0e6, CarrierSelector::Preceding),
            (".hb 2Meg\n.pss fund=1Meg\n", 1.0e6, CarrierSelector::Pss),
            (".pss fund=1Meg\n.hb 2Meg\n", 2.0e6, CarrierSelector::Hb),
        ] {
            let source = format!("{CIRCUIT}{solves}{PAC}\n.end\n");
            let netlist = Netlist::parse(&source)
                .unwrap_or_else(|error| panic!("the engine reads `{solves}`: {error}"));
            rspice_core::execution::DeckPlan::from_netlist(
                &netlist,
                &rspice_core::resource::ResourceLimits::default(),
            )
            .unwrap_or_else(|error| panic!("the engine binds the card in `{solves}`: {error}"));

            let tasks = periodic_tasks(&netlist)
                .unwrap_or_else(|errors| panic!("`{solves}` must read: {errors:?}"));
            let config = tasks
                .iter()
                .find_map(|task| task.spec_options.pac.as_ref())
                .unwrap_or_else(|| panic!("`{solves}` queues a .PAC configuration"));
            assert_eq!(config.carrier, carrier, "`{solves}`");
            assert!(
                (config.pss_fundamental_freq - expected_fundamental).abs() < 1.0,
                "`{solves}` must bind the periodic solve written last, got {}",
                config.pss_fundamental_freq
            );
        }
    }

    #[test]
    fn autonomous_sampled_pnoise_studio_manual_deck_retains_timing_and_input_reference() {
        let source = "sampled oscillator\nIprobe 0 osc dc 0\nR1 osc 0 1k\n.pss autonomous=yes oscnode=osc periodguess=1m\n\
            .pnoise lin 3 10 100 out=osc sampling=edge input=Iprobe inputsideband=1 maxsideband=4 integratednoise=yes\n.end\n";
        let netlist = Netlist::parse(source).unwrap();
        let tasks = periodic_tasks(&netlist).unwrap();
        let config = tasks
            .iter()
            .find_map(|task| task.spec_options.pnoise.as_ref())
            .unwrap();
        assert_eq!(config.noise_ref, PnoiseReference::Input);
        // The simulator's parser reads a source's name in capitals, as it
        // reads every name of a card.
        assert_eq!(config.input_source, "IPROBE");
        assert_eq!(config.input_sideband, 1);
        assert!(config.integrated_noise);
        assert!(matches!(
            &config.sampling,
            Some(rspice_core::analysis::pnoise::PeriodicNoiseSampling::Edge { .. })
        ));
    }

    #[test]
    fn sampled_pnoise_studio_manual_deck_preserves_each_request_in_order() {
        let source = "sampled manual\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.pss fund=1k\n\
                      .pnoise lin 3 10 100 out=out sampling=phase samplephase=37\n\
                      .pnoise lin 3 10 100 out=out sampling=delay threshold=0.3 direction=falling occurrence=2 phasetol=1u minslew=2k refout=V(clk,ref) refthreshold=0.7 refdirection=either refoccurrence=3 refphasetol=2u refminslew=3k periods=4\n.end\n";
        let netlist = Netlist::parse(source).unwrap();
        let expected: Vec<_> = netlist
            .analyses
            .iter()
            .filter_map(|analysis| match analysis {
                rspice_core::netlist::AnalysisCommand::Pnoise(card) => Some(card.sampling.clone()),
                _ => None,
            })
            .collect();
        let tasks = periodic_tasks(&netlist).unwrap();
        let actual: Vec<_> = tasks
            .iter()
            .filter_map(|task| {
                task.spec_options
                    .pnoise
                    .as_ref()
                    .map(|config| config.sampling.clone())
            })
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 2);
    }

    /// Every keyword this lane taught the form reaches the same typed request
    /// from a hand-written deck, valued as the deck authored it.
    ///
    /// Accepting a key is not carrying it, and three of these were accepted
    /// and dropped: `FROM=` was read only to decide whether to refuse the
    /// card, and an asymmetric `SIDEBANDMIN=`/`SIDEBANDMAX=` pair was refused
    /// outright because the typed request held one symmetric number. So each
    /// is read back off the queued configuration rather than merely tolerated.
    #[test]
    fn the_reader_carries_the_carrier_the_sideband_ends_and_the_tolerances() {
        const CIRCUIT: &str = "periodic\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n";
        const DECK: &str = ".pss fund=1Meg\n\
             .pac dec 10 1k 1Meg input=V1 out=out sidebandmin=-2 sidebandmax=4 reltol=1e-5 \
             abstol=1e-15 from=pss\n\
             .pxf dec 10 1k 1Meg input=V1 out=out reltol=2e-5 abstol=2e-15 from=pss\n\
             .pnoise dec 10 1 1Meg out=out from=pss\n";

        let source = format!("{CIRCUIT}{DECK}.end\n");
        let netlist = Netlist::parse(&source).expect("the engine reads the deck");
        let tasks = periodic_tasks(&netlist).expect("and so does the studio");

        let pac = tasks
            .iter()
            .find_map(|task| task.spec_options.pac.as_ref())
            .expect("the .PAC card is queued");
        assert_eq!(
            (pac.sideband_min, pac.sideband_max),
            (-2, 4),
            "an asymmetric range is the range the deck asked for"
        );
        assert_eq!(pac.carrier, CarrierSelector::Pss);
        assert!((pac.reltol - 1.0e-5).abs() <= 1.0e-20, "{}", pac.reltol);
        assert!((pac.abstol - 1.0e-15).abs() <= 1.0e-30, "{}", pac.abstol);

        let pxf = tasks
            .iter()
            .find_map(|task| task.spec_options.pxf.as_ref())
            .expect("the .PXF card is queued");
        assert_eq!(pxf.carrier, CarrierSelector::Pss);
        assert!((pxf.reltol - 2.0e-5).abs() <= 1.0e-20, "{}", pxf.reltol);

        let pnoise = tasks
            .iter()
            .find_map(|task| task.spec_options.pnoise.as_ref())
            .expect("the .PNOISE card is queued");
        assert_eq!(pnoise.carrier, CarrierSelector::Pss);

        // A deck that names no carrier binds to the preceding periodic solve,
        // which is the third position rather than a default spelling of the
        // one above.
        let unnamed =
            format!("{CIRCUIT}.pss fund=1Meg\n.pac dec 10 1k 1Meg input=V1 out=out\n.end\n");
        let netlist = Netlist::parse(&unnamed).expect("the engine reads the unnamed deck");
        let tasks = periodic_tasks(&netlist).expect("and so does the studio");
        let pac = tasks
            .iter()
            .find_map(|task| task.spec_options.pac.as_ref())
            .expect("the .PAC card is queued");
        assert_eq!(pac.carrier, CarrierSelector::Preceding);
        assert_eq!((pac.sideband_min, pac.sideband_max), (-5, 5));
    }

    /// A comment after a card, a space inside its braces or its parentheses and a card in a
    /// branch the deck does not take are the engine's to read: the page queues what the engine
    /// read, each `.PNOISE` with its own sampling.
    #[test]
    fn the_page_queues_the_periodic_cards_the_engine_read() {
        let source = "periodic\n.param f0=500k\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n\
.pss fund={f0 * 2} harms=5 ; steady state\n\
.pac dec 5 1k 1Meg input=V1 out=V(out, in) $ across the resistor\n\
.if (0)\n.pnoise lin 3 10 100 out=out sampling=phase samplephase=10\n.pxf dec 5 1k 1Meg input=V1 out=out\n.endif\n\
.pnoise lin 3 10 100 out=out sampling=phase samplephase=37\n.end\n";
        let netlist = Netlist::parse(source).unwrap();

        let tasks = periodic_tasks(&netlist).unwrap();

        let [pss, spectrum, pac, pnoise] = tasks.as_slice() else {
            panic!("four tasks: {tasks:?}");
        };
        assert!(matches!(
            pss.spec,
            AnalysisSpec::Pss { fundamental_freq, .. } if fundamental_freq == 1.0e6
        ));
        assert!(matches!(
            spectrum.spec,
            AnalysisSpec::PssSpectrum { num_harmonics: 5 }
        ));
        let pac = pac.spec_options.pac.as_ref().unwrap();
        assert_eq!(pac.output_node.as_deref(), Some("OUT"));
        assert_eq!(pac.output_ref.as_deref(), Some("IN"));
        assert!(matches!(
            pnoise.spec_options.pnoise.as_ref().unwrap().sampling,
            Some(rspice_core::analysis::pnoise::PeriodicNoiseSampling::Phase { phase_degrees, .. })
                if phase_degrees == 37.0
        ));
    }

    /// A tolerance the card states is the card's, one it does not state is that of the deck's
    /// `.options`, and one neither states is the card's default.
    #[test]
    fn a_periodic_card_without_a_tolerance_takes_that_of_the_options() {
        let source = "periodic\n.options reltol=1e-5\nV1 in 0 SIN(0 1 1Meg)\nR1 in out 1k\nC1 out 0 1n\n\
.pss fund=1Meg\n.pac dec 5 1k 1Meg input=V1 out=out\n\
.pxf dec 5 1k 1Meg input=V1 out=out reltol=1e-3 abstol=1e-9\n.end\n";
        let netlist = Netlist::parse(source).unwrap();

        let tasks = periodic_tasks(&netlist).unwrap();

        let pac = tasks.iter().find_map(|task| task.spec_options.pac.as_ref());
        let pxf = tasks.iter().find_map(|task| task.spec_options.pxf.as_ref());
        assert_eq!(
            pac.map(|pac| (pac.reltol, pac.abstol)),
            Some((1.0e-5, 1.0e-12))
        );
        assert_eq!(
            pxf.map(|pxf| (pxf.reltol, pxf.abstol)),
            Some((1.0e-3, 1.0e-9))
        );
    }
}
