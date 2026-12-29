//! The meters a build put on Verilog-A instance terminals, read back.
//!
//! The builder inserts a zero-volt source in series with each terminal whose
//! current a deck names (see `engine::builder::veriloga_terminal_meters`).
//! The source's branch unknown is that current. These are the reads every
//! analysis publishes it through, under the instance's own names.

use super::*;
#[cfg(feature = "veriloga")]
use rspice_veriloga::canonical_ir::HirOutputScaling;

/// One metered terminal of one Verilog-A instance.
///
/// Only a build that can elaborate a Verilog-A instance makes one.
#[cfg_attr(
    not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
    allow(dead_code)
)]
#[derive(Debug, Clone)]
pub(crate) struct VerilogATerminalMeter {
    /// Flattened instance name.
    pub(crate) instance: String,
    /// Current label, `i` and the port name in lower case: `@x1[ia]`.
    pub(crate) label: String,
    /// The card's other labels for this terminal's current, lower case: a
    /// diode card routed to a generated model reads its anode as `@d1[id]`.
    pub(crate) aliases: Vec<String>,
    /// Whether this is the first terminal of an instance with at most two and
    /// the deck asks for `I(instance)`, which therefore names it.
    pub(crate) instance_current: bool,
    /// A mixed module's discrete port: its converter is the instance's, so it
    /// sits on the private side of the meter.
    pub(crate) discrete: bool,
    /// Whether the deck asks for the instance's power, `P(x1)`, which sums
    /// this terminal's current times its net's voltage with the others'.
    pub(crate) power: bool,
    /// The meter's source name; its branch carries the current.
    pub(crate) source: String,
    /// The node the instance's terminal connects to instead of the deck's.
    pub(crate) private_node: String,
    /// The deck's net the terminal was connected to.
    pub(crate) external_node: String,
    /// One-based MNA branch ordinal of the meter, set once the circuit is built.
    pub(crate) branch: usize,
}

/// What a deck reads of one runtime Verilog-A instance beyond its ports: its
/// module variables, as the module declares them (`X1:gm`, `@X1[gm]`,
/// `N(X1:gm)`, or a pattern such as `@X1[*]` that matches them), and the
/// currents of its named branches read the same way (`X1:br`).
#[derive(Debug, Clone)]
pub(crate) struct VerilogAVariableReads {
    /// Flattened instance name.
    pub(crate) instance: String,
    /// Each variable once, in the order first asked for.
    pub(crate) variables: Vec<String>,
    /// Each named branch once, as declared.
    pub(crate) branches: Vec<String>,
    /// A variable the deck spells in another case than the module declares
    /// it (`X1:gm` for `GM`): the deck's spelling and the declared one, so
    /// the value is published under the name the deck reads.
    pub(crate) aliases: Vec<(String, String)>,
    /// Each variable's value at the last accepted transient point, in the
    /// order of [`Self::variables`]; empty until the first.
    pub(crate) values: Vec<Value>,
    /// Where [`Self::variables`] are found, once the instance is built; none
    /// for an instance the circuit does not hold as a runtime device.
    #[cfg(feature = "veriloga")]
    pub(crate) places: Option<VerilogAVariablePlaces>,
}

/// Where the variables a deck reads of one runtime Verilog-A instance are
/// found ([`CircuitData::place_veriloga_variable_reads`]).
#[cfg(feature = "veriloga")]
#[derive(Debug, Clone)]
pub(crate) struct VerilogAVariablePlaces {
    /// The instance's position among the circuit's runtime devices.
    device: usize,
    /// The module the instance was built from.
    module: std::sync::Arc<rspice_veriloga::canonical_ir::CanonicalIrArtifact>,
    /// Each variable's slot in the compiled module, if it has one, and how
    /// its value scales with the instance's multiplicity.
    variables: Vec<(Option<usize>, HirOutputScaling)>,
}

/// `value` of a variable declared with `scaling`, as an instance of
/// `multiplicity` parallel devices reports it.
#[cfg(feature = "veriloga")]
pub(super) fn scaled_output(value: Value, scaling: HirOutputScaling, multiplicity: Value) -> Value {
    match scaling {
        HirOutputScaling::Unscaled => value,
        HirOutputScaling::Multiply => value * multiplicity,
        HirOutputScaling::Divide => value / multiplicity,
    }
}

impl VerilogAVariableReads {
    /// The solver unknown of the named branch `branch`, by the name the
    /// builder gave it.
    pub(crate) fn branch_unknown(&self, branch: &str) -> String {
        format!("{}:{branch}", self.instance)
    }
}

impl VerilogATerminalMeter {
    /// Every label the meter's current is published under: its own, then the
    /// card's aliases.
    pub(crate) fn labels(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.label.as_str())
            .chain(self.aliases.iter().map(String::as_str))
            .filter(|label| !label.is_empty())
    }

    /// `x1:ia`, the spelling an `@x1[ia]` probe resolves through, for each of
    /// [`Self::labels`].
    pub(crate) fn parameter_names(&self) -> impl Iterator<Item = String> + '_ {
        self.labels()
            .map(|label| format!("{}:{label}", self.instance))
    }

    /// The names the meter's branch is also read by: each of
    /// [`Self::parameter_names`] but the meter's own (`x1:out`).
    pub(crate) fn label_branches(&self) -> impl Iterator<Item = String> + '_ {
        self.parameter_names()
            .filter(|name| !name.eq_ignore_ascii_case(&self.source))
    }
}

impl CircuitData {
    /// Give a metered discrete port's net the deck's name back.
    ///
    /// The meter puts the instance and its converter on a private node, so
    /// the bit the instance drives would be recorded under that node's name
    /// rather than the net the deck connected it to. The two nodes are one
    /// net through a zero-volt source, equal in every voltage, so the names
    /// trade places once the circuit is built: the deck's name marks the node
    /// that carries the bit, and the deck's other connections keep the
    /// private one. A net that is ground keeps its name.
    pub(crate) fn name_metered_discrete_ports_after_their_nets(&mut self) {
        for meter in &self.veriloga_terminal_meters {
            if !meter.discrete {
                continue;
            }
            let (Some(&private), Some(&external)) = (
                self.node_map.get(&meter.private_node),
                self.node_map.get(&meter.external_node),
            ) else {
                continue;
            };
            if external == 0 || private == 0 {
                continue;
            }
            self.node_map.insert(meter.external_node.clone(), private);
            self.node_map.insert(meter.private_node.clone(), external);
        }
    }

    /// The meters on Verilog-A instance terminals, in build order.
    #[inline]
    pub(crate) fn veriloga_terminal_meters(&self) -> &[VerilogATerminalMeter] {
        &self.veriloga_terminal_meters
    }

    /// Each other name a meter's branch is read by, with its meter's index
    /// in [`Self::veriloga_terminal_meters`], in build order.
    #[inline]
    pub(crate) fn veriloga_terminal_labels(&self) -> &[(usize, String)] {
        &self.veriloga_terminal_labels
    }

    /// The power each Verilog-A instance the deck asks `P(x1)` of absorbs at
    /// `solution`: every metered port's current times its net's voltage.
    pub(crate) fn veriloga_instance_powers(
        &self,
        solution: &[Value],
    ) -> Result<Vec<(String, Value)>, String> {
        let mut powers: Vec<(String, Value)> = Vec::new();
        for meter in self
            .veriloga_terminal_meters
            .iter()
            .filter(|meter| meter.power)
        {
            let voltage = if Self::is_ground_name(&meter.external_node) {
                0.0
            } else {
                self.node_map
                    .get(&meter.external_node)
                    .and_then(|&node| node.checked_sub(1))
                    .and_then(|row| solution.get(row).copied())
                    .unwrap_or(0.0)
            };
            let power = voltage * self.veriloga_terminal_meter_current(solution, meter)?;
            match powers
                .iter_mut()
                .find(|(instance, _)| instance.eq_ignore_ascii_case(&meter.instance))
            {
                Some((_, total)) => *total += power,
                None => powers.push((meter.instance.clone(), power)),
            }
        }
        Ok(powers)
    }

    /// Take what the deck reads inside each runtime Verilog-A instance, and
    /// find where each variable stands in its built instance.
    ///
    /// Once is enough: a place depends on the instance's position and on its
    /// compiled model, and a built circuit changes neither. A rollback, a
    /// checkpoint and a resumed run put back copies of the same devices in
    /// the same order, and a step, a sweep or an `.alter` that needs another
    /// model builds another circuit, which comes here again. The multiplicity
    /// is the device's own, read with the values.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn place_veriloga_variable_reads(&mut self, reads: Vec<VerilogAVariableReads>) {
        self.veriloga_variable_reads = reads;
        #[cfg(feature = "veriloga")]
        {
            let mut reads = std::mem::take(&mut self.veriloga_variable_reads);
            self.find_veriloga_variables(&mut reads);
            self.veriloga_variable_reads = reads;
        }
    }

    /// Find where each variable of `reads` stands in its built instance.
    #[cfg(feature = "veriloga")]
    pub(crate) fn find_veriloga_variables(&self, reads: &mut [VerilogAVariableReads]) {
        let mut devices = std::collections::HashMap::new();
        if !reads.is_empty() {
            for (index, device) in self.veriloga_devices.iter().enumerate() {
                devices
                    .entry(device.name.to_ascii_lowercase())
                    .or_insert((index, device));
            }
        }
        for reads in reads {
            if reads.variables.is_empty() {
                continue;
            }
            let name = reads.instance.to_ascii_lowercase();
            let placed = devices.get(&name).copied();
            let module = self.veriloga_instance_modules.get(&name);
            let (Some((index, device)), Some(module)) = (placed, module) else {
                continue;
            };
            let mut scalings = std::collections::HashMap::new();
            for variable in &module.hir.variables {
                let output = variable.output.as_ref();
                scalings
                    .entry(variable.name.as_str())
                    .or_insert(output.map_or_else(Default::default, |output| output.scaling));
            }
            reads.places = Some(VerilogAVariablePlaces {
                device: index,
                module: std::sync::Arc::clone(module),
                variables: reads
                    .variables
                    .iter()
                    .map(|name| {
                        let scaling = scalings.get(name.as_str()).copied();
                        (device.variable_slot(name), scaling.unwrap_or_default())
                    })
                    .collect(),
            });
        }
    }

    /// Compute and read each variable the deck or a `$simprobe` reads of a
    /// runtime Verilog-A instance, at the instance's last evaluation.
    #[cfg(feature = "veriloga")]
    pub(super) fn observe_veriloga_variables(&mut self) -> Result<(), String> {
        let probed = self.simprobes.iter().flat_map(|all| &all.reads);
        for reads in self.veriloga_variable_reads.iter().chain(probed) {
            let Some(places) = &reads.places else {
                continue;
            };
            self.veriloga_devices
                .observe_variables(places.device, &places.module)
                .map_err(|(name, error)| {
                    format!(
                        "the variables of the Verilog-A instance '{name}' could not be read: \
                         {error}"
                    )
                })?;
        }
        self.read_veriloga_variables();
        Ok(())
    }

    /// Read each variable the deck or a `$simprobe` reads of a runtime
    /// Verilog-A instance, as the instance holds it. The instance is not
    /// evaluated.
    #[cfg(feature = "veriloga")]
    pub(super) fn read_veriloga_variables(&mut self) {
        let probed = self.simprobes.iter_mut().flat_map(|all| &mut all.reads);
        for reads in self.veriloga_variable_reads.iter_mut().chain(probed) {
            let Some(places) = &reads.places else {
                continue;
            };
            let Some(device) = self.veriloga_devices.get(places.device) else {
                continue;
            };
            debug_assert!(
                reads.instance.eq_ignore_ascii_case(&device.name)
                    && reads
                        .variables
                        .iter()
                        .zip(&places.variables)
                        .all(|(name, &(slot, _))| device.variable_slot(name) == slot),
                "the variables of '{}' are not where they were when it was built",
                reads.instance
            );
            let multiplicity = device.multiplicity();
            reads.values.clear();
            reads
                .values
                .extend(places.variables.iter().map(|&(slot, scaling)| {
                    let value = slot.and_then(|slot| device.variable_at(slot));
                    scaled_output(value.unwrap_or(Value::NAN), scaling, multiplicity)
                }));
        }
    }

    /// What the deck reads inside each runtime Verilog-A instance.
    #[inline]
    pub(crate) fn veriloga_variable_reads(&self) -> &[VerilogAVariableReads] {
        &self.veriloga_variable_reads
    }

    /// The module variables and branch currents the deck reads, as device
    /// observables `(instance, name, value)`: the variables as the instances'
    /// evaluation at the last accepted transient point left them, the
    /// branches from `solution`.
    pub(crate) fn veriloga_variable_observables(
        &self,
        solution: &[Value],
    ) -> Vec<(String, String, Value)> {
        let mut observables = Vec::new();
        for reads in &self.veriloga_variable_reads {
            for (index, variable) in reads.variables.iter().enumerate() {
                let value = reads.values.get(index).copied().unwrap_or(Value::NAN);
                observables.push((reads.instance.clone(), variable.clone(), value));
            }
            for (written, declared) in &reads.aliases {
                let value = reads
                    .variables
                    .iter()
                    .position(|variable| variable == declared)
                    .and_then(|index| reads.values.get(index).copied())
                    .unwrap_or(Value::NAN);
                observables.push((reads.instance.clone(), written.clone(), value));
            }
            for branch in &reads.branches {
                let value = self
                    .node_map
                    .get(&reads.branch_unknown(branch))
                    .and_then(|&node| node.checked_sub(1))
                    .and_then(|row| solution.get(row).copied())
                    .unwrap_or(Value::NAN);
                observables.push((reads.instance.clone(), branch.clone(), value));
            }
        }
        observables
    }

    /// Current entering a metered terminal at `solution`, positive into the
    /// instance.
    pub(crate) fn veriloga_terminal_meter_current(
        &self,
        solution: &[Value],
        meter: &VerilogATerminalMeter,
    ) -> Result<Value, String> {
        meter
            .branch
            .checked_sub(1)
            .and_then(|branch| solution.get(self.num_nodes() + branch))
            .copied()
            .ok_or_else(|| {
                format!(
                    "the current meter of terminal '{}' of the Verilog-A instance '{}' is \
                     outside the solution",
                    meter.label, meter.instance
                )
            })
    }

    /// Report each metered terminal of a generated instance at the meter's
    /// value: the current in the solved system, rather than the flow the
    /// device stamped at the iterate the last solve started from.
    ///
    /// A runtime-compiled instance has no entry in the report — its port
    /// names are the module's, outside the persisted label vocabulary — so its
    /// meters publish through the observables of the analysis instead.
    pub(crate) fn apply_veriloga_terminal_meters(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
    ) -> Result<(), String> {
        for meter in &self.veriloga_terminal_meters {
            let Some(entry) = report
                .entries
                .iter_mut()
                .find(|entry| entry.name.eq_ignore_ascii_case(&meter.instance))
            else {
                continue;
            };
            let current = self.veriloga_terminal_meter_current(solution, meter)?;
            for (parameter, value) in &mut entry.params {
                if meter
                    .labels()
                    .any(|label| parameter.eq_ignore_ascii_case(label))
                {
                    *value = current;
                }
            }
        }
        Ok(())
    }
}
