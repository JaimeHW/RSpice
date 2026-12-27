//! Generated AC stamps cache coefficients before they know the frequency.
//! Keep a separate exponent for products crossing operator boundaries and
//! recover small terms in sums of parallel charges. The original CFG outputs
//! stay live: operand checks, histories and transient stamps are unaffected.

use super::{
    BTreeMap, CfgBinaryOp as Op, CfgFunction, CfgTerminator, CfgUnaryOp, CfgValueKind as Kind,
    CfgValueType, DynamicPower, FrequencyEntry, HashMap, HashSet, MirEquationKind, StampPlan,
    ValueId, back_edge_targets,
};
use crate::canonical_ir::schedule::immediate_post_dominators;
use rspice_veriloga_runtime::arithmetic::ScaledValue;

#[derive(Clone)]
enum Factor {
    Number(f64),
    Input(ValueId),
    Output(usize),
    Temporary(usize),
}

#[derive(Clone, Default)]
struct Term {
    negative: bool,
    factors: Vec<(Factor, bool)>,
    guards: Vec<(Factor, bool)>,
}

/// Address intermediate results by index so shared subexpressions are only
/// emitted once, even if two operands of a product use the same tangent.
enum Temporary {
    Sum(Vec<Term>),
    // Keep each product intact through the sum and divide only once.
    Dot {
        pairs: Vec<[Vec<Term>; 2]>,
        divisor: Vec<Term>,
    },
}

/// A scalar or an individual packed derivative lane.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Part {
    id: ValueId,
    lane: Option<u32>,
}

impl Part {
    fn at(self, id: ValueId) -> Self {
        Self { id, ..self }
    }

    fn scalar(id: ValueId) -> Self {
        Self { id, lane: None }
    }

    fn absent(self, function: &CfgFunction) -> bool {
        matches!((self.lane, &function.value(self.id).kind),
            (Some(lane), Kind::LaneWiden { input })
                if function.lane_position(*input, lane).is_none())
    }
}

/// Recover a diamond's result using the original condition. Its arms may
/// themselves contain diamonds. Leave loop-carried parameters opaque.
type Choices = HashMap<ValueId, (ValueId, ValueId, ValueId)>;

pub(super) fn choices(function: &CfgFunction) -> Choices {
    let mut choices = Choices::new();
    if function.blocks.len() == 1 {
        return choices;
    }
    let joins = immediate_post_dominators(function);
    let headers = back_edge_targets(function);
    let mut incoming = vec![0; function.blocks.len()];
    for block in &function.blocks {
        for target in block.successors() {
            incoming[usize::from(target)] += 1;
        }
    }
    for block in &function.blocks {
        let CfgTerminator::Branch {
            condition,
            then_target,
            then_args,
            else_target,
            else_args,
        } = &block.terminator
        else {
            continue;
        };
        let Some(join) = joins[usize::from(block.id)] else {
            continue;
        };
        if then_target == else_target
            || join == block.id
            || incoming[usize::from(join)] != 2
            || headers.contains(&join)
        {
            continue;
        }
        let arm = |mut current, direct| {
            if current == join {
                return Some(direct);
            }
            if incoming[usize::from(current)] != 1 {
                return None;
            }
            // Skip over nested control flow to the edge actually supplying
            // this arm's argument. No arm is replayed at AC stamp time.
            while current != block.id && !headers.contains(&current) {
                let next = joins[usize::from(current)]?;
                if next == current {
                    return None;
                }
                if next == join {
                    return match &function.block(current).terminator {
                        CfgTerminator::Jump { target, args } if *target == join => Some(args),
                        _ => None,
                    };
                }
                current = next;
            }
            None
        };
        let (Some(yes), Some(no)) = (arm(*then_target, then_args), arm(*else_target, else_args))
        else {
            continue;
        };
        for ((&param, &a), &b) in function.block(join).params.iter().zip(yes).zip(no) {
            choices.insert(param, (*condition, a, b));
        }
    }
    choices
}

pub(super) struct Coefficient {
    terms: Vec<Term>,
    temporaries: Vec<(usize, Temporary)>,
    constant: Option<ScaledValue>,
    pub slot: usize,
}

/// The bias load caches shared input values. Only the first reactive stamp
/// at that bias needs to evaluate the nested gain program.
#[derive(Default)]
pub(super) struct DeferredInputs {
    slots: HashMap<ValueId, usize>,
    pub positions: Option<Vec<usize>>,
}

/// Explicit terminal-charge devices use the charge-routing arithmetic.
/// For ordinary Verilog-A, recover the gain applied to each dynamic term.
pub(super) enum RateGains {
    TerminalCharges,
    Polynomial,
    Projected(HashSet<ValueId>),
}

impl RateGains {
    fn applies(&self, id: ValueId) -> bool {
        match self {
            Self::TerminalCharges => false,
            Self::Polynomial => true,
            Self::Projected(rates) => !rates.is_empty() && rates.contains(&id),
        }
    }
}

struct Recovery<'a> {
    function: &'a CfgFunction,
    choices: &'a Choices,
    general: bool,
    primal: &'a [bool],
    gains: &'a RateGains,
    remaining: usize,
    parts: Vec<Part>,
    references: Vec<usize>,
    cached: HashMap<Part, usize>,
    dynamic: bool,
}

impl Recovery<'_> {
    fn defer(&mut self, part: Part) -> Factor {
        let index = *self.cached.entry(part).or_insert_with(|| {
            self.parts.push(part);
            self.parts.len() - 1
        });
        self.references.push(index);
        self.dynamic = true;
        Factor::Temporary(index)
    }

    /// Visit the shared operands bottom-up. A chain of product rules can be
    /// deep even for a linear-sized DAG. Keep both the walk and the emitted
    /// bindings iterative and use the same work budget as the outer gains.
    fn temporaries(&mut self) -> Option<Vec<(usize, Temporary)>> {
        enum Step {
            Visit(usize),
            Emit(usize, Temporary),
        }
        let mut stack: Vec<_> = self.references.drain(..).map(Step::Visit).collect();
        let mut ordered = Vec::new();
        let mut active = Vec::new();
        let mut emitted = Vec::new();
        while let Some(step) = stack.pop() {
            match step {
                Step::Visit(index) => {
                    emitted.resize(self.parts.len(), false);
                    active.resize(self.parts.len(), false);
                    if emitted[index] {
                        continue;
                    }
                    if std::mem::replace(&mut active[index], true) {
                        return None; // a loop-carried gain has no finite expansion
                    }
                    let part = self.parts[index];
                    let function = self.function;
                    let value = match &function.value(part.id).kind {
                        Kind::LaneSumProductsDiv { terms, divisor }
                        | Kind::SumProductsDiv { terms, divisor } => {
                            let mut pairs = Vec::new();
                            for &(v, k) in terms {
                                if !part.at(v).absent(function) {
                                    pairs.push([
                                        self.terms(&[(v, false)], part.lane, true)?,
                                        self.terms(&[(k, false)], None, true)?,
                                    ]);
                                }
                            }
                            let divisor = self.terms(&[(*divisor, false)], None, true)?;
                            Temporary::Dot { pairs, divisor }
                        }
                        _ => Temporary::Sum(self.terms(&[(part.id, false)], part.lane, true)?),
                    };
                    stack.push(Step::Emit(index, value));
                    stack.extend(self.references.drain(..).map(Step::Visit));
                }
                Step::Emit(index, value) => {
                    emitted[index] = true;
                    ordered.push((index, value));
                }
            }
        }
        Some(ordered)
    }

    fn terms(
        &mut self,
        roots: &[(ValueId, bool)],
        lane: Option<u32>,
        nested: bool,
    ) -> Option<Vec<Term>> {
        let function = self.function;
        let primal = self.primal;
        let mut terms = Vec::new();
        let mut pending: Vec<_> = roots
            .iter()
            .rev()
            .map(|&(id, negative)| {
                (
                    vec![(Part { id, lane }, false)],
                    Term {
                        negative,
                        ..Term::default()
                    },
                    nested,
                )
            })
            .collect();
        let mut product = false;
        let mut addends = roots.len();
        while let Some((mut operands, mut term, mut extended)) = pending.pop() {
            while let Some((part, divide)) = operands.pop() {
                self.remaining = self.remaining.checked_sub(1)?;
                extended |= self.gains.applies(part.id);
                let value = function.value(part.id);
                let factor = match value.kind {
                    // An authored gain, e.g. (a*b)*ddt(q), has already
                    // rounded to a real. Only work across multiplication
                    // introduced by charge recovery or differentiation.
                    Kind::Binary {
                        op: Op::Add | Op::Sub | Op::Mul | Op::Div,
                        ..
                    } if primal[usize::from(part.id)] => {
                        self.dynamic = true;
                        Factor::Input(part.id)
                    }
                    Kind::LaneExtract { input, lane } => {
                        operands.push((
                            Part {
                                id: input,
                                lane: Some(lane),
                            },
                            divide,
                        ));
                        continue;
                    }
                    Kind::LaneWiden { input } => {
                        if part.absent(function) {
                            term.factors.push((Factor::Number(0.), divide));
                        } else {
                            operands.push((part.at(input), divide));
                        }
                        continue;
                    }
                    // Inside a dot product, evaluate a scalar gain once
                    // instead of distributing other factors over the sum.
                    // This also keeps the two arms of a packed selection
                    // from duplicating their surrounding products.
                    Kind::Binary {
                        op: Op::Add | Op::Sub,
                        ..
                    }
                    | Kind::Select { .. }
                        if nested
                            && !divide
                            && (!operands.is_empty() || !term.factors.is_empty())
                            && (part.lane.is_some()
                                || matches!(value.kind, Kind::Binary { .. })) =>
                    {
                        self.defer(part)
                    }
                    Kind::Binary {
                        op: op @ (Op::Add | Op::Sub),
                        left,
                        right,
                    }
                    | Kind::LaneBinary {
                        op: op @ (Op::Add | Op::Sub),
                        left,
                        right,
                    } if !divide => {
                        // Differential probes subtract two widened unit vectors;
                        // only one contributes to each lane.
                        if part.at(left).absent(function) {
                            term.negative ^= op == Op::Sub;
                            operands.push((part.at(right), false));
                        } else if part.at(right).absent(function) {
                            operands.push((part.at(left), false));
                        } else {
                            self.remaining = self.remaining.checked_sub(
                                operands.len() + term.factors.len() + term.guards.len(),
                            )?;
                            addends += 1;
                            let mut rhs = operands.clone();
                            rhs.push((part.at(right), false));
                            let mut other = term.clone();
                            other.negative ^= op == Op::Sub;
                            pending.push((rhs, other, extended));
                            operands.push((part.at(left), false));
                        }
                        continue;
                    }
                    Kind::LaneSumProductsDiv { ref terms, divisor }
                    | Kind::SumProductsDiv { ref terms, divisor }
                        if !divide =>
                    {
                        // AD may rescale the same probe into a packed dot
                        // product. Do not distribute a multi-term quotient.
                        let mut active = terms
                            .iter()
                            .copied()
                            .filter(|&(v, _)| !part.at(v).absent(function));
                        let (vector, scalar) = active.next()?;
                        if active.next().is_none() {
                            operands.push((Part::scalar(divisor), true));
                            operands.push((Part::scalar(scalar), false));
                            operands.push((part.at(vector), false));
                            continue;
                        }
                        if !extended {
                            return None;
                        }
                        product = true;
                        self.defer(part)
                    }
                    Kind::Unary {
                        op: op @ (CfgUnaryOp::Neg | CfgUnaryOp::FreezeDerivative),
                        input,
                    } => {
                        term.negative ^= op == CfgUnaryOp::Neg;
                        operands.push((part.at(input), divide));
                        continue;
                    }
                    Kind::Binary {
                        op: Op::CheckedValue,
                        right,
                        ..
                    } => {
                        // On success the checked scalar is its right operand.
                        // A failed check exits before publication.
                        operands.push((part.at(right), divide));
                        continue;
                    }
                    Kind::Binary {
                        op: op @ (Op::Mul | Op::Div),
                        left,
                        right,
                    }
                    | Kind::LaneScalar {
                        op: op @ (Op::Mul | Op::Div),
                        input: left,
                        scalar: right,
                    } => {
                        if divide && op == Op::Div {
                            return None;
                        }
                        operands.push((Part::scalar(right), divide || op == Op::Div));
                        operands.push((part.at(left), divide));
                        continue;
                    }
                    Kind::BlockParameter | Kind::Select { .. }
                        if !divide
                            && let Some((condition, yes, no)) = self.choice(part, extended) =>
                    {
                        // A join can sit inside a product or numerator.
                        // Both arms still need the factors on either
                        // side of that join, e.g. a*(s ? ddt(b*v) : 0).
                        self.dynamic = true;
                        self.remaining = self
                            .remaining
                            .checked_sub(operands.len() + term.factors.len() + term.guards.len())?;
                        let mut otherwise = operands.clone();
                        otherwise.push((part.at(no), false));
                        let mut other = term.clone();
                        other.guards.push((Factor::Input(condition), false));
                        pending.push((otherwise, other, extended));
                        term.guards.push((Factor::Input(condition), true));
                        operands.push((part.at(yes), false));
                        continue;
                    }
                    Kind::LaneSplat(v) | Kind::RealConstant(v) if v.is_finite() => {
                        if v.abs() == 1. {
                            term.negative ^= v.is_sign_negative();
                            continue;
                        }
                        Factor::Number(v)
                    }
                    Kind::Parameter(_)
                    | Kind::Temperature
                    | Kind::ThermalVoltage
                    | Kind::ThermalVoltagePerKelvin
                    | Kind::Multiplicity
                    | Kind::NodePotential(_)
                    | Kind::BranchUnknownFlow(_) => {
                        self.dynamic = true;
                        Factor::Input(part.id)
                    }
                    // Reuse the actual bias-point gain or nonlinear derivative.
                    // AD may use predicates numerically, e.g. 2*(x>0)-1 for
                    // abs(x). numeric_newton_output supplies their 0/1 values.
                    _ if extended && value.value_type == CfgValueType::Boolean
                        || value.value_type == CfgValueType::Real
                            && (self.general
                                || extended
                                || matches!(
                                    value.kind,
                                    Kind::Unary { .. } | Kind::BlockParameter
                                )) =>
                    {
                        self.dynamic = true;
                        Factor::Input(part.id)
                    }
                    _ => return None,
                };
                term.factors.push((factor, divide));
            }
            // A disabled contribution is often zero times a literal
            // capacitance. Drop that product without assuming anything
            // about model inputs or discarding a possible division by zero.
            if !term.guards.is_empty()
                && term
                    .factors
                    .iter()
                    .all(|f| matches!(f, (Factor::Number(_), false)))
                && term
                    .factors
                    .iter()
                    .any(|f| matches!(f, (Factor::Number(v), false) if *v == 0.))
            {
                continue;
            }
            // A lone reciprocal can also exceed binary64 before stamping.
            product |= term.factors.len() > 1 || matches!(term.factors.as_slice(), [(_, true)]);
            terms.push(term);
        }
        if !nested && !product && (addends < 3 || terms.len() < 3) {
            return None;
        }
        Some(terms)
    }

    fn choice(&self, part: Part, extended: bool) -> Option<(ValueId, ValueId, ValueId)> {
        match self.function.value(part.id).kind {
            Kind::Select {
                condition,
                then_value,
                else_value,
            } if extended && part.lane.is_some() => Some((condition, then_value, else_value)),
            _ => self.choices.get(&part.id).copied(),
        }
    }
}

impl Coefficient {
    fn recover(
        function: &CfgFunction,
        roots: &[(ValueId, bool)],
        choices: &Choices,
        general: bool,
        primal: &[bool],
        gains: &RateGains,
    ) -> Option<Box<Self>> {
        // Bound DAG unfolding and duplication of partially built terms across
        // all operands. Nested dot products are referenced by index, not copied.
        let mut recovery = Recovery {
            function,
            choices,
            general,
            primal,
            gains,
            remaining: function
                .values
                .len()
                .saturating_mul(2)
                .saturating_add(roots.len()),
            parts: Vec::new(),
            references: Vec::new(),
            cached: HashMap::new(),
            dynamic: false,
        };
        let terms = recovery.terms(roots, None, false)?;
        let temporaries = recovery.temporaries()?;
        let constant = if recovery.dynamic {
            None
        } else {
            Some(constant(&terms)?)
        };
        Some(Box::new(Self {
            terms,
            temporaries,
            constant,
            slot: 0,
        }))
    }

    pub(super) fn deferred(&self) -> bool {
        !self.temporaries.is_empty()
    }

    pub(super) fn place(
        &mut self,
        outputs: &mut Vec<ValueId>,
        slot: usize,
        cache: &mut DeferredInputs,
    ) {
        self.slot = slot;
        let DeferredInputs { slots, positions } = cache;
        let mut deferred = self.deferred().then(|| positions.get_or_insert_default());
        let mut place = |terms: &mut [Term]| {
            for term in terms {
                for (factor, _) in term.factors.iter_mut().chain(&mut term.guards) {
                    if let Factor::Input(id) = *factor {
                        let position = if let Some(inputs) = &mut deferred {
                            *slots.entry(id).or_insert_with(|| {
                                inputs.push(outputs.len());
                                outputs.push(id);
                                inputs.len() - 1
                            })
                        } else {
                            let position = outputs.len();
                            outputs.push(id);
                            position
                        };
                        *factor = Factor::Output(position);
                    }
                }
            }
        };
        place(&mut self.terms);
        for (_, temporary) in &mut self.temporaries {
            match temporary {
                Temporary::Sum(terms) => place(terms),
                Temporary::Dot { pairs, divisor } => {
                    for operand in pairs.iter_mut().flatten() {
                        place(operand);
                    }
                    place(divisor);
                }
            }
        }
    }

    pub(super) fn emit(&self, value: impl Fn(usize) -> String) -> String {
        if let Some(value) = self.constant {
            let [v, e] = value.parts();
            return format!("[{v:?}f64, f64::from_bits({})]", e.to_bits());
        }
        if self.temporaries.is_empty() {
            return format!("{}.parts()", self.sum(&self.terms, &value));
        }
        let mut bindings = String::new();
        for (index, temporary) in &self.temporaries {
            let expression = match temporary {
                Temporary::Sum(terms) => self.sum(terms, &value),
                Temporary::Dot { pairs, divisor } => {
                    let pairs = pairs
                        .iter()
                        .map(|[v, k]| format!("[{},{}]", self.sum(v, &value), self.sum(k, &value)))
                        .collect::<Vec<_>>()
                        .join(",");
                    let divisor = self.sum(divisor, &value);
                    format!(
                        "AcScale::sum_products_div([{pairs}].into_iter(),{divisor}).unwrap_or(AcScale::new(f64::NAN))"
                    )
                }
            };
            bindings.push_str(&format!("let ac_gain_{index}={expression};"));
        }
        format!("{{{bindings}{}.parts()}}", self.sum(&self.terms, &value))
    }

    fn sum(&self, summands: &[Term], value: &impl Fn(usize) -> String) -> String {
        let input = |factor: &Factor| match factor {
            Factor::Number(v) => format!("{v:?}f64"),
            Factor::Output(pos) => value(*pos),
            Factor::Input(_) => unreachable!("coefficient has not been placed"),
            Factor::Temporary(_) => unreachable!("a scaled result is not a binary64 input"),
        };
        let mut terms = Vec::with_capacity(summands.len());
        for term in summands {
            let mut expr = format!("AcScale::new({}1.)", if term.negative { "-" } else { "" });
            let mut bindings = String::new();
            for (index, (factor, divide)) in term.factors.iter().enumerate() {
                if index > 0 && index.is_multiple_of(16) {
                    // Bound method-call nesting on long chains of gains.
                    bindings.push_str(&format!("let gain={expr};"));
                    expr = "gain".to_owned();
                }
                let op = if *divide { "divide" } else { "multiply" };
                let scaled = match factor {
                    Factor::Temporary(i) => format!("ac_gain_{i}"),
                    _ => format!("AcScale::new({})", input(factor)),
                };
                if index == 0 && !term.negative && !divide && !self.temporaries.is_empty() {
                    expr = scaled;
                } else {
                    expr.push_str(&format!(".{op}({scaled})"));
                }
            }
            if !bindings.is_empty() {
                expr = format!("{{{bindings}{expr}}}");
            }
            if !term.guards.is_empty() {
                let guard = term
                    .guards
                    .iter()
                    .map(|(factor, positive)| {
                        let op = if *positive { "!=" } else { "==" };
                        format!("{} {op} 0.", input(factor))
                    })
                    .collect::<Vec<_>>()
                    .join(" && ");
                expr = format!("if {guard} {{ {expr} }} else {{ AcScale::new(0.) }}");
            }
            terms.push(expr);
        }
        if terms.is_empty() {
            return "AcScale::new(0.)".to_owned();
        }
        if terms.len() == 1 {
            return format!("({})", terms[0]);
        }
        if let [a, b] = terms.as_slice() {
            return format!("({a}).plus({b})");
        }
        let products = terms
            .into_iter()
            .map(|term| format!("[{term},AcScale::new(1.),AcScale::new(1.)]"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "AcScale::sum_triple_products_ratio([{products}].into_iter(),[[AcScale::new(1.);3]].into_iter()).unwrap_or(AcScale::new(f64::NAN))"
        )
    }
}

fn constant(terms: &[Term]) -> Option<ScaledValue> {
    let one = ScaledValue::new(1.);
    let mut values = Vec::with_capacity(terms.len());
    for term in terms {
        let mut scaled = ScaledValue::new(if term.negative { -1. } else { 1. });
        for (factor, divide) in &term.factors {
            let Factor::Number(v) = *factor else {
                unreachable!()
            };
            scaled = if *divide {
                scaled.divide(ScaledValue::new(v))
            } else {
                scaled.multiply(ScaledValue::new(v))
            };
        }
        values.push([scaled, one, one]);
    }
    let sum =
        ScaledValue::sum_triple_products_ratio(values.into_iter(), [[one; 3]].into_iter()).ok()?;
    sum.is_finite().then_some(sum)
}

/// Dense first-order lanes and the general polynomial path are mutually
/// exclusive. Take only affected lanes off the ordinary stamp path. Opposite
/// orientations of the same branch contribute with opposite signs.
pub(super) fn plan(
    function: &CfgFunction,
    primal_ids: &[Option<ValueId>],
    gains: &RateGains,
    conduction: &StampPlan,
    reactive: &mut StampPlan,
    frequency: &mut Vec<FrequencyEntry>,
) -> Vec<ValueId> {
    let general = !frequency.is_empty();
    if !general && reactive.rows.is_empty() {
        return Vec::new();
    }
    let mut primal = vec![false; function.values.len()];
    for &id in primal_ids.iter().flatten() {
        primal[usize::from(id)] = true;
    }
    let mut checks = Vec::new();
    let choices = choices(function);
    let mut entries = std::mem::take(frequency);
    for (equation, row) in reactive.rows.iter().enumerate() {
        for &(unknown, value) in &row.derivatives {
            entries.push(FrequencyEntry {
                equation,
                unknown,
                power: DynamicPower::default().differentiated(),
                sites: Vec::new(),
                value,
                position: 0,
                active: None,
                active_position: None,
                extended: None,
            });
        }
    }
    let mut groups = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let row = &conduction.rows[entry.equation];
        if row.kind != MirEquationKind::Current {
            continue;
        }
        let key = (
            row.pos.min(row.neg),
            row.pos.max(row.neg),
            entry.unknown,
            entry.power,
            entry.active,
        );
        groups
            .entry(key)
            .or_insert_with(Vec::new)
            .push((index, row.pos > row.neg));
    }
    let mut resolved = HashSet::new();
    let mut moved = HashSet::new();
    // Even two statements can contain three or more terms, as in
    // `I(p)<+x; I(p)<+gain*x-x;`. Count terms after inspecting the roots.
    for group in groups.values().filter(|group| group.len() >= 2) {
        let (first, reversed) = group[0];
        let roots: Vec<_> = group
            .iter()
            .map(|&(at, flip)| (entries[at].value, flip != reversed))
            .collect();
        let Some(extended) =
            Coefficient::recover(function, &roots, &choices, general, &primal, gains)
        else {
            continue;
        };
        entries[first].extended = Some(extended);
        for &(index, _) in &group[1..] {
            let entry = &entries[index];
            resolved.insert(index);
            moved.insert((entry.equation, entry.unknown));
            checks.push(entry.value);
        }
    }
    for (index, mut entry) in entries.into_iter().enumerate() {
        if resolved.contains(&index) {
            continue;
        }
        if entry.extended.is_none() {
            entry.extended = Coefficient::recover(
                function,
                &[(entry.value, false)],
                &choices,
                general,
                &primal,
                gains,
            );
        }
        if entry.extended.is_some() {
            moved.insert((entry.equation, entry.unknown));
        } else if !general {
            continue;
        }
        frequency.push(entry);
    }
    for (index, row) in reactive.rows.iter_mut().enumerate() {
        row.derivatives
            .retain(|&(unknown, _)| !moved.contains(&(index, unknown)));
    }
    checks
}
