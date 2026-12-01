//! The energy ledger a transient keeps when its deck asks for an efficiency report, and the
//! report read from it over a window.
//!
//! A device's power at an accepted point is the sum over its terminals of each terminal's voltage
//! from ground times the current the device draws in through it: the currents Kirchhoff's current
//! law sums at that point. Its energy is that power integrated trapezoidally from the run's first
//! point. By Tellegen's theorem the powers of all the devices sum to zero wherever the solution
//! satisfies Kirchhoff's current law, so their energies sum to zero too, to within the Newton
//! tolerance; the report's checksum is that sum.
//!
//! The ledger keeps each device's energy, the integral of the square of its main current and the
//! main current itself at every point it kept, so a report over any window reads its averages,
//! its RMS currents and its peaks from them without running the circuit again.

use crate::Value;
use crate::netlist::EfficiencyOptions;

/// What a device is to an efficiency report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerKind {
    /// An independent voltage source.
    VoltageSource,
    /// An independent current source.
    CurrentSource,
    /// A resistor.
    Resistor,
    /// A capacitor or an inductor: the energy it takes over a window is stored, not dissipated.
    Reactive,
    /// Any other device.
    Device,
}

/// One device the ledger accounts for. A device's builder-made parts (a diode's or a
/// transistor's series resistances) are accounted under the device.
#[derive(Debug, Clone, PartialEq)]
pub struct LedgerDevice {
    /// The device's flattened name.
    pub name: String,
    pub kind: LedgerKind,
    /// An independent source whose waveform repeats (a gate drive, a ramp): it is never taken
    /// for the input.
    pub periodic: bool,
}

/// Each device's energy, the integral of its main current's square, and that current, at every
/// accepted point the run kept.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransientEnergyLedger {
    /// The devices, in the order of the traces.
    pub devices: Vec<LedgerDevice>,
    /// The circuit's device families whose terminal currents the ledger cannot read, with the
    /// number of devices of each. Their power is missing from the ledger, so a circuit with any
    /// of them fails the checksum.
    pub uncovered: Vec<(String, usize)>,
    /// The time of each point, in seconds.
    pub time: Vec<Value>,
    /// Each device's energy since the run's first point, in joules: positive when it absorbed
    /// energy, negative when it delivered it.
    pub energy: Vec<Vec<Value>>,
    /// Each device's integral of the square of its main current since the run's first point, in
    /// ampere-squared seconds.
    pub current_squared: Vec<Vec<Value>>,
    /// Each device's main current at each point, in amperes: the current into its first
    /// terminal.
    pub current: Vec<Vec<Value>>,
    /// The run's RELTOL: the checksum's tolerance as a fraction of the energy through the
    /// circuit.
    pub reltol: Value,
    /// The report the run made over its own window.
    pub report: Option<EfficiencyReport>,
}

/// Which window a report covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EfficiencyWindow {
    /// The window a `.TRAN ... STEADY` run kept after it found the steady state.
    SteadyState,
    /// The last whole period of the deck's clock.
    LastPeriod,
    /// The whole run.
    WholeRun,
    /// A window the reader chose.
    Chosen,
}

/// The device a report takes for its input or its load.
#[derive(Debug, Clone, PartialEq)]
pub enum EfficiencyPick {
    /// The device the deck named, or the one LTspice's rule found.
    Device(String),
    /// LTspice's rule found no device or several; these are the candidates, possibly none.
    Ambiguous(Vec<String>),
}

impl EfficiencyPick {
    /// The device, when the pick is settled.
    pub fn device(&self) -> Option<&str> {
        match self {
            Self::Device(name) => Some(name),
            Self::Ambiguous(_) => None,
        }
    }
}

/// One device's line in a report.
#[derive(Debug, Clone, PartialEq)]
pub struct EfficiencyDevice {
    pub name: String,
    /// The RMS of its main current over the window, in amperes.
    pub irms: Value,
    /// The largest magnitude of its main current at a point in the window, in amperes.
    pub ipeak: Value,
    /// Its average power over the window, in watts: positive when it absorbs power.
    pub dissipation: Value,
}

/// An efficiency report over one window.
#[derive(Debug, Clone, PartialEq)]
pub struct EfficiencyReport {
    /// The window, in seconds.
    pub window: (Value, Value),
    pub window_kind: EfficiencyWindow,
    pub input: EfficiencyPick,
    pub load: EfficiencyPick,
    /// The average power the input delivers, in watts.
    pub input_power: Option<Value>,
    /// The average power the load absorbs, in watts.
    pub output_power: Option<Value>,
    /// The average power every other independent source delivers (gate drives, ramps, bias
    /// supplies), in watts.
    pub drive_power: Value,
    /// The change over the window in the energy the capacitors and inductors hold, in joules.
    pub stored_energy_change: Value,
    /// `output_power / (input_power - stored_energy_change / span)`, when the input and the
    /// load are settled and the input delivers more than the reactances took.
    pub efficiency: Option<Value>,
    /// Every device, the largest dissipation first.
    pub devices: Vec<EfficiencyDevice>,
    /// The sum of every device's energy over the window, in joules: zero but for the Newton
    /// tolerance.
    pub checksum: Value,
    /// The largest checksum the Newton tolerance explains: RELTOL of the energy through the
    /// circuit.
    pub checksum_tolerance: Value,
    /// The device families the ledger could not read, with their device counts.
    pub uncovered: Vec<(String, usize)>,
}

impl EfficiencyReport {
    /// The window's length, in seconds.
    pub fn span(&self) -> Value {
        self.window.1 - self.window.0
    }

    /// Whether every device was accounted for and the energies sum to zero within the tolerance.
    pub fn checksum_holds(&self) -> bool {
        self.uncovered.is_empty() && self.checksum.abs() <= self.checksum_tolerance
    }
}

impl TransientEnergyLedger {
    /// The index of the device named `name`, compared without case.
    pub fn device(&self, name: &str) -> Option<usize> {
        self.devices
            .iter()
            .position(|device| device.name.eq_ignore_ascii_case(name))
    }

    /// The report over `window`, with the input and the load `choice` names or LTspice's rule
    /// finds.
    ///
    /// LTspice's rule: the input is the circuit's one voltage source and the load its one current
    /// source, or else a resistor named Rload. A source whose waveform repeats is drive, never
    /// the input. Where the rule finds no device or several, the pick lists the candidates and
    /// the report gives no efficiency.
    pub fn report(
        &self,
        window: (Value, Value),
        window_kind: EfficiencyWindow,
        choice: &EfficiencyOptions,
    ) -> Result<EfficiencyReport, String> {
        let (start, end) = window;
        let (first, last) = match (self.time.first(), self.time.last()) {
            (Some(&first), Some(&last)) => (first, last),
            _ => return Err("the run kept no point to report over".to_owned()),
        };
        if !(start.is_finite() && end.is_finite() && start < end) {
            return Err(format!(
                "the window from {start} s to {end} s is empty; it must end after it starts"
            ));
        }
        let slack = 1e-9 * (last - first).abs().max(Value::MIN_POSITIVE);
        if start < first - slack || end > last + slack {
            return Err(format!(
                "the window from {start} s to {end} s leaves the run, which kept {first} s to \
                 {last} s"
            ));
        }
        let span = end - start;
        let delta = |trace: &[Value]| at(&self.time, trace, end) - at(&self.time, trace, start);
        let energies: Vec<Value> = self.energy.iter().map(|trace| delta(trace)).collect();

        let input = self.pick_input(choice.input.as_deref());
        let load = self.pick_load(choice.load.as_deref());
        let input_index = input.device().and_then(|name| self.device(name));
        let load_index = load.device().and_then(|name| self.device(name));
        let input_power = input_index.map(|index| -energies[index] / span);
        let output_power = load_index.map(|index| energies[index] / span);
        // A source that is, or could be, the input or the load is not drive.
        let candidate = |pick: &EfficiencyPick, name: &str| match pick {
            EfficiencyPick::Device(device) => device.eq_ignore_ascii_case(name),
            EfficiencyPick::Ambiguous(candidates) => candidates
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(name)),
        };
        let mut drive = 0.0;
        let mut stored = 0.0;
        let mut checksum = 0.0;
        let mut throughput = 0.0;
        for (device, &energy) in self.devices.iter().zip(&energies) {
            checksum += energy;
            throughput += energy.abs();
            match device.kind {
                LedgerKind::VoltageSource | LedgerKind::CurrentSource
                    if !candidate(&input, &device.name) && !candidate(&load, &device.name) =>
                {
                    drive -= energy;
                }
                LedgerKind::Reactive => stored += energy,
                _ => {}
            }
        }
        let efficiency = match (input_power, output_power) {
            (Some(input), Some(output)) => {
                let delivered = input - stored / span;
                (delivered > 0.0).then(|| output / delivered)
            }
            _ => None,
        };

        let mut devices: Vec<EfficiencyDevice> = self
            .devices
            .iter()
            .enumerate()
            .map(|(index, device)| {
                let squared = delta(&self.current_squared[index]).max(0.0);
                EfficiencyDevice {
                    name: device.name.clone(),
                    irms: (squared / span).sqrt(),
                    ipeak: peak(&self.time, &self.current[index], window),
                    dissipation: energies[index] / span,
                }
            })
            .collect();
        devices.sort_by(|a, b| b.dissipation.total_cmp(&a.dissipation));

        Ok(EfficiencyReport {
            window,
            window_kind,
            input,
            load,
            input_power,
            output_power,
            drive_power: drive / span,
            stored_energy_change: stored,
            efficiency,
            devices,
            checksum,
            // Each device's energy is counted once absorbed and once delivered.
            checksum_tolerance: self.reltol * 0.5 * throughput,
            uncovered: self.uncovered.clone(),
        })
    }

    fn pick_input(&self, named: Option<&str>) -> EfficiencyPick {
        if let Some(name) = named {
            return self.named(name);
        }
        self.only(|device| device.kind == LedgerKind::VoltageSource && !device.periodic)
    }

    fn pick_load(&self, named: Option<&str>) -> EfficiencyPick {
        if let Some(name) = named {
            return self.named(name);
        }
        match self.only(|device| device.kind == LedgerKind::CurrentSource) {
            EfficiencyPick::Ambiguous(sources) if sources.is_empty() => self.only(|device| {
                device.kind == LedgerKind::Resistor && device.name.eq_ignore_ascii_case("RLOAD")
            }),
            pick => pick,
        }
    }

    fn named(&self, name: &str) -> EfficiencyPick {
        match self.device(name) {
            Some(index) => EfficiencyPick::Device(self.devices[index].name.clone()),
            None => EfficiencyPick::Ambiguous(Vec::new()),
        }
    }

    fn only(&self, candidate: impl Fn(&LedgerDevice) -> bool) -> EfficiencyPick {
        let candidates: Vec<String> = self
            .devices
            .iter()
            .filter(|device| candidate(device))
            .map(|device| device.name.clone())
            .collect();
        match <[String; 1]>::try_from(candidates) {
            Ok([only]) => EfficiencyPick::Device(only),
            Err(candidates) => EfficiencyPick::Ambiguous(candidates),
        }
    }

    /// Drop every point before `start`, the first one a steady-state run keeps.
    pub(crate) fn drop_before(&mut self, start: Value) {
        let keep_from = self.time.partition_point(|&time| time < start);
        if keep_from == 0 {
            return;
        }
        self.time.drain(..keep_from);
        for trace in self
            .energy
            .iter_mut()
            .chain(&mut self.current_squared)
            .chain(&mut self.current)
        {
            trace.drain(..keep_from.min(trace.len()));
        }
    }
}

/// `trace` at `time`, linearly interpolated between the points either side; the end value
/// outside them.
fn at(times: &[Value], trace: &[Value], time: Value) -> Value {
    let after = times.partition_point(|&point| point < time);
    if after == 0 {
        return trace.first().copied().unwrap_or(0.0);
    }
    if after >= times.len() {
        return trace.last().copied().unwrap_or(0.0);
    }
    let (t0, t1) = (times[after - 1], times[after]);
    let (v0, v1) = (trace[after - 1], trace[after]);
    if t1 <= t0 {
        return v1;
    }
    v0 + (v1 - v0) * (time - t0) / (t1 - t0)
}

/// The largest magnitude `trace` reaches in `window`: at its points inside, and at the window's
/// ends as the points either side give them.
fn peak(times: &[Value], trace: &[Value], (start, end): (Value, Value)) -> Value {
    let from = times.partition_point(|&time| time < start);
    let to = times.partition_point(|&time| time <= end);
    trace[from..to]
        .iter()
        .chain([at(times, trace, start), at(times, trace, end)].iter())
        .fold(0.0, |largest: Value, value| largest.max(value.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, kind: LedgerKind, periodic: bool) -> LedgerDevice {
        LedgerDevice {
            name: name.to_owned(),
            kind,
            periodic,
        }
    }

    /// A 10 V supply into a 2 ohm load and a 3 ohm loss for 1 s, with a gate drive of 1 W and
    /// a capacitor taking 0.5 J: every energy a straight line.
    fn ledger() -> TransientEnergyLedger {
        let power = [-20.0, -1.0, 8.0, 12.0, 0.5, 0.5];
        let current = [-2.0, -0.1, 2.0, 2.0, 0.0, 0.1];
        TransientEnergyLedger {
            devices: vec![
                device("Vin", LedgerKind::VoltageSource, false),
                device("Vg", LedgerKind::VoltageSource, true),
                device("Rloss", LedgerKind::Resistor, false),
                device("Rload", LedgerKind::Resistor, false),
                device("C1", LedgerKind::Reactive, false),
                device("Rg", LedgerKind::Resistor, false),
            ],
            uncovered: Vec::new(),
            time: vec![0.0, 0.5, 1.0],
            energy: power
                .iter()
                .map(|&power| vec![0.0, 0.5 * power, power])
                .collect(),
            current_squared: current
                .iter()
                .map(|&current: &Value| vec![0.0, 0.5 * current * current, current * current])
                .collect(),
            current: current.iter().map(|&current| vec![current; 3]).collect(),
            reltol: 1e-3,
            report: None,
        }
    }

    #[test]
    fn the_report_reads_ltspice_s_input_and_load_and_adjusts_for_stored_energy() {
        let report = ledger()
            .report(
                (0.0, 1.0),
                EfficiencyWindow::WholeRun,
                &EfficiencyOptions::default(),
            )
            .expect("the window is inside the run");
        assert_eq!(report.input, EfficiencyPick::Device("Vin".to_owned()));
        assert_eq!(report.load, EfficiencyPick::Device("Rload".to_owned()));
        assert_eq!(report.input_power, Some(20.0));
        assert_eq!(report.output_power, Some(12.0));
        assert_eq!(report.drive_power, 1.0);
        assert_eq!(report.stored_energy_change, 0.5);
        // 12 W out of the 19.5 W the input delivered beyond what the capacitor stored.
        assert_eq!(report.efficiency, Some(12.0 / 19.5));
        assert_eq!(report.checksum, 0.0);
        assert!(report.checksum_holds());
        let names: Vec<&str> = report.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Rload", "Rloss", "C1", "Rg", "Vg", "Vin"]);
        assert_eq!(report.devices[0].irms, 2.0);
        assert_eq!(report.devices[0].ipeak, 2.0);
    }

    #[test]
    fn a_half_window_halves_nothing_but_the_span() {
        let report = ledger()
            .report(
                (0.25, 0.75),
                EfficiencyWindow::Chosen,
                &EfficiencyOptions::default(),
            )
            .expect("the window is inside the run");
        assert_eq!(report.input_power, Some(20.0));
        assert_eq!(report.stored_energy_change, 0.25);
    }

    #[test]
    fn two_supplies_leave_the_input_to_the_deck() {
        let mut ledger = ledger();
        ledger.devices[1].periodic = false;
        let report = ledger
            .report(
                (0.0, 1.0),
                EfficiencyWindow::WholeRun,
                &EfficiencyOptions::default(),
            )
            .expect("the window is inside the run");
        assert_eq!(
            report.input,
            EfficiencyPick::Ambiguous(vec!["Vin".to_owned(), "Vg".to_owned()])
        );
        assert_eq!(report.efficiency, None);
        // Either could be the input, so neither is drive.
        assert_eq!(report.drive_power, 0.0);
        let named = ledger
            .report(
                (0.0, 1.0),
                EfficiencyWindow::WholeRun,
                &EfficiencyOptions {
                    input: Some("vin".to_owned()),
                    load: None,
                },
            )
            .expect("the window is inside the run");
        assert_eq!(named.input, EfficiencyPick::Device("Vin".to_owned()));
        assert_eq!(named.drive_power, 1.0);
    }

    #[test]
    fn energy_that_does_not_balance_fails_the_checksum() {
        let mut ledger = ledger();
        ledger.energy[3][2] += 0.1;
        let report = ledger
            .report(
                (0.0, 1.0),
                EfficiencyWindow::WholeRun,
                &EfficiencyOptions::default(),
            )
            .expect("the window is inside the run");
        assert!((report.checksum - 0.1).abs() < 1e-12);
        assert!(!report.checksum_holds());
    }

    #[test]
    fn a_window_outside_the_run_is_refused() {
        let error = ledger()
            .report(
                (0.5, 2.0),
                EfficiencyWindow::Chosen,
                &EfficiencyOptions::default(),
            )
            .expect_err("the run ended at 1 s");
        assert!(error.contains("leaves the run"), "{error}");
    }
}
