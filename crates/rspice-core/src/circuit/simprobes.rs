//! What each `$simprobe` of the circuit's Verilog-A instances reads
//! (Verilog-AMS LRM 2.4 section 9.16).
//!
//! The builder looks every name up before anything is solved (see
//! `engine::builder::simprobes`) and leaves one entry here for each quantity a
//! call can ask for. The value a call returns is that of the last accepted
//! point; at an operating point it is that of the point itself, which the
//! engine solves again until the values stand still.

use super::*;

/// Where a probed quantity is found in the built circuit.
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) enum SimprobeSource {
    /// Variable `variable` of entry `read` of [`Simprobes::reads`].
    Variable { read: usize, variable: usize },
    /// The current into a terminal of a Verilog-A instance, by its meter.
    Terminal(usize),
    /// The current of a named branch of a Verilog-A instance, which is a
    /// solver unknown.
    Branch(NodeId),
    /// The current into a device's first terminal.
    Current { device: String },
    /// That current times the voltage between the device's two terminals.
    Power {
        device: String,
        positive: NodeId,
        negative: NodeId,
    },
    /// A quantity the device's operating-point report lists.
    Reported { device: String, quantity: String },
    /// An instance parameter, which no solve moves.
    Constant(Value),
}

/// The Verilog-A instance that makes a call.
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(crate) enum SimprobeCaller {
    /// By its place among the runtime Verilog-A devices.
    Device(usize),
    /// By its place among the instances with digital parts.
    MixedHost(usize),
}

/// One quantity a `$simprobe` can ask for.
#[derive(Debug, Clone)]
pub(crate) struct Simprobe {
    pub(crate) caller: SimprobeCaller,
    /// The probe's number in the caller.
    pub(crate) number: usize,
    /// `file:line: $simprobe` and what it asks for, for messages.
    pub(crate) call: String,
    pub(crate) source: SimprobeSource,
}

/// Every probe of the circuit that names something in it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Simprobes {
    pub(crate) probes: Vec<Simprobe>,
    /// The module variables the probes read, observed with those the deck
    /// reads.
    pub(crate) reads: Vec<VerilogAVariableReads>,
    /// The devices whose report a probe reads, as the circuit names them.
    pub(crate) reported: HashSet<String>,
}

/// What a device reports as `quantity`, a name of either case.
fn reported(entry: &DeviceOpEntry, quantity: &str) -> Option<Value> {
    let module = || entry.module.iter().flat_map(|module| &module.quantities);
    entry
        .params
        .iter()
        .find(|(label, _)| label.eq_ignore_ascii_case(quantity))
        .map(|&(_, value)| value)
        .or_else(|| {
            module()
                .find(|found| found.name == quantity)
                .or_else(|| module().find(|found| found.name.eq_ignore_ascii_case(quantity)))
                .map(|found| found.value)
        })
}

impl CircuitData {
    /// Whether a `$simprobe` reads something in this circuit.
    #[inline]
    pub(crate) fn has_simprobes(&self) -> bool {
        self.simprobes.is_some()
    }

    pub(crate) fn simprobes(&self) -> &[Simprobe] {
        self.simprobes.as_deref().map_or(&[], |all| &all.probes)
    }

    /// What each of the devices `wanted`, by upper-case name, reports: its
    /// name as the circuit has it, and the quantities a `$simprobe` can ask of
    /// it.
    #[cfg(feature = "veriloga")]
    pub(crate) fn reported_quantities(
        &self,
        wanted: &HashSet<String>,
    ) -> HashMap<String, (String, Vec<String>)> {
        let wants = |name: &str| wanted.contains(&name.to_ascii_uppercase());
        let mut report = self.device_op_report_at(None, &wants);
        let unsolved = vec![0.0; self.num_nodes() + self.num_branches()];
        self.name_unsolved_quantities(&mut report, &unsolved, &wants);
        let mut all = HashMap::new();
        for entry in report.entries {
            let module = entry.module.into_iter();
            let mut names: Vec<String> = Vec::new();
            for name in entry
                .params
                .iter()
                .map(|(label, _)| (*label).to_owned())
                .chain(
                    module
                        .flat_map(|module| module.quantities)
                        .map(|quantity| quantity.name),
                )
            {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            all.entry(entry.name.to_ascii_uppercase())
                .or_insert((entry.name, names));
        }
        all
    }

    /// Read every probe at `solution`. `report` is that of
    /// [`Simprobes::reported`], and the module variables were observed at the
    /// solution's evaluation.
    fn read_simprobes(
        &self,
        all: &Simprobes,
        solution: &[Value],
        report: &DeviceOpReport,
    ) -> Result<Vec<Value>, String> {
        let voltage = |node: NodeId| match node {
            0 => Some(0.0),
            node => solution.get(node - 1).copied(),
        };
        let current = |device: &str| {
            let branch = self.get_branch_by_name(device)?.checked_sub(1)?;
            solution.get(self.num_nodes() + branch).copied()
        };
        let mut entries = HashMap::with_capacity(report.entries.len());
        for entry in &report.entries {
            entries.entry(entry.name.as_str()).or_insert(entry);
        }
        all.probes
            .iter()
            .map(|probe| {
                let value = match &probe.source {
                    SimprobeSource::Variable { read, variable } => {
                        all.reads[*read].values.get(*variable).copied()
                    }
                    SimprobeSource::Terminal(meter) => Some(self.veriloga_terminal_meter_current(
                        solution,
                        &self.veriloga_terminal_meters[*meter],
                    )?),
                    SimprobeSource::Branch(unknown) => voltage(*unknown),
                    SimprobeSource::Current { device } => current(device),
                    SimprobeSource::Power {
                        device,
                        positive,
                        negative,
                    } => current(device)
                        .zip(voltage(*positive))
                        .zip(voltage(*negative))
                        .map(|((current, positive), negative)| current * (positive - negative)),
                    SimprobeSource::Reported { device, quantity } => entries
                        .get(device.as_str())
                        .and_then(|entry| reported(entry, quantity)),
                    SimprobeSource::Constant(value) => Some(*value),
                };
                value
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| format!("{} has no finite value at a solved point", probe.call))
            })
            .collect()
    }

    /// What every probe reads at the operating point `solution`, which the
    /// devices were last evaluated at.
    pub(crate) fn simprobes_at_operating_point(
        &mut self,
        solution: &[Value],
    ) -> Result<Vec<Value>, String> {
        #[cfg(feature = "veriloga")]
        self.observe_veriloga_variables()?;
        let Some(all) = self.simprobes.take() else {
            return Ok(Vec::new());
        };
        let report = if all.reported.is_empty() {
            Ok(DeviceOpReport::default())
        } else {
            let drops = self.dc_voltage_drops(solution);
            self.native_op_report_for_solution(solution, &drops, &|name| {
                all.reported.contains(name)
            })
        };
        let values = report.and_then(|report| self.read_simprobes(&all, solution, &report));
        self.simprobes = Some(all);
        values
    }

    /// Take what every probe reads at the accepted transient point
    /// `solution`: the value its call returns during the next step. `report`
    /// gives the report of the devices its filter names.
    pub(crate) fn accept_simprobes(
        &mut self,
        solution: &[Value],
        report: impl FnOnce(&Self, &dyn Fn(&str) -> bool) -> Result<DeviceOpReport, String>,
    ) -> Result<(), String> {
        let Some(all) = self.simprobes.take() else {
            return Ok(());
        };
        let report = if all.reported.is_empty() {
            Ok(DeviceOpReport::default())
        } else {
            report(self, &|name| all.reported.contains(name))
        };
        let values = report.and_then(|report| self.read_simprobes(&all, solution, &report));
        self.simprobes = Some(all);
        self.set_simprobes(&values?);
        Ok(())
    }

    /// Set what every probe's call returns.
    pub(crate) fn set_simprobes(&mut self, values: &[Value]) {
        #[cfg(feature = "veriloga")]
        for (probe, &value) in self
            .simprobes
            .iter()
            .flat_map(|all| &all.probes)
            .zip(values)
        {
            match probe.caller {
                SimprobeCaller::Device(index) => {
                    if let Some(device) = self.veriloga_devices.get_mut(index) {
                        device.set_analog_probe(probe.number, value);
                    }
                }
                SimprobeCaller::MixedHost(index) => self.mixed_signal_hosts[index]
                    .analog_device_mut()
                    .set_analog_probe(probe.number, value),
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = values;
    }

    /// What every probe's call returns now.
    pub(crate) fn held_simprobes(&self) -> Vec<Value> {
        self.simprobes()
            .iter()
            .map(|probe| {
                #[cfg(feature = "veriloga")]
                let held = match probe.caller {
                    SimprobeCaller::Device(index) => self
                        .veriloga_devices
                        .get(index)
                        .and_then(|device| device.analog_probe(probe.number)),
                    SimprobeCaller::MixedHost(index) => self.mixed_signal_hosts[index]
                        .analog_device()
                        .analog_probe(probe.number),
                };
                #[cfg(not(feature = "veriloga"))]
                let held = {
                    let _ = (probe.caller, probe.number);
                    None
                };
                held.unwrap_or(0.0)
            })
            .collect()
    }
}
