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
/// derivative-shadow name the compiler gives it (`x@d3`, `x@dI0`, `x@dN2`,
/// `a@d1[0]`): a higher-order shadow is a derivative along its last axis.
/// `None` for an operating-point value and for the limiter-correction shadow
/// (`x@dL`), which no small-signal or periodic column exports.
pub(crate) fn shadow_axis(name: &str) -> Option<Axis> {
    let at = name.rfind("@d")?;
    let suffix = &name[at + 2..];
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
}

/// One operator site, by family and the slot its instructions address: the
/// integration slot of an `idt`, the filter of a `laplace_*`, the buffer of an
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

impl PeriodicOperatorAxis {
    pub(crate) fn of(axis: Axis) -> Option<Self> {
        match axis {
            Axis::Node(node) => Some(Self::Node(node)),
            Axis::Branch(branch) => Some(Self::Branch(branch)),
            Axis::Noise(_) => None,
        }
    }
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
    /// Sites whose initial condition or delay has a nonzero derivative.
    pub dependent_parameters: Vec<bool>,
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
    /// The derivative column each variable slot's assignment computes, for
    /// first-order derivative shadows only. Compiled code carries its columns
    /// itself.
    #[cfg_attr(
        all(
            any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")),
            not(feature = "frame-oracle")
        ),
        allow(dead_code)
    )]
    columns: Arc<[Option<PeriodicOperatorAxis>]>,
    outputs: Vec<f64>,
    seed: Option<usize>,
    column: Option<PeriodicOperatorAxis>,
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
    pub(crate) fn new(
        sites: Arc<[PeriodicOperatorSite]>,
        columns: Arc<[Option<PeriodicOperatorAxis>]>,
    ) -> Self {
        let count = sites.len();
        Self {
            sites,
            columns,
            outputs: vec![0.0; count],
            seed: None,
            column: None,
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
        self.column = None;
        self.record = PeriodicOperatorRecord::empty(self.sites.len());
    }

    /// The column the next program differentiates along, or `None` for a
    /// primal program.
    pub(crate) fn set_column(&mut self, column: Option<PeriodicOperatorAxis>) {
        self.column = column;
    }

    /// The column an assignment to variable `slot` differentiates along.
    #[cfg(any(
        feature = "frame-oracle",
        not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))
    ))]
    pub(crate) fn set_assignment_column(&mut self, slot: usize) {
        self.column = self.columns.get(slot).copied().flatten();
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

    /// Record a first derivative of `site` along the running column and
    /// return the output's tangent.
    pub(crate) fn derivative(
        &mut self,
        site: usize,
        input_derivative: f64,
        parameter_derivative: f64,
    ) -> f64 {
        self.derivative_on(site, self.column, input_derivative, parameter_derivative)
    }

    /// [`Self::derivative`] along `column`, which compiled code names where
    /// it differentiates rather than setting it per program.
    pub(crate) fn derivative_on(
        &mut self,
        site: usize,
        column: Option<PeriodicOperatorAxis>,
        input_derivative: f64,
        parameter_derivative: f64,
    ) -> f64 {
        if let Some(column) = column {
            self.record
                .input_partials
                .insert((site, column), input_derivative);
        }
        if parameter_derivative != 0.0 {
            self.record.dependent_parameters[site] = true;
            if let Some(column) = column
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

/// The column a periodic frame records an assignment to the variable named
/// `name` along: a first-order shadow's axis. Nothing else (a primal, a
/// higher-order shadow, a noise axis) holds a first derivative along a
/// column.
pub(crate) fn assignment_column(name: &str) -> Option<PeriodicOperatorAxis> {
    if name.matches("@d").count() != 1 {
        return None;
    }
    shadow_axis(name).and_then(PeriodicOperatorAxis::of)
}

/// A derivative column as compiled code carries it, one `f64` operand: a node
/// as its index, a branch `b` as `-(b + 1)`, and no column as one half below
/// zero, which no index encodes.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn encode_column(column: Option<PeriodicOperatorAxis>) -> f64 {
    match column {
        Some(PeriodicOperatorAxis::Node(node)) => node as f64,
        Some(PeriodicOperatorAxis::Branch(branch)) => -((branch + 1) as f64),
        None => -0.5,
    }
}

/// The column [`encode_column`] wrote.
#[cfg(any(
    feature = "native",
    all(feature = "wasm-jit", any(target_arch = "wasm32", test))
))]
pub(crate) fn decode_column(tag: f64) -> Option<PeriodicOperatorAxis> {
    if tag.fract() != 0.0 {
        None
    } else if tag >= 0.0 {
        Some(PeriodicOperatorAxis::Node(tag as usize))
    } else {
        Some(PeriodicOperatorAxis::Branch((-tag) as usize - 1))
    }
}

impl PeriodicOperatorRecord {
    fn empty(count: usize) -> Self {
        Self {
            inputs: vec![None; count],
            initial_conditions: vec![None; count],
            delays: vec![None; count],
            input_partials: BTreeMap::new(),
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
        use super::{PeriodicOperatorAxis, decode_column, encode_column};
        for column in [
            None,
            Some(PeriodicOperatorAxis::Node(0)),
            Some(PeriodicOperatorAxis::Node(7)),
            Some(PeriodicOperatorAxis::Branch(0)),
            Some(PeriodicOperatorAxis::Branch(12)),
        ] {
            assert_eq!(decode_column(encode_column(column)), column);
        }
    }

    #[test]
    fn shadow_names_name_their_last_axis() {
        assert_eq!(shadow_axis("x"), None);
        assert_eq!(shadow_axis("x@d3"), Some(Axis::Node(3)));
        assert_eq!(shadow_axis("x@dI0"), Some(Axis::Branch(0)));
        assert_eq!(shadow_axis("x@dN128"), Some(Axis::Noise(128)));
        assert_eq!(shadow_axis("x@dL"), None);
        assert_eq!(shadow_axis("a@d1[0]"), Some(Axis::Node(1)));
        assert_eq!(shadow_axis("q@d1@d2"), Some(Axis::Node(2)));
        assert_eq!(shadow_axis("@ddx_update3"), None);
        assert_eq!(shadow_axis("@ddx_update3@d0"), Some(Axis::Node(0)));
    }
}
