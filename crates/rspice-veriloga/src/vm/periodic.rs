//! Operators with state evaluated at outputs a periodic solver supplies.
//!
//! Harmonic balance carries every `idt`, `idtmod`, `laplace_*` and `absdelay`
//! site, and every `ddt` site that is not the derivative of a charge the
//! module contributes, as unknowns of its own: the site's output is a waveform the solver owns, tied
//! to the site's input by the operator's transfer at each harmonic. To build
//! that system it needs, at every collocation sample, the module's residual
//! with each output held at a supplied value, each site's input there, and the
//! exact partials of both.
//!
//! A [`PeriodicOperatorFrame`] installed on a context supplies the outputs and
//! records the inputs. A site's primal instruction records its input (and its
//! initial condition or delay) and pushes the supplied output; it touches no
//! operator state. A site's derivative instruction records the input's
//! derivative along the column the running program differentiates, and pushes
//! the output's tangent: one for the seeded site, zero for every other.
//!
//! Forward-mode derivative programs are linear in their tangents, so an
//! evaluation with no seed gives the partials with every output held, and the
//! difference of a seeded evaluation from it gives the partials with respect
//! to the seeded output — on the residual, through the stamp, and on every
//! other site's input, through its record.

use crate::derivative_rules::SHADOW_MARKER;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A derivative direction of the compiled model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Axis {
    /// A node voltage, as the unified node index (terminals, then internal
    /// nodes).
    Node(usize),
    /// A branch-current unknown.
    Branch(usize),
    /// The tangent of noise process `process_id`.
    Noise(usize),
}

/// The axis a variable's assignment differentiates along, read from the
/// derivative-shadow name the compiler gives it (`x @d3`, `x @dI0`, `x @dN2`,
/// `a @d1[0]`): a higher-order shadow is a derivative along its last axis.
/// `None` for an operating-point value and for the limiter-correction shadow
/// (`x @dL`), which no small-signal or periodic column exports.
pub(crate) fn shadow_axis(name: &str) -> Option<Axis> {
    let (_, suffix) = name.rsplit_once(SHADOW_MARKER)?;
    let suffix = suffix.split_once('[').map_or(suffix, |(head, _)| head);
    let (axis, digits): (fn(usize) -> Axis, &str) = match suffix.strip_prefix('I') {
        Some(digits) => (Axis::Branch, digits),
        None => match suffix.strip_prefix('N') {
            Some(digits) => (Axis::Noise, digits),
            None => (Axis::Node, suffix),
        },
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(axis)
}

/// The family of an operator a periodic solver carries as its own unknowns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeriodicOperatorKind {
    /// `idt(expr, ic)`: `1/(jω)` at each harmonic, its DC term fixed by `ic`.
    Integral,
    /// A rational `laplace_*` filter: `H(jω)` at each harmonic.
    Laplace,
    /// `absdelay(expr, td)`: `e^{-jωτ}` at each harmonic.
    Delay,
    /// `ddt(expr)` the residual cannot carry as the derivative of a charge it
    /// contributes: `jω` at each harmonic.
    Derivative,
    /// `idtmod(expr, ic, modulus, offset)`: its unwrapped integral is supplied
    /// as an `idt`'s output is, and the site pushes it wrapped into
    /// `[offset, offset + modulus)` (LRM 2.4 section 4.5.5).
    WrappedIntegral,
    /// A sampled `zi_*` filter: its output is supplied, held or on a ramp
    /// between two samples. It gives no tangents: a solver reads its input's
    /// partials, and those in its output, as differences.
    Sampled,
}

/// One operator site, by family and the slot its instructions address: the
/// integration slot of an `idt`, the filter of a `laplace_*` or `zi_*`, the buffer of an
/// `absdelay`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeriodicOperatorSite {
    pub kind: PeriodicOperatorKind,
    pub slot: usize,
}

/// A derivative column of the compiled model: a node (terminals, then
/// internal nodes) or a branch-current unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeriodicOperatorAxis {
    Node(usize),
    Branch(usize),
}

/// What one evaluation under a frame saw, indexed like the frame's sites.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeriodicOperatorRecord {
    /// The input each site's primal instruction saw.
    pub inputs: Vec<Option<f64>>,
    /// The initial condition each `idt` site's primal instruction saw.
    pub initial_conditions: Vec<Option<f64>>,
    /// The delay each `absdelay` site's primal instruction saw.
    pub delays: Vec<Option<f64>>,
    /// `d input / d axis` for each site along each column a derivative
    /// program evaluated it.
    pub input_partials: BTreeMap<(usize, PeriodicOperatorAxis), f64>,
    /// `d input / d n` for each site along the unit train `n` of each noise
    /// process, by its `process_id`, a noise gain evaluated it for.
    pub noise_partials: BTreeMap<(usize, usize), f64>,
    /// Sites whose initial condition or delay has a nonzero derivative along
    /// an unknown.
    pub dependent_parameters: Vec<bool>,
    /// A site whose initial condition, modulus or delay a noise process moves.
    pub noisy_parameter: Option<usize>,
    /// `d initial condition / d axis` for each `idt` site along each column
    /// a derivative program found it nonzero: the condition's derivative,
    /// for the DC row LRM 2.4 section 4.5.4 gives an `idt`, whose output its
    /// initial condition fixes.
    pub initial_condition_partials: BTreeMap<(usize, PeriodicOperatorAxis), f64>,
}

/// Supplied outputs and the record of one evaluation.
#[derive(Clone, Debug)]
pub(crate) struct PeriodicOperatorFrame {
    sites: Arc<[PeriodicOperatorSite]>,
    /// How many of the sites, from the first, the analysis solves an equation
    /// of. What a noise process adds to the input of one of them drives that
    /// equation; the output of any other is only supplied, and a noise gain
    /// goes through it as it does without a frame.
    solved: usize,
    outputs: Vec<f64>,
    seed: Option<usize>,
    /// Whether the instance evaluates under this frame on the interpreter
    /// rather than its compiled code: only the frame oracle's interpreted
    /// twin does.
    #[cfg(feature = "frame-oracle")]
    interpreted: bool,
    /// Whether an `idtmod` site wraps its supplied integral; off, it pushes
    /// the integral itself, so a caller can read the module on either side
    /// of a wrap.
    wraps: bool,
    pub(crate) record: PeriodicOperatorRecord,
}

impl PeriodicOperatorFrame {
    pub(crate) fn new(sites: Arc<[PeriodicOperatorSite]>) -> Self {
        let count = sites.len();
        Self {
            sites,
            solved: count,
            outputs: vec![0.0; count],
            seed: None,
            #[cfg(feature = "frame-oracle")]
            interpreted: false,
            wraps: true,
            record: PeriodicOperatorRecord::empty(count),
        }
    }

    /// See [`Self::interpreted`](PeriodicOperatorFrame#structfield.interpreted).
    #[cfg(feature = "frame-oracle")]
    pub(crate) fn interpreted(&self) -> bool {
        self.interpreted
    }

    #[cfg(feature = "frame-oracle")]
    pub(crate) fn set_interpreted(&mut self, interpreted: bool) {
        self.interpreted = interpreted;
    }

    /// Supply the outputs and the seeded site for the next evaluation, and
    /// clear the record.
    pub(crate) fn prepare(&mut self, outputs: &[f64], seed: Option<usize>) {
        self.outputs.clear();
        self.outputs.extend_from_slice(outputs);
        self.outputs.resize(self.sites.len(), 0.0);
        self.seed = seed.filter(|&site| site < self.sites.len());
        self.record = PeriodicOperatorRecord::empty(self.sites.len());
    }

    /// Whether `idtmod` sites wrap their supplied integrals from now on.
    pub(crate) fn set_wrapping(&mut self, wraps: bool) {
        self.wraps = wraps;
    }

    /// The value an `idtmod` site pushes for the supplied integral `value`.
    pub(crate) fn wrapped(
        &self,
        value: f64,
        modulus: f64,
        offset: f64,
    ) -> Result<f64, &'static str> {
        if !self.wraps {
            return Ok(value);
        }
        rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO
            .wrapped_value(value, modulus, offset)
    }

    pub(crate) fn site(&self, kind: PeriodicOperatorKind, slot: usize) -> Option<usize> {
        self.sites
            .iter()
            .position(|site| site.kind == kind && site.slot == slot)
    }

    /// The site a noise process stops at, if the analysis solves its equation
    /// (see [`Self::solved`](PeriodicOperatorFrame#structfield.solved)).
    pub(crate) fn solved_site(&self, kind: PeriodicOperatorKind, slot: usize) -> Option<usize> {
        self.site(kind, slot).filter(|&site| site < self.solved)
    }

    /// See [`Self::solved`](PeriodicOperatorFrame#structfield.solved).
    pub(crate) fn solve_first(&mut self, sites: usize) {
        self.solved = sites.min(self.sites.len());
    }

    /// The output supplied for `site`.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    pub(crate) fn output(&self, site: usize) -> f64 {
        self.outputs[site]
    }

    /// Record a primal evaluation of `site` and return its supplied output.
    pub(crate) fn primal(
        &mut self,
        site: usize,
        input: f64,
        initial_condition: Option<f64>,
        delay: Option<f64>,
    ) -> f64 {
        self.record.inputs[site] = Some(input);
        if initial_condition.is_some() {
            self.record.initial_conditions[site] = initial_condition;
        }
        if delay.is_some() {
            self.record.delays[site] = delay;
        }
        self.outputs[site]
    }

    /// Record a first derivative of `site` along `column` and return the
    /// output's tangent.
    pub(crate) fn derivative(
        &mut self,
        site: usize,
        column: DerivativeColumn,
        input_derivative: f64,
        parameter_derivative: f64,
    ) -> f64 {
        match column {
            DerivativeColumn::Unknown(axis) => {
                self.record
                    .input_partials
                    .insert((site, axis), input_derivative);
            }
            DerivativeColumn::Noise(process) => {
                self.record
                    .noise_partials
                    .insert((site, process), input_derivative);
                if parameter_derivative != 0.0 {
                    self.record.noisy_parameter = Some(site);
                }
            }
            DerivativeColumn::Value | DerivativeColumn::Limiter => {}
        }
        if parameter_derivative != 0.0 && !matches!(column, DerivativeColumn::Noise(_)) {
            self.record.dependent_parameters[site] = true;
            if let DerivativeColumn::Unknown(column) = column
                && self.sites[site].kind == PeriodicOperatorKind::Integral
            {
                self.record
                    .initial_condition_partials
                    .insert((site, column), parameter_derivative);
            }
        }
        if self.seed == Some(site) { 1.0 } else { 0.0 }
    }
}

/// What a program's value differentiates along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DerivativeColumn {
    /// Nothing: it computes a value, or a derivative a `ddx` asked for.
    #[default]
    Value,
    /// The displacement a `$limit` puts between the iterate and the point the
    /// module is evaluated at.
    Limiter,
    /// An unknown of the module.
    Unknown(PeriodicOperatorAxis),
    /// The unit train of the noise process with this `process_id`: a noise
    /// gain.
    Noise(usize),
}

impl From<&crate::codegen::ColumnAxis> for DerivativeColumn {
    fn from(axis: &crate::codegen::ColumnAxis) -> Self {
        Self::Unknown(match *axis {
            crate::codegen::ColumnAxis::Node(node) => PeriodicOperatorAxis::Node(node),
            crate::codegen::ColumnAxis::Branch(branch) => PeriodicOperatorAxis::Branch(branch),
        })
    }
}

/// The column an assignment to the variable named `name` differentiates
/// along: a first-order shadow's axis. Nothing else (a primal, a higher-order
/// shadow) holds a first derivative along a column.
pub(crate) fn assignment_column(name: &str) -> DerivativeColumn {
    let Some((_, axis)) = name
        .split_once(SHADOW_MARKER)
        .filter(|(_, axis)| !axis.contains(SHADOW_MARKER))
    else {
        return DerivativeColumn::Value;
    };
    if axis == "L" || axis.starts_with("L[") {
        return DerivativeColumn::Limiter;
    }
    match shadow_axis(name) {
        Some(Axis::Node(node)) => DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(node)),
        Some(Axis::Branch(branch)) => {
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(branch))
        }
        Some(Axis::Noise(process)) => DerivativeColumn::Noise(process),
        None => DerivativeColumn::Value,
    }
}

/// A derivative column as compiled code carries it, one `f64` operand: a node
/// as its index, a branch `b` as `-(b + 1)`, a noise process `p` as `p + 1/2`,
/// and the two columns no index encodes as one half and one quarter below
/// zero.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn encode_derivative_column(column: DerivativeColumn) -> f64 {
    match column {
        DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(node)) => node as f64,
        DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(branch)) => -((branch + 1) as f64),
        DerivativeColumn::Noise(process) => process as f64 + 0.5,
        DerivativeColumn::Limiter => -0.5,
        DerivativeColumn::Value => -0.25,
    }
}

/// The column [`encode_derivative_column`] wrote.
#[cfg(any(
    feature = "native",
    all(feature = "wasm-jit", any(target_arch = "wasm32", test))
))]
pub(crate) fn decode_derivative_column(tag: f64) -> DerivativeColumn {
    // Every derivative a compiled `ddt` passes comes through here, so the
    // index is read by conversion, without a call to round it.
    let index = tag as i64;
    if index as f64 == tag {
        DerivativeColumn::Unknown(if index >= 0 {
            PeriodicOperatorAxis::Node(index as usize)
        } else {
            PeriodicOperatorAxis::Branch(index.unsigned_abs() as usize - 1)
        })
    } else if tag == -0.5 {
        DerivativeColumn::Limiter
    } else if tag == index as f64 + 0.5 {
        DerivativeColumn::Noise(index.unsigned_abs() as usize)
    } else {
        DerivativeColumn::Value
    }
}

impl PeriodicOperatorRecord {
    fn empty(count: usize) -> Self {
        Self {
            inputs: vec![None; count],
            initial_conditions: vec![None; count],
            delays: vec![None; count],
            input_partials: BTreeMap::new(),
            noise_partials: BTreeMap::new(),
            noisy_parameter: None,
            dependent_parameters: vec![false; count],
            initial_condition_partials: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod shadow_axis_tests {
    use super::{Axis, shadow_axis};

    #[test]
    #[cfg(any(
        feature = "native",
        all(feature = "wasm-jit", any(target_arch = "wasm32", test))
    ))]
    fn compiled_columns_decode_to_what_they_encode() {
        use super::{
            DerivativeColumn, PeriodicOperatorAxis, decode_derivative_column,
            encode_derivative_column,
        };
        for column in [
            DerivativeColumn::Value,
            DerivativeColumn::Limiter,
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(0)),
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(7)),
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(0)),
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(12)),
            DerivativeColumn::Noise(0),
            DerivativeColumn::Noise(7),
        ] {
            let tag = encode_derivative_column(column);
            assert_eq!(decode_derivative_column(tag), column);
        }
    }

    #[test]
    fn an_assignment_differentiates_along_its_first_order_shadows_axis() {
        use super::{DerivativeColumn, PeriodicOperatorAxis, assignment_column};
        let node = |node| DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(node));
        let branch = |branch| DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(branch));
        for (name, column) in [
            ("x", DerivativeColumn::Value),
            ("x @d3", node(3)),
            ("a @d1[0]", node(1)),
            ("x @dI2", branch(2)),
            ("x @dL", DerivativeColumn::Limiter),
            ("a @dL[4]", DerivativeColumn::Limiter),
            ("x @dN7", DerivativeColumn::Noise(7)),
            ("x @d1 @d2", DerivativeColumn::Value),
            ("@ddx_update 3", DerivativeColumn::Value),
            ("@ddx_update 3 @d0", node(0)),
            ("@ddx_update 3 @d0 @d1", DerivativeColumn::Value),
        ] {
            assert_eq!(assignment_column(name), column, "{name}");
        }
    }

    #[test]
    fn shadow_names_name_their_last_axis() {
        assert_eq!(shadow_axis("x"), None);
        assert_eq!(shadow_axis("x@d3"), None);
        assert_eq!(shadow_axis("x @d3"), Some(Axis::Node(3)));
        assert_eq!(shadow_axis("x @dI0"), Some(Axis::Branch(0)));
        assert_eq!(shadow_axis("x @dN128"), Some(Axis::Noise(128)));
        assert_eq!(shadow_axis("x @dL"), None);
        assert_eq!(shadow_axis("a @d1[0]"), Some(Axis::Node(1)));
        assert_eq!(shadow_axis("q @d1 @d2"), Some(Axis::Node(2)));
        assert_eq!(shadow_axis("@ddx_update 3"), None);
        assert_eq!(shadow_axis("@ddx_update 3 @d0"), Some(Axis::Node(0)));
    }
}
