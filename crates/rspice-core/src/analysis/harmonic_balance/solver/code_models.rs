//! Memoryless XSPICE code models sampled at the collocation points.

use super::*;
use crate::device::MatrixStamper;
use crate::xspice::{PortConnection, XspiceInstance};

/// A code model that declares itself memoryless, read at each collocation
/// sample through its node voltages, with the one-based nodes its ports
/// reach.
#[derive(Debug)]
pub(super) struct HbCodeModel {
    instance: XspiceInstance,
    nodes: Vec<usize>,
}

impl HbCodeModel {
    pub(super) fn name(&self) -> &str {
        &self.instance.name
    }

    /// The one-based nodes the instance's ports reach, ground left out.
    pub(super) fn nodes(&self) -> &[usize] {
        &self.nodes
    }

    /// Stamp the instance's output currents at `solution` into `f`, as a
    /// behavioral current source stamps its own: each current leaves its
    /// `pos` row and enters its `neg` row, and its partials are those rows'
    /// conductances. A memoryless model stores no charge, so it has no Q.
    pub(super) fn stamp_periodic_f(
        &mut self,
        solution: &[Value],
        time: Value,
        f: &mut impl MatrixStamper,
    ) -> Result<(), HbError> {
        let currents = self
            .instance
            .sample_memoryless_currents(solution, time)
            .map_err(|error| {
                HbError::InvalidCircuit(format!("Code-model instance '{}': {error}", self.name()))
            })?;
        for output in currents {
            f.stamp_rhs(output.pos, -output.current);
            f.stamp_rhs(output.neg, output.current);
            for (column, partial) in output.partials {
                f.stamp(output.pos, column + 1, partial);
                f.stamp(output.neg, column + 1, -partial);
            }
        }
        Ok(())
    }

    /// The instance's port noise currents with the instance evaluated at
    /// `solution`, as its model states them at that sample's inputs.
    fn port_noise_at(
        &mut self,
        solution: &[Value],
    ) -> Result<Vec<crate::xspice::PortNoiseCurrent>, HbError> {
        self.instance
            .sample_memoryless_currents(solution, 0.0)
            .map_err(|error| {
                HbError::InvalidCircuit(format!("Code-model instance '{}': {error}", self.name()))
            })?;
        Ok(self.instance.port_noise_currents())
    }

    /// The one-based terminals of port `port`, ground as zero, when the port
    /// is a node or a node pair.
    fn port_terminals(&self, port: &str) -> Option<[usize; 2]> {
        match self.instance.connection(port)? {
            PortConnection::Analog(node) => Some([*node, 0]),
            PortConnection::Differential(pos, neg)
            | PortConnection::VoltageOutput { pos, neg }
            | PortConnection::CurrentOutput { pos, neg } => Some([*pos, *neg]),
            _ => None,
        }
    }
}

/// One port noise mechanism of a code model over the orbit: a current
/// between two terminals whose density is white with a flicker corner, as
/// the model states it at each collocation sample's inputs.
#[derive(Debug)]
pub(crate) struct CodeModelNoise {
    /// The instance and the mechanism.
    pub(crate) name: String,
    /// The one-based terminals the current flows between, ground as zero.
    pub(crate) terminals: [usize; 2],
    /// The white current density (A²/Hz) at each collocation sample.
    pub(crate) white: Vec<Value>,
    /// The flicker corner (Hz): the 1/f density is `white * corner / f`.
    pub(crate) corner: Value,
}

impl HbSolver {
    /// Every code model's port noise over the orbit of `state`, sampled at
    /// each collocation point of the periodic solution.
    pub(crate) fn code_model_noise(
        &mut self,
        state: &HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<CodeModelNoise>, HbError> {
        if self.code_models.is_empty() {
            return Ok(Vec::new());
        }
        let waves = self.native_state_waveforms(state)?;
        let count = self.fft.size();
        let mut solution = vec![0.0; waves.len()];
        let mut noises: Vec<CodeModelNoise> = Vec::new();
        for time in 0..count {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            for (value, wave) in solution.iter_mut().zip(&waves) {
                *value = wave[time];
            }
            let mut index = 0;
            for device in &mut self.code_models {
                for noise in device.port_noise_at(&solution)? {
                    let Some(terminals) = device.port_terminals(noise.port) else {
                        continue;
                    };
                    let name = format!("{} {}", device.name(), noise.mechanism);
                    if noise.spectrum.is_some() {
                        return Err(HbError::InvalidCircuit(format!(
                            "{name}: a port noise density written as an expression of \
                             frequency is not white with a flicker corner"
                        )));
                    }
                    if !noise.white.is_finite() || noise.white < 0.0 || !noise.corner.is_finite() {
                        return Err(HbError::NonFiniteSample(format!(
                            "{name}: port noise density {} with corner {}",
                            noise.white, noise.corner
                        )));
                    }
                    if time == 0 {
                        noises.push(CodeModelNoise {
                            name: name.clone(),
                            terminals,
                            white: vec![0.0; count],
                            corner: noise.corner.max(0.0),
                        });
                    }
                    match noises.get_mut(index) {
                        Some(entry)
                            if entry.name == name
                                && entry.terminals == terminals
                                && entry.corner == noise.corner.max(0.0) =>
                        {
                            entry.white[time] = noise.white;
                        }
                        _ => {
                            return Err(HbError::InvalidCircuit(format!(
                                "{name}: the port noise mechanisms change over the orbit"
                            )));
                        }
                    }
                    index += 1;
                }
            }
            if index != noises.len() {
                return Err(HbError::InvalidCircuit(
                    "code-model port noise mechanisms change over the orbit".into(),
                ));
            }
        }
        Ok(noises)
    }
}

impl HbSolver {
    /// Register a code model the collocation sampler reads: memoryless,
    /// with node voltages in and currents between nodes out
    /// ([`XspiceInstance::memoryless_sampling_refusal`]).
    pub(crate) fn add_code_model(&mut self, instance: XspiceInstance) -> Result<(), HbError> {
        if let Some(reason) = instance.memoryless_sampling_refusal() {
            return Err(HbError::InvalidCircuit(format!(
                "Code-model instance '{}': {reason}",
                instance.name
            )));
        }
        let mut nodes = Vec::new();
        for connection in instance.connections() {
            match connection {
                PortConnection::Analog(node) => nodes.push(*node),
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg }
                | PortConnection::CurrentOutput { pos, neg } => nodes.extend([*pos, *neg]),
                _ => {}
            }
        }
        nodes.retain(|&node| node > 0);
        nodes.sort_unstable();
        nodes.dedup();
        if nodes.iter().any(|&node| node > self.num_nodes) {
            return Err(HbError::InvalidCircuit(format!(
                "Code-model instance '{}' has unregistered periodic nodes",
                instance.name
            )));
        }
        self.code_models.push(HbCodeModel { instance, nodes });
        Ok(())
    }

    /// Whether any code model takes part in the periodic solve.
    pub(crate) fn has_code_models(&self) -> bool {
        !self.code_models.is_empty()
    }
}
