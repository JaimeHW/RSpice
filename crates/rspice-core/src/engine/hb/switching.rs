//! Voltage switches whose law carries a state, under harmonic balance.
//!
//! Harmonic balance evaluates every device at its collocation samples and
//! nowhere else. A switch whose law is memoryless between two resistances
//! (no hysteresis) is exact there, as long as it keeps one state. A switch
//! with hysteresis (`VH`) or an Xyce ON/OFF curve has a law that depends on
//! its history, which HB cannot evolve; but a switch that holds one state
//! through the period has no history to evolve. So, as Spectre and ADS keep
//! the engine a user chose, HB runs such a switch in the state it holds,
//! found from the one-period transient from the operating point that the
//! transient-assisted start (TAHB) runs, and kept for that start.
//!
//! A switch held this way is given the memoryless law of its state: an
//! ideal switch held on is on down to the threshold that would turn it off,
//! a smooth one keeps the transition its state's threshold centres, and an
//! Xyce curve switch sits at the resistance it held. After the solve each
//! held switch's own law is replayed over the solution's samples from the
//! state it was held in, and a switch whose state the solution would change
//! is refused rather than published.
//!
//! A switch that changes state within the period is refused before the
//! solve, naming each such switch and the shooting card that solves the
//! circuit (see [`switching_refusal`]); the solver refuses a steady state
//! that turns an ideal switch on and off, for a circuit whose switching the
//! transient from the operating point did not show.

use crate::Netlist;
use crate::Value;
use crate::abort_signal::AbortSignal;
use crate::analysis::harmonic_balance::{HbFft, SwitchingReason, switching_refusal};
use crate::analysis::{HbConfig, HbSolverState};
use crate::circuit::CircuitData;
use crate::device::{NonlinearDevice, SwitchState, VoltageSwitch};
use crate::engine::transient::TransientIntegralTrace;
use crate::engine::{Engine, SimulationError, TransientResult, UnsupportedCapabilityError};
use crate::identity::AnalysisKind;

/// The one-period first-tone transient a TAHB start transforms, with the
/// integral states it traced.
pub(in crate::engine::hb) type FirstToneTransient = (TransientResult, TransientIntegralTrace);

/// A state a switch held at every point it was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine::hb) enum HeldState {
    On,
    Off,
}

impl From<HeldState> for SwitchState {
    fn from(state: HeldState) -> Self {
        match state {
            HeldState::On => SwitchState::On,
            HeldState::Off => SwitchState::Off,
        }
    }
}

/// What a switch did over a run of solutions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine::hb) enum Course {
    /// It held one state, at its full on or off resistance, throughout.
    Held(HeldState),
    /// It changed state.
    Toggled,
    /// Its law sat between its two resistances at some point, which only a
    /// curve (an Xyce ON/OFF curve) does. HB can only hold its endpoints.
    BetweenRails,
}

/// Whether a switch's law changes state at a threshold or carries a state:
/// no `SMOOTH`, hysteresis, or an Xyce curve. A smooth switch without
/// hysteresis is a memoryless nonlinearity HB solves as it stands.
pub(in crate::engine::hb) fn changes_state(switch: &VoltageSwitch) -> bool {
    is_ideal(switch) || carries_state(switch)
}

/// Whether a switch's law depends on its history: hysteresis or an Xyce
/// curve. HB can run such a switch only in a state it is given.
pub(in crate::engine::hb) fn carries_state(switch: &VoltageSwitch) -> bool {
    switch.has_stateful_control()
}

/// The control threshold of the memoryless law that holds `switch` in
/// `state`, and the `SMOOTH` that law keeps.
///
/// An ideal switch held on stays on down to the threshold that turns it off,
/// `VT - VH` for either sign of `VH` (a positive band turns off below its
/// lower edge, a negative one on entering it), and held off up to `VT + VH`.
/// A smooth switch's transition is centred on its state's threshold, as the
/// transient switch centres it. An Xyce curve switch has no threshold HB can
/// use, so it is held at its resistance outright and only the replay after
/// the solve tells whether it stays there.
pub(in crate::engine::hb) fn held_law(switch: &VoltageSwitch, state: HeldState) -> (Value, Value) {
    if switch.uses_xyce_curve_semantics() {
        let always = match state {
            HeldState::On => Value::MIN,
            HeldState::Off => Value::MAX,
        };
        return (always, 0.0);
    }
    let threshold = match (state, switch.smooth == 0.0) {
        (HeldState::On, true) => switch.vt - switch.vh,
        (HeldState::Off, true) => switch.vt + switch.vh,
        (HeldState::On, false) => switch.vt - switch.vh.abs(),
        (HeldState::Off, false) => switch.vt + switch.vh.abs(),
    };
    (threshold, switch.smooth)
}

/// One switch's own law, followed through a run of solutions.
struct Follower {
    device: VoltageSwitch,
    held: Option<HeldState>,
    toggled: bool,
    between_rails: bool,
}

impl Follower {
    fn new(switch: &VoltageSwitch, start: Option<HeldState>) -> Self {
        let device = match start {
            Some(state) => switch.clone().with_initial_state(state.into()),
            None => switch.clone(),
        };
        Self {
            device,
            held: start,
            toggled: false,
            between_rails: false,
        }
    }

    /// Take the switch through one accepted solution, indexed by node id
    /// less one, as the transient accepts a point.
    fn observe(&mut self, solution: &[Value]) {
        if self.toggled {
            return;
        }
        self.device.update(solution);
        self.device.commit_transient_hysteresis();
        let state = match self.device.state() {
            SwitchState::On => HeldState::On,
            SwitchState::Off => HeldState::Off,
            SwitchState::Transitioning => {
                self.between_rails = true;
                return;
            }
        };
        match self.held {
            Some(held) => self.toggled = held != state,
            None => self.held = Some(state),
        }
    }

    /// A switch that reached both of its states toggled, whether or not it
    /// passed along a curve between them.
    fn course(&self) -> Course {
        match (self.toggled, self.between_rails, self.held) {
            (true, _, _) => Course::Toggled,
            (false, true, _) | (false, false, None) => Course::BetweenRails,
            (false, false, Some(state)) => Course::Held(state),
        }
    }
}

/// Follow `switches` (indices into `circuit.vswitches`) through `points`
/// solutions, `fill` writing each one's control voltages into a buffer
/// indexed by node id less one. Each switch starts from `start`, or from
/// its state as built when `start` gives none.
fn follow(
    circuit: &CircuitData,
    switches: &[usize],
    start: impl Fn(usize) -> Option<HeldState>,
    points: usize,
    mut fill: impl FnMut(usize, &mut [Value]),
) -> Vec<(usize, Course)> {
    let mut followers = switches
        .iter()
        .map(|&index| Follower::new(&circuit.vswitches[index], start(index)))
        .collect::<Vec<_>>();
    let mut solution = vec![0.0; circuit.num_nodes()];
    for point in 0..points {
        fill(point, &mut solution);
        for follower in &mut followers {
            follower.observe(&solution);
        }
    }
    switches
        .iter()
        .zip(&followers)
        .map(|(&index, follower)| (index, follower.course()))
        .collect()
}

/// The control nodes of `switches`, by node id.
fn control_nodes(circuit: &CircuitData, switches: &[usize]) -> Vec<usize> {
    let mut nodes = switches
        .iter()
        .flat_map(|&index| {
            let switch = &circuit.vswitches[index];
            [switch.ctrl_pos, switch.ctrl_neg]
        })
        .filter(|&node| node > 0)
        .collect::<Vec<_>>();
    nodes.sort_unstable();
    nodes.dedup();
    nodes
}

/// What the one-period transient showed for the switches HB must look at.
pub(in crate::engine::hb) struct SwitchPeriod {
    /// Each such switch, by index into `circuit.vswitches`, with its course.
    pub(in crate::engine::hb) courses: Vec<(usize, Course)>,
    /// The transient, for the transient-assisted start to transform.
    pub(in crate::engine::hb) transient: Option<FirstToneTransient>,
}

impl SwitchPeriod {
    /// Switches whose law carries a state, with the state each held; `None`
    /// when one of them did not hold one.
    pub(in crate::engine::hb) fn held_stateful(
        &self,
        circuit: &CircuitData,
    ) -> Option<Vec<(usize, HeldState)>> {
        self.courses
            .iter()
            .filter(|(index, _)| carries_state(&circuit.vswitches[*index]))
            .map(|&(index, course)| match course {
                Course::Held(state) => Some((index, state)),
                Course::Toggled | Course::BetweenRails => None,
            })
            .collect()
    }
}

impl Engine {
    /// One first-tone period of transient from the operating point, under
    /// the step control Xyce's transient-assisted start uses: backward
    /// Euler, no step longer than a tenth of the period. With `tahb_points`,
    /// the collocation points of a TAHB start, it reruns at a tenth of the
    /// relative tolerance until the run accepts 1.2 steps per point or the
    /// tolerance falls below 1e-6, as Xyce's HB::runTol does.
    pub(in crate::engine::hb) fn hb_first_tone_transient(
        &self,
        netlist: &Netlist,
        config: &HbConfig,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        tahb_points: Option<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<FirstToneTransient, SimulationError> {
        let first_tone_frequency = config
            .tones
            .first()
            .map(|tone| tone.frequency)
            .unwrap_or(config.fundamental_freq);
        if !first_tone_frequency.is_finite() || first_tone_frequency <= 0.0 {
            return Err(super::HbError::InvalidConfig(
                "TAHB=1 first authored tone must be finite and positive".to_string(),
            )
            .into());
        }
        let transient_period = first_tone_frequency.recip();
        // Xyce's HB::runTol (N_ANP_HB.C:2221-2361) integrates one first-tone
        // period under the transient's own step control: no .TRAN maximum
        // step, so a tenth of the window (N_TIA_StepErrorControl.C:899-906),
        // and backward Euler (maxOrder = 1). It reruns at a tenth of the
        // TIMEINT RELTOL until the run accepts at least 1.2 steps per HB
        // sample or the tolerance has fallen below 1e-6 (acceptICTranRun,
        // :2374-2377).
        let max_step = 0.1 * transient_period;
        if !transient_period.is_finite() || !max_step.is_finite() || max_step <= 0.0 {
            return Err(super::HbError::InvalidConfig(
                "TAHB=1 first-tone transient period or timestep is not representable".to_string(),
            )
            .into());
        }
        let wanted_steps = tahb_points.map(|points| 1.2 * points as Value);
        // Keep this seed's integration policy through the nested transient run.
        let mut seed_engine = self.try_resolved_with_config(self.config_for_deck(netlist))?;
        seed_engine.config.transient_timeint_max_order = 1;
        let mut relative_tolerance = seed_engine.transient_lte_reltol();
        loop {
            seed_engine.config.transient_lte_reltol = Some(relative_tolerance);
            let run = seed_engine
                .run_tran_for_periodic_seed(netlist, transient_period, max_step, dc_seed, abort)
                .map_err(|error| match error {
                    SimulationError::Aborted => SimulationError::Aborted,
                    other if tahb_points.is_some() => SimulationError::Circuit(format!(
                        "TAHB=1 first-tone transient initial-state construction failed: {other}"
                    )),
                    other => other,
                })?;
            let accepted_steps = run.0.time.len().saturating_sub(1) as Value;
            match wanted_steps {
                Some(wanted) if accepted_steps < wanted && relative_tolerance >= 1.0e-6 => {
                    relative_tolerance /= 10.0;
                }
                _ => return Ok(run),
            }
        }
    }

    /// The course of every switch HB must look at (see [`changes_state`])
    /// over one first-tone period of transient from the operating point.
    ///
    /// The transient runs only when the circuit has such a switch, and, for
    /// a transient-assisted start (`tahb_points`), is the one that start
    /// transforms, so the look costs that start nothing. A transient that
    /// fails leaves the switches unfollowed (`None`), unless the start needs
    /// it, which then fails as it always has.
    pub(in crate::engine::hb) fn hb_switch_period(
        &self,
        netlist: &Netlist,
        circuit: &CircuitData,
        config: &HbConfig,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        tahb_points: Option<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<Option<SwitchPeriod>, SimulationError> {
        let switches = circuit
            .vswitches
            .iter()
            .enumerate()
            .filter(|(_, switch)| changes_state(switch))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if switches.is_empty() {
            return Ok(Some(SwitchPeriod {
                courses: Vec::new(),
                transient: None,
            }));
        }
        let run = match self.hb_first_tone_transient(netlist, config, dc_seed, tahb_points, abort) {
            Ok(run) => run,
            Err(error) if tahb_points.is_some() || matches!(error, SimulationError::Aborted) => {
                return Err(error);
            }
            Err(error) => {
                log::debug!(
                    "HB: the one-period transient that finds each switch's state failed: {error}"
                );
                return Ok(None);
            }
        };
        let transient = &run.0;
        let names = circuit.node_names_sorted();
        let mut columns = Vec::new();
        for node in control_nodes(circuit, &switches) {
            let column = names.get(node - 1).and_then(|name| {
                transient
                    .node_names
                    .iter()
                    .position(|candidate| candidate.eq_ignore_ascii_case(name))
            });
            match column.filter(|&column| {
                transient
                    .voltages
                    .get(column)
                    .is_some_and(|waveform| waveform.len() == transient.time.len())
            }) {
                Some(column) => columns.push((node, column)),
                None => {
                    log::debug!(
                        "HB: the one-period transient kept no waveform for switch control node {node}"
                    );
                    return Ok(None);
                }
            }
        }
        let courses = follow(
            circuit,
            &switches,
            |_| None,
            transient.time.len(),
            |point, solution| {
                for &(node, column) in &columns {
                    solution[node - 1] = transient.voltages[column][point];
                }
            },
        );
        Ok(Some(SwitchPeriod {
            courses,
            transient: Some(run),
        }))
    }

    /// The state each switch whose law carries a state runs in, by index
    /// into `circuit.vswitches`. Without a period that shows every such
    /// switch holding one state, they are refused as HB has always refused
    /// them.
    pub(in crate::engine::hb) fn hb_held_switches(
        netlist: &Netlist,
        circuit: &CircuitData,
        config: &HbConfig,
        period: Option<&SwitchPeriod>,
    ) -> Result<Vec<(usize, HeldState)>, SimulationError> {
        let stateful = circuit
            .vswitches
            .iter()
            .filter(|switch| carries_state(switch))
            .map(|switch| switch.name.clone())
            .collect::<Vec<_>>();
        if stateful.is_empty() {
            return Ok(Vec::new());
        }
        period
            .and_then(|period| period.held_stateful(circuit))
            .ok_or_else(|| {
                switching_refusal_error(
                    &stateful,
                    SwitchingReason::Unfollowed,
                    config,
                    authored_harmonics(netlist, config),
                    AnalysisKind::HarmonicBalance,
                )
            })
    }

    /// Refuse the circuit when the one-period transient showed a switch HB
    /// must look at changing state, naming every such switch.
    pub(in crate::engine::hb) fn hb_refuse_toggling_switches(
        netlist: &Netlist,
        circuit: &CircuitData,
        config: &HbConfig,
        period: Option<&SwitchPeriod>,
        kind: AnalysisKind,
    ) -> Result<(), SimulationError> {
        let Some(period) = period else {
            return Ok(());
        };
        let toggling = period
            .courses
            .iter()
            .filter(|(_, course)| !matches!(course, Course::Held(_)))
            .map(|&(index, _)| &circuit.vswitches[index])
            .collect::<Vec<_>>();
        if toggling.is_empty() {
            return Ok(());
        }
        let reason = if toggling.iter().any(|switch| is_ideal(switch)) {
            SwitchingReason::Sampled {
                sample_points: config
                    .checked_fft_size()
                    .map_err(|error| super::HbError::InvalidConfig(error.to_string()))?,
            }
        } else {
            SwitchingReason::Remembered
        };
        let names = toggling
            .iter()
            .map(|switch| switch.name.clone())
            .collect::<Vec<_>>();
        Err(switching_refusal_error(
            &names,
            reason,
            config,
            authored_harmonics(netlist, config),
            kind,
        ))
    }

    /// Refuse the solution `state` when it would move a held smooth or
    /// curve switch out of the state it was held in. The solver refuses a
    /// steady state that turns an ideal switch, held or not, on and off.
    pub(in crate::engine::hb) fn hb_refuse_unheld_switches(
        netlist: &Netlist,
        circuit: &CircuitData,
        state: &HbSolverState,
        config: &HbConfig,
        held: &[(usize, HeldState)],
    ) -> Result<(), SimulationError> {
        let unheld = Self::hb_unheld_switches(circuit, state, config, held)?;
        if unheld.is_empty() {
            return Ok(());
        }
        let names = unheld
            .iter()
            .map(|&index| circuit.vswitches[index].name.clone())
            .collect::<Vec<_>>();
        Err(switching_refusal_error(
            &names,
            SwitchingReason::Remembered,
            config,
            authored_harmonics(netlist, config),
            AnalysisKind::HarmonicBalance,
        ))
    }

    /// The held smooth and curve switches the solution `state` does not
    /// hold in one state: the law each was given was fixed by the state it
    /// was held in, so its own law, replayed over the samples twice round
    /// the period from that state, must keep it there.
    fn hb_unheld_switches(
        circuit: &CircuitData,
        state: &HbSolverState,
        config: &HbConfig,
        held: &[(usize, HeldState)],
    ) -> Result<Vec<usize>, SimulationError> {
        let replayed = held
            .iter()
            .filter(|(index, _)| !is_ideal(&circuit.vswitches[*index]))
            .copied()
            .collect::<Vec<_>>();
        if replayed.is_empty() {
            return Ok(Vec::new());
        }
        let switches = replayed.iter().map(|&(index, _)| index).collect::<Vec<_>>();
        let points = config
            .checked_fft_size()
            .map_err(|error| super::HbError::InvalidConfig(error.to_string()))?;
        let mut fft =
            HbFft::try_with_size(config.num_harmonics, points).map_err(super::hb_grid_failure)?;
        let samples = control_nodes(circuit, &switches)
            .into_iter()
            .filter(|&node| node <= state.x.len())
            .map(|node| (node, fft.to_time_domain(&state.x[node - 1])))
            .collect::<Vec<_>>();
        let start = |index: usize| {
            replayed
                .iter()
                .find(|(candidate, _)| *candidate == index)
                .map(|&(_, state)| state)
        };
        let mut unheld = follow(circuit, &switches, start, 2 * points, |point, solution| {
            for (node, waveform) in &samples {
                solution[node - 1] = waveform[point % points];
            }
        })
        .into_iter()
        .filter(|(_, course)| !matches!(course, Course::Held(_)))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
        unheld.sort_unstable();
        Ok(unheld)
    }
}

/// Whether a switch is ideal: exactly `RON` or `ROFF` by state, so HB can
/// change its state only at a sample.
fn is_ideal(switch: &VoltageSwitch) -> bool {
    switch.smooth == 0.0
        && !switch.uses_xyce_curve_semantics()
        && !switch.resolved_branch().continuous_control()
}

/// The first authored tone of `config`.
fn first_tone(config: &HbConfig) -> crate::Value {
    config
        .tones
        .first()
        .map_or(config.fundamental_freq, |tone| tone.frequency)
}

/// The `HARMS=` the deck's `.HB` card at the first tone of `config` wrote,
/// for the shooting card a refusal names.
pub(in crate::engine::hb) fn authored_harmonics(
    netlist: &Netlist,
    config: &HbConfig,
) -> Option<usize> {
    let tone = first_tone(config);
    netlist.analyses.iter().find_map(|analysis| match analysis {
        crate::netlist::AnalysisCommand::Hb(card)
            if card.frequencies.first() == Some(&tone) && card.frequencies.len() == 1 =>
        {
            card.harmonics.first().copied()
        }
        _ => None,
    })
}

/// The refusal of `switches`, by name, for `reason`, in `kind`, with the
/// line to write instead as its suggestion.
pub(in crate::engine) fn switching_refusal_error(
    switches: &[String],
    reason: SwitchingReason,
    config: &HbConfig,
    harmonics: Option<usize>,
    kind: AnalysisKind,
) -> SimulationError {
    let (sentence, card) = switching_refusal(
        switches,
        reason,
        first_tone(config),
        config.tones.len().max(1),
        harmonics,
    );
    UnsupportedCapabilityError::new(HB_SWITCHING, sentence)
        .with_suggestion(card)
        .for_analysis_kind(kind)
        .into()
}

/// The capability a switch that changes state within the period lacks
/// under harmonic balance.
pub(in crate::engine) const HB_SWITCHING: &str = "analysis.hb.switching";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimulationConfig;

    fn run_hb(
        deck: &str,
        config: HbConfig,
    ) -> Result<crate::engine::HbAnalysisResult, SimulationError> {
        let netlist = Netlist::parse(deck).expect("the fixture deck parses");
        Engine::new(SimulationConfig::default()).run_hb(&netlist, config)
    }

    /// The 12-11 converter test's buck with its ramp held at 0 V, so the
    /// switch is on all period and only the input ripple drives it.
    fn static_buck(vh: &str) -> String {
        format!(
            "static buck\nVin in 0 SIN(12 1 100k)\nVramp ramp 0 0\nVc vc 0 0.45\n\
             S1 in sw vc ramp swm\nD1 0 sw dfw\nL1 sw x 22u\nRL x out 20m\nC1 out y 22u\n\
             RC y 0 20m\nRload out 0 2.0\nRsn sw z 100\nCsn z 0 1n\n\
             .model swm SW(Ron=20m Roff=1Meg Vt=0 Vh={vh})\n\
             .model dfw D(Is=1e-6 N=1.05 Rs=10m)\n.end\n"
        )
    }

    /// A switch with hysteresis that the period shows on throughout runs
    /// in that state, and gives the answer the same switch without
    /// hysteresis gives, sample for sample.
    #[test]
    fn a_hysteretic_switch_on_all_period_runs_as_the_switch_without_hysteresis() {
        let config = HbConfig::new(100.0e3).with_harmonics(8);
        let held = run_hb(&static_buck("1m"), config.clone()).expect("the held switch runs");
        let plain = run_hb(&static_buck("0"), config).expect("the plain switch runs");
        assert_eq!(held.result.node_names, plain.result.node_names);
        for (held, plain) in held
            .result
            .spectral_voltages
            .iter()
            .zip(&plain.result.spectral_voltages)
        {
            assert_eq!(
                held.coefficients, plain.coefficients,
                "v({})",
                held.node_name
            );
        }
        // Twelve volts across 20 mOhm, 20 mOhm and 2 Ohm.
        let out = dc(&held, "out");
        assert!((out - 12.0 * 2.0 / 2.04).abs() < 1.0e-3, "v(out) = {out}");
    }

    fn dc(result: &crate::engine::HbAnalysisResult, node: &str) -> Value {
        result
            .result
            .spectral_voltages
            .iter()
            .find(|spectrum| spectrum.node_name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("the result has v({node})"))
            .dc()
    }

    /// A peak detector charging its capacitor C over many periods: the
    /// switch watching it is off through the first period and the control
    /// sits above its turn-on threshold all of the steady-state period.
    fn peak_detector(model: &str) -> String {
        format!(
            "peak detector\nVs s 0 SIN(0 1 1meg)\nRs s a 10k\nD1 a c dmod\nC1 c 0 1n\n\
             Rl c 0 1meg\nV1 one 0 1\nRx one x 1k\nS1 x 0 c 0 smod\n\
             .model dmod D(Is=1e-9)\n.model smod SW({model})\n.end\n"
        )
    }

    /// An ideal switch held off whose control sits above its turn-on
    /// threshold at every sample is on all period: a state it keeps.
    #[test]
    fn an_ideal_switch_held_off_and_on_at_every_sample_is_a_switch_on_all_period() {
        let result = run_hb(
            &peak_detector("Vt=0.5 Vh=0.1 Ron=1 Roff=1Meg"),
            HbConfig::new(1.0e6).with_harmonics(16),
        )
        .expect("a switch on all period runs");
        let (c, x) = (dc(&result, "c"), dc(&result, "x"));
        assert!(c > 0.6, "the detector settles above turn-on: v(c) = {c}");
        assert!(x < 1.0e-2, "the switch is on: v(x) = {x}");
    }

    /// A switch the first period leaves off, whose threshold the steady
    /// state's control ripples across, is refused by name once the solve
    /// shows it: its switching instants would sit on the sample grid.
    #[test]
    fn a_steady_state_that_turns_an_ideal_switch_on_and_off_is_refused() {
        let config = HbConfig::new(1.0e6).with_harmonics(16);
        let off = run_hb(&peak_detector("Vt=10 Ron=1 Roff=1Meg"), config.clone())
            .expect("a switch off all period runs");
        // The switch loads nothing the detector drives, so a threshold at
        // the control's mean is crossed by its ripple and changes nothing
        // else.
        let mean = dc(&off, "c");
        let error = run_hb(
            &peak_detector(&format!("Vt={mean:.15e} Ron=1 Roff=1Meg")),
            config,
        )
        .expect_err("the steady state toggles the switch");
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("a switching refusal: {error}");
        };
        assert_eq!(refusal.capability, HB_SWITCHING);
        assert!(
            refusal
                .detail
                .to_ascii_lowercase()
                .contains("switch s1 turns on and off within each period"),
            "{error}"
        );
        assert_eq!(refusal.suggestion.as_deref(), Some(".PSS FUND=1Meg"));
    }

    /// A smooth switch with hysteresis held off takes the transition its
    /// off state centres; a steady state whose control turns it on is a
    /// state that law was never solved for, and is refused.
    #[test]
    fn a_held_smooth_switch_the_steady_state_turns_on_is_refused() {
        let error = run_hb(
            &peak_detector("Vt=0.5 Vh=0.1 Ron=1 Roff=1Meg SMOOTH=10m"),
            HbConfig::new(1.0e6).with_harmonics(16),
        )
        .expect_err("the held law does not hold");
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("a switching refusal: {error}");
        };
        assert_eq!(refusal.capability, HB_SWITCHING);
        assert!(
            refusal
                .detail
                .to_ascii_lowercase()
                .contains("switch s1 changes state"),
            "{error}"
        );
        assert_eq!(refusal.suggestion.as_deref(), Some(".PSS FUND=1Meg"));
    }

    fn switch(params: &[(&str, Value)]) -> VoltageSwitch {
        let params = params
            .iter()
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect();
        VoltageSwitch::new("S1".into(), 1, 2, 3, 0).with_params(&params)
    }

    /// Courses of one switch through control voltages on node 3.
    fn course_of(switch: &VoltageSwitch, start: Option<HeldState>, controls: &[Value]) -> Course {
        let mut follower = Follower::new(switch, start);
        for &control in controls {
            follower.observe(&[0.0, 0.0, control]);
        }
        follower.course()
    }

    #[test]
    fn a_hysteretic_switch_holds_its_state_inside_its_band_and_toggles_across_it() {
        let hysteretic = switch(&[("VT", 0.0), ("VH", 0.1), ("RON", 1.0), ("ROFF", 1.0e6)]);
        assert_eq!(
            course_of(&hysteretic, None, &[0.45, 0.2, -0.05, 0.3]),
            Course::Held(HeldState::On)
        );
        assert_eq!(
            course_of(&hysteretic, None, &[0.45, -0.2, 0.45]),
            Course::Toggled
        );
        // Held off from the start, a control inside the band keeps it off.
        assert_eq!(
            course_of(&hysteretic, Some(HeldState::Off), &[0.05, -0.05, 0.09]),
            Course::Held(HeldState::Off)
        );
        assert_eq!(
            course_of(&hysteretic, Some(HeldState::Off), &[0.05, 0.11]),
            Course::Toggled
        );
    }

    #[test]
    fn an_ideal_switch_toggles_when_its_control_crosses_the_threshold() {
        let ideal = switch(&[("VT", 0.0), ("RON", 1.0), ("ROFF", 1.0e6)]);
        assert!(changes_state(&ideal) && !carries_state(&ideal));
        assert_eq!(
            course_of(&ideal, None, &[0.45, 0.2, 0.01]),
            Course::Held(HeldState::On)
        );
        assert_eq!(course_of(&ideal, None, &[0.45, -0.01]), Course::Toggled);
        let smooth = switch(&[("VT", 0.0), ("RON", 1.0), ("ROFF", 1.0e6), ("SMOOTH", 0.01)]);
        assert!(!changes_state(&smooth));
    }

    /// The held law reproduces the hysteretic law's state for every control
    /// that does not change it.
    #[test]
    fn the_held_law_switches_where_the_held_state_would_change() {
        for vh in [0.1, -0.1] {
            let hysteretic = switch(&[("VT", 0.2), ("VH", vh), ("RON", 1.0), ("ROFF", 1.0e6)]);
            for (state, control_keeps, control_changes) in
                [(HeldState::On, 0.31, 0.09), (HeldState::Off, 0.09, 0.31)]
            {
                let (threshold, smooth) = held_law(&hysteretic, state);
                assert_eq!(smooth, 0.0);
                let on = |control: Value| control >= threshold;
                assert_eq!(
                    on(control_keeps),
                    state == HeldState::On,
                    "VH={vh} {state:?}"
                );
                assert_eq!(
                    on(control_changes),
                    state != HeldState::On,
                    "VH={vh} {state:?}"
                );
                assert_eq!(
                    course_of(&hysteretic, Some(state), &[control_keeps]),
                    Course::Held(state)
                );
                assert_eq!(
                    course_of(&hysteretic, Some(state), &[control_changes]),
                    Course::Toggled
                );
            }
        }
    }
}
