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
                HbError::InvalidCircuit(format!("XSPICE instance '{}': {error}", self.name()))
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
}

impl HbSolver {
    /// Register a code model the collocation sampler reads: memoryless,
    /// with node voltages in and currents between nodes out
    /// ([`XspiceInstance::memoryless_sampling_refusal`]).
    pub(crate) fn add_code_model(&mut self, instance: XspiceInstance) -> Result<(), HbError> {
        if let Some(reason) = instance.memoryless_sampling_refusal() {
            return Err(HbError::InvalidCircuit(format!(
                "XSPICE instance '{}': {reason}",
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
                "XSPICE instance '{}' has unregistered periodic nodes",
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
