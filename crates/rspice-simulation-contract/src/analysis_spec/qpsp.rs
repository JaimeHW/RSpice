//! QPSP authoring and native-card interchange.
use super::types::AnalysisSpec;
use crate::config::FrequencySweep;
use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod;
use rspice_core::engine::{QpspLattices, QpspRequest};
use rspice_core::netlist::{FreqVariation, PeriodicSweep, QpacSweep, QpspCard, QpspCardLattices};

pub use crate::quasi_periodic_controls::QpspControls;

impl AnalysisSpec {
    /// The `.QPSP` card this specification writes, refused as the engine
    /// would refuse it.
    pub fn qpsp_card(&self) -> Result<QpspCard, String> {
        let Self::Qpsp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ports,
            lattices,
            controls,
        } = self
        else {
            return Err("QPSP configuration requested for another analysis".into());
        };
        let noise = controls.noise_reference.as_ref();
        let card = QpspCard {
            sweep: match &controls.explicit_offsets {
                Some(values) => QpacSweep::Explicit(values.clone()),
                None => QpacSweep::Generated(PeriodicSweep {
                    start_freq: *start_freq,
                    stop_freq: *stop_freq,
                    points: *points_per_unit,
                    variation: match sweep {
                        FrequencySweep::Linear => FreqVariation::Lin,
                        FrequencySweep::Decade => FreqVariation::Dec,
                        FrequencySweep::Octave => FreqVariation::Oct,
                    },
                }),
            },
            ports: ports.clone(),
            lattices: match lattices {
                QpspLattices::Zero => QpspCardLattices::Zero,
                QpspLattices::Listed(tuples) => QpspCardLattices::Listed(tuples.clone()),
                QpspLattices::All => QpspCardLattices::All,
            },
            mixed_mode: controls.mixed_mode.then_some(true),
            donoise: controls.noise_correlations.then_some(true),
            noise_input_port: noise.map(|reference| reference.input_port),
            noise_output_port: noise.map(|reference| reference.output_port),
            noise_input_lattice: noise.and_then(|reference| reference.input_lattice.clone()),
            noise_output_lattice: noise.and_then(|reference| reference.output_lattice.clone()),
            image_lattice: noise.and_then(|reference| reference.image_lattice.clone()),
            reference_temperature: noise.map(|reference| reference.reference_temperature_kelvin),
            unused_temperature: noise
                .filter(|reference| !reference.terminations_at_ports)
                .map(|reference| reference.termination_temperature_kelvin),
            unused_at_ports: noise
                .filter(|reference| reference.terminations_at_ports)
                .map(|_| true),
            linear_solver: Some(
                match controls.solver.linear.method {
                    QuasiPeriodicLinearMethod::Auto => "AUTO",
                    QuasiPeriodicLinearMethod::Direct => "DIRECT",
                    QuasiPeriodicLinearMethod::Krylov => "KRYLOV",
                }
                .into(),
            ),
            krylov_restart: Some(controls.solver.linear.restart),
            krylov_cycles: Some(controls.solver.linear.max_cycles),
            linear_tolerance: Some(controls.solver.linear.relative_tolerance),
            current_absolute_tolerance: Some(controls.solver.current_absolute_tolerance),
            voltage_absolute_tolerance: Some(controls.solver.voltage_absolute_tolerance),
        };
        QpspRequest::from_qpsp_card(&card).map_err(|e| e.to_string())?;
        Ok(card)
    }

    /// The specification a deck's `.QPSP` card asks for, refused as the
    /// engine would refuse the card: the sweep as the card writes it, and
    /// every port, sideband, noise and solver setting it gives.
    pub fn from_qpsp_card(card: &QpspCard) -> Result<Self, String> {
        let request = QpspRequest::from_qpsp_card(card).map_err(|e| e.to_string())?;
        let (start_freq, stop_freq, points_per_unit, sweep, explicit_offsets) = match &card.sweep {
            QpacSweep::Generated(s) => (
                s.start_freq,
                s.stop_freq,
                s.points,
                match s.variation {
                    FreqVariation::Lin => FrequencySweep::Linear,
                    FreqVariation::Dec => FrequencySweep::Decade,
                    FreqVariation::Oct => FrequencySweep::Octave,
                },
                None,
            ),
            QpacSweep::Explicit(values) => {
                (0.0, 0.0, 1, FrequencySweep::Linear, Some(values.clone()))
            }
        };
        Ok(Self::Qpsp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ports: request.ports,
            lattices: request.lattices,
            controls: QpspControls {
                solver: request.solver,
                explicit_offsets,
                mixed_mode: request.mixed_mode,
                noise_correlations: request.noise_correlations,
                noise_reference: request.noise_reference,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::netlist::{AnalysisCommand, parse_netlist};

    #[test]
    fn the_card_a_specification_writes_reads_back_as_the_same_request() {
        let spec = AnalysisSpec::Qpsp {
            start_freq: 1e3,
            stop_freq: 1e6,
            points_per_unit: 5,
            sweep: FrequencySweep::Decade,
            ports: vec![2, 1],
            lattices: QpspLattices::Listed(vec![vec![0, 0], vec![1, -1]]),
            controls: QpspControls::default(),
        };
        let card = spec.qpsp_card().unwrap();
        let deck = format!(
            "* qpsp\nP1 a 0 portnum=1 z0=50\nP2 b 0 portnum=2 z0=50\nR1 a b 50\n.qpss 1k 1.5k\n{}\n.end\n",
            card.to_spice()
        );
        let netlist = parse_netlist(&deck).unwrap();
        let read = netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                AnalysisCommand::Qpsp(card) => Some(card),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            QpspRequest::from_qpsp_card(read).unwrap(),
            QpspRequest::from_qpsp_card(&card).unwrap()
        );
    }

    #[test]
    fn port_noise_and_mixed_mode_reach_the_card_and_read_back() {
        let spec = AnalysisSpec::Qpsp {
            start_freq: 1e3,
            stop_freq: 1e6,
            points_per_unit: 5,
            sweep: FrequencySweep::Decade,
            ports: Vec::new(),
            lattices: QpspLattices::Listed(vec![vec![0, 0], vec![1, -1]]),
            controls: QpspControls {
                mixed_mode: true,
                noise_correlations: true,
                noise_reference: Some(rspice_core::engine::QpspNoiseReference {
                    input_port: 1,
                    output_port: 3,
                    output_lattice: Some(vec![1, -1]),
                    image_lattice: Some(vec![-1, 1]),
                    termination_temperature_kelvin: 0.0,
                    ..Default::default()
                }),
                ..QpspControls::default()
            },
        };
        let card = spec.qpsp_card().unwrap();
        let written = card.to_spice();
        assert!(
            written.contains(
                "MIXEDMODE=YES DONOISE=YES NOISEIN=1 NOISEOUT=3 NOISEOUTLATTICE=(1,-1) \
                 IMAGELATTICE=(-1,1) TREF=290 TUNUSED=0"
            ),
            "{written}"
        );
        let request = QpspRequest::from_qpsp_card(&card).unwrap();
        let AnalysisSpec::Qpsp { controls, .. } = &spec else {
            unreachable!()
        };
        assert!(request.mixed_mode && request.noise_correlations);
        assert_eq!(request.noise_reference, controls.noise_reference);
    }

    /// A deck's card reads into the specification that writes it back: the
    /// same request, ports, sidebands, noise and solver settings included.
    #[test]
    fn a_deck_card_reads_into_the_specification_that_writes_it() {
        for card in [
            ".QPSP DEC 3 1k 1Meg PORTS=(2,1) LATTICES=((0,0),(1,-1)) DONOISE=YES NOISEIN=1 \
             NOISEOUT=2 NOISEOUTLATTICE=(1,-1) TREF=300 TUNUSED=PORTS SOLVER=DIRECT",
            ".QPSP LIST=(1k,20k) LATTICES=ALL MIXEDMODE=YES LINEARTOL=1e-10",
        ] {
            let deck = format!(
                "* qpsp\nP1 a 0 portnum=1 z0=50\nP2 b 0 portnum=2 z0=50\nR1 a b 50\n\
                 .qpss 1k 1.5k\n{card}\n.end\n"
            );
            let netlist = parse_netlist(&deck).unwrap();
            let read = netlist
                .analyses
                .iter()
                .find_map(|analysis| match analysis {
                    AnalysisCommand::Qpsp(card) => Some(card),
                    _ => None,
                })
                .unwrap();
            let spec = AnalysisSpec::from_qpsp_card(read).unwrap();
            assert_eq!(
                QpspRequest::from_qpsp_card(&spec.qpsp_card().unwrap()).unwrap(),
                QpspRequest::from_qpsp_card(read).unwrap(),
                "{card}"
            );
        }
    }

    #[test]
    fn a_sweep_sp_refuses_is_refused_before_a_run() {
        let spec = AnalysisSpec::Qpsp {
            start_freq: 0.0,
            stop_freq: 1e6,
            points_per_unit: 5,
            sweep: FrequencySweep::Decade,
            ports: Vec::new(),
            lattices: QpspLattices::Zero,
            controls: QpspControls::default(),
        };
        assert!(spec.qpsp_card().is_err());
    }
}
