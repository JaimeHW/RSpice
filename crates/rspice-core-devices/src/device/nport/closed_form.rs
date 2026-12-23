//! A network known by formulas at every frequency: a line, a pair of coupled
//! lines, or the end of one.
//!
//! The frequency-domain analyses read the formulas at the very frequency
//! they work at. A time-domain analysis needs an ordinary differential
//! equation, so there each piece of the network that is smooth gets a
//! passive rational model ([`vector_fitting::line`]) and
//! the line's own equations put the pieces together ([`Equations`]).
//!
//! **A line in time.** Take a line, or a mode of a pair, whose impedance at
//! DC is `R`, with voltage `V` and inward current `I` at an end, and with the
//! reflection `G = (Z - R)/(Z + R)` and the propagation factor `H`. The part
//! of the wave that the end itself sends back is
//!
//! ```text
//! g = G·(2V - g),
//! ```
//!
//! the wave it launches is `j = V + R·I - g`, and what arrives there is the
//! other end's, `V - R·I - g = H·j'`. These hold for every `Z(f)`, so the
//! only approximations are the models of `G` and `H`. The delay of `H` is one
//! ideal line that carries both directions: driven through its impedance by
//! `2w`, where `w` is `j` through the rational part of `H`, its end stands at
//! `p = w + w'(t - T)`.

use super::time_domain::{DELAY_LINE_OHMS, names};
use crate::NodeId;
use crate::device::microstrip::{CoupledMicrostrip, Microstrip, OpenEnd, Wave};
use num_complex::Complex64;
use rspice_core_base::abort_signal::AbortSignal;
use rspice_core_base::numerics::vector_fitting::{
    FitError,
    line::{Filter, LineModel, LineSamples, fit_line, fit_reflection, sample_points, scattering},
};
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

/// A network whose behaviour is a formula of the frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Formulas {
    /// A strip `length` metres long, port 1 to port 2.
    Line { strip: Microstrip, length: f64 },
    /// Two strips beside each other: port 1 to port 2, and port 4 to port 3,
    /// with ports 1 and 4 at one end.
    Pair {
        strips: CoupledMicrostrip,
        length: f64,
    },
    /// The open end of a strip.
    OpenEnd(OpenEnd),
}

/// Such a network and the reference resistances its scattering matrix is
/// given for.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedForm {
    formulas: Formulas,
    /// One for each port.
    reference_ohms: Vec<f64>,
    dc: Vec<f64>,
}

impl ClosedForm {
    pub fn new(formulas: Formulas) -> Self {
        let (reference_ohms, dc) = match &formulas {
            // At DC a line is a connection, and its end nothing.
            Formulas::Line { strip, .. } => {
                (vec![strip.low_impedance(); 2], vec![0.0, 1.0, 1.0, 0.0])
            }
            Formulas::Pair { strips, .. } => {
                let [even, odd] = strips.low_impedances();
                let mut dc = vec![0.0; 16];
                for (k, j) in [(0, 1), (1, 0), (2, 3), (3, 2)] {
                    dc[k * 4 + j] = 1.0;
                }
                (vec![(even * odd).sqrt(); 4], dc)
            }
            Formulas::OpenEnd(end) => (vec![end.low_impedance()], vec![1.0]),
        };
        Self {
            formulas,
            reference_ohms,
            dc,
        }
    }

    pub fn ports(&self) -> usize {
        self.reference_ohms.len()
    }

    pub fn reference_ohms(&self) -> &[f64] {
        &self.reference_ohms
    }

    pub fn dc(&self) -> &[f64] {
        &self.dc
    }

    /// The frequency the formulas reach.
    pub fn highest_frequency_hz(&self) -> f64 {
        match &self.formulas {
            Formulas::Line { strip, .. } => strip.highest_frequency_hz(),
            Formulas::Pair { strips, .. } => strips.highest_frequency_hz(),
            Formulas::OpenEnd(end) => end.highest_frequency_hz(),
        }
    }

    /// The scattering matrix at `frequency_hz`, by rows.
    pub fn at(&self, frequency_hz: f64) -> Vec<Complex64> {
        if frequency_hz == 0.0 {
            return self.dc.iter().map(|&s| Complex64::new(s, 0.0)).collect();
        }
        let r = self.reference_ohms[0];
        match &self.formulas {
            Formulas::Line { strip, length } => {
                let (near, across) = wave_scattering(strip.wave(frequency_hz), *length, r);
                vec![near, across, across, near]
            }
            Formulas::Pair { strips, length } => {
                let [even, odd] = strips
                    .waves(frequency_hz)
                    .map(|wave| wave_scattering(wave, *length, r));
                let own = |of: fn((Complex64, Complex64)) -> Complex64| (of(even) + of(odd)) / 2.0;
                let other =
                    |of: fn((Complex64, Complex64)) -> Complex64| (of(even) - of(odd)) / 2.0;
                let (near, across) = (own(|s| s.0), own(|s| s.1));
                let (near_other, across_other) = (other(|s| s.0), other(|s| s.1));
                let mut s = vec![Complex64::new(0.0, 0.0); 16];
                for k in 0..4 {
                    // Ports 1 and 4 stand at one end, 2 and 3 at the other.
                    let through = [1, 0, 3, 2][k];
                    let beside = [3, 2, 1, 0][k];
                    let diagonal = [2, 3, 0, 1][k];
                    s[k * 4 + k] = near;
                    s[k * 4 + through] = across;
                    s[k * 4 + beside] = near_other;
                    s[k * 4 + diagonal] = across_other;
                }
                s
            }
            Formulas::OpenEnd(end) => {
                let y = end.admittance(frequency_hz) * r;
                vec![(1.0 - y) / (1.0 + y)]
            }
        }
    }

    /// What the network's time-domain equations are made from.
    pub fn pieces(&self, abort: &dyn AbortSignal) -> Result<Pieces, FitError> {
        let points = sample_points();
        let (band_hz, lines, end) = match &self.formulas {
            Formulas::Line { strip, length } => {
                let band = strip.highest_frequency_hz();
                let model = line_model(
                    |f| strip.wave(f),
                    *length,
                    strip.low_impedance(),
                    band,
                    abort,
                )?;
                (band, vec![model], None)
            }
            Formulas::Pair { strips, length } => {
                let band = strips.highest_frequency_hz();
                let mut models = Vec::with_capacity(2);
                for (mode, ohms) in strips.low_impedances().into_iter().enumerate() {
                    models.push(line_model(
                        |f| strips.waves(f)[mode],
                        *length,
                        ohms,
                        band,
                        abort,
                    )?);
                }
                (band, models, None)
            }
            Formulas::OpenEnd(end) => {
                let band = end.highest_frequency_hz();
                let values: Vec<Complex64> = points.iter().map(|x| self.at(x * band)[0]).collect();
                let (filter, error) = fit_reflection(&values, abort)?;
                (band, Vec::new(), Some((filter, error)))
            }
        };
        Ok(Pieces {
            band_hz,
            lines,
            end,
        })
    }
}

/// The scattering entries of `length` metres of a line, referred to `r`.
fn wave_scattering(wave: Wave, length: f64, r: f64) -> (Complex64, Complex64) {
    let g = (wave.impedance - r) / (wave.impedance + r);
    let h = Complex64::from_polar((-wave.attenuation * length).exp(), -wave.phase * length);
    scattering(Complex64::new(g, 0.0), h)
}

/// The passive model of `length` metres of a line up to `band_hz`.
fn line_model(
    wave: impl Fn(f64) -> Wave,
    length: f64,
    r: f64,
    band_hz: f64,
    abort: &dyn AbortSignal,
) -> Result<LineModel, FitError> {
    let waves: Vec<Wave> = sample_points().iter().map(|x| wave(x * band_hz)).collect();
    let of = |value: &dyn Fn(&Wave) -> f64| waves.iter().map(value).collect::<Vec<f64>>();
    fit_line(
        &LineSamples {
            reflection: &of(&|wave| (wave.impedance - r) / (wave.impedance + r)),
            loss: &of(&|wave| wave.attenuation * length),
            phase: &of(&|wave| wave.phase * length),
        },
        abort,
    )
}

/// The passive models of a network's smooth pieces, in frequencies of
/// `band_hz`.
#[derive(Debug, Clone, PartialEq)]
pub struct Pieces {
    pub band_hz: f64,
    /// A line's, or the even and the odd mode's.
    pub lines: Vec<LineModel>,
    /// An open end's reflection, and its largest error.
    pub end: Option<(Filter, f64)>,
}

/// A row or a column of the circuit's equations: a node's, or a branch's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    Node(NodeId),
    Branch(NodeId),
}

/// A network's equations in time, as constant coefficients.
///
/// Its nodes are its states, each with a grounded capacitance
/// ([`Self::capacitance`]), and the waves it launches.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Equations {
    pub entries: Vec<(Unknown, Unknown, f64)>,
    pub states: Vec<NodeId>,
    /// The nodes without a capacitance.
    pub waves: Vec<NodeId>,
    pub lines: Vec<IdealLine>,
    /// Each state's capacitance, in farads.
    pub capacitance: f64,
}

/// An ideal line of [`DELAY_LINE_OHMS`] between two nodes, that carries both
/// directions.
#[derive(Debug, Clone, PartialEq)]
pub struct IdealLine {
    pub name: String,
    pub ends: [NodeId; 2],
    pub delay_s: f64,
    /// Whether a filter feeds it, so that its waves have no corners.
    pub smooth: bool,
}

/// A weighted sum of unknowns.
type Sum = Vec<(Unknown, f64)>;

impl Equations {
    /// The equations of `network` made of `pieces`, between ports of these
    /// `terminals` and `branches`. `node` makes the node of a name.
    pub fn new(
        name: &str,
        network: &ClosedForm,
        pieces: &Pieces,
        terminals: &[(NodeId, NodeId)],
        branches: &[NodeId],
        mut node: impl FnMut(String) -> NodeId,
    ) -> Self {
        let mut equations = Self {
            capacitance: 1.0 / (TAU * pieces.band_hz),
            ..Self::default()
        };
        for (&(pos, neg), &branch) in terminals.iter().zip(branches) {
            equations.add(Unknown::Node(pos), &[(Unknown::Branch(branch), 1.0)], 1.0);
            equations.add(Unknown::Node(neg), &[(Unknown::Branch(branch), 1.0)], -1.0);
        }
        // A sum over ports: its voltage and its inward current.
        let across = |ports: &[(usize, f64)]| -> (Sum, Sum) {
            let mut voltage = Sum::new();
            let mut current = Sum::new();
            for &(port, weight) in ports {
                let (pos, neg) = terminals[port];
                voltage.push((Unknown::Node(pos), weight));
                voltage.push((Unknown::Node(neg), -weight));
                current.push((Unknown::Branch(branches[port]), weight));
            }
            (voltage, current)
        };
        match &network.formulas {
            Formulas::Line { strip, .. } => {
                let ends = [across(&[(0, 1.0)]), across(&[(1, 1.0)])];
                let model = &pieces.lines[0];
                let r = strip.low_impedance();
                equations.line(name, model, r, ends, [0, 1], branches, &mut node);
            }
            Formulas::Pair { strips, .. } => {
                for (mode, r) in strips.low_impedances().into_iter().enumerate() {
                    let sign = [FRAC_1_SQRT_2, -FRAC_1_SQRT_2][mode];
                    let ends =
                        [[0, 3], [1, 2]].map(|[a, b]| across(&[(a, FRAC_1_SQRT_2), (b, sign)]));
                    let rows = [[0, 1], [3, 2]][mode];
                    let model = &pieces.lines[mode];
                    equations.line(name, model, r, ends, rows, branches, &mut node);
                }
            }
            Formulas::OpenEnd(_) => {
                if let Some((filter, _)) = &pieces.end {
                    let r = network.reference_ohms[0];
                    let (voltage, current) = across(&[(0, 1.0)]);
                    let mut incident = voltage.clone();
                    incident.extend(scaled(&current, r));
                    let states = equations.filter(name, 0, 0, filter, &incident, &mut node);
                    let row = Unknown::Branch(branches[0]);
                    equations.add(row, &voltage, 1.0);
                    equations.add(row, &current, -r);
                    equations.add(row, &states, -1.0);
                    equations.add(row, &incident, -filter.d);
                }
            }
        }
        equations
    }

    /// The longest delay of its ideal lines, in seconds.
    pub fn longest_delay(&self) -> Option<f64> {
        self.lines.iter().map(|line| line.delay_s).reduce(f64::max)
    }

    /// Add `weight·sum` to `row`; ground has no row and no column.
    fn add(&mut self, row: Unknown, sum: &[(Unknown, f64)], weight: f64) {
        if row == Unknown::Node(0) {
            return;
        }
        let present = sum
            .iter()
            .filter(|(column, value)| *column != Unknown::Node(0) && *value != 0.0);
        self.entries
            .extend(present.map(|&(column, value)| (row, column, weight * value)));
    }

    /// The states of `filter` driven by `input`, and their weighted sum: its
    /// output but for its direct part. They are states `first + 1` and on of
    /// port `port`.
    fn filter(
        &mut self,
        name: &str,
        port: usize,
        first: usize,
        filter: &Filter,
        input: &[(Unknown, f64)],
        node: &mut impl FnMut(String) -> NodeId,
    ) -> Sum {
        let (a, b) = filter.realisation();
        let states: Vec<NodeId> = (1..=filter.order())
            .map(|state| node(names::state(name, port + 1, first + state)))
            .collect();
        for (index, &state) in states.iter().enumerate() {
            let row = Unknown::Node(state);
            for (&other, &value) in states.iter().zip(&a[index]) {
                self.add(row, &[(Unknown::Node(other), value)], -1.0);
            }
            self.add(row, input, -b[index]);
        }
        self.states.extend(&states);
        states
            .into_iter()
            .zip(&filter.c)
            .map(|(state, &c)| (Unknown::Node(state), c))
            .collect()
    }

    /// A line's equations, between `ends` that each have a voltage and an
    /// inward current, on the branch rows of ports `rows`.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        name: &str,
        model: &LineModel,
        r: f64,
        ends: [(Sum, Sum); 2],
        rows: [usize; 2],
        branches: &[NodeId],
        node: &mut impl FnMut(String) -> NodeId,
    ) {
        let reflection = &model.reflection;
        let delay_s = model.delay * self.capacitance;
        let mut launched = Vec::with_capacity(2);
        let mut arrivals = Vec::with_capacity(2);
        for ((voltage, current), port) in ends.iter().zip(rows) {
            // g = (c·x + 2·d·V)/(1 + d), and x is driven by 2V - g.
            let order = reflection.order();
            let mut g: Sum = (1..=order)
                .zip(&reflection.c)
                .map(|(state, &c)| {
                    let state = node(names::state(name, port + 1, state));
                    (Unknown::Node(state), c / (1.0 + reflection.d))
                })
                .collect();
            g.extend(scaled(voltage, 2.0 * reflection.d / (1.0 + reflection.d)));
            let mut input = scaled(voltage, 2.0);
            input.extend(scaled(&g, -1.0));
            self.filter(name, port, 0, reflection, &input, node);

            let j = node(names::state(
                name,
                port + 1,
                order + model.through.order() + 1,
            ));
            self.waves.push(j);
            let launch = [(Unknown::Node(j), 1.0)];
            let row = Unknown::Node(j);
            self.add(row, &launch, 1.0);
            self.add(row, voltage, -1.0);
            self.add(row, current, -r);
            self.add(row, &g, 1.0);
            let mut w = self.filter(name, port, order, &model.through, &launch, node);
            w.push((Unknown::Node(j), model.through.d));
            launched.push(w);

            let mut arriving = voltage.clone();
            arriving.extend(scaled(current, -r));
            arriving.extend(scaled(&g, -1.0));
            arrivals.push(arriving);
        }
        if delay_s > 0.0 {
            let ends = rows.map(|port| {
                node(names::state(
                    name,
                    port + 1,
                    reflection.order() + model.through.order() + 2,
                ))
            });
            for (end, &p) in ends.iter().enumerate() {
                let row = Unknown::Node(p);
                self.add(row, &[(row, 1.0)], 1.0 / DELAY_LINE_OHMS);
                self.add(row, &launched[end], -2.0 / DELAY_LINE_OHMS);
                let branch = Unknown::Branch(branches[rows[end]]);
                self.add(branch, &arrivals[end], 1.0);
                self.add(branch, &[(row, 1.0)], -1.0);
                self.add(branch, &launched[end], 1.0);
            }
            self.waves.extend(ends);
            self.lines.push(IdealLine {
                name: names::line(name, (rows[0] + 1, rows[1] + 1, 1)),
                ends,
                delay_s,
                smooth: model.through.order() > 0,
            });
        } else {
            for (end, arriving) in arrivals.iter().enumerate() {
                let branch = Unknown::Branch(branches[rows[end]]);
                self.add(branch, arriving, 1.0);
                self.add(branch, &launched[1 - end], -1.0);
            }
        }
    }
}

fn scaled(sum: &[(Unknown, f64)], by: f64) -> Sum {
    sum.iter()
        .map(|&(unknown, value)| (unknown, value * by))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::microstrip::{Dispersion, OpenEndFormulas, StaticFormulas, Substrate};
    use rspice_core_base::abort_signal::NoAbort;
    use std::collections::HashMap;

    const ALUMINA: Substrate = Substrate {
        permittivity: 9.8,
        height: 1e-3,
        loss_tangent: 2e-4,
        metal_thickness: 35e-6,
        resistivity: 0.022e-6,
        roughness: 0.15e-6,
    };
    const FR4: Substrate = Substrate {
        permittivity: 4.5,
        loss_tangent: 0.02,
        ..ALUMINA
    };

    fn strip(substrate: Substrate, width: f64) -> Microstrip {
        Microstrip::new(
            substrate,
            width,
            StaticFormulas::HammerstadJensen,
            Dispersion::KirschningJansen,
        )
    }

    fn line(substrate: Substrate, width: f64, length: f64) -> ClosedForm {
        let strip = strip(substrate, width);
        ClosedForm::new(Formulas::Line { strip, length })
    }

    fn pair(substrate: Substrate, width: f64, gap: f64, length: f64) -> ClosedForm {
        let strips = CoupledMicrostrip::new(
            substrate,
            width,
            gap,
            StaticFormulas::HammerstadJensen,
            Dispersion::KirschningJansen,
        );
        ClosedForm::new(Formulas::Pair { strips, length })
    }

    /// Solve `a·x = b` by elimination with row pivoting.
    fn solve(mut a: Vec<Vec<Complex64>>, mut b: Vec<Complex64>) -> Vec<Complex64> {
        let n = b.len();
        for k in 0..n {
            let pivot = (k..n)
                .max_by(|&i, &j| a[i][k].norm().total_cmp(&a[j][k].norm()))
                .unwrap();
            a.swap(k, pivot);
            b.swap(k, pivot);
            for i in k + 1..n {
                let factor = a[i][k] / a[k][k];
                let (above, below) = a.split_at_mut(i);
                for (entry, &by) in below[0][k..].iter_mut().zip(&above[k][k..]) {
                    *entry -= factor * by;
                }
                let by = b[k];
                b[i] -= factor * by;
            }
        }
        for k in (0..n).rev() {
            let known: Complex64 = (k + 1..n).map(|j| a[k][j] * b[j]).sum();
            b[k] = (b[k] - known) / a[k][k];
        }
        b
    }

    /// The voltages and inward currents of the ports of `network`'s equations
    /// in time at `frequency`, with each port behind `ohms` and a source of
    /// 2 V at port `driven`.
    fn ports_in_time(
        network: &ClosedForm,
        pieces: &Pieces,
        frequency: f64,
        ohms: f64,
        driven: usize,
    ) -> Vec<(Complex64, Complex64)> {
        let n = network.ports();
        let terminals: Vec<(NodeId, NodeId)> = (1..=n).map(|port| (port, 0)).collect();
        let branches: Vec<NodeId> = (1..=n).collect();
        let mut named = HashMap::new();
        let equations = Equations::new("A1", network, pieces, &terminals, &branches, |name| {
            let next = n + 1 + named.len();
            *named.entry(name).or_insert(next)
        });
        let nodes = n + named.len();
        let place = |unknown: Unknown| match unknown {
            Unknown::Node(node) => node - 1,
            Unknown::Branch(branch) => nodes + branch - 1,
        };
        let zero = Complex64::new(0.0, 0.0);
        let mut a = vec![vec![zero; nodes + n]; nodes + n];
        let mut b = vec![zero; nodes + n];
        for &(row, column, value) in &equations.entries {
            a[place(row)][place(column)] += value;
        }
        let s = Complex64::new(0.0, TAU * frequency);
        for &state in &equations.states {
            a[state - 1][state - 1] += s * equations.capacitance;
        }
        for line in &equations.lines {
            // The two ends' admittances of an ideal line.
            let turn = TAU * frequency * line.delay_s;
            let own = Complex64::new(0.0, -turn.cos() / turn.sin()) / DELAY_LINE_OHMS;
            let other = Complex64::new(0.0, 1.0 / turn.sin()) / DELAY_LINE_OHMS;
            let [near, far] = line.ends.map(|node| node - 1);
            a[near][near] += own;
            a[far][far] += own;
            a[near][far] += other;
            a[far][near] += other;
        }
        for (port, row) in a.iter_mut().enumerate().take(n) {
            row[port] += 1.0 / ohms;
        }
        b[driven] = Complex64::new(2.0 / ohms, 0.0);
        let x = solve(a, b);
        (0..n).map(|port| (x[port], x[nodes + port])).collect()
    }

    /// What a length of line does to a wave.
    struct Exact {
        near: Complex64,
        across: Complex64,
        loss: f64,
        phase: f64,
    }

    /// The formulas' answer for `length` metres of `wave`, referred to `r`.
    fn exact(wave: Wave, length: f64, r: f64) -> Exact {
        let (near, across) = wave_scattering(wave, length, r);
        Exact {
            near,
            across,
            loss: wave.attenuation * length,
            phase: wave.phase * length,
        }
    }

    /// Some of the points the fit reports its errors at, and one above the
    /// band.
    fn checked_points() -> impl Iterator<Item = f64> {
        sample_points().into_iter().step_by(17).chain([3.0])
    }

    /// Check `model` at the ends of one mode, whose waves are `incoming` and
    /// `outgoing`: it is the model's scattering to rounding, and the formulas'
    /// `exact` within the errors the model reports.
    fn check_mode(
        model: &LineModel,
        x: f64,
        exact: &Exact,
        incoming: [Complex64; 2],
        outgoing: [Complex64; 2],
        what: &str,
    ) {
        let (near, across) = scattering(model.reflection.at(x), model.propagation(x));
        let errors = model.report.errors(x, exact.loss, exact.phase);
        for end in 0..2 {
            let (own, other) = (incoming[end], incoming[1 - end]);
            let own_error = (outgoing[end] - near * own - across * other).norm();
            assert!(own_error < 1e-9, "{what} at {x}: {own_error} off its model");
            let Some([near, across]) = errors else {
                continue;
            };
            let error = (outgoing[end] - exact.near * own - exact.across * other).norm();
            let allowed = near * own.norm() + across * other.norm();
            assert!(
                error <= allowed * (1.0 + 1e-9),
                "{what} at {x}: {error} off the formulas, past {allowed}"
            );
        }
    }

    #[test]
    fn a_lines_equations_in_time_are_its_formulas() {
        for (name, substrate, width, length) in [
            ("alumina, 0.1 mm", ALUMINA, 1e-3, 1e-4),
            ("alumina, 1 mm", ALUMINA, 1e-3, 1e-3),
            ("alumina, 10 mm", ALUMINA, 1e-3, 1e-2),
            ("FR4, 100 mm", FR4, 1.9e-3, 1e-1),
        ] {
            let network = line(substrate, width, length);
            let pieces = network.pieces(&NoAbort).unwrap();
            let r = network.reference_ohms()[0];
            for x in checked_points() {
                let frequency = x * pieces.band_hz;
                let exact = exact(strip(substrate, width).wave(frequency), length, r);
                for driven in [0, 1] {
                    let ports = ports_in_time(&network, &pieces, frequency, 50.0, driven);
                    let wave =
                        |sign: f64| [0, 1].map(|k| (ports[k].0 + ports[k].1 * (sign * r)) / 2.0);
                    check_mode(&pieces.lines[0], x, &exact, wave(1.0), wave(-1.0), name);
                }
            }
        }
    }

    #[test]
    fn a_pairs_equations_in_time_are_its_two_modes() {
        let network = pair(ALUMINA, 1e-3, 0.5e-3, 5e-3);
        let Formulas::Pair { strips, length } = network.formulas else {
            unreachable!("the network is a pair");
        };
        let pieces = network.pieces(&NoAbort).unwrap();
        for x in checked_points() {
            let frequency = x * pieces.band_hz;
            for driven in 0..4 {
                let ports = ports_in_time(&network, &pieces, frequency, 50.0, driven);
                for (mode, r) in strips.low_impedances().into_iter().enumerate() {
                    let exact = exact(strips.waves(frequency)[mode], length, r);
                    let sign = [1.0, -1.0][mode];
                    let wave = |way: f64| {
                        [[0, 3], [1, 2]].map(|[one, other]| {
                            let of = |k: usize| ports[k].0 + ports[k].1 * (way * r);
                            (of(one) + of(other) * sign) / 8.0_f64.sqrt()
                        })
                    };
                    let what = ["even mode", "odd mode"][mode];
                    check_mode(&pieces.lines[mode], x, &exact, wave(1.0), wave(-1.0), what);
                }
            }
        }
    }

    #[test]
    fn an_open_ends_equations_in_time_are_its_formulas() {
        let end = OpenEnd::new(strip(ALUMINA, 1e-3), OpenEndFormulas::Kirschning);
        let network = ClosedForm::new(Formulas::OpenEnd(end));
        let pieces = network.pieces(&NoAbort).unwrap();
        let (_, error) = pieces.end.clone().unwrap();
        let r = network.reference_ohms()[0];
        for x in sample_points().into_iter().step_by(17) {
            let [(v, i)] = ports_in_time(&network, &pieces, x * pieces.band_hz, r, 0)[..] else {
                unreachable!("an open end has one port");
            };
            // The source sends in 1 V.
            let off = ((v - i * r) / 2.0 - network.at(x * pieces.band_hz)[0]).norm();
            assert!(off <= error * (1.0 + 1e-9), "{x}: {off} past {error}");
        }
    }

    /// The model in time is no worse than the formulas it stands for, from
    /// 0.1 to 10 GHz over a substrate of 1 mm: Kirschning and Jansen state
    /// 0.6 % for the permittivity, which is 0.3 % of the delay, and a line's
    /// loss is taken to be known to 2 %, or to 0.01 dB. Below 1 GHz the phase
    /// may be off by what it may be off there: a causal line with FR4's
    /// losses has a delay that falls with frequency, which the formulas leave
    /// out.
    #[test]
    fn a_line_in_time_is_as_good_as_its_formulas() {
        const DB_PER_NEPER: f64 = 8.685_889_638;
        for (name, substrate, width) in [("alumina", ALUMINA, 1e-3), ("FR4", FR4, 1.9e-3)] {
            for length in [0.01, 0.02, 0.05, 0.1, 0.3, 1.0] {
                let network = line(substrate, width, length);
                let pieces = network.pieces(&NoAbort).unwrap();
                let model = &pieces.lines[0];
                let r = network.reference_ohms()[0];
                for k in 0..=60 {
                    let frequency = 1e8 * 100.0_f64.powf(f64::from(k) / 60.0);
                    let x = frequency / pieces.band_hz;
                    let wave = strip(substrate, width).wave(frequency);
                    let exact = exact(wave, length, r);
                    let across = scattering(model.reflection.at(x), model.propagation(x)).1;
                    let ratio = across / exact.across;
                    let (loss, turn) = (ratio.norm().ln().abs(), ratio.arg().abs());
                    let may_lose = (0.02 * exact.loss).max(0.01 / DB_PER_NEPER);
                    let may_turn = 0.003 * exact.phase * (1e9 / frequency).max(1.0);
                    assert!(
                        loss <= may_lose && turn <= may_turn,
                        "{name}, {length} m at {frequency} Hz: {loss} Np of {may_lose}, \
                         {turn} rad of {may_turn}"
                    );
                }
            }
        }
    }

    /// Lengths out of a scan of 239 for each board: the first four are where
    /// a search that took the frequencies it looks at for evenly spaced had
    /// let through a gain of up to 9e-5, and the last is the only one from
    /// 10 mm to 1 m whose errors are over the ones aimed for, by a twentieth.
    #[test]
    fn a_line_in_time_is_passive_where_a_scan_found_it_was_not() {
        for (substrate, width, length) in [
            (ALUMINA, 1e-3, 0.760_949_668_545_987_8e-3),
            (ALUMINA, 1e-3, 1.941_491_945_743_880_6e-3),
            (ALUMINA, 1e-3, 96.172_487_111_529_65e-3),
            (FR4, 1.9e-3, 3.101_168_926_574_778_6e-3),
            (FR4, 1.9e-3, 733.746_797_065_138_1e-3),
        ] {
            let network = line(substrate, width, length);
            let pieces = network.pieces(&NoAbort).unwrap();
            let model = &pieces.lines[0];
            // The limit is kept with a margin that falls with the square of
            // the frequency. Below a hundredth of the band it is under what
            // rounding makes of a sum, and nothing there is sharp.
            for k in 0..=20_000 {
                let x = 1e-2 * 1e6_f64.powf(f64::from(k) / 20_000.0);
                let (near, across) = scattering(model.reflection.at(x), model.propagation(x));
                let gain = (near + across).norm().max((near - across).norm());
                assert!(gain <= 1.0, "{length} m at {x} of the band: {gain}");
            }
            let r = network.reference_ohms()[0];
            for x in sample_points() {
                let wave = strip(substrate, width).wave(x * pieces.band_hz);
                let exact = exact(wave, length, r);
                let Some([_, may]) = model.report.errors(x, exact.loss, exact.phase) else {
                    continue;
                };
                let across = scattering(model.reflection.at(x), model.propagation(x)).1;
                let error = (across - exact.across).norm();
                assert!(
                    error <= may * (1.0 + 1e-9),
                    "{length} m at {x} of the band: {error} past {may}"
                );
            }
        }
    }

    /// What one strip of a pair passes to the other is the difference of the
    /// two modes, whose delays differ by little: a small error in each is a
    /// larger one in it.
    #[test]
    fn a_pairs_crosstalk_in_time_is_its_formulas() {
        for (substrate, width, gap, length) in
            [(ALUMINA, 1e-3, 0.5e-3, 1e-2), (FR4, 1.9e-3, 0.3e-3, 1e-1)]
        {
            let network = pair(substrate, width, gap, length);
            let Formulas::Pair { strips, .. } = network.formulas else {
                unreachable!("the network is a pair");
            };
            let pieces = network.pieces(&NoAbort).unwrap();
            let r = network.reference_ohms()[0];
            for x in checked_points().filter(|&x| x <= 1.0) {
                let frequency = x * pieces.band_hz;
                // A mode's errors are given for its own impedance. Referred
                // to another they grow by no more than the two's ratio.
                let mut may = 0.0;
                for (mode, own) in strips.low_impedances().into_iter().enumerate() {
                    let exact = exact(strips.waves(frequency)[mode], length, own);
                    let errors = pieces.lines[mode].report.errors(x, exact.loss, exact.phase);
                    let [near, across] = errors.expect("these pairs are followed over the band");
                    may += (own / r).max(r / own) * (near + across) / 2.0;
                }
                let exact = network.at(frequency);
                let ports = ports_in_time(&network, &pieces, frequency, r, 0);
                for (port, what) in [(2, "far"), (3, "near")] {
                    // The source sends in 1 V.
                    let (v, i) = ports[port];
                    let error = ((v - i * r) / 2.0 - exact[port * 4]).norm();
                    assert!(
                        error <= may + 1e-9,
                        "{what} end of {length} m at {frequency} Hz: {error} past {may}"
                    );
                }
            }
        }
    }

    /// The scattering matrix of a pair is its two modes': alike and opposed
    /// waves into the strips leave as the even and the odd mode do.
    #[test]
    fn a_pairs_matrix_is_its_two_modes() {
        let network = pair(ALUMINA, 1e-3, 0.5e-3, 5e-3);
        let Formulas::Pair { strips, length } = network.formulas else {
            unreachable!("the network is a pair");
        };
        let r = network.reference_ohms()[0];
        for frequency in [1e8, 3e9, 2e10] {
            let s = network.at(frequency);
            for (wave, sign) in strips.waves(frequency).into_iter().zip([1.0, -1.0]) {
                let (near, across) = wave_scattering(wave, length, r);
                // Ports 1 and 4 at one end, 2 and 3 at the other.
                let into = [1.0, 0.0, 0.0, sign];
                let out = [near, across, across * sign, near * sign];
                for (k, wanted) in out.into_iter().enumerate() {
                    let got: Complex64 = (0..4).map(|j| s[k * 4 + j] * into[j]).sum();
                    assert!(
                        (got - wanted).norm() < 1e-14,
                        "port {}: {got}, not {wanted}",
                        k + 1
                    );
                }
            }
        }
    }

    /// Ports 1 and 4 stand at one end of a pair. Two strips far apart leave
    /// each other alone, and each is the single strip.
    #[test]
    fn strips_far_apart_are_two_lines() {
        // A pair's metal has a thickness of its own formulas.
        let bare = Substrate {
            metal_thickness: 0.0,
            ..ALUMINA
        };
        let single = line(bare, 1e-3, 1e-2);
        let apart = pair(bare, 1e-3, 0.1, 1e-2);
        // What couples the strips in the formulas falls as ten times the
        // square of the height over the gap.
        const COUPLING: f64 = 10.0 / (100.0 * 100.0);
        let ratio = apart.reference_ohms()[0] / single.reference_ohms()[0];
        assert!((ratio - 1.0).abs() < COUPLING, "{ratio}");
        for frequency in [1e8, 1e9, 1e10] {
            let (alone, s) = (single.at(frequency), apart.at(frequency));
            for (k, j, wanted) in [
                (0, 0, alone[0]),
                (0, 1, alone[1]),
                (3, 2, alone[1]),
                (0, 2, Complex64::new(0.0, 0.0)),
                (0, 3, Complex64::new(0.0, 0.0)),
            ] {
                let off = (s[k * 4 + j] - wanted).norm();
                assert!(off < COUPLING, "S{}{} at {frequency}: {off}", k + 1, j + 1);
            }
        }
    }

    #[test]
    fn every_network_starts_from_its_dc() {
        let end = OpenEnd::new(strip(FR4, 1.9e-3), OpenEndFormulas::Hammerstad);
        for network in [
            line(FR4, 1.9e-3, 0.1),
            pair(FR4, 1.9e-3, 0.3e-3, 0.1),
            ClosedForm::new(Formulas::OpenEnd(end)),
        ] {
            for (at, &dc) in network.at(1e-3).iter().zip(network.dc()) {
                assert!((at - dc).norm() < 1e-6, "{at} is not {dc}");
            }
        }
    }
}
