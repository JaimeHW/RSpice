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
    Ok(QpspRequest {
        offsets_hz: Vec::new(),
        ports: card.ports.clone(),
        lattices: match &card.lattices {
            QpspCardLattices::Zero => QpspLattices::Zero,
            QpspCardLattices::Listed(tuples) => QpspLattices::Listed(tuples.clone()),
            QpspCardLattices::All => QpspLattices::All,
        },
        solver,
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
        Ok(QpspCard {
            sweep: QpacSweep::Explicit(self.offsets_hz.clone()),
            ports: self.ports.clone(),
            lattices: match &self.lattices {
                QpspLattices::Zero => QpspCardLattices::Zero,
                QpspLattices::Listed(tuples) => QpspCardLattices::Listed(tuples.clone()),
                QpspLattices::All => QpspCardLattices::All,
            },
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
        let engine = self.resolved_for_netlist(netlist);
        let request =
            QpspRequest::from_qpsp_card_with_abort(card, &engine.config.resource_limits, abort)?;
        engine.run_qpsp_from_qpss_with_abort(netlist, request, point, abort)
    }
}
