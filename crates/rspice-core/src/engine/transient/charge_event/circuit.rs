//! Prepared physical circuit equations. Device families are admitted
//! explicitly; an absent sampler never means a zero contribution.

use super::*;
use crate::circuit::SourceTimeSide;
use crate::device::Bjt;
use crate::engine::periodic_capability::PeriodicDeviceFamily;
use crate::engine::transient::bjt::arrival::{self, IncomingClocks};
use crate::engine::transient::source_events::PhysicalSourceOwner;
use rspice_veriloga_runtime::transport_delay::{DelayBuffer, DelayTimeSide};

mod behavioral;
mod ccvs;
mod coupling;
pub(in crate::engine::transient) mod linear;
mod prepare;
pub(super) use prepare::CompiledCurrentStructure;
mod sample;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(in crate::engine::transient) struct EventPhase<'a> {
    pub history: &'a DelayBuffer,
    /// Forward current from the independently solved incoming state.
    pub endpoint: Value,
    /// The first physical clock the event serves, where that is before the
    /// event's own ([`arrival::incoming_clocks`]). `None` reads the incoming
    /// side of the event's own clock.
    pub incoming_from: Option<Value>,
}

impl EventPhase<'_> {
    /// The clocks this device's delayed current is read at on `side` of an
    /// event at `time`.
    pub(in crate::engine::transient) fn clocks(
        &self,
        time: Value,
        side: DelayTimeSide,
    ) -> std::result::Result<IncomingClocks, String> {
        match (side, self.incoming_from) {
            (DelayTimeSide::Incoming, Some(from)) => {
                arrival::incoming_clocks(self.history, from, time)
            }
            _ => Ok(IncomingClocks {
                value: time,
                slope: time,
            }),
        }
    }
}

pub(in crate::engine::transient) struct PreparedEventCircuit<'a> {
    circuit: &'a crate::CircuitData,
    linear: Option<linear::LinearDescriptor>,
    models: Vec<Bjt>,
    forward_charge_limits: Vec<bool>,
    ports: Vec<(usize, usize)>,
    /// None marks a branch that requires the full descriptor owner.
    equations: Vec<Option<EventBranchEquation>>,
    /// Source constraints without prescribed offsets: zero R/L branches,
    /// VCVS and finite-current CCVS (affine or physically sampled).
    constant_sources: Vec<EventVoltageSource>,
    ccvs_current_rows: Vec<ccvs::CurrentRow>,
    current_structure: Option<Arc<CurrentConservation>>,
    flux_structure: Option<Arc<FluxConservation>>,
    /// The clocks of source events an event landed ulps after
    /// ([`Self::set_incoming_source_clocks`]).
    incoming_source_clocks: Vec<(PhysicalSourceOwner, Value)>,
}

fn side(side: SourceTimeSide) -> Result<DelayTimeSide> {
    match side {
        SourceTimeSide::LeftLimit => Ok(DelayTimeSide::Incoming),
        SourceTimeSide::RightLimit => Ok(DelayTimeSide::Outgoing),
        SourceTimeSide::Published => Err(error(
            "physical event equations require an incoming or outgoing source side",
        )),
    }
}

impl PreparedEventCircuit<'_> {
    /// Source events that land with a later clock: a line arrival rounds up
    /// past a source corner it coincides with, and the event lands on the
    /// arrival. A source's incoming slope is its slope before its own clock,
    /// which at the landing's own clock is already past the corner.
    pub(in crate::engine::transient) fn set_incoming_source_clocks(
        &mut self,
        clocks: Vec<(PhysicalSourceOwner, Value)>,
    ) {
        self.incoming_source_clocks = clocks;
    }

    /// The clock a source's slope is read at on `side` of an event at `time`.
    fn source_slope_clock(
        &self,
        owner: PhysicalSourceOwner,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        if side != SourceTimeSide::LeftLimit {
            return time;
        }
        self.incoming_source_clocks
            .iter()
            .find(|(source, _)| *source == owner)
            .map_or(time, |&(_, clock)| clock)
    }

    pub(in crate::engine::transient) fn linear_descriptor(
        &self,
    ) -> Option<&linear::LinearDescriptor> {
        self.linear.as_ref()
    }

    fn retained_structure_values(&self) -> usize {
        self.ccvs_current_rows
            .capacity()
            .saturating_mul(3)
            .saturating_add(
                self.current_structure
                    .as_ref()
                    .map_or(0, |basis| basis.retained_values)
                    .saturating_add(
                        self.flux_structure
                            .as_ref()
                            .map_or(0, |basis| basis.retained_values),
                    ),
            )
    }

    pub(in crate::engine::transient) fn forward_charge_limit(&self, index: usize) -> bool {
        self.forward_charge_limits[index]
    }

    pub(in crate::engine::transient) fn select_outgoing_charge_limits(
        &mut self,
        state: &ChargeEventState,
        abort: &dyn AbortSignal,
    ) -> Result<bool> {
        check_abort(abort)?;
        let mut changed = false;
        for (model, selected) in self.models.iter().zip(&mut self.forward_charge_limits) {
            check_abort(abort)?;
            let outgoing = model
                .legacy_event_forward_charge_limit(&state.solution, &state.coordinate_rates)
                .map_err(|detail| error(format!("BJT '{}': {detail}", model.name)))?;
            changed |= *selected != outgoing;
            *selected = outgoing;
        }
        Ok(changed)
    }

    pub(in crate::engine::transient) fn models(&self) -> &[Bjt] {
        &self.models
    }

    pub(in crate::engine::transient) fn topology(
        &self,
        time: Value,
        source_side: SourceTimeSide,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<ChargeEventTopology> {
        if self.linear.is_some() {
            return Err(error(
                "this event requires the full linear voltage-impulse descriptor",
            ));
        }
        with_retained_values(options, self.retained_structure_values(), |bounded| {
            self.topology_inner(time, source_side, bounded, abort)
        })
    }

    fn topology_inner(
        &self,
        time: Value,
        source_side: SourceTimeSide,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<ChargeEventTopology> {
        check_abort(abort)?;
        options.validate()?;
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            self.circuit.matrix_size(),
            options.limits.max_matrix_unknowns,
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            self.circuit
                .matrix_size()
                .saturating_mul(64)
                .saturating_add(self.ports.len().saturating_mul(2))
                .saturating_add(
                    self.constant_sources
                        .len()
                        .saturating_add(self.circuit.voltage_sources.len())
                        .saturating_add(self.circuit.behavioral_sources.voltage_sources.len())
                        .saturating_mul(SOURCE_STORAGE_VALUES),
                ),
            options.limits.max_result_values,
        )?;
        side(source_side)?;
        if !time.is_finite() || time < 0.0 {
            return Err(error("invalid physical event time"));
        }
        let mut sources = self.constant_sources.clone();
        let table = &self.circuit.voltage_sources;
        for index in 0..table.len() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            let value = table.transient_value_at_on_side(index, time, source_side);
            let clock =
                self.source_slope_clock(PhysicalSourceOwner::Voltage(index), time, source_side);
            let slope = table
                .time_derivative_at_on_side(index, clock, 1, source_side)
                .ok_or_else(|| {
                    error(format!(
                        "source '{}' has no regular slope on the requested side",
                        table.names[index]
                    ))
                })?;
            sources.push(EventVoltageSource {
                positive: table.node_pos[index],
                negative: table.node_neg[index],
                branch: self.circuit.num_nodes() + table.branch_indices[index] - 1,
                equation: EventVoltageEquation::Affine {
                    value,
                    slope,
                    control: None,
                },
            });
        }
        for source in &self.circuit.behavioral_sources.voltage_sources {
            let equation = if let Some(program) = source.physical_time_program() {
                let [value, slope] =
                    self.behavioral_time_values(&source.name, Some(program), time, options, abort)?;
                EventVoltageEquation::Affine {
                    value,
                    slope,
                    control: None,
                }
            } else {
                EventVoltageEquation::Sampled
            };
            sources.push(EventVoltageSource {
                positive: source.node_pos,
                negative: source.node_neg,
                branch: self.circuit.num_nodes() + source.branch_ordinal - 1,
                equation,
            });
        }
        let mut topology = ChargeEventTopology::new(
            self.circuit.num_nodes(),
            self.circuit.matrix_size(),
            &self.ports,
            sources,
            self.equations
                .iter()
                .copied()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| error("event branch requires the full linear descriptor"))?,
            options,
            abort,
        )?;
        if let Some(prepared) = &self.current_structure {
            topology.install_current_conservation(Arc::clone(prepared))?;
        }
        if let Some(prepared) = &self.flux_structure {
            topology.install_flux_conservation(Arc::clone(prepared))?;
        }
        Ok(topology)
    }

    pub(in crate::engine::transient) fn forward_inputs(
        &self,
        state: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Option<Value>>> {
        self.validate_state(state)?;
        let mut inputs = Vec::with_capacity(self.models.len());
        for model in &self.models {
            check_abort(abort)?;
            let current = if model.legacy_excess_phase_delay() == 0.0 {
                None
            } else {
                let branch = model
                    .legacy_forward_transport_branch(&model.mna_internal_state_at_solution(state))
                    .ok_or_else(|| {
                        error(format!(
                            "BJT '{}' has no GP forward-current equation",
                            model.name
                        ))
                    })?;
                if !branch.current.is_finite() {
                    return Err(error(format!(
                        "BJT '{}' has nonfinite forward current",
                        model.name
                    )));
                }
                Some(branch.current)
            };
            inputs.push(current);
        }
        Ok(inputs)
    }

    fn validate_state(&self, state: &[Value]) -> Result<()> {
        if state.len() != self.circuit.matrix_size() || state.iter().any(|value| !value.is_finite())
        {
            return Err(error("invalid physical circuit state"));
        }
        Ok(())
    }
}
