//! `.QPSP` card resolution: the sweep through `.SP`'s frequency rule, and
//! lossless request authoring.
use super::*;
use crate::ResourceLimits;
use crate::analysis::quasi_periodic::QuasiPeriodicLinearMethod;
use crate::netlist::{QpacSweep, QpspCard, QpspCardLattices};

fn request_fields(card: &QpspCard) -> Result<QpspRequest, SimulationError> {
    let mut solver = QuasiPeriodicAcConfig::default();
    if let Some(method) = &card.linear_solver {
        solver.linear.method = match method.to_ascii_uppercase().as_str() {
            "AUTO" => QuasiPeriodicLinearMethod::Auto,
            "DIRECT" => QuasiPeriodicLinearMethod::Direct,
            "KRYLOV" => QuasiPeriodicLinearMethod::Krylov,
            _ => return Err(qpsp_error("SOLVER must be AUTO, DIRECT or KRYLOV")),
        };
    }
    if let Some(v) = card.krylov_restart {
        solver.linear.restart = v;
    }
    if let Some(v) = card.krylov_cycles {
        solver.linear.max_cycles = v;
    }
    if let Some(v) = card.linear_tolerance {
        solver.linear.relative_tolerance = v;
    }
    if let Some(v) = card.current_absolute_tolerance {
        solver.current_absolute_tolerance = v;
    }
    if let Some(v) = card.voltage_absolute_tolerance {
        solver.voltage_absolute_tolerance = v;
    }
    let defaults = QpspNoiseReference::default();
    let noise_reference = match (card.noise_input_port, card.noise_output_port) {
        (Some(input_port), Some(output_port)) => Some(QpspNoiseReference {
            input_port,
            output_port,
            input_lattice: card.noise_input_lattice.clone(),
            output_lattice: card.noise_output_lattice.clone(),
            reference_temperature_kelvin: card
                .reference_temperature
                .unwrap_or(defaults.reference_temperature_kelvin),
            termination_temperature_kelvin: card
                .unused_temperature
                .unwrap_or(defaults.termination_temperature_kelvin),
            terminations_at_ports: card.unused_at_ports.unwrap_or(false),
            image_lattice: card.image_lattice.clone(),
        }),
        (None, None)
            if card.noise_input_lattice.is_none()
                && card.noise_output_lattice.is_none()
                && card.image_lattice.is_none()
                && card.reference_temperature.is_none()
                && card.unused_temperature.is_none()
                && card.unused_at_ports.is_none() =>
        {
            None
        }
        _ => {
            return Err(qpsp_error(
                "noise parameters are read between the channels NOISEIN= and NOISEOUT= name; \
                 give both",
            ));
        }
    };
    Ok(QpspRequest {
        offsets_hz: Vec::new(),
        ports: card.ports.clone(),
        lattices: match &card.lattices {
            QpspCardLattices::Zero => QpspLattices::Zero,
            QpspCardLattices::Listed(tuples) => QpspLattices::Listed(tuples.clone()),
            QpspCardLattices::All => QpspLattices::All,
        },
        solver,
        mixed_mode: card.mixed_mode.unwrap_or(false),
        noise_correlations: card.donoise.unwrap_or(false),
        noise_reference,
    })
}

impl QpspRequest {
    /// Resolve a card's sweep as `.SP` resolves its own, so a sweep `.SP`
    /// refuses is refused here in `.SP`'s words.
    pub fn from_qpsp_card_with_abort(
        card: &QpspCard,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        check_abort(abort)?;
        let mut request = request_fields(card)?;
        request.offsets_hz = match &card.sweep {
            QpacSweep::Generated(sweep) => crate::engine::sp::card_frequency_grid(
                sweep.variation,
                sweep.points,
                sweep.start_freq,
                sweep.stop_freq,
                limits.max_result_values,
                abort,
            )?,
            QpacSweep::Explicit(values) => {
                crate::ResourceLimitError::ensure(
                    crate::ResourceKind::ResultValues,
                    values.len(),
                    limits.max_result_values,
                )?;
                values.clone()
            }
        };
        request.validate()?;
        check_abort(abort)?;
        Ok(request)
    }

    pub fn from_qpsp_card(card: &QpspCard) -> Result<Self, SimulationError> {
        Self::from_qpsp_card_with_abort(card, &ResourceLimits::default(), &NoAbort)
    }

    /// The card this request runs as: its resolved offsets listed exactly,
    /// and every solver setting written out.
    pub fn to_spice(&self) -> Result<String, SimulationError> {
        self.validate()?;
        let noise = self.noise_reference.as_ref();
        Ok(QpspCard {
            sweep: QpacSweep::Explicit(self.offsets_hz.clone()),
            ports: self.ports.clone(),
            lattices: match &self.lattices {
                QpspLattices::Zero => QpspCardLattices::Zero,
                QpspLattices::Listed(tuples) => QpspCardLattices::Listed(tuples.clone()),
                QpspLattices::All => QpspCardLattices::All,
            },
            mixed_mode: self.mixed_mode.then_some(true),
            donoise: self.noise_correlations.then_some(true),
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
                match self.solver.linear.method {
                    QuasiPeriodicLinearMethod::Auto => "AUTO",
                    QuasiPeriodicLinearMethod::Direct => "DIRECT",
                    QuasiPeriodicLinearMethod::Krylov => "KRYLOV",
                }
                .into(),
            ),
            krylov_restart: Some(self.solver.linear.restart),
            krylov_cycles: Some(self.solver.linear.max_cycles),
            linear_tolerance: Some(self.solver.linear.relative_tolerance),
            current_absolute_tolerance: Some(self.solver.current_absolute_tolerance),
            voltage_absolute_tolerance: Some(self.solver.voltage_absolute_tolerance),
        }
        .to_spice())
    }
}

impl Engine {
    pub fn run_qpsp_card_from_qpss_with_abort(
        &self,
        netlist: &Netlist,
        card: &QpspCard,
        point: &QpssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<QpspAnalysisResult, SimulationError> {
        check_abort(abort)?;
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        let request =
            QpspRequest::from_qpsp_card_with_abort(card, &engine.config.resource_limits, abort)?;
        engine.run_qpsp_from_qpss_with_abort(netlist, request, point, abort)
    }
}
