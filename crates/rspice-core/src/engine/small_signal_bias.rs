//! The one bias preparation every small-signal analysis linearizes around.
//!
//! AC, S-parameters, the transfer function, AC sensitivity, noise, SP noise,
//! STB, distortion and the adjoint DC sensitivity all need the same thing
//! before their first frequency: a circuit whose every participant holds one
//! accepted operating point. For an analog circuit that is the converged DC
//! solution and the device caches aligned with it. For a circuit with a mixed
//! Verilog-AMS module it is more — the coupled time-zero fixed point has to be
//! *committed* as the held equilibrium (design S1), because every operating-point
//! trial is speculative and rolls back: without the commit the discrete half
//! would be linearized at the state its initial blocks left rather than at the
//! state the bias settled.
//!
//! Each analysis used to carry its own copy of this sequence, and the copies
//! had drifted: some delivered the Verilog-A initialization tasks and some did
//! not, some refused coupled lines and some did not. This is the one copy, and
//! the differences that are analysis semantics rather than drift are keyed by
//! the analysis it is asked for.

use super::held_findings::HeldFindings;
use super::{CapabilityAnalysis, Engine, SimulationError, UnsupportedCapabilityError};
use crate::abort_signal::{AbortSignal, ModelRunSignal};
use crate::circuit::ConductanceReader;
use crate::solver::StaticMatrix;
use crate::{CircuitData, Netlist, Value};

#[cfg(test)]
thread_local! {
    /// Leaves every conductance unprepared on this thread, as an analysis
    /// that forgot to prepare them would.
    pub(in crate::engine) static SKIP_CONDUCTANCES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Where the bias a small-signal analysis linearizes around comes from.
///
/// The operating point is the only source an analysis's own call selects. An
/// engine that holds an accepted transient state (design S10, a card's
/// `ACTIMES=` or `CHECKPOINT=`) overrides it: every analysis on that engine
/// adopts the state, skipping the solve and the commit because the state is
/// already accepted (`small_signal_state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine) enum BiasSource {
    /// The coupled time-zero operating point, committed as the held
    /// equilibrium (design S1).
    OperatingPoint,
    /// A fresh operating point with an explicit Verilog-A PZ method.
    #[cfg(feature = "veriloga")]
    PzStudy(&'static str),
}

impl BiasSource {
    pub(in crate::engine) fn check_capability(
        self,
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        if let Self::PzStudy(operator) = self
            && analysis == CapabilityAnalysis::Pz
        {
            return Engine::ensure_pz_study_capability(circuit, operator);
        }
        Engine::ensure_analysis_capability(circuit, analysis)
    }
}

/// A circuit prepared for linearization, with its matrix structure and the
/// bias every participant holds.
pub(in crate::engine) struct SmallSignalBias {
    pub circuit: CircuitData,
    pub matrix: StaticMatrix,
    pub bias: Vec<Value>,
}

impl SmallSignalBias {
    /// Add private AC currents only after accepting the bias, including
    /// any captured transient state. Reuse one pattern across the sweep.
    pub(in crate::engine) fn with_ac_capacitor_currents(
        mut self,
        engine: &Engine,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        let circuit = &mut self.circuit;
        let links = circuit.ac_capacitor_links(frequencies, abort)?;
        if !links.is_empty() {
            let extra = links
                .iter()
                .filter(|&&(i, _)| circuit.capacitors.ic_branch_indices[i].is_none())
                .count();
            engine.ensure_matrix_unknowns(circuit.matrix_size().saturating_add(extra))?;
            circuit.allocate_ac_capacitor_rows(&links);
            self.matrix = engine.build_matrix(circuit)?;
            circuit.link_indices(&self.matrix);
            self.bias.resize(circuit.matrix_size(), 0.);
        }
        Ok(self)
    }
}

/// The native charge-model checks a small-signal analysis runs, by the name
/// its refusals carry. The adjoint DC sensitivity (physical analysis 0)
/// linearizes static equations only and runs none.
fn dynamic_charge_label(analysis: CapabilityAnalysis, physical: u8) -> Option<&'static str> {
    use CapabilityAnalysis as A;
    match (analysis, physical) {
        (_, 0) => None,
        (A::Sp, 3) => Some("SP noise"),
        (A::Ac | A::Sp | A::Tf | A::Sens, _) => Some("AC"),
        (A::Noise, _) => Some("Noise"),
        (A::Stb, _) => Some("STB"),
        (A::Disto, _) => Some("Distortion"),
        (A::Pz, _) => Some("Pole-zero"),
        _ => None,
    }
}

/// Whether `smallsig()` reads 1 while `analysis` solves its bias and
/// linearizes: in the frequency-domain small-signal analyses, their operating
/// points included, and not in the DC linearizations. LTspice 26.1.1 reads 0
/// in `.tf`, and a held output already sits at its DC value in a DC
/// linearization, so the transfer function and DC sensitivity hold nothing.
/// `physical` 0 marks the adjoint DC sensitivity.
pub(in crate::engine) fn reads_small_signal(analysis: CapabilityAnalysis, physical: u8) -> bool {
    use CapabilityAnalysis as A;
    match analysis {
        A::Ac | A::Noise | A::Sp | A::Stb | A::Pz | A::Disto => true,
        A::Sens => physical != 0,
        _ => false,
    }
}

/// The coupled-line refusal of the analyses that have one: a CPL line has no
/// small-signal load, so the AC family and distortion refuse it instead of
/// returning silently dead ports.
fn coupled_line_token(analysis: CapabilityAnalysis, physical: u8) -> Option<&'static str> {
    use CapabilityAnalysis as A;
    match (analysis, physical) {
        (A::Ac | A::Sp | A::Tf | A::Sens, 1) => {
            Some("analysis.ac.device.coupled_transmission_line")
        }
        (A::Disto, _) => Some("analysis.disto.device.coupled_transmission_line"),
        _ => None,
    }
}

impl Engine {
    /// Prepare the bias `analysis` linearizes around.
    ///
    /// `physical` is the Verilog-A analysis identity the models see while the
    /// bias is solved: 1 for the AC family, 3 for noise, 0 for a static
    /// linearization. `circuit` is the caller's elaborated circuit when it had
    /// to resolve ports or probes first; otherwise one is built.
    ///
    /// The sequence: the capability gate; the Verilog-A analysis begin and its
    /// initialization tasks; the start of digital execution; the device
    /// checks; the operating point; the held-equilibrium commit and its
    /// threshold findings; the accepted operating point of every analog model;
    /// and the device caches aligned with the bias.
    pub(in crate::engine) fn prepare_small_signal_bias(
        &self,
        netlist: &Netlist,
        circuit: Option<CircuitData>,
        analysis: CapabilityAnalysis,
        physical: u8,
        source: BiasSource,
        abort: &dyn AbortSignal,
    ) -> Result<SmallSignalBias, SimulationError> {
        let small_signal = reads_small_signal(analysis, physical);
        self.prepare_small_signal_bias_reading(
            netlist,
            circuit,
            analysis,
            physical,
            source,
            small_signal,
            abort,
        )
    }

    /// [`Self::prepare_small_signal_bias`] with `smallsig()` reading 1 when
    /// `small_signal` is set, for a caller whose analysis alone does not say
    /// whether it linearizes in the frequency domain.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine) fn prepare_small_signal_bias_reading(
        &self,
        netlist: &Netlist,
        circuit: Option<CircuitData>,
        analysis: CapabilityAnalysis,
        physical: u8,
        source: BiasSource,
        small_signal: bool,
        abort: &dyn AbortSignal,
    ) -> Result<SmallSignalBias, SimulationError> {
        if let Some(state) = self.small_signal_state.clone() {
            if source != BiasSource::OperatingPoint {
                return Err(SimulationError::Circuit(
                    "sampled and Padé pole-zero studies require a fresh operating point; transient-state reuse is unsupported".into()
                ));
            }
            return self.prepare_small_signal_bias_at_state(
                netlist,
                circuit,
                analysis,
                physical,
                small_signal,
                &state,
                abort,
            );
        }
        let run_scope = ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        let mut circuit = match circuit {
            Some(circuit) => circuit,
            None => self.build_circuit_with_abort(netlist, abort)?,
        };
        source.check_capability(&circuit, analysis)?;
        self.prepare_small_signal_expressions(&mut circuit, small_signal)?;
        circuit
            .begin_veriloga_equilibrium_analysis(physical)
            .map_err(SimulationError::Circuit)?;
        Self::deliver_initial_analog_tasks(&mut circuit, abort)?;
        #[cfg(feature = "veriloga")]
        circuit.start_mixed_digital_execution()?;
        Self::ensure_small_signal_devices(&circuit, analysis, physical)?;
        circuit
            .prepare_veriloga_equilibrium_analysis_point(physical, true, false)
            .map_err(SimulationError::Circuit)?;
        self.ensure_matrix_unknowns(circuit.small_signal_matrix_size())?;
        circuit.allocate_ac_wave_branches();
        let mut matrix = if circuit.matrix_size() == 0 {
            Self::model_observation_matrix()?
        } else {
            self.build_matrix(&circuit)?
        };
        circuit.link_indices(&matrix);

        let has_nonlinear = circuit.has_nonlinear_devices();
        let zero_bias_explicit_lines = physical == 1
            && matches!(
                analysis,
                CapabilityAnalysis::Ac
                    | CapabilityAnalysis::Sp
                    | CapabilityAnalysis::Tf
                    | CapabilityAnalysis::Sens
            )
            && circuit.can_use_zero_bias_for_explicit_xspice_ac();
        let bias = if circuit.matrix_size() == 0 {
            Vec::new()
        } else if zero_bias_explicit_lines {
            log::debug!("using zero-bias small-signal state for explicit transmission-line AC");
            vec![0.0; circuit.matrix_size()]
        } else {
            let bias =
                self.solve_dc_operating_point_with_abort(netlist, &mut circuit, &mut matrix, abort);
            // The bias of every small-signal analysis is the coupled t = 0
            // fixed point, and an astable mixed loop has none.
            #[cfg(feature = "veriloga")]
            let bias = bias.map_err(|error| {
                circuit.refuse_coupled_loop_without_fixed_point(error, analysis.kind(), &matrix)
            });
            bias?
        };
        if has_nonlinear && !bias.is_empty() {
            self.try_observe_dc_operating_point(&mut circuit, &mut matrix, &bias)?;
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if let Some(message) = circuit.take_xspice_evaluation_error() {
            return Err(SimulationError::Circuit(format!(
                "Code-model evaluation failed: {message}"
            )));
        }
        self.hold_equilibrium(&mut circuit, &bias)?
            .report(&circuit, analysis, None);
        self.accept_frequency_operating_point(
            netlist,
            &mut circuit,
            &mut matrix,
            &bias,
            physical,
            abort,
        )?;
        circuit
            .finish_veriloga_equilibrium_operating_point(physical)
            .map_err(SimulationError::Circuit)?;
        circuit.refresh_jiles_atherton_inductances(&bias);
        // Only a DC bias is held. A transient-state linearization brings
        // its own junction voltages.
        circuit.hold_dc_terminal_drives(&bias, |_, value| value);
        Self::prepare_small_signal_state(&mut circuit, &bias)?;
        Ok(SmallSignalBias {
            circuit,
            matrix,
            bias,
        })
    }

    /// A frozen transient state keeps its bias, but its expressions read
    /// `smallsig()` for the analysis taking the derivative.
    pub(in crate::engine) fn prepare_small_signal_expressions(
        &self,
        circuit: &mut CircuitData,
        small_signal: bool,
    ) -> Result<(), SimulationError> {
        if small_signal {
            circuit.behavioral_sources.enter_small_signal_analysis();
            for resistor in circuit.behavioral_resistors.values_mut() {
                resistor.enter_small_signal_analysis();
            }
            for capacitor in circuit.capacitors.value_expressions.iter_mut().flatten() {
                capacitor.program.enter_small_signal_analysis();
            }
        }
        self.prepare_conductances(circuit, ConductanceReader::SmallSignal)
    }

    /// Compile the conductances that `reader` reads of `circuit`'s resistors
    /// whose value is an expression, where this build compiles expressions.
    /// An analysis calls this before its first read, and one that does not
    /// is refused at that read.
    pub(in crate::engine) fn prepare_conductances(
        &self,
        circuit: &mut CircuitData,
        reader: ConductanceReader,
    ) -> Result<(), SimulationError> {
        #[cfg(test)]
        if SKIP_CONDUCTANCES.with(std::cell::Cell::get) {
            return Ok(());
        }
        #[cfg(behavioral_kernels)]
        self.install_conductance_kernels(
            circuit
                .behavioral_resistors
                .values_mut()
                .filter_map(|resistor| resistor.unprepared_for(reader)),
        )?;
        for resistor in circuit.behavioral_resistors.values_mut() {
            resistor.mark_prepared_for(reader);
        }
        Ok(())
    }

    /// The device refusals `analysis` raises before it linearizes: coupled
    /// lines where the analysis has no small-signal load for them, and the
    /// native charge models it cannot linearize.
    pub(in crate::engine) fn ensure_small_signal_devices(
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
        physical: u8,
    ) -> Result<(), SimulationError> {
        if let Some(token) = coupled_line_token(analysis, physical)
            && !circuit.coupled_tlines.is_empty()
        {
            return Err(UnsupportedCapabilityError::new(
                token,
                format!(
                    "{} does not support coupled multiconductor (CPL) transmission lines",
                    if analysis == CapabilityAnalysis::Disto {
                        "Distortion analysis"
                    } else {
                        analysis.label()
                    }
                ),
            )
            .for_analysis_kind(analysis.kind())
            .into());
        }
        match dynamic_charge_label(analysis, physical) {
            Some("AC") => Self::ensure_supported_ac_dynamic_charges(circuit),
            Some(label) => Self::ensure_supported_dynamic_charges(circuit, label),
            None => Ok(()),
        }
    }

    /// Commit the converged operating point as the held equilibrium and return
    /// what it says about the converters (S1, S5(c)). The caller decides how
    /// to report it: once per analysis, or over a sweep.
    ///
    /// An XSPICE event model is not committed here: SPICE evaluates every DC
    /// point at time zero, where a sequential code model drives its initial
    /// state (`d_dff` drives `ic` unless set or reset), so it has no state
    /// to carry from one point to the next.
    pub(in crate::engine) fn hold_equilibrium(
        &self,
        circuit: &mut CircuitData,
        bias: &[Value],
    ) -> Result<HeldFindings, SimulationError> {
        #[cfg(feature = "veriloga")]
        // A portless task can read a digital initializer even when there
        // are no Newton unknowns. Settle its host before accepting the bias.
        if circuit.has_mixed_signal_hosts()
            && (circuit.matrix_size() > 0 || circuit.has_point_analog_tasks())
        {
            circuit.accept_mixed_equilibrium(bias)?;
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = bias;
        Ok(self.held_findings(circuit))
    }

    /// The converter inputs the held equilibrium holds at a decision
    /// boundary, under this engine's Newton tolerances, and the nets its
    /// converters drive at their level for x.
    pub(in crate::engine) fn held_findings(&self, circuit: &CircuitData) -> HeldFindings {
        #[cfg(feature = "veriloga")]
        {
            if !circuit.has_mixed_signal_hosts() && !circuit.has_xspice_devices() {
                return HeldFindings::default();
            }
            HeldFindings {
                thresholds: circuit
                    .mixed_threshold_findings(self.voltage_reltol(), self.voltage_abstol()),
                unknown: circuit.unknown_sites(),
            }
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = circuit;
            HeldFindings::default()
        }
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod tests {
    use super::{BiasSource, CapabilityAnalysis};
    use crate::circuit::{ConverterLabel, ThresholdFinding};
    use crate::engine::Engine;

    struct SourceFile(std::path::PathBuf);

    impl SourceFile {
        fn new(name: &str, source: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("rspice_bias_{name}_{}.v", std::process::id()));
            std::fs::write(&path, source).expect("write module");
            Self(path)
        }
    }

    impl Drop for SourceFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn findings(deck: &str) -> Vec<ThresholdFinding> {
        held(deck).0
    }

    /// The findings at the held equilibrium, and the code models it holds.
    fn held(deck: &str) -> (Vec<ThresholdFinding>, Vec<String>) {
        let netlist = crate::Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let bias = engine
            .prepare_small_signal_bias(
                &netlist,
                None,
                CapabilityAnalysis::Ac,
                1,
                BiasSource::OperatingPoint,
                &crate::abort_signal::NoAbort,
            )
            .expect("the held equilibrium is prepared");
        let models = bias
            .circuit
            .xspice_instances
            .iter()
            .map(|instance| instance.model_name().to_owned())
            .collect();
        (engine.held_findings(&bias.circuit).thresholds, models)
    }

    fn sampler_deck(module: &SourceFile, level: f64) -> String {
        format!(
            "* converter input at {level} V\n\
             .param vcc=1.8\n\
             vd din 0 {level}\n\
             vac a 0 dc 0 ac 1\n\
             ra a 0 1k\n\
             x1 din q sampler\n\
             rq q 0 1k\n\
             .hdl \"{}\"\n\
             .end\n",
            module.0.display().to_string().replace('\\', "/")
        )
    }

    /// S5(c): an A/D input exactly at its vcc/2 threshold is reported once,
    /// naming the converter and the module port it feeds; 10 mV away it is
    /// not.
    #[test]
    fn a_converter_input_on_its_threshold_is_reported_and_one_off_it_is_not() {
        let module = SourceFile::new(
            "sampler",
            "`timescale 1ns/1ps\n\
             module sampler(din, q);\n\
               input din; output q; reg q;\n\
               initial q = 1'b0;\n\
               always @(din) q = din;\n\
             endmodule\n",
        );
        let on = findings(&sampler_deck(&module, 0.9));
        assert_eq!(on.len(), 1, "{on:?}");
        let finding = &on[0];
        assert!(finding.net.eq_ignore_ascii_case("din"), "{finding}");
        assert!(
            matches!(&finding.converter, ConverterLabel::Inserted { port, .. }
                if port.eq_ignore_ascii_case("x1.din")),
            "{finding}"
        );
        assert!(
            matches!(
                finding.kind,
                crate::circuit::ThresholdFindingKind::OnThreshold { threshold, .. }
                    if (threshold - 0.9).abs() < 1.0e-12
            ),
            "{finding}"
        );
        assert!(findings(&sampler_deck(&module, 0.91)).is_empty());
    }

    /// A converter that tracks its supply is reported in volts, as a static
    /// one is: its threshold is half of V(vdd) at the solved point, and its
    /// input is on it within the same `reltol·max(|v|, |θ|) + vntol`.
    ///
    /// `din` divides the inferred 1.8 V rail through `r1` and `r2`, so the
    /// auto A/D is the supply-tracking twin and its threshold is 0.9 V. With
    /// `.param vcc=1.8` it is the stock bridge at a static 0.9 V. Equal
    /// resistors put `din` on the threshold; 1000.889 Ω puts it 0.4 mV above,
    /// inside reltol's 0.9 mV; 1020 Ω puts it 8.9 mV above, outside.
    #[test]
    fn a_tracking_converter_on_its_threshold_is_reported_in_volts() {
        let deck = |r2: &str, declared: &str| {
            format!(
                "* tracking converter input near its threshold\n\
                 {declared}\
                 vdd vdd 0 dc 1.8\n\
                 r1 vdd din 1k\n\
                 r2 din 0 {r2}\n\
                 abuf [din] [dout] buf\n\
                 .model buf d_buffer\n\
                 .end\n"
            )
        };
        for (declared, converter) in [
            ("", "__rspice_tracking_adc"),
            (".param vcc=1.8\n", "adc_bridge"),
        ] {
            for (r2, reported) in [("1k", true), ("1000.889", true), ("1020", false)] {
                let (found, models) = held(&deck(r2, declared));
                assert!(
                    models.iter().any(|model| model == converter),
                    "{declared:?} converts through {converter}: {models:?}"
                );
                if !reported {
                    assert!(found.is_empty(), "r2 = {r2} {declared:?}: {found:?}");
                    continue;
                }
                assert_eq!(found.len(), 1, "r2 = {r2} {declared:?}: {found:?}");
                let finding = &found[0];
                assert!(finding.net.eq_ignore_ascii_case("din"), "{finding}");
                let r2: f64 = if r2 == "1k" {
                    1000.0
                } else {
                    r2.parse().unwrap()
                };
                let din = 1.8 * r2 / (1000.0 + r2);
                assert!((finding.voltage - din).abs() < 1.0e-12, "{finding}");
                assert!(
                    matches!(
                        finding.kind,
                        crate::circuit::ThresholdFindingKind::OnThreshold { threshold, .. }
                            if (threshold - 0.9).abs() < 1.0e-12
                    ),
                    "{declared:?}: {finding}"
                );
            }
        }
    }

    /// S5(c), the band: an XSPICE converter with an unknown band and no
    /// earlier decision publishes X, and the finding says so.
    #[test]
    fn a_converter_inside_its_unknown_band_is_reported() {
        let band = findings(
            "* converter input inside its unknown band\n\
             vd din 0 0.5\n\
             aadc [din] [dd] adc\n\
             .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
             adac [dd] [q] dac\n\
             .model dac dac_bridge (out_low=0 out_high=1)\n\
             rq q 0 1k\n\
             .end\n",
        );
        assert_eq!(band.len(), 1, "{band:?}");
        assert!(
            matches!(
                band[0].kind,
                crate::circuit::ThresholdFindingKind::UndefinedBand { low, high }
                    if low == 0.4 && high == 0.6
            ),
            "{}",
            band[0]
        );
        assert!(
            matches!(&band[0].converter, ConverterLabel::Placed { name, port: None }
                if name.eq_ignore_ascii_case("aadc")),
            "{}",
            band[0]
        );
    }
}
