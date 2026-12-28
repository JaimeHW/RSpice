//! Polynomial frequency expansion used by the optional Rust-source emitter.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::validation_factor;
use crate::canonical_ir::cfg::{
    CfgBinaryOp, CfgFunction, CfgInstruction, CfgTerminator, CfgUnaryOp, CfgValue, CfgValueKind,
    CfgValueType,
};
use crate::canonical_ir::{ExprId, ShapeId, ValueId};
use crate::metrics::{PipelineCancelled, PipelineControl, PipelinePhase};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DynamicPower {
    pub ddt: u32,
    pub idt: u32,
    // Interned multiset of transfer-function sites. The common D/I-only
    // case has ID zero and does not touch the table.
    pub(super) factors: u32,
}

impl DynamicPower {
    pub(crate) fn differentiated(self) -> Self {
        Self {
            ddt: self.ddt + 1,
            ..self
        }
    }
    fn integrated(self) -> Self {
        Self {
            idt: self.idt + 1,
            ..self
        }
    }
    fn needs_guard(self) -> bool {
        self.idt > 0 || self.factors != 0
    }
}

#[derive(Default)]
struct FactorTable {
    ids: BTreeMap<std::rc::Rc<[ExprId]>, u32>,
    sites: Vec<std::rc::Rc<[ExprId]>>,
}
impl FactorTable {
    fn get(&self, id: u32) -> &[ExprId] {
        if id == 0 {
            &[]
        } else {
            &self.sites[(id - 1) as usize]
        }
    }
    fn intern(&mut self, sites: Vec<ExprId>) -> u32 {
        if sites.is_empty() {
            return 0;
        }
        if let Some(id) = self.ids.get(sites.as_slice()) {
            return *id;
        }
        let id = self.sites.len() as u32 + 1;
        let sites: std::rc::Rc<[ExprId]> = sites.into();
        self.sites.push(sites.clone());
        self.ids.insert(sites, id);
        id
    }
}

#[derive(Default)]
struct Products(std::cell::RefCell<FactorTable>);
impl Products {
    fn sites(&self, power: DynamicPower) -> Vec<ExprId> {
        if power.factors == 0 {
            return Vec::new();
        }
        self.0.borrow().get(power.factors).to_vec()
    }
    fn degree(&self, power: DynamicPower) -> u64 {
        let sites = if power.factors == 0 {
            0
        } else {
            self.0.borrow().get(power.factors).len()
        };
        u64::from(power.ddt) + u64::from(power.idt) + sites as u64
    }
    fn with_site(&self, power: DynamicPower, site: ExprId) -> DynamicPower {
        let mut sites = self.sites(power);
        let i = sites.partition_point(|x| *x < site);
        sites.insert(i, site);
        DynamicPower {
            factors: self.0.borrow_mut().intern(sites),
            ..power
        }
    }
    fn without_site(&self, power: DynamicPower, site: ExprId) -> DynamicPower {
        let mut sites = self.sites(power);
        let i = sites
            .binary_search(&site)
            .expect("site in its own frequency term");
        sites.remove(i);
        DynamicPower {
            factors: self.0.borrow_mut().intern(sites),
            ..power
        }
    }
    fn product(&self, a: DynamicPower, b: DynamicPower) -> DynamicPower {
        let factors = match (a.factors, b.factors) {
            (0, x) | (x, 0) => x,
            _ => {
                let mut sites = self.sites(a);
                sites.extend_from_slice(self.0.borrow().get(b.factors));
                sites.sort_unstable();
                self.0.borrow_mut().intern(sites)
            }
        };
        DynamicPower {
            ddt: a.ddt + b.ddt,
            idt: a.idt + b.idt,
            factors,
        }
    }
}

#[derive(Debug)]
pub(crate) enum FrequencyError {
    Cancelled(PipelineCancelled),
    Unsupported(String),
}

type Polynomial = BTreeMap<DynamicPower, ValueId>;
type Powers = BTreeSet<DynamicPower>;

#[derive(Clone)]
pub(crate) struct FrequencyCoefficient {
    pub value: ValueId,
    pub sites: Vec<ExprId>,
    /// A scalar zero/one value, independent of the numerical coefficient.
    /// Integrals and filters can be singular at the requested frequency.
    pub active: Option<ValueId>,
}

/// Append the frequency coefficients of `roots`, including the constant term,
/// retaining all existing ids.
/// `primal_count` is the size before AD's scalar `ddx` preparation: source
/// readbacks are frozen coefficients, but the symbolic operations introduced
/// to differentiate those readbacks still carry their integration multipliers.
pub(crate) fn expand(
    function: &mut CfgFunction,
    primal_count: usize,
    roots: &[ValueId],
    control: &dyn PipelineControl,
) -> Result<Vec<BTreeMap<DynamicPower, FrequencyCoefficient>>, FrequencyError> {
    let products = Products::default();
    let source = function.clone();
    let count = source.values.len();
    // The operating point also supplies AD's explicitly held scales. For
    // example tanh splits its tangent across two sech factors using
    // sqrt(max(abs(dx), 1)). Only dx itself carries the transfer. Expanding
    // the scale would turn a conditioning choice into a nonlinear function
    // of frequency. A separate use of dx still needs its full polynomial.
    let frozen = |value: &CfgValue| {
        usize::from(value.id) < primal_count
            || value.value_type == CfgValueType::Boolean
            || matches!(
                value.kind,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::FreezeDerivative,
                    ..
                }
            )
    };
    let mut inputs = vec![Vec::new(); count];
    for value in &source.values {
        if !frozen(value) {
            inputs[usize::from(value.id)] = value.kind.operands();
        }
    }
    for block in &source.blocks {
        for (target, args) in block.terminator.edges() {
            for (&param, &arg) in source.block(target).params.iter().zip(args) {
                if !frozen(source.value(param)) {
                    inputs[usize::from(param)].push(arg);
                }
            }
        }
    }
    let mut needed = vec![false; count];
    let mut pending = roots.to_vec();
    while let Some(value) = pending.pop() {
        if !std::mem::replace(&mut needed[usize::from(value)], true) {
            pending.extend(&inputs[usize::from(value)]);
        }
    }
    let mut users = vec![Vec::new(); count];
    let mut queue = VecDeque::new();
    let mut queued = needed.clone();
    let mut powers = vec![Powers::new(); count];
    for (index, operands) in inputs
        .iter()
        .enumerate()
        .filter(|(index, _)| needed[*index])
    {
        queue.push_back(index);
        for operand in operands {
            users[usize::from(*operand)].push(index);
        }
    }
    let mut iterations = 0usize;
    while let Some(index) = queue.pop_front() {
        queued[index] = false;
        iterations += 1;
        if iterations.is_multiple_of(1024) && control.is_cancelled() {
            return Err(FrequencyError::Cancelled(PipelineCancelled {
                phase: PipelinePhase::DerivativeExtraction,
            }));
        }
        let value = &source.values[index];
        let next = if matches!(
            value.kind,
            CfgValueKind::RealConstant(0.0) | CfgValueKind::LaneSplat(0.0)
        ) {
            // A literal zero has no transfer. An operating-point expression
            // that merely evaluates to zero still has its structural support.
            Powers::new()
        } else if frozen(value) {
            Powers::from([DynamicPower::default()])
        } else {
            value_powers(&value.kind, &inputs[index], &powers, &products)?
        };
        if next
            .iter()
            .any(|power| products.degree(*power) > count as u64)
        {
            return Err(FrequencyError::Unsupported("an integration multiplier recurs through a loop; its frequency response has no finite coefficient expansion".into()));
        }
        let old_len = powers[index].len();
        powers[index].extend(next);
        if old_len != powers[index].len() {
            for &user in &users[index] {
                if !std::mem::replace(&mut queued[user], true) {
                    queue.push_back(user);
                }
            }
        }
    }

    let mut expanded = powers
        .iter()
        .enumerate()
        .map(|(index, support)| {
            dynamic(support)
                || (index >= primal_count
                    && !support.is_empty()
                    && matches!(
                        source.values[index].kind,
                        CfgValueKind::IntegralDerivative { wrap: Some(_), .. }
                    ))
        })
        .collect::<Vec<_>>();
    // Even a constant-power circular derivative differs from its transient
    // form: AC excludes the initial-condition tangent. Carry that replacement
    // through arithmetic and block arguments that otherwise need no expansion.
    let mut pending = expanded
        .iter()
        .enumerate()
        .filter_map(|(index, &copy)| copy.then_some(index))
        .collect::<Vec<_>>();
    while let Some(index) = pending.pop() {
        for &user in &users[index] {
            if !powers[user].is_empty() && !std::mem::replace(&mut expanded[user], true) {
                pending.push(user);
            }
        }
    }
    let expand_value = |index: usize| expanded[index];
    let mut coefficients = vec![Polynomial::new(); count];
    for (index, support) in powers.iter().enumerate() {
        if support.len() == 1 && support.contains(&DynamicPower::default()) && !expand_value(index)
        {
            coefficients[index].insert(DynamicPower::default(), ValueId::from(index));
        } else {
            for &power in support {
                let id = ValueId::from(function.values.len());
                let kind = if matches!(source.values[index].kind, CfgValueKind::IdtScale) {
                    CfgValueKind::RealConstant(1.0)
                } else {
                    CfgValueKind::BlockParameter
                };
                function.values.push(CfgValue {
                    id,
                    value_type: source.values[index].value_type,
                    kind,
                });
                coefficients[index].insert(power, id);
            }
        }
    }
    let mut builder = Expansion {
        products: &products,
        function,
        coefficients: &coefficients,
        constants: BTreeMap::new(),
        constants_emitted: Vec::new(),
    };
    for block in &source.blocks {
        if control.is_cancelled() {
            return Err(FrequencyError::Cancelled(PipelineCancelled {
                phase: PipelinePhase::DerivativeExtraction,
            }));
        }
        let mut params = block.params.clone();
        for param in &block.params {
            if expand_value(usize::from(*param)) {
                params.extend(coefficients[usize::from(*param)].values());
            }
        }
        let mut instructions = Vec::new();
        for instruction in &block.instructions {
            instructions.push(instruction.clone());
            let value = source.value(instruction.result);
            if !expand_value(usize::from(value.id)) {
                continue;
            }
            for (&power, &target) in &coefficients[usize::from(value.id)] {
                builder.emit_coefficient(value, power, target, &mut instructions)?;
            }
        }
        let mut terminator = block.terminator.clone();
        let mut extend_edge = |target, args: &mut Vec<ValueId>| {
            let original = args.clone();
            for (&param, arg) in source.block(target).params.iter().zip(original) {
                if expand_value(usize::from(param)) {
                    for &power in coefficients[usize::from(param)].keys() {
                        args.push(builder.coefficient(arg, power, source.value(param).value_type));
                    }
                }
            }
        };
        match &mut terminator {
            CfgTerminator::Jump { target, args } => extend_edge(*target, args),
            CfgTerminator::Branch {
                then_target,
                then_args,
                else_target,
                else_args,
                ..
            } => {
                extend_edge(*then_target, then_args);
                extend_edge(*else_target, else_args);
            }
            _ => {}
        }
        let target = &mut builder.function.blocks[usize::from(block.id)];
        target.params = params;
        target.instructions = instructions;
        target.terminator = terminator;
    }
    builder.function.blocks[usize::from(source.entry)]
        .instructions
        .splice(0..0, builder.constants_emitted);
    builder.function.validate().map_err(|error| {
        FrequencyError::Unsupported(format!("frequency coefficient CFG: {error}"))
    })?;
    let activity = if roots.iter().any(|root| {
        powers[usize::from(*root)]
            .iter()
            .any(|power| power.needs_guard())
    }) {
        append_activity(
            function,
            &source,
            primal_count,
            &powers,
            &products,
            roots,
            control,
        )?
    } else {
        vec![Polynomial::new(); count]
    };
    Ok(roots
        .iter()
        .map(|root| {
            coefficients[usize::from(*root)]
                .iter()
                .map(|(&power, &value)| {
                    (
                        power,
                        FrequencyCoefficient {
                            value,
                            sites: products.sites(power),
                            active: (power.needs_guard())
                                .then(|| activity[usize::from(*root)][&power]),
                        },
                    )
                })
                .collect()
        })
        .collect())
}

/// Carry structural presence through the polynomial graph. These flags are
/// scalar even for packed tangents: a widen inserts absent lanes, and ordinary
/// scalar CFG simplification can share identical activation across all lanes.
/// A zero output gain alone never deactivates a singular transfer. A
/// frequency-independent input derivative can, however, leave an integral
/// undriven in a particular lane.
fn append_activity(
    function: &mut CfgFunction,
    source: &CfgFunction,
    primal_count: usize,
    powers: &[Powers],
    products: &Products,
    roots: &[ValueId],
    control: &dyn PipelineControl,
) -> Result<Vec<Polynomial>, FrequencyError> {
    let mut masks = vec![BTreeMap::new(); source.values.len()];
    let mut constants = Vec::new();
    let mut push_constant = |constant| {
        let id = ValueId::from(function.values.len());
        function.values.push(CfgValue {
            id,
            value_type: CfgValueType::Real,
            kind: CfgValueKind::RealConstant(constant),
        });
        constants.push(CfgInstruction { result: id });
        id
    };
    let zero = push_constant(0.0);
    let one = push_constant(1.0);
    // In first-order packed models an integral enters a lane only at its
    // call. Its input is static, and no later derivative can move it to
    // another lane. The executed flag already includes every such pole.
    // Replaying all downstream arithmetic as scalar routing masks would
    // duplicate the model once per seed, even for unrelated ddt charges.
    let direct = source.values.iter().zip(powers).all(|(v, support)| {
        if !support.iter().any(|p| p.needs_guard()) {
            return true;
        }
        if support.iter().any(|p| p.factors != 0) {
            return false;
        }
        match v.kind {
            CfgValueKind::IdtScale => false,
            CfgValueKind::IntegralDerivative {
                input_derivative, ..
            } => v.value_type.shape().is_some() && !dynamic(&powers[usize::from(input_derivative)]),
            CfgValueKind::LaneExtract { .. } => true,
            // A scalar readback used inside a packed product could
            // distribute one lane's pole to a different lane.
            _ => {
                v.value_type.shape().is_some()
                    && v.kind.operands().into_iter().all(|id| {
                        source.value(id).value_type.shape().is_some()
                            || !powers[usize::from(id)].iter().any(|p| p.needs_guard())
                    })
            }
        }
    });
    let mut tracked = vec![false; source.values.len()];
    for (index, support) in powers.iter().enumerate() {
        let value = &source.values[index];
        // Track dynamic powers alone. For an integral with a static input
        // tangent, read that tangent at the call, before downstream routing.
        tracked[index] = index >= primal_count
            && (!direct || matches!(value.kind, CfgValueKind::IntegralDerivative { .. }))
            && dynamic(support)
            && matches!(
                value.kind,
                CfgValueKind::BlockParameter
                    | CfgValueKind::DdtDerivative { .. }
                    | CfgValueKind::LaplaceDerivative { .. }
                    | CfgValueKind::SlewDerivative { .. }
                    | CfgValueKind::TransitionDerivative { .. }
                    | CfgValueKind::ZiDerivative { .. }
                    | CfgValueKind::AbsDelayDerivative { order: 1, .. }
                    | CfgValueKind::IntegralDerivative { .. }
                    | CfgValueKind::Select { .. }
                    | CfgValueKind::SumProductsDiv { .. }
                    | CfgValueKind::LaneSumProductsDiv { .. }
                    | CfgValueKind::Binary {
                        op: CfgBinaryOp::Add
                            | CfgBinaryOp::Sub
                            | CfgBinaryOp::Mul
                            | CfgBinaryOp::Div,
                        ..
                    }
                    | CfgValueKind::LaneBinary { .. }
                    | CfgValueKind::LaneScalar { .. }
                    | CfgValueKind::Unary {
                        op: CfgUnaryOp::Neg,
                        ..
                    }
                    | CfgValueKind::LaneWiden { .. }
                    | CfgValueKind::LaneExtract { .. }
            );
        let lanes = source.lanes_of(value.id).map_or_else(
            || vec![None],
            |lanes| lanes.iter().copied().map(Some).collect(),
        );
        for &power in support {
            for &lane in &lanes {
                let id = if tracked[index] {
                    let id = ValueId::from(function.values.len());
                    function.values.push(CfgValue {
                        id,
                        value_type: CfgValueType::Real,
                        kind: CfgValueKind::BlockParameter,
                    });
                    id
                } else {
                    one
                };
                masks[index].insert((power, lane), id);
            }
        }
    }
    let get = |value: ValueId, power, lane| {
        let lane = if source.value(value).value_type.shape().is_some() {
            lane
        } else {
            None
        };
        masks[usize::from(value)]
            .get(&(power, lane))
            .copied()
            .unwrap_or(zero)
    };
    // A zero tangent before an integral leaves it undriven. In particular
    // ddt(x) has no signal when dx=0, even though ddt itself remains in
    // the graph. A zero gain *after* an integral cannot erase its pole.
    let drive = |builder: &mut Activity<'_>, input, power, lane| {
        let mask = get(input, power, lane);
        if mask == zero || dynamic(&powers[usize::from(input)]) {
            mask
        } else {
            builder.driven(input, lane)
        }
    };
    // Preserve the fact that a driven integral executed even if a later
    // branch discards its result. Each derivative lane has its own flag.
    // Noise visitors can stop after any lane, so a pole on a later source
    // cannot make an earlier source singular. Only allocate flags for
    // unfiltered integrals carried by a requested lane.
    let plain = |p: &DynamicPower| p.idt > 0 && p.factors == 0;
    let root_lane = |root| match source.value(root).kind {
        CfgValueKind::LaneExtract { lane, .. } => Some(lane),
        _ => None,
    };
    let lanes = roots
        .iter()
        .copied()
        .filter(|&r| powers[usize::from(r)].iter().any(plain))
        .map(root_lane)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let carry = !lanes.is_empty();
    let mut returned = None;
    // Only joins need a block parameter. A single incoming edge's flag
    // dominates its target and can be used there directly.
    let mut incoming = vec![(0usize, 0usize, Vec::new()); source.blocks.len()];
    if carry {
        for block in &source.blocks {
            for next in block.successors() {
                incoming[usize::from(next)].0 += 1;
            }
        }
    }
    for id in crate::canonical_ir::ad::reverse_postorder(source) {
        let block = source.block(id);
        if control.is_cancelled() {
            return Err(FrequencyError::Cancelled(PipelineCancelled {
                phase: PipelinePhase::DerivativeExtraction,
            }));
        }
        let mut instructions = Vec::new();
        let mut params = Vec::new();
        // Later backedges still need the predecessor count to supply
        // the loop header's activity parameters.
        let (edges, seen, initial) = &mut incoming[usize::from(id)];
        let mut executed = std::mem::take(initial);
        if *edges > 1 && block.id != source.entry {
            let shared = *edges == *seen && !executed.is_empty();
            let mut merged = Vec::with_capacity(lanes.len());
            for _ in &lanes {
                let flag = ValueId::from(function.values.len());
                function.values.push(CfgValue {
                    id: flag,
                    value_type: CfgValueType::Real,
                    kind: CfgValueKind::BlockParameter,
                });
                merged.push(flag);
            }
            params.extend_from_slice(&merged);
            // When every incoming edge carries the same flags, those
            // values dominate this block. Dead parameter removal drops
            // the unused arguments. A loop header still needs its merge.
            if !shared {
                executed = merged;
            }
        } else {
            executed.resize(lanes.len(), zero);
        }
        for param in &block.params {
            if tracked[usize::from(*param)] {
                params.extend(masks[usize::from(*param)].values().copied());
            }
        }
        for instruction in &block.instructions {
            let value = source.value(instruction.result);
            if !tracked[usize::from(value.id)] {
                continue;
            }
            for (&(power, lane), &target) in &masks[usize::from(value.id)] {
                let mut builder = Activity {
                    function,
                    instructions: &mut instructions,
                    zero,
                    one,
                };
                let mut product_sum = |terms: &[(ValueId, ValueId)]| {
                    let mut sum = zero;
                    for &(left, right) in terms {
                        for &a in &powers[usize::from(left)] {
                            for &b in &powers[usize::from(right)] {
                                if products.product(a, b) == power {
                                    let (left_mask, right_mask) =
                                        if power.idt == 0 && power.factors == 0 {
                                            (
                                                drive(&mut builder, left, a, lane),
                                                drive(&mut builder, right, b, lane),
                                            )
                                        } else {
                                            (get(left, a, lane), get(right, b, lane))
                                        };
                                    let product =
                                        builder.binary(CfgBinaryOp::Mul, left_mask, right_mask);
                                    sum = builder.binary(CfgBinaryOp::Max, sum, product);
                                }
                            }
                        }
                    }
                    sum
                };
                let result = match &value.kind {
                    CfgValueKind::LaplaceDerivative {
                        operator,
                        input_derivative,
                        ..
                    }
                    | CfgValueKind::AbsDelayDerivative {
                        operator,
                        input_derivative,
                        order: 1,
                        ..
                    }
                    | CfgValueKind::SlewDerivative {
                        operator,
                        input_derivative,
                        ..
                    }
                    | CfgValueKind::TransitionDerivative {
                        operator,
                        input_derivative,
                        ..
                    }
                    | CfgValueKind::ZiDerivative {
                        operator,
                        input_derivative,
                        ..
                    } => get(
                        *input_derivative,
                        products.without_site(power, *operator),
                        lane,
                    ),
                    CfgValueKind::DdtDerivative {
                        input_derivative, ..
                    } => power.ddt.checked_sub(1).map_or(zero, |ddt| {
                        drive(
                            &mut builder,
                            *input_derivative,
                            DynamicPower { ddt, ..power },
                            lane,
                        )
                    }),
                    CfgValueKind::IntegralDerivative {
                        input_derivative,
                        wrap,
                        ..
                    } => {
                        let input = power.idt.checked_sub(1).map_or(zero, |idt| {
                            drive(
                                &mut builder,
                                *input_derivative,
                                DynamicPower { idt, ..power },
                                lane,
                            )
                        });
                        if plain(&power)
                            && let Ok(i) = lanes.binary_search(&lane)
                        {
                            executed[i] = builder.binary(CfgBinaryOp::Max, executed[i], input);
                        }
                        let modulus = wrap
                            .as_ref()
                            .map_or(zero, |(_, _, derivative)| get(*derivative, power, lane));
                        builder.binary(CfgBinaryOp::Max, input, modulus)
                    }
                    CfgValueKind::Select {
                        condition,
                        then_value,
                        else_value,
                    } => {
                        let then_value = get(*then_value, power, lane);
                        let else_value = get(*else_value, power, lane);
                        if then_value == else_value {
                            then_value
                        } else {
                            builder.push(CfgValueKind::Select {
                                condition: *condition,
                                then_value,
                                else_value,
                            })
                        }
                    }
                    CfgValueKind::SumProductsDiv { terms, .. }
                    | CfgValueKind::LaneSumProductsDiv { terms, .. } => product_sum(terms),
                    CfgValueKind::Binary { op, left, right }
                    | CfgValueKind::LaneBinary { op, left, right }
                    | CfgValueKind::LaneScalar {
                        op,
                        input: left,
                        scalar: right,
                    } => match op {
                        CfgBinaryOp::Mul => product_sum(&[(*left, *right)]),
                        CfgBinaryOp::Div => get(*left, power, lane),
                        CfgBinaryOp::Add | CfgBinaryOp::Sub => builder.binary(
                            CfgBinaryOp::Max,
                            get(*left, power, lane),
                            get(*right, power, lane),
                        ),
                        _ => one, // Frequency-independent derivative arithmetic.
                    },
                    CfgValueKind::Unary { input, .. } | CfgValueKind::LaneWiden { input } => {
                        get(*input, power, lane)
                    }
                    CfgValueKind::LaneExtract { input, lane } => get(*input, power, Some(*lane)),
                    _ => unreachable!("tracked activity instruction"),
                };
                // Keep the reserved id for forward edges; the ordinary CFG
                // optimizer removes this exact copy after all blocks exist.
                builder.function.values[usize::from(target)].kind =
                    if let CfgValueKind::RealConstant(value) = builder.function.value(result).kind {
                        CfgValueKind::RealConstant(value)
                    } else {
                        CfgValueKind::Binary {
                            op: CfgBinaryOp::Mul,
                            left: result,
                            right: one,
                        }
                    };
                builder.instructions.push(CfgInstruction { result: target });
            }
        }
        if carry && matches!(block.terminator, CfgTerminator::Return) {
            returned = Some((block.id, std::mem::take(&mut executed)));
        }
        let mut additions = Vec::new();
        for (target, args) in block.terminator.edges() {
            let mut extra = Vec::new();
            if carry && target != source.entry {
                let (edges, seen, flags) = &mut incoming[usize::from(target)];
                if *edges > 1 {
                    extra.extend_from_slice(&executed);
                }
                if *seen == 0 {
                    flags.clone_from(&executed);
                } else if *flags != executed {
                    flags.clear();
                }
                *seen += 1;
            }
            for (&param, &arg) in source.block(target).params.iter().zip(args) {
                if tracked[usize::from(param)] {
                    for &(power, lane) in masks[usize::from(param)].keys() {
                        extra.push(get(arg, power, lane));
                    }
                }
            }
            additions.push(extra);
        }
        let target = &mut function.blocks[usize::from(block.id)];
        target.params.extend(params);
        target.instructions.extend(instructions);
        let mut additions = additions.into_iter();
        match &mut target.terminator {
            CfgTerminator::Jump { args, .. } => args.extend(additions.next().unwrap()),
            CfgTerminator::Branch {
                then_args,
                else_args,
                ..
            } => {
                then_args.extend(additions.next().unwrap());
                else_args.extend(additions.next().unwrap());
            }
            _ => {}
        }
    }
    if let Some((exit, executed)) = returned {
        let mut instructions = Vec::new();
        let mut builder = Activity {
            function,
            instructions: &mut instructions,
            zero,
            one,
        };
        for &root in roots {
            let Ok(i) = lanes.binary_search(&root_lane(root)) else {
                continue;
            };
            for (&(power, lane), mask) in &mut masks[usize::from(root)] {
                if lane.is_none() && plain(&power) {
                    *mask = if direct {
                        executed[i]
                    } else {
                        builder.binary(CfgBinaryOp::Max, *mask, executed[i])
                    };
                }
            }
        }
        function.blocks[usize::from(exit)]
            .instructions
            .extend(instructions);
    }
    function.blocks[usize::from(source.entry)]
        .instructions
        .splice(0..0, constants);
    function.validate().map_err(|error| {
        FrequencyError::Unsupported(format!("frequency activation CFG: {error}"))
    })?;
    Ok(masks
        .into_iter()
        .map(|masks| {
            masks
                .into_iter()
                .filter_map(|((power, lane), value)| lane.is_none().then_some((power, value)))
                .collect()
        })
        .collect())
}

struct Activity<'a> {
    function: &'a mut CfgFunction,
    instructions: &'a mut Vec<CfgInstruction>,
    zero: ValueId,
    one: ValueId,
}

impl Activity<'_> {
    fn driven(&mut self, mut input: ValueId, lane: Option<u32>) -> ValueId {
        // The coefficient emitter carries independent tangent gains in
        // extended range. Do not decide that an integral is undriven just
        // because their binary64 product rounded to zero. Only peel packed
        // scales: an authored scalar a*b in (a*b)*V has already rounded,
        // whereas a*(b*V) applies two independent scales to the seed.
        let mut active = self.one;
        while let CfgValueKind::LaneScalar {
            op: op @ (CfgBinaryOp::Mul | CfgBinaryOp::Div),
            input: previous,
            scalar,
        } = self.function.value(input).kind
        {
            if matches!(self.function.value(previous).kind, CfgValueKind::LaneSplat(v) if v.abs() == 1.)
            {
                break;
            }
            let gain = if op == CfgBinaryOp::Div {
                // A finite denominator cannot turn a unit seed into zero.
                // Keep an authored infinite denominator undriven.
                self.push(CfgValueKind::Binary {
                    op,
                    left: self.one,
                    right: scalar,
                })
            } else {
                scalar
            };
            let present = self.nonzero(gain, None);
            active = self.binary(CfgBinaryOp::Mul, active, present);
            input = previous;
        }
        let source = self.nonzero(input, lane);
        self.binary(CfgBinaryOp::Mul, active, source)
    }

    fn nonzero(&mut self, input: ValueId, lane: Option<u32>) -> ValueId {
        let value = self.function.value(input);
        if let CfgValueKind::RealConstant(x) | CfgValueKind::LaneSplat(x) = value.kind {
            return if x == 0. { self.zero } else { self.one };
        }
        let left = match (lane, value.value_type.shape()) {
            (Some(lane), Some(_)) => self.push(CfgValueKind::LaneExtract { input, lane }),
            _ => input,
        };
        let condition = self.typed(
            CfgValueType::Boolean,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Ne,
                left,
                right: self.zero,
            },
        );
        self.push(CfgValueKind::Select {
            condition,
            then_value: self.one,
            else_value: self.zero,
        })
    }

    fn push(&mut self, kind: CfgValueKind) -> ValueId {
        self.typed(CfgValueType::Real, kind)
    }

    fn typed(&mut self, value_type: CfgValueType, kind: CfgValueKind) -> ValueId {
        let id = ValueId::from(self.function.values.len());
        self.function.values.push(CfgValue {
            id,
            value_type,
            kind,
        });
        self.instructions.push(CfgInstruction { result: id });
        id
    }

    fn binary(&mut self, op: CfgBinaryOp, left: ValueId, right: ValueId) -> ValueId {
        // Every operand is a structural zero/one flag, so these identities
        // cannot erase a numerical NaN or change signed-zero arithmetic.
        let constant = |value| match self.function.value(value).kind {
            CfgValueKind::RealConstant(value) => Some(value),
            _ => None,
        };
        match (op, constant(left), constant(right)) {
            (CfgBinaryOp::Max, Some(1.0), _) | (CfgBinaryOp::Max, _, Some(1.0)) => self.one,
            (CfgBinaryOp::Mul, Some(0.0), _) | (CfgBinaryOp::Mul, _, Some(0.0)) => self.zero,
            (CfgBinaryOp::Max, Some(0.0), _) | (CfgBinaryOp::Mul, Some(1.0), _) => right,
            (CfgBinaryOp::Max, _, Some(0.0)) | (CfgBinaryOp::Mul, _, Some(1.0)) => left,
            _ if left == right => left,
            _ => self.push(CfgValueKind::Binary { op, left, right }),
        }
    }
}

fn dynamic(powers: &Powers) -> bool {
    powers.iter().any(|power| *power != DynamicPower::default())
}

fn value_powers(
    kind: &CfgValueKind,
    inputs: &[ValueId],
    powers: &[Powers],
    products: &Products,
) -> Result<Powers, FrequencyError> {
    let at = |value: &ValueId| &powers[usize::from(*value)];
    Ok(match kind {
        CfgValueKind::IdtScale => Powers::from([DynamicPower::default().integrated()]),
        // The small-signal action of a timing perturbation is zero at
        // equilibrium, including mixed input/delay actions.
        CfgValueKind::AbsDelayDerivative { order: 2, .. } => Powers::new(),
        CfgValueKind::AbsDelayDerivative {
            operator,
            input_derivative,
            order: 1,
            ..
        }
        | CfgValueKind::LaplaceDerivative {
            operator,
            input_derivative,
            ..
        }
        | CfgValueKind::SlewDerivative {
            operator,
            input_derivative,
            ..
        }
        | CfgValueKind::TransitionDerivative {
            operator,
            input_derivative,
            ..
        }
        | CfgValueKind::ZiDerivative {
            operator,
            input_derivative,
            ..
        } => at(input_derivative)
            .iter()
            .map(|power| products.with_site(*power, *operator))
            .collect(),
        CfgValueKind::DdtDerivative {
            input_derivative, ..
        } => at(input_derivative)
            .iter()
            .map(|power| power.differentiated())
            .collect(),
        CfgValueKind::IntegralDerivative {
            input_derivative,
            wrap,
            ..
        } => {
            let mut result: Powers = at(input_derivative)
                .iter()
                .map(|power| power.integrated())
                .collect();
            if let Some((_, _, modulus_derivative)) = wrap {
                result.extend(at(modulus_derivative));
            }
            result
        }
        CfgValueKind::BlockParameter => inputs
            .iter()
            .flat_map(|input| at(input).iter().copied())
            .collect(),
        CfgValueKind::Select {
            condition,
            then_value,
            else_value,
        } => {
            independent_powers(kind, &[*condition], powers)?;
            at(then_value).union(at(else_value)).copied().collect()
        }
        CfgValueKind::SumProductsDiv { terms, divisor }
        | CfgValueKind::LaneSumProductsDiv { terms, divisor } => {
            independent_powers(kind, &[*divisor], powers)?;
            if at(divisor).is_empty() {
                Powers::new()
            } else {
                terms
                    .iter()
                    .flat_map(|(a, b)| {
                        at(a)
                            .iter()
                            .flat_map(|a| at(b).iter().map(move |b| products.product(*a, *b)))
                    })
                    .collect()
            }
        }
        CfgValueKind::Binary { op, left, right }
        | CfgValueKind::LaneBinary { op, left, right }
        | CfgValueKind::LaneScalar {
            op,
            input: left,
            scalar: right,
        } => match op {
            CfgBinaryOp::Add | CfgBinaryOp::Sub => at(left).union(at(right)).copied().collect(),
            CfgBinaryOp::Mul => at(left)
                .iter()
                .flat_map(|left| {
                    at(right)
                        .iter()
                        .map(|right| products.product(*left, *right))
                })
                .collect(),
            CfgBinaryOp::Div if !dynamic(at(right)) => {
                if at(right).is_empty() {
                    Powers::new()
                } else {
                    at(left).clone()
                }
            }
            _ => independent_powers(kind, inputs, powers)?,
        },
        CfgValueKind::Unary {
            op: CfgUnaryOp::Neg,
            input,
        }
        | CfgValueKind::LaneWiden { input }
        | CfgValueKind::LaneExtract { input, .. } => at(input).clone(),
        _ => independent_powers(kind, inputs, powers)?,
    })
}

fn independent_powers(
    kind: &CfgValueKind,
    inputs: &[ValueId],
    powers: &[Powers],
) -> Result<Powers, FrequencyError> {
    if inputs
        .iter()
        .any(|input| dynamic(&powers[usize::from(*input)]))
    {
        return Err(FrequencyError::Unsupported(format!(
            "non-polynomial integration multiplier in {kind:?}"
        )));
    }
    Ok(
        if inputs
            .iter()
            .any(|input| powers[usize::from(*input)].is_empty())
        {
            Powers::new()
        } else {
            Powers::from([DynamicPower::default()])
        },
    )
}

struct Expansion<'a> {
    products: &'a Products,
    function: &'a mut CfgFunction,
    coefficients: &'a [Polynomial],
    constants: BTreeMap<Option<ShapeId>, ValueId>,
    constants_emitted: Vec<CfgInstruction>,
}

impl Expansion<'_> {
    fn coefficient(&mut self, value: ValueId, power: DynamicPower, ty: CfgValueType) -> ValueId {
        if let Some(value) = self.coefficients[usize::from(value)].get(&power) {
            return *value;
        }
        self.zero(ty)
    }

    fn zero(&mut self, ty: CfgValueType) -> ValueId {
        if let Some(value) = self.constants.get(&ty.shape()) {
            return *value;
        }
        let kind = if ty.shape().is_some() {
            CfgValueKind::LaneSplat(0.0)
        } else {
            CfgValueKind::RealConstant(0.0)
        };
        let id = ValueId::from(self.function.values.len());
        self.function.values.push(CfgValue {
            id,
            value_type: ty,
            kind,
        });
        self.constants.insert(ty.shape(), id);
        self.constants_emitted.push(CfgInstruction { result: id });
        id
    }

    fn push(
        &mut self,
        ty: CfgValueType,
        kind: CfgValueKind,
        instructions: &mut Vec<CfgInstruction>,
    ) -> ValueId {
        let id = ValueId::from(self.function.values.len());
        self.function.values.push(CfgValue {
            id,
            value_type: ty,
            kind,
        });
        instructions.push(CfgInstruction { result: id });
        id
    }

    fn emit_coefficient(
        &mut self,
        value: &CfgValue,
        power: DynamicPower,
        target: ValueId,
        instructions: &mut Vec<CfgInstruction>,
    ) -> Result<(), FrequencyError> {
        let ty = value.value_type;
        let kind = match &value.kind {
            CfgValueKind::IdtScale => CfgValueKind::RealConstant(1.0),
            CfgValueKind::DdtDerivative {
                primal,
                input_derivative,
                ..
            } => {
                let input = self.coefficient(
                    *input_derivative,
                    DynamicPower {
                        ddt: power.ddt - 1,
                        ..power
                    },
                    ty,
                );
                if ty.shape().is_some() {
                    let scalar = validation_factor(self.function, *primal, instructions);
                    CfgValueKind::LaneScalar {
                        op: CfgBinaryOp::Mul,
                        input,
                        scalar,
                    }
                } else {
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::CheckedValue,
                        left: *primal,
                        right: input,
                    }
                }
            }
            CfgValueKind::IntegralDerivative {
                primal,
                input_derivative,
                wrap: Some((modulus, offset, modulus_derivative)),
                ..
            } => {
                let ic = match self.function.values[usize::from(*primal)].kind {
                    CfgValueKind::IdtMod { ic, .. } | CfgValueKind::IdtModInitial { ic, .. } => ic,
                    _ => {
                        return Err(FrequencyError::Unsupported(
                            "circular-integrator derivative has no direct primal".into(),
                        ));
                    }
                };
                let integral_derivative = if let Some(idt) = power.idt.checked_sub(1) {
                    self.coefficient(*input_derivative, DynamicPower { idt, ..power }, ty)
                } else {
                    self.zero(ty)
                };
                let modulus_derivative = self.coefficient(*modulus_derivative, power, ty);
                CfgValueKind::IdtModBranchDerivative {
                    primal: *primal,
                    ic,
                    modulus: *modulus,
                    offset: *offset,
                    integral_derivative,
                    modulus_derivative,
                }
            }
            CfgValueKind::IntegralDerivative {
                wrap: None,
                input_derivative,
                ..
            }
            | CfgValueKind::LaplaceDerivative {
                input_derivative, ..
            }
            | CfgValueKind::AbsDelayDerivative {
                input_derivative,
                order: 1,
                ..
            }
            | CfgValueKind::SlewDerivative {
                input_derivative, ..
            }
            | CfgValueKind::TransitionDerivative {
                input_derivative, ..
            }
            | CfgValueKind::ZiDerivative {
                input_derivative, ..
            } => {
                let input_power = match value.kind {
                    CfgValueKind::LaplaceDerivative { operator, .. }
                    | CfgValueKind::AbsDelayDerivative {
                        operator, order: 1, ..
                    }
                    | CfgValueKind::SlewDerivative { operator, .. }
                    | CfgValueKind::TransitionDerivative { operator, .. }
                    | CfgValueKind::ZiDerivative { operator, .. } => {
                        self.products.without_site(power, operator)
                    }
                    _ => DynamicPower {
                        idt: power.idt - 1,
                        ..power
                    },
                };
                let input = self.coefficient(*input_derivative, input_power, ty);
                let one = self.push(
                    CfgValueType::Real,
                    CfgValueKind::RealConstant(1.0),
                    instructions,
                );
                if ty.shape().is_some() {
                    CfgValueKind::LaneScalar {
                        op: CfgBinaryOp::Mul,
                        input,
                        scalar: one,
                    }
                } else {
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::Mul,
                        left: input,
                        right: one,
                    }
                }
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => CfgValueKind::Select {
                condition: self.coefficient(
                    *condition,
                    DynamicPower::default(),
                    CfgValueType::Boolean,
                ),
                then_value: self.coefficient(*then_value, power, ty),
                else_value: self.coefficient(*else_value, power, ty),
            },
            CfgValueKind::SumProductsDiv { terms, divisor }
            | CfgValueKind::LaneSumProductsDiv { terms, divisor } => {
                let mut products = Vec::new();
                for &(left, right) in terms {
                    for (&a_power, &a) in &self.coefficients[usize::from(left)] {
                        for (&b_power, &b) in &self.coefficients[usize::from(right)] {
                            if self.products.product(a_power, b_power) == power {
                                products.push((a, b));
                            }
                        }
                    }
                }
                let divisor =
                    self.coefficient(*divisor, DynamicPower::default(), CfgValueType::Real);
                if ty.shape().is_some() {
                    CfgValueKind::LaneSumProductsDiv {
                        terms: products,
                        divisor,
                    }
                } else {
                    CfgValueKind::SumProductsDiv {
                        terms: products,
                        divisor,
                    }
                }
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left,
                right,
            }
            | CfgValueKind::LaneBinary {
                op: CfgBinaryOp::Mul,
                left,
                right,
            }
            | CfgValueKind::LaneScalar {
                op: CfgBinaryOp::Mul,
                input: left,
                scalar: right,
            } => {
                let mut sum = None;
                for (&a_power, &a) in &self.coefficients[usize::from(*left)] {
                    for (&b_power, &b) in &self.coefficients[usize::from(*right)] {
                        if self.products.product(a_power, b_power) != power {
                            continue;
                        }
                        let mut term = value.kind.clone();
                        // A repeated operand can have different powers on its
                        // two occurrences, so map positions, not operand ids.
                        let mut operands = [a, b].into_iter();
                        term.map_operands(|_| operands.next().expect("binary operand"));
                        let term = self.push(ty, term, instructions);
                        sum = Some(match sum {
                            None => term,
                            Some(left) => self.push(
                                ty,
                                if ty.shape().is_some() {
                                    CfgValueKind::LaneBinary {
                                        op: CfgBinaryOp::Add,
                                        left,
                                        right: term,
                                    }
                                } else {
                                    CfgValueKind::Binary {
                                        op: CfgBinaryOp::Add,
                                        left,
                                        right: term,
                                    }
                                },
                                instructions,
                            ),
                        });
                    }
                }
                let input = sum.expect("support was computed from products");
                self.function.value(input).kind.clone()
            }
            _ => {
                let mut kind = value.kind.clone();
                let division = matches!(
                    kind,
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::Div,
                        ..
                    } | CfgValueKind::LaneScalar {
                        op: CfgBinaryOp::Div,
                        ..
                    }
                );
                let mut position = 0;
                kind.map_operands(|operand| {
                    let power = if division && position == 1 {
                        DynamicPower::default()
                    } else {
                        power
                    };
                    position += 1;
                    self.coefficient(operand, power, self.function.value(operand).value_type)
                });
                kind
            }
        };
        self.function.values[usize::from(target)].kind = kind;
        instructions.push(CfgInstruction { result: target });
        Ok(())
    }
}

#[test]
fn a_held_scale_only_freezes_its_own_use_of_the_tangent() {
    use crate::canonical_ir::cfg::SsaBuilder;
    let mut builder = SsaBuilder::new();
    let block = builder.create_block();
    let tangent = builder.push_leaf(CfgValueType::Real, CfgValueKind::IdtScale);
    let mut emit = |kind| builder.push(block, CfgValueType::Real, kind);
    let magnitude = emit(CfgValueKind::Unary {
        op: CfgUnaryOp::Abs,
        input: tangent,
    });
    let held = emit(CfgValueKind::Unary {
        op: CfgUnaryOp::FreezeDerivative,
        input: magnitude,
    });
    builder.set_terminator(block, CfgTerminator::Return);
    builder.seal_block(block);
    let (mut function, outputs) = builder
        .finish_with_outputs(block, &[held, tangent, magnitude])
        .unwrap();
    let [held, tangent, magnitude] = outputs[..] else {
        unreachable!()
    };
    let control = crate::metrics::NoPipelineControl;
    let terms = expand(&mut function.clone(), 0, &[held, tangent], &control).unwrap();
    assert_eq!(terms[0][&DynamicPower::default()].value, held);
    assert!(terms[1].contains_key(&DynamicPower::default().integrated()));
    // The same abs directly in the transfer is not a polynomial.
    assert!(matches!(
        expand(&mut function, 0, &[held, magnitude], &control),
        Err(FrequencyError::Unsupported(message)) if message.contains("non-polynomial")
    ));
}
