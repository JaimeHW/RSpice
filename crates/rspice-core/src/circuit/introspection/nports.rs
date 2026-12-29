//! Operating-point entries for N-port blocks: the power each one takes in
//! at all its ports together, negative for one that gives power out. Its
//! ports' currents are branches of their own.
use super::*;

impl CircuitData {
    pub(super) fn add_nport_entries(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        for block in &self.nports {
            if !wants(&block.name) {
                continue;
            }
            let mut power = 0.0;
            for (&(positive, negative), &branch) in block.terminals.iter().zip(&block.branches) {
                let node = |node| {
                    solution_node_voltage(solution, node)
                        .ok_or_else(|| format!("N-port '{}': node outside solution", block.name))
                };
                let current = solution
                    .get(self.num_nodes + branch - 1)
                    .copied()
                    .filter(|current| current.is_finite())
                    .ok_or_else(|| format!("N-port '{}': branch outside solution", block.name))?;
                power += (node(positive)? - node(negative)?) * current;
            }
            report.entries.push(DeviceOpEntry::new(
                block.name.clone(),
                OpLabel::NPORT,
                None,
                vec![(OpLabel::POWER, power)],
            ));
        }
        Ok(())
    }
}
