//! Resolve the singular part of a retained signal using the output grammar.
//!
//! `None` retains the historical sampled-waveform contract. Once a result
//! carries an impulse section, every requested signal of that kind must have explicit,
//! complete coverage. Empty complete histories and missing histories differ.

use super::*;
use crate::netlist::expr::{
    BinOpKind, ExprError, FunctionInstance, OutputExpression, OutputExpressionError, UnaryOpKind,
};
use crate::transient_observation::ImpulseTraceRef;
use crate::{CurrentImpulseOwner, CurrentImpulseTrace};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ImpulseObservationError {
    #[error("impulse observation evaluation aborted")]
    Aborted,
    #[error("{detail}")]
    Invalid { detail: String },
}

impl From<ImpulseObservationError> for crate::analysis::fourier::FourierError {
    fn from(error: ImpulseObservationError) -> Self {
        match error {
            ImpulseObservationError::Aborted => Self::Aborted,
            ImpulseObservationError::Invalid { detail } => Self::CurrentObservation { detail },
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ImpulseContribution<'a> {
    pub(crate) trace: ImpulseTraceRef<'a>,
    pub(crate) weight: Value,
}

#[derive(Default)]
pub(crate) struct ResolvedImpulseObservation<'a> {
    pub(crate) terms: Vec<ImpulseContribution<'a>>,
    pub(crate) observes_signal: bool,
}

fn failure(detail: impl Into<String>) -> ImpulseObservationError {
    ImpulseObservationError::Invalid {
        detail: detail.into(),
    }
}

#[derive(Default, Clone)]
struct Form<'a> {
    // Some only for a time-independent, real, finite expression. A sampled
    // voltage or an impulse-free current is still time dependent.
    constant: Option<Value>,
    terms: Vec<ImpulseContribution<'a>>,
}

impl Form<'_> {
    fn scale(&mut self, weight: Value) -> Result<(), ImpulseObservationError> {
        for term in &mut self.terms {
            let scaled = term.weight * weight;
            if !scaled.is_finite() || (scaled == 0.0 && term.weight != 0.0 && weight != 0.0) {
                return Err(failure(
                    "impulse expression coefficient is not representable",
                ));
            }
            term.weight = scaled;
        }
        self.terms.retain(|term| term.weight != 0.0);
        Ok(())
    }
}

/// Where a node is read: the output expression it belongs to and the call
/// whose body holds it, if any.
#[derive(Clone, Copy)]
struct Scope<'o, 'c, 'a> {
    output: &'o OutputExpression,
    call: Option<&'c Call<'o, 'a>>,
}

/// A call entered: the instance whose body is read, and the form of each
/// argument, which its formal reads.
struct Call<'o, 'a> {
    instance: &'o FunctionInstance,
    arguments: Vec<Form<'a>>,
}

impl<'a> Call<'_, 'a> {
    /// The form of the argument the formal `name` reads.
    fn argument(&self, name: &str) -> Option<&Form<'a>> {
        self.instance
            .formals()
            .iter()
            .zip(&self.arguments)
            .find_map(|(formal, argument)| (formal == name).then_some(argument))
    }
}

struct Resolver<'a, 'b> {
    traces: &'a [CurrentImpulseTrace],
    current_recorded: bool,
    device_values: &'a [TransientDeviceOpTrace],
    voltage_traces: Option<&'a [crate::VoltageImpulseTrace]>,
    voltage_aliases: HashMap<String, Option<usize>>,
    ground: crate::netlist::GroundPolicy,
    // None denotes an ambiguous alias, independent of insertion order.
    aliases: HashMap<String, Option<usize>>,
    retained_currents: HashSet<String>,
    retained_voltages: HashSet<String>,
    params: &'b crate::netlist::ParamContext,
    netlist: Option<&'b Netlist>,
    abort: &'b dyn AbortSignal,
    extent: (Value, Value),
    window: (Value, Value),
    observes_signal: std::cell::Cell<bool>,
}

impl<'a> Resolver<'a, '_> {
    fn voltage(&self, prefix: &str, nodes: &[String]) -> Result<Form<'a>, ImpulseObservationError> {
        if !(1..=2).contains(&nodes.len()) {
            return Err(failure("voltage impulse probes require one or two nodes"));
        }
        let Some(traces) = self.voltage_traces else {
            return Ok(Form::default());
        };
        self.observes_signal.set(true);
        // Resolve only requested interface ports. A retained physical node wins
        // over an identically spelled formal port, just as in finite output.
        let requested = nodes
            .iter()
            .filter(|node| {
                !self
                    .retained_voltages
                    .contains(&canonical_measure_signal_name(&format!("V({node})")))
                    && !self.ground.is_ground(node)
            })
            .cloned()
            .collect::<HashSet<_>>();
        let interfaces = if let Some(netlist) = self.netlist {
            collect_requested_interface_node_aliases_with_abort(netlist, &requested, self.abort)
                .map_err(|error| match error {
                    crate::netlist::ParseWithAbortError::Aborted => {
                        ImpulseObservationError::Aborted
                    }
                    crate::netlist::ParseWithAbortError::Parse(error) => failure(error.to_string()),
                })?
        } else {
            InterfaceNodeAliases::default()
        };
        let nodes = nodes
            .iter()
            .map(|node| {
                if requested.contains(node) {
                    interfaces.resolve(node).unwrap_or(node)
                } else {
                    node
                }
            })
            .collect::<Vec<_>>();
        let canonical = |node: &str| {
            canonical_measure_signal_name(&format!("V({})", self.ground.canonical_node(node)))
        };
        let same_node = matches!(nodes.as_slice(), [positive, negative]
            if canonical(positive) == canonical(negative));
        if same_node || nodes.iter().all(|node| self.ground.is_ground(node)) {
            return Ok(Form {
                constant: Some(0.0),
                terms: Vec::new(),
            });
        }
        let mut form = Form::default();
        form.terms
            .try_reserve_exact(nodes.len())
            .map_err(|_| failure("cannot allocate voltage impulse terms"))?;
        for (side, node) in nodes.iter().enumerate() {
            if self.abort.is_aborted() {
                return Err(ImpulseObservationError::Aborted);
            }
            if self.ground.is_ground(node) {
                continue;
            }
            let name = canonical(node);
            let trace = match self.voltage_aliases.get(&name) {
                Some(Some(index)) => traces.get(*index).ok_or_else(|| {
                    failure(format!(
                        "voltage impulse alias '{name}' has no retained trace"
                    ))
                })?,
                Some(None) => {
                    return Err(failure(format!(
                        "voltage impulse alias '{name}' is ambiguous"
                    )));
                }
                None => {
                    return Err(failure(format!(
                        "voltage '{name}' has no complete impulse history"
                    )));
                }
            };
            if !trace.complete {
                return Err(failure(format!(
                    "voltage '{name}' has an incomplete impulse history"
                )));
            }
            trace
                .validate(self.extent.0, self.extent.1)
                .map_err(failure)?;
            if trace.has_impulses_in_window(self.window.0, self.window.1) {
                if !matches!(prefix, "V" | "VR") {
                    return Err(failure(format!(
                        "voltage projection '{prefix}({})' is not defined for voltage impulses",
                        nodes.join(",")
                    )));
                }
                form.terms.push(ImpulseContribution {
                    trace: ImpulseTraceRef::Voltage(trace),
                    weight: if side == 0 { 1.0 } else { -1.0 },
                });
            }
        }
        Ok(form)
    }

    // A power column holds the ordinary product. Only singularities on
    // its own leads, within the observation window, need another product
    // rule. A complete, empty history is proof of an ordinary waveform.
    fn power(&self, authored: &str, device: &str) -> Result<Form<'a>, ImpulseObservationError> {
        let undefined = || {
            failure(format!(
                "power probe '{authored}' needs a defined voltage/current impulse product"
            ))
        };
        self.observes_signal.set(true);
        if self.current_recorded {
            let currents: &[&str] = if self.aliases.contains_key(&format!("I({device})")) {
                &["I"]
            } else if self.aliases.contains_key(&format!("IC({device})")) {
                &["IC", "IB"]
            } else if self.aliases.contains_key(&format!("ID({device})")) {
                &["ID", "IG"]
            } else {
                return Err(failure(format!(
                    "power probe '{authored}' has no complete lead current history"
                )));
            };
            for current in currents {
                if !self
                    .probe(&format!("{current}({device})"))?
                    .terms
                    .is_empty()
                {
                    return Err(undefined());
                }
            }
        }
        if let Some(traces) = self.voltage_traces {
            // With no singular voltages in the result, even a transported
            // waveform without its source deck has enough information.
            if self.retained_voltages.iter().all(|name| {
                let Some(Some(index)) = self.voltage_aliases.get(name) else {
                    return false;
                };
                traces.get(*index).is_some_and(|trace| {
                    trace.complete && trace.points.is_empty() && trace.derivatives.is_empty()
                })
            }) {
                return Ok(Form::default());
            }
            let matches_device = |element: &&crate::netlist::Element| {
                canonical_measure_signal_name(&element.name) == device
            };
            let Some(netlist) = self.netlist else {
                return Err(undefined());
            };
            let flat;
            let element = if let Some(element) = netlist.elements.iter().find(matches_device) {
                element
            } else {
                flat = crate::netlist::flatten_netlist_with_models_with_abort(netlist, self.abort)
                    .map_err(|error| match error {
                        crate::netlist::ParseWithAbortError::Aborted => {
                            ImpulseObservationError::Aborted
                        }
                        crate::netlist::ParseWithAbortError::Parse(error) => {
                            failure(error.to_string())
                        }
                    })?;
                flat.elements
                    .iter()
                    .find(matches_device)
                    .ok_or_else(undefined)?
            };
            use crate::netlist::ElementKind;
            let base = match element.kind {
                ElementKind::Bjt { .. }
                | ElementKind::Mosfet { .. }
                | ElementKind::Jfet { .. }
                | ElementKind::Mesfet { .. } => 2,
                _ => 1,
            };
            let reference = element.nodes.get(base).ok_or_else(undefined)?;
            for node in element.nodes.iter().take(base) {
                if !self
                    .voltage("V", &[node.clone(), reference.clone()])?
                    .terms
                    .is_empty()
                {
                    return Err(undefined());
                }
            }
        }
        Ok(Form::default())
    }

    fn probe(&self, authored: &str) -> Result<Form<'a>, ImpulseObservationError> {
        let canonical = canonical_measure_signal_name(authored);
        if n_probe_voltage_name(&canonical)
            .is_some_and(|voltage| self.retained_voltages.contains(&voltage))
            && let Some((_, arguments)) = split_equation_output_operator(&canonical)
        {
            // A retained node takes precedence over a same-named device output.
            return self.voltage("V", &arguments);
        }
        if let Some((prefix, nodes)) = split_equation_output_operator(&canonical)
            && is_equation_voltage_accessor(&prefix.to_ascii_uppercase())
        {
            return self.voltage(&prefix.to_ascii_uppercase(), &nodes);
        }
        if self
            .retained_voltages
            .contains(&canonical_measure_signal_name(&format!("V({authored})")))
        {
            return self.voltage("V", &[authored.to_owned()]);
        }
        // A direct Fourier API call can supply a raw vector name without
        // going through the output-card parser.
        if canonical.ends_with("#BRANCH")
            && let Some(SaveSignal::Current(device)) = crate::netlist::parse_save_probe(authored)
        {
            return self.probe(&format!("I({device})"));
        }
        let (lookup, projection) = match split_equation_output_operator(&canonical) {
            Some((prefix, args))
                if !self.aliases.contains_key(&canonical)
                    && is_current_projection_accessor(&prefix.to_ascii_uppercase()) =>
            {
                let [device] = args.as_slice() else {
                    return Err(failure(format!("invalid current probe '{authored}'")));
                };
                (
                    canonical_measure_signal_name(&format!("I({device})")),
                    Some(prefix.to_ascii_uppercase()),
                )
            }
            _ => (canonical.clone(), None),
        };
        let trace = match self.aliases.get(&lookup) {
            Some(Some(index)) => self.traces.get(*index),
            Some(None) => {
                return Err(failure(format!(
                    "current impulse alias '{authored}' is ambiguous"
                )));
            }
            None => None,
        };
        let Some(trace) = trace else {
            let operand = authored
                .strip_prefix("N(")
                .or_else(|| authored.strip_prefix("n("))
                .and_then(|name| name.strip_suffix(')'))
                .unwrap_or(authored);
            if !self.retained_currents.contains(&canonical)
                && let Some(device) = crate::analysis::measure::branch_current_parameter(operand)
            {
                return self.probe(&format!("I({device})"));
            }
            let current = projection.is_some()
                || split_equation_output_operator(&canonical).is_some_and(|(prefix, _)| {
                    is_current_output_accessor(&prefix.to_ascii_uppercase())
                })
                || match crate::netlist::parse_save_probe(authored) {
                    Some(SaveSignal::DeviceParam { param, .. }) => {
                        current_parameter(&param) || self.retained_currents.contains(&canonical)
                    }
                    _ => self.retained_currents.contains(&canonical),
                };
            if current && self.current_recorded {
                return Err(failure(format!(
                    "current '{authored}' has no complete impulse history"
                )));
            }
            if let Some(device) = canonical
                .strip_prefix("P(")
                .or_else(|| canonical.strip_prefix("W("))
                .and_then(|name| name.strip_suffix(')'))
            {
                return self.power(authored, device);
            }
            // Observe saved power through its parameter spellings as well.
            let operand = canonical
                .strip_prefix("N(")
                .and_then(|name| name.strip_suffix(')'))
                .unwrap_or(&canonical);
            if let Some(device) = operand
                .strip_prefix('@')
                .and_then(|name| name.strip_suffix("[P]"))
                .or_else(|| operand.strip_suffix(".P"))
                && self.device_values.iter().any(|trace| {
                    trace.parameter.eq_ignore_ascii_case("P")
                        && canonical_measure_signal_name(&trace.device_name) == device
                })
            {
                return self.power(authored, device);
            }
            return Ok(Form::default());
        };
        self.observes_signal.set(true);
        if !trace.complete {
            return Err(failure(format!(
                "current '{authored}' has an incomplete impulse history"
            )));
        }
        trace
            .validate(self.extent.0, self.extent.1)
            .map_err(failure)?;
        let has_impulses = trace.has_impulses_in_window(self.window.0, self.window.1);
        if projection
            .as_deref()
            .is_some_and(|prefix| !matches!(prefix, "I" | "IR"))
            && has_impulses
        {
            return Err(failure(format!(
                "current projection '{authored}' is not defined for current impulses"
            )));
        }
        let mut form = Form::default();
        if has_impulses {
            form.terms
                .try_reserve_exact(1)
                .map_err(|_| failure("cannot allocate impulse terms"))?;
            form.terms.push(ImpulseContribution {
                trace: ImpulseTraceRef::Current(trace),
                weight: 1.0,
            });
        }
        Ok(form)
    }

    fn expression(
        &self,
        expression: &NetExpr,
        scope: Scope<'_, '_, 'a>,
    ) -> Result<Form<'a>, ImpulseObservationError> {
        if self.abort.is_aborted() {
            return Err(ImpulseObservationError::Aborted);
        }
        if let Some(form) = self.called(expression, scope)? {
            return Ok(form);
        }
        let mut form = match expression {
            NetExpr::Param(name) => {
                if self.params.get_complex(name).is_some()
                    && !matches!(
                        name.to_ascii_uppercase().as_str(),
                        "TIME" | "FREQ" | "FREQUENCY" | "HERTZ"
                    )
                {
                    Form {
                        constant: self.constant(expression, scope),
                        ..Form::default()
                    }
                } else {
                    self.probe(name)?
                }
            }
            NetExpr::Number(_) | NetExpr::ComplexNumber(_) => Form {
                constant: self.constant(expression, scope),
                ..Form::default()
            },
            NetExpr::StringLiteral(_) => Form::default(),
            NetExpr::FnCall { name, args }
                if is_equation_probe_accessor(name)
                    || is_equation_noise_accessor(name)
                    || is_equation_generic_output_accessor(name) =>
            {
                let arguments = args
                    .iter()
                    .map(|arg| {
                        equation_probe_argument(Some(arg)).ok_or_else(|| {
                            failure(format!("invalid impulse probe argument in {name}()"))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.probe(&format!("{name}({})", arguments.join(",")))?
            }
            NetExpr::UnaryOp { op, operand } => {
                let mut child = self.expression(operand, scope)?;
                if !child.terms.is_empty() {
                    match op {
                        UnaryOpKind::Neg => child.scale(-1.0)?,
                        UnaryOpKind::Not => {
                            return Err(failure("logical operations on impulses are undefined"));
                        }
                    }
                }
                child.constant = child
                    .constant
                    .and_then(|_| self.constant(expression, scope));
                child
            }
            NetExpr::BinOp { op, left, right } => {
                let mut left = self.expression(left, scope)?;
                let mut right = self.expression(right, scope)?;
                let constant = if left.constant.is_some() && right.constant.is_some() {
                    self.constant(expression, scope)
                } else {
                    None
                };
                if !left.terms.is_empty() || !right.terms.is_empty() {
                    match op {
                        BinOpKind::Add | BinOpKind::Sub => {
                            if matches!(op, BinOpKind::Sub) {
                                right.scale(-1.0)?;
                            }
                            left.terms
                                .try_reserve(right.terms.len())
                                .map_err(|_| failure("cannot allocate impulse terms"))?;
                            left.terms.extend(right.terms);
                        }
                        BinOpKind::Mul if left.terms.is_empty() && left.constant.is_some() => {
                            right.scale(
                                left.constant
                                    .ok_or_else(|| failure("missing constant multiplier"))?,
                            )?;
                            left = right;
                        }
                        BinOpKind::Mul if right.terms.is_empty() && right.constant.is_some() => {
                            left.scale(
                                right
                                    .constant
                                    .ok_or_else(|| failure("missing constant multiplier"))?,
                            )?;
                        }
                        BinOpKind::Div
                            if right.terms.is_empty()
                                && right.constant.is_some_and(|v| v != 0.0) =>
                        {
                            let divisor = right
                                .constant
                                .ok_or_else(|| failure("missing constant divisor"))?;
                            for term in &mut left.terms {
                                let scaled = term.weight / divisor;
                                if !scaled.is_finite() || (scaled == 0.0 && term.weight != 0.0) {
                                    return Err(failure(
                                        "impulse expression coefficient is not representable",
                                    ));
                                }
                                term.weight = scaled;
                            }
                        }
                        _ => {
                            return Err(failure(
                                "impulses require an affine expression with time-independent real coefficients; nonlinear or time-varying impulse operations are unsupported",
                            ));
                        }
                    }
                }
                left.constant = constant;
                left
            }
            NetExpr::FnCall { name, args } => {
                // Statistical calls must not be sampled again while deriving
                // a coefficient, nor certified time independent merely because
                // their explicit arguments are constants.
                let mut all_constant = !matches!(
                    name.to_ascii_uppercase().as_str(),
                    "RAND" | "RANDOM" | "GAUSS" | "AGAUSS" | "UNIF" | "AUNIF" | "MC" | "FLAT"
                );
                for arg in args {
                    let child = self.expression(arg, scope)?;
                    if !child.terms.is_empty() {
                        return Err(failure(
                            "functions of impulses are undefined; use an affine expression",
                        ));
                    }
                    all_constant &= child.constant.is_some();
                }
                Form {
                    constant: all_constant
                        .then(|| self.constant(expression, scope))
                        .flatten(),
                    ..Form::default()
                }
            }
        };
        // Coalesce repeated owners before the transform. Exact cancellation
        // must not leave two large terms whose rounding hides another owner.
        form.terms
            .sort_unstable_by_key(|term| term.trace.identity());
        let mut merged: Vec<ImpulseContribution<'a>> = Vec::new();
        merged
            .try_reserve_exact(form.terms.len())
            .map_err(|_| failure("cannot allocate impulse terms"))?;
        for term in form.terms {
            if let Some(last) = merged.last_mut()
                && last.trace.identity() == term.trace.identity()
            {
                last.weight += term.weight;
                if !last.weight.is_finite() {
                    return Err(failure(
                        "impulse expression coefficient is not representable",
                    ));
                }
            } else {
                merged.push(term);
            }
        }
        merged.retain(|term| term.weight != 0.0);
        form.terms = merged;
        Ok(form)
    }

    /// The form of a formal, which reads its argument's, or of a call, which
    /// reads as its function's body; `None` for any other node.
    fn called<'o>(
        &self,
        expression: &NetExpr,
        scope: Scope<'o, '_, 'a>,
    ) -> Result<Option<Form<'a>>, ImpulseObservationError> {
        if let NetExpr::Param(name) = expression
            && let Some(argument) = scope.call.and_then(|call| call.argument(name))
        {
            return Ok(Some(argument.clone()));
        }
        let NetExpr::FnCall { name, args } = expression else {
            return Ok(None);
        };
        let Some(instance) = scope.output.instance(name) else {
            return Ok(None);
        };
        // Each argument's form is found once for the call.
        let arguments = args
            .iter()
            .map(|arg| self.expression(arg, scope))
            .collect::<Result<Vec<_>, _>>()?;
        let call = Call {
            instance,
            arguments,
        };
        self.expression(
            instance.body(),
            Scope {
                output: scope.output,
                call: Some(&call),
            },
        )
        .map(Some)
    }

    fn constant(&self, expression: &NetExpr, scope: Scope<'_, '_, 'a>) -> Option<Value> {
        // Use the same parameter/dialect evaluator, retaining complex and
        // nonfinite failures instead of projecting them into coefficients.
        let value = if scope.call.is_none() && scope.output.instances().is_empty() {
            crate::netlist::expr::evaluate_complex_raw(expression, self.params).ok()?
        } else {
            // In a body, a formal reads its argument's constant; a call
            // evaluates its function's compiled body.
            let mut program = PreparedExpression::compile_output(
                expression,
                scope.output,
                self.params,
                &HashSet::new(),
                &mut |_| Ok(None),
            )
            .ok()?;
            program
                .evaluate_with_abort(
                    self.params,
                    &mut |name| {
                        let Some(argument) = scope.call.and_then(|call| call.argument(name)) else {
                            return Ok(None);
                        };
                        argument
                            .constant
                            .map(|value| Some(ComplexValue::from(value)))
                            .ok_or_else(|| {
                                ExprError::InvalidArgument(format!(
                                    "argument {name} is not a constant"
                                ))
                            })
                    },
                    self.abort,
                )
                .ok()?
        };
        Some(value)
            .filter(|value| is_real(*value) && value.re.is_finite())
            .map(|value| value.re)
    }
}

/// Whether a device parameter is a lead current by its spelling alone: `I`,
/// or Xyce's `I` and one letter. A parameter of any other length is a current
/// where its `device:param` names a solved branch, which only the result
/// knows.
pub(crate) fn current_parameter(parameter: &str) -> bool {
    let parameter = parameter.to_ascii_uppercase();
    parameter == "I" || is_device_lead_current_accessor(&parameter)
}

pub(crate) fn resolve<'a>(
    netlist: Option<&Netlist>,
    result: &'a TransientResult,
    spec: &str,
    window: (Value, Value),
    abort: &dyn AbortSignal,
) -> Result<Vec<ImpulseContribution<'a>>, ImpulseObservationError> {
    resolve_with_coverage(netlist, result, spec, window, abort).map(|resolved| resolved.terms)
}

pub(crate) fn resolve_with_coverage<'a>(
    netlist: Option<&Netlist>,
    result: &'a TransientResult,
    spec: &str,
    window: (Value, Value),
    abort: &dyn AbortSignal,
) -> Result<ResolvedImpulseObservation<'a>, ImpulseObservationError> {
    if abort.is_aborted() {
        return Err(ImpulseObservationError::Aborted);
    }
    if result.current_impulses.is_none() && result.voltage_impulses.is_none() {
        return Ok(ResolvedImpulseObservation::default());
    }
    let traces = result.current_impulses.as_deref().unwrap_or_default();
    let mut voltage_aliases = HashMap::new();
    if let Some(traces) = &result.voltage_impulses {
        voltage_aliases
            .try_reserve(traces.len())
            .map_err(|_| failure("cannot allocate voltage impulse aliases"))?;
        for (index, trace) in traces.iter().enumerate() {
            if abort.is_aborted() {
                return Err(ImpulseObservationError::Aborted);
            }
            let name = canonical_measure_signal_name(&format!("V({})", trace.node_name));
            voltage_aliases
                .entry(name)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(index));
        }
    }
    let mut aliases: HashMap<String, Option<usize>> = HashMap::new();
    aliases
        .try_reserve(
            traces
                .len()
                .checked_mul(4)
                .ok_or_else(|| failure("current impulse alias capacity overflow"))?,
        )
        .map_err(|_| failure("cannot allocate current impulse aliases"))?;
    for (index, trace) in traces.iter().enumerate() {
        if abort.is_aborted() {
            return Err(ImpulseObservationError::Aborted);
        }
        let names = match &trace.owner {
            CurrentImpulseOwner::Branch { branch_name } => vec![format!("I({branch_name})")],
            CurrentImpulseOwner::DeviceLead {
                device_name,
                parameter,
            } => vec![
                format!("@{device_name}[{parameter}]"),
                format!("{device_name}:{parameter}"),
                format!("{parameter}({device_name})"),
                format!("N({device_name}:{parameter})"),
            ],
        };
        for name in names {
            aliases
                .entry(canonical_measure_signal_name(&name))
                .and_modify(|entry| {
                    if *entry != Some(index) {
                        *entry = None;
                    }
                })
                .or_insert(Some(index));
        }
    }
    let empty_params = crate::netlist::ParamContext::new();
    let mut retained_currents = HashSet::new();
    retained_currents
        .try_reserve(
            result
                .device_op_traces
                .len()
                .checked_mul(4)
                .ok_or_else(|| failure("current trace alias capacity overflow"))?,
        )
        .map_err(|_| failure("cannot allocate current trace aliases"))?;
    // A device parameter whose `device:param` names a solved branch is that
    // branch's current: a metered Verilog-A terminal, `@x1[iout]`, is the
    // branch of its zero-volt meter `x1:iout`, whatever the port name's length.
    let mut solved_branches = HashSet::new();
    if !result.device_op_traces.is_empty() {
        solved_branches
            .try_reserve(result.branch_names.len())
            .map_err(|_| failure("cannot allocate solved branch names"))?;
        for name in &result.branch_names {
            if abort.is_aborted() {
                return Err(ImpulseObservationError::Aborted);
            }
            solved_branches.insert(canonical_measure_signal_name(&format!("I({name})")));
        }
    }
    for trace in &result.device_op_traces {
        if abort.is_aborted() {
            return Err(ImpulseObservationError::Aborted);
        }
        let device = &trace.device_name;
        let param = &trace.parameter;
        let branch = canonical_measure_signal_name(&format!("I({device}:{param})"));
        let metered = solved_branches.contains(&branch);
        if !metered && !current_parameter(param) {
            continue;
        }
        // The meter's own impulse history is the terminal's.
        let branch_history = if metered {
            aliases.get(&branch).copied()
        } else {
            None
        };
        for alias in [
            format!("@{device}[{param}]"),
            format!("{device}:{param}"),
            format!("{param}({device})"),
            format!("N({device}:{param})"),
        ] {
            let alias = canonical_measure_signal_name(&alias);
            if let Some(history) = branch_history {
                aliases
                    .try_reserve(1)
                    .map_err(|_| failure("cannot allocate current impulse aliases"))?;
                aliases.entry(alias.clone()).or_insert(history);
            }
            retained_currents.insert(alias);
        }
    }
    let params = netlist.map_or(&empty_params, |netlist| &netlist.params);
    let mut retained_voltages = HashSet::new();
    retained_voltages
        .try_reserve(result.node_names.len())
        .map_err(|_| failure("cannot allocate retained voltage names"))?;
    for node in &result.node_names {
        if abort.is_aborted() {
            return Err(ImpulseObservationError::Aborted);
        }
        if !node.is_empty() {
            retained_voltages.insert(canonical_measure_signal_name(&format!("V({node})")));
        }
    }
    let resolver = Resolver {
        traces,
        current_recorded: result.current_impulses.is_some(),
        device_values: &result.device_op_traces,
        voltage_traces: result.voltage_impulses.as_deref(),
        voltage_aliases,
        ground: netlist.map_or(
            crate::netlist::GroundPolicy::NgspiceGnd,
            Netlist::ground_policy,
        ),
        aliases,
        retained_currents,
        retained_voltages,
        params,
        netlist,
        abort,
        extent: (
            result.time.first().copied().ok_or(failure(
                "impulse observations require a nonempty time extent",
            ))?,
            result.time.last().copied().ok_or(failure(
                "impulse observations require a nonempty time extent",
            ))?,
        ),
        window,
        observes_signal: std::cell::Cell::new(false),
    };
    let trimmed = spec.trim();
    let terms = if let Some(body) = trimmed
        .strip_prefix('{')
        .and_then(|body| body.strip_suffix('}'))
    {
        let output = OutputExpression::parse(body, params, abort).map_err(|error| match error {
            OutputExpressionError::Aborted => ImpulseObservationError::Aborted,
            OutputExpressionError::Parse(detail) | OutputExpressionError::Semantic(detail) => {
                failure(detail)
            }
        })?;
        for tree in output.trees() {
            tree.ensure_stack_safe_depth()
                .map_err(|error| failure(error.to_string()))?;
        }
        resolver
            .expression(
                output.root(),
                Scope {
                    output: &output,
                    call: None,
                },
            )?
            .terms
    } else {
        resolver.probe(trimmed)?.terms
    };
    if abort.is_aborted() {
        return Err(ImpulseObservationError::Aborted);
    }
    Ok(ResolvedImpulseObservation {
        terms,
        observes_signal: resolver.observes_signal.get(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CurrentImpulsePoint;
    use crate::analysis::{FourierAnalysis, FourierConfig, FourierError};

    fn fixture() -> TransientResult {
        let time = (0..=256).map(|n| n as Value / 128.0).collect::<Vec<_>>();
        TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            step_sizes: vec![1.0 / 128.0; time.len()],
            voltages: vec![vec![3.0; time.len()]],
            branch_currents: vec![vec![0.0; time.len()]],
            unsaved_device_ops: Vec::new(),
            device_op_traces: vec![TransientDeviceOpTrace {
                device_name: "X1.Q1".into(),
                parameter: "ic".into(),
                values: vec![0.0; time.len()],
            }],
            time,
            num_nodes: 1,
            node_names: vec!["out".into()],
            branch_names: vec!["X1.V1".into()],
            digital_traces: vec![],
            digital_buses: vec![],
            real_traces: vec![],
            hdl_sources: vec![],
            event_only_nodes: Vec::new(),
            store_traces: vec![],
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: vec![],
            voltage_impulses: None,
            current_impulses: Some(vec![
                CurrentImpulseTrace {
                    derivatives: Vec::new(),
                    owner: CurrentImpulseOwner::Branch {
                        branch_name: "X1.V1".into(),
                    },
                    complete: true,
                    points: vec![CurrentImpulsePoint {
                        time: 1.25,
                        charge_coulombs: 0.002,
                    }],
                },
                CurrentImpulseTrace {
                    derivatives: Vec::new(),
                    owner: CurrentImpulseOwner::DeviceLead {
                        device_name: "X1.Q1".into(),
                        parameter: "ic".into(),
                    },
                    complete: true,
                    points: vec![CurrentImpulsePoint {
                        time: 1.25,
                        charge_coulombs: -0.002,
                    }],
                },
            ]),
        }
    }

    /// The sampled column of one authored output, resolved the way an output
    /// card resolves it. A braced or unrecognized spelling is an expression
    /// and needs the deck's parameter scope.
    fn finite_samples(
        netlist: Option<&Netlist>,
        result: &TransientResult,
        spec: &str,
    ) -> Result<Vec<Value>, String> {
        let trimmed = spec.trim();
        let braced = trimmed
            .strip_prefix('{')
            .and_then(|body| body.strip_suffix('}'));
        let kind = match braced {
            Some(body) => OutputOperandKind::Expression {
                body: body.to_string(),
            },
            None => match crate::netlist::parse_save_probe(trimmed) {
                Some(
                    signal @ (SaveSignal::Voltage(_)
                    | SaveSignal::VoltageDiff(_, _)
                    | SaveSignal::Current(_)
                    | SaveSignal::DeviceParam { .. }
                    | SaveSignal::Raw(_)),
                ) => OutputOperandKind::Probe(signal),
                _ => OutputOperandKind::Expression {
                    body: trimmed.to_string(),
                },
            },
        };
        let no_params = crate::netlist::ParamContext::new();
        let params = match netlist {
            Some(netlist) => &netlist.params,
            None if matches!(kind, OutputOperandKind::Expression { .. }) => {
                return Err(format!("'{spec}' is an expression and needs a deck"));
            }
            None => &no_params,
        };
        let signals = transient_signal_map(result);
        let index = CanonicalMeasureSignalIndex::new(&signals);
        evaluate_output_operand(trimmed, &kind, &result.time, &index, params, &NoAbort)
            .map(|column| column.into_parts().2)
            .map_err(|_| format!("'{spec}' does not resolve against the result"))
    }

    fn spectrum(
        result: &TransientResult,
        spec: &str,
        netlist: Option<&Netlist>,
    ) -> Result<crate::analysis::FourierResult, FourierError> {
        let finite = finite_samples(netlist, result, spec)
            .map_err(|error| FourierError::from(failure(error)))?;
        FourierAnalysis::new(FourierConfig::new(1.0).with_harmonics(4))
            .analyze_transient_output_with_abort(netlist, result, spec, &finite, &NoAbort)
    }

    fn close(actual: Value, expected: Value) {
        assert!(
            (actual - expected).abs() <= 2e-14 * expected.abs().max(1e-3),
            "{actual} != {expected}"
        );
    }

    #[test]
    fn fourier_current_impulse_has_analytic_charge_phase_and_all_aliases() {
        let result = fixture();
        // A 1 mF capacitor's +2 V jump transfers +2 mC. The source's
        // orientation-reversed terminal has the opposite signed charge.
        for spec in ["I(X1.V1)", "i( x1:v1 )", "IR(X1.V1)", "x1:v1#bRanch"] {
            let output = spectrum(&result, spec, None).unwrap();
            close(output.dc_component, 0.002);
            for n in 1..=4 {
                close(output.harmonics[n].magnitude, 0.004);
                let angle = output.harmonics[n].phase.to_radians();
                close(
                    output.harmonics[n].magnitude * angle.cos(),
                    0.004 * (-(n as Value) * std::f64::consts::FRAC_PI_2).cos(),
                );
                close(
                    output.harmonics[n].magnitude * angle.sin(),
                    0.004 * (-(n as Value) * std::f64::consts::FRAC_PI_2).sin(),
                );
            }
            close(output.thd.unwrap(), 3.0_f64.sqrt() * 100.0);
        }
        for spec in [
            "IC(X1.Q1)",
            "ic(x1:q1)",
            "@X1.Q1[IC]",
            "x1:q1:ic",
            "N(X1.Q1:ic)",
        ] {
            let output = spectrum(&result, spec, None).unwrap();
            close(output.dc_component, -0.002);
            close(output.harmonics[1].magnitude, 0.004);
            close(output.harmonics[1].phase, 90.0);
        }
    }

    /// A metered Verilog-A terminal is the branch of its zero-volt meter, so
    /// `@x1[iout]` — longer than Xyce's two-letter lead form — reads the
    /// meter's impulse history under every spelling, and a missing history is
    /// refused as it is for any other current instead of being read as none.
    #[test]
    fn a_metered_terminal_current_reads_its_meters_impulse_history() {
        let mut result = fixture();
        result.branch_names = vec!["X1:IOUT".into()];
        result.device_op_traces = vec![TransientDeviceOpTrace {
            device_name: "X1".into(),
            parameter: "iout".into(),
            values: vec![0.0; result.time.len()],
        }];
        result.current_impulses = Some(vec![CurrentImpulseTrace {
            derivatives: Vec::new(),
            owner: CurrentImpulseOwner::Branch {
                branch_name: "X1:IOUT".into(),
            },
            complete: true,
            points: vec![CurrentImpulsePoint {
                time: 1.25,
                charge_coulombs: 0.002,
            }],
        }]);
        for spec in ["I(X1:IOUT)", "@X1[iout]", "x1:iout", "N(x1:iout)"] {
            let output = spectrum(&result, spec, None).unwrap();
            close(output.dc_component, 0.002);
            close(output.harmonics[1].magnitude, 0.004);
        }
        result.current_impulses = Some(vec![]);
        for spec in ["@x1[iout]", "x1:iout"] {
            assert!(
                spectrum(&result, spec, None)
                    .unwrap_err()
                    .to_string()
                    .contains("no complete impulse history"),
                "{spec}"
            );
        }
    }

    #[test]
    fn fourier_current_impulse_window_counts_periodic_endpoint_once() {
        let mut result = fixture();
        result.current_impulses.as_mut().unwrap()[0].points = vec![
            CurrentImpulsePoint {
                time: 0.0,
                charge_coulombs: 10.0,
            },
            CurrentImpulsePoint {
                time: 1.0,
                charge_coulombs: 0.003,
            },
            CurrentImpulsePoint {
                time: 2.0,
                charge_coulombs: 0.002,
            },
        ];
        let output = spectrum(&result, "I(X1.V1)", None).unwrap();
        close(output.dc_component, 0.002);
        close(output.harmonics[1].magnitude, 0.004);
        close(output.harmonics[1].phase, 0.0);
        // The preceding period owns the seam, which the next period excludes.
        result.time.truncate(129);
        result.branch_currents[0].truncate(129);
        result.current_impulses.as_mut().unwrap()[0].points.pop();
        let output = spectrum(&result, "I(X1.V1)", None).unwrap();
        close(output.dc_component, 0.003);
    }

    /// The impulse interval is the analysis window itself, `(t0, t1]`, so a
    /// charge step that falls after an authored window end contributes to
    /// nothing — the window a card names bounds the singular current exactly
    /// as it bounds the sampled one.
    #[test]
    fn an_impulse_after_the_window_end_is_not_counted() {
        let result = fixture();
        let windowed = |stop: Value| {
            let mut config = FourierConfig::new(1.0).with_harmonics(4);
            config.window_stop = Some(stop);
            let finite = finite_samples(None, &result, "I(X1.V1)").unwrap();
            FourierAnalysis::new(config)
                .analyze_transient_output_with_abort(None, &result, "I(X1.V1)", &finite, &NoAbort)
        };
        // The fixture's branch carries no sampled current and one +2 mC step
        // at t = 1.25 s, so the whole spectrum is that step or nothing.
        close(windowed(1.5).unwrap().dc_component, 0.002);
        let excluded = windowed(1.125).unwrap();
        assert_eq!(excluded.dc_component, 0.0);
        assert!(excluded.harmonics.iter().all(|h| h.magnitude == 0.0));
    }

    #[test]
    fn fourier_current_impulse_combines_finite_and_singular_coefficients() {
        let mut result = fixture();
        result.branch_currents[0].fill(1.0);
        let output = spectrum(&result, "I(X1.V1)", None).unwrap();
        close(output.dc_component, 1.002);
        close(output.harmonics[1].magnitude, 0.004);
        close(output.harmonics[1].phase, -90.0);
    }

    #[test]
    fn fourier_current_impulse_affine_functions_parameters_and_owner_cancellation() {
        let result = fixture();
        let netlist = Netlist::parse(
            "affine\n.param gain=3\n.func twice(x) {2*x}\nV1 out 0 0\nR1 out 0 1k\n.end\n",
        )
        .unwrap();
        for spec in [
            "{gain*I(X1.V1)+IC(X1.Q1)}",
            "{twice(I(X1.V1))}",
            "{I(X1.V1)/0.5}",
        ] {
            let output = spectrum(&result, spec, Some(&netlist)).unwrap();
            close(output.dc_component, 0.004);
            close(output.harmonics[1].magnitude, 0.008);
        }
        let zero = spectrum(&result, "{I(X1.V1)+IC(X1.Q1)}", Some(&netlist)).unwrap();
        assert_eq!(zero.dc_component, 0.0);
        assert!(zero.harmonics.iter().all(|h| h.magnitude == 0.0));
        let finite = spectrum(&result, "{I(X1.V1)-I(X1.V1)+V(out)}", Some(&netlist)).unwrap();
        close(finite.dc_component, 3.0);
    }

    #[test]
    fn fourier_current_impulse_refuses_undefined_algebra_and_incomplete_coverage() {
        let mut result = fixture();
        let netlist = Netlist::parse("nonlinear\nV1 out 0 0\nR1 out 0 1k\n.end\n").unwrap();
        for spec in [
            "{ABS(I(X1.V1))}",
            "{I(X1.V1)*I(X1.V1)}",
            "{V(out)*I(X1.V1)}",
            "{TIME*I(X1.V1)}",
            "IM(X1.V1)",
        ] {
            assert!(
                matches!(
                    spectrum(&result, spec, Some(&netlist)),
                    Err(FourierError::CurrentObservation { .. })
                ),
                "{spec}"
            );
        }
        result.current_impulses.as_mut().unwrap()[0].complete = false;
        assert!(
            spectrum(&result, "I(X1.V1)", None)
                .unwrap_err()
                .to_string()
                .contains("incomplete")
        );
        result.current_impulses = Some(vec![]);
        assert!(
            spectrum(&result, "I(X1.V1)", None)
                .unwrap_err()
                .to_string()
                .contains("no complete")
        );
        assert!(spectrum(&result, "V(out)", None).is_ok());
        result.current_impulses = None;
        assert_eq!(
            spectrum(&result, "I(X1.V1)", None).unwrap().dc_component,
            0.0
        );
    }

    #[test]
    fn fourier_current_impulse_complete_zero_allows_regular_nonlinear_current() {
        let mut result = fixture();
        result.current_impulses.as_mut().unwrap()[0].points.clear();
        result.branch_currents[0].fill(-2.0);
        let netlist = Netlist::parse("regular\nV1 out 0 0\n.end\n").unwrap();
        close(
            spectrum(&result, "{ABS(I(X1.V1))}", Some(&netlist))
                .unwrap()
                .dc_component,
            2.0,
        );
        result.branch_currents[0].clear();
        assert!(spectrum(&result, "I(X1.V1)", None).is_err());
    }

    #[test]
    fn fourier_current_impulse_outside_window_does_not_block_regular_algebra() {
        let mut result = fixture();
        result.current_impulses.as_mut().unwrap()[0].points[0].time = 0.25;
        result.branch_currents[0].fill(-2.0);
        let netlist = Netlist::parse("regular final period\nV1 out 0 0\n.end\n").unwrap();
        close(
            spectrum(&result, "{ABS(I(X1.V1))}", Some(&netlist))
                .unwrap()
                .dc_component,
            2.0,
        );
        close(
            spectrum(&result, "IM(X1.V1)", None).unwrap().dc_component,
            2.0,
        );
    }

    #[test]
    fn fourier_current_impulse_raw_names_bind_inventory_without_guessing_node_suffixes() {
        let mut result = fixture();
        result.node_names[0] = "x1.ic".into();
        result.current_impulses = Some(vec![]);
        close(spectrum(&result, "x1:ic", None).unwrap().dc_component, 3.0);
        assert!(
            spectrum(&result, "x1:q1:ic", None)
                .unwrap_err()
                .to_string()
                .contains("no complete impulse history")
        );
    }

    #[test]
    fn fourier_current_impulse_n_probe_preserves_node_precedence() {
        let mut result = fixture();
        result.node_names[0] = "x1:q1:ic".into();
        let netlist = Netlist::parse("node precedence\nV1 out 0 3\n.end\n").unwrap();
        let voltage = spectrum(&result, "V(x1:q1:ic)", Some(&netlist)).unwrap();
        for spec in ["N(x1:q1:ic)", "{N(X1.Q1:IC)}", "V(x1:q1:ic)"] {
            let output = spectrum(&result, spec, Some(&netlist)).unwrap();
            close(output.dc_component, 3.0);
            for (harmonic, reference) in output.harmonics.iter().zip(&voltage.harmonics) {
                assert_eq!(harmonic.magnitude, reference.magnitude);
            }
        }
        for spec in ["@X1:Q1[ic]", "IC(X1:Q1)"] {
            close(spectrum(&result, spec, None).unwrap().dc_component, -0.002);
        }
    }

    #[test]
    fn fourier_current_impulse_n_node_needs_no_current_coverage() {
        let mut result = fixture();
        result.node_names[0] = "marker:IC".into();
        result.current_impulses = Some(vec![]);
        close(
            spectrum(&result, "N(marker:IC)", None)
                .unwrap()
                .dc_component,
            3.0,
        );
        assert!(spectrum(&result, "@X1:Q1[ic]", None).is_err());
    }

    #[test]
    fn current_impulse_n_measurements_keep_the_node_value() {
        let mut result = fixture();
        result.node_names[0] = "x1:q1:ic".into();
        let netlist = Netlist::parse(
            "node measures\nV1 out 0 3\n\
             .meas tran area INTEG N(x1:q1:ic) FROM=1 TO=2\n\
             .meas tran expr INTEG {N(x1:q1:ic)} FROM=1 TO=2\n\
             .meas tran peak MAX N(x1:q1:ic) FROM=1 TO=2\n.end\n",
        )
        .unwrap();
        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 3);
        for measurement in measurements {
            assert!(measurement.passed, "{measurement:?}");
            close(measurement.value.unwrap(), 3.0);
        }
    }

    #[test]
    fn fourier_current_impulse_resume_seam_matches_uninterrupted_window() {
        let mut full = fixture();
        full.current_impulses.as_mut().unwrap()[0].points.insert(
            0,
            CurrentImpulsePoint {
                time: 1.0,
                charge_coulombs: 0.003,
            },
        );
        let expected = spectrum(&full, "I(X1.V1)", None).unwrap();
        let mut resumed = full.clone();
        resumed.time.drain(..128);
        resumed.branch_currents[0].drain(..128);
        // The physical event accepted at the checkpoint is not replayed.
        resumed.current_impulses.as_mut().unwrap()[0]
            .points
            .remove(0);
        assert_eq!(spectrum(&resumed, "I(X1.V1)", None).unwrap(), expected);
        close(expected.dc_component, 0.002);
    }

    #[test]
    fn fourier_current_impulse_rejects_alias_collision_bad_points_and_honors_abort() {
        let mut result = fixture();
        let mut duplicate = result.current_impulses.as_ref().unwrap()[0].clone();
        duplicate.owner = CurrentImpulseOwner::Branch {
            branch_name: "x1:v1".into(),
        };
        result.current_impulses.as_mut().unwrap().push(duplicate);
        assert!(
            spectrum(&result, "I(X1.V1)", None)
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        result.current_impulses.as_mut().unwrap().pop();
        result.current_impulses.as_mut().unwrap()[0].points[0].charge_coulombs = Value::NAN;
        assert!(spectrum(&result, "I(X1.V1)", None).is_err());
        struct Cancel;
        impl AbortSignal for Cancel {
            fn is_aborted(&self) -> bool {
                true
            }
        }
        assert!(matches!(
            resolve(None, &result, "I(X1.V1)", (1.0, 2.0), &Cancel),
            Err(ImpulseObservationError::Aborted)
        ));
    }

    #[test]
    fn fourier_current_impulse_preserves_subnormal_charge_and_extreme_time_scale() {
        let mut result = fixture();
        for time in &mut result.time {
            *time *= 1e-300;
        }
        result.current_impulses.as_mut().unwrap()[0].points[0] = CurrentImpulsePoint {
            time: 1.25e-300,
            charge_coulombs: Value::from_bits(1),
        };
        let output = FourierAnalysis::new(FourierConfig::new(1e300).with_harmonics(1))
            .analyze_transient_output_with_abort(
                None,
                &result,
                "I(X1.V1)",
                &result.branch_currents[0],
                &NoAbort,
            )
            .unwrap();
        let expected = Value::from_bits(1) / 1e-300;
        assert!((output.dc_component / expected - 1.0).abs() < 2e-14);
        assert!((output.harmonics[1].magnitude / (2.0 * expected) - 1.0).abs() < 2e-14);
    }
}
