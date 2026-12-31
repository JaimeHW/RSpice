//! Bounded, single-clock concurrent assertions. Signal references in the
//! operand programs name the same elaborated storage as ordinary RTL.
use super::diagnostic::SourceSpanRef;
use super::digital::{CanonicalDigitalPlan, DigitalEdge, DigitalScopeId, DigitalSourceLine};
use super::ids::DigitalSignalId;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

pub const MAX_OPERATIONS: usize = 128;
/// Upper bound on the sum of simultaneously live attempts and sampled
/// values, counting duplicate operands separately before runtime sharing.
const MAX_CELLS: usize = 1 << 20;

pub(super) fn validate(plan: &CanonicalDigitalPlan) -> Result<(), &'static str> {
    let mut remaining = MAX_CELLS;
    for property in &plan.properties {
        property.validate(plan)?;
        let reads = property
            .antecedent
            .iter()
            .chain(&property.consequent)
            .map(|op| match op {
                PropertyOp::Read(id, sample) => sample
                    .history()
                    .saturating_mul(plan.signals[usize::from(*id)].width as usize),
                _ => 0,
            })
            .fold(0usize, usize::saturating_add);
        let cells = reads.saturating_add(1 + usize::from(property.last_offset()));
        remaining = remaining
            .checked_sub(cells)
            .ok_or("assertion history and delay windows exceed 1048576 cells")?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sample {
    Current,
    Past(u16),
    /// Compare a signal with the sampled operand from an earlier edge.
    EqualPast {
        now: DigitalSignalId,
        depth: u16,
        exact: bool,
    },
    Rose,
    Fell,
    Stable,
}

impl Sample {
    pub fn history(self) -> usize {
        match self {
            Self::Current => 0,
            Self::Past(n) | Self::EqualPast { depth: n, .. } => usize::from(n),
            Self::Rose | Self::Fell | Self::Stable => 1,
        }
    }
}

/// Postfix operations on one-bit integral operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PropertyOp {
    Read(DigitalSignalId, Sample),
    /// An integral predicate using the same typed operator program as RTL.
    Expression(u8),
    Constant(bool),
    Not,
    And,
    Or,
    Equal,
    CaseEqual,
}

/// Resolve literal arguments at elaboration and time functions only
/// on failure, in the same scope as the executing assertion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PropertyArgument {
    Literal(SmolStr),
    Empty,
    Bits(super::digital_value::FourStateValue, bool),
    Real(f64),
    Time(super::digital::DigitalTimeQuery),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PropertyFailure {
    Error(Vec<PropertyArgument>),
    Assign(DigitalSignalId, bool),
    Silent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DigitalProperty {
    /// In simulation an assumption is checked like an assertion. It is
    /// never a constraint on the values driven by the design.
    pub assumption: bool,
    pub scope: DigitalScopeId,
    pub label: Option<SmolStr>,
    pub clock: DigitalSignalId,
    pub edge: DigitalEdge,
    /// A live (unsampled) expression which cancels pending attempts.
    pub disable: Vec<PropertyOp>,
    /// Empty for a direct assertion with no implication.
    pub antecedent: Vec<PropertyOp>,
    pub consequent: Vec<PropertyOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expressions: Vec<super::digital::DigitalOverrideValue>,
    pub window: (u16, u16),
    /// Required consecutive matches of the terminal Boolean operand.
    pub repeat: u16,
    pub failure: PropertyFailure,
    pub span: SourceSpanRef,
    pub origin: Option<DigitalSourceLine>,
}

impl DigitalProperty {
    /// Last possible sample relative to an attempt's triggering edge.
    pub fn last_offset(&self) -> u16 {
        self.window.1.saturating_add(self.repeat.saturating_sub(1))
    }

    pub(crate) fn remap(&mut self, signals: &[DigitalSignalId]) {
        let update = |id: &mut DigitalSignalId| *id = signals[usize::from(*id)];
        update(&mut self.clock);
        for op in self
            .disable
            .iter_mut()
            .chain(&mut self.antecedent)
            .chain(&mut self.consequent)
        {
            if let PropertyOp::Read(id, sample) = op {
                update(id);
                if let Sample::EqualPast { now, .. } = sample {
                    update(now);
                }
            }
        }
        for value in &mut self.expressions {
            for id in &mut value.dependencies {
                update(id);
            }
            value.dependencies.sort_unstable();
            value.dependencies.dedup();
        }
        if let PropertyFailure::Assign(id, _) = &mut self.failure {
            update(id)
        }
    }

    pub(crate) fn validate(&self, plan: &CanonicalDigitalPlan) -> Result<(), &'static str> {
        let word = |id| {
            plan.signal(id)
                .filter(|s| !s.kind.is_real() && !s.event && s.local.is_none())
                .ok_or("assertion requires a static integral signal")
        };
        let signal = |id| {
            let s = word(id)?;
            (s.width == 1 && s.sv_layout.is_none())
                .then_some(s)
                .ok_or("assertion requires a single-bit integral signal")
        };
        signal(self.clock)?;
        if self
            .disable
            .iter()
            .any(|op| matches!(op,PropertyOp::Read(_,sample) if *sample!=Sample::Current))
        {
            return Err("disable iff requires live, unsampled operands");
        }
        if let PropertyFailure::Error(args) = &self.failure
            && args
                .iter()
                .any(|arg| matches!(arg,PropertyArgument::Real(v) if !v.is_finite()))
        {
            return Err("invalid real in assertion diagnostic");
        }
        if let PropertyFailure::Assign(id, _) = self.failure {
            let s = signal(id)?;
            if !s.procedurally_assignable || s.input_variable {
                return Err("assertion assignment needs a writable variable");
            }
        }
        let (low, high) = self.window;
        if low > high
            || self.repeat == 0
            || self.repeat > crate::ast::MAX_PROPERTY_DELAY
            || self.last_offset() > crate::ast::MAX_PROPERTY_DELAY
            || (self.antecedent.is_empty() && high != 0)
            || plan.scopes.get(self.scope.index()).is_none_or(|scope| {
                !matches!(
                    scope.kind,
                    super::digital::DigitalScopeKind::Module
                        | super::digital::DigitalScopeKind::Generate
                )
            })
        {
            return Err("invalid assertion scope or delay window");
        }
        if self.consequent.is_empty() {
            return Err("assertion requires a consequent");
        }
        let mut expressions = self.expressions.iter().enumerate();
        for (part, ops) in [&self.disable, &self.antecedent, &self.consequent]
            .into_iter()
            .enumerate()
        {
            if let [PropertyOp::Expression(n)] = ops.as_slice() {
                let Some((expected, value)) = expressions.next() else {
                    return Err("missing sampled expression");
                };
                let function = &value.evaluator.function;
                if part == 0
                    || usize::from(*n) != expected
                    || value.evaluator.time_scale != plan.scopes[self.scope.index()].time_scale
                    || function.values.len() > MAX_OPERATIONS
                    || function.validate().is_err()
                    || super::digital_event_calls::dependencies(function, value.result, &[])
                        .as_ref()
                        != Ok(&value.dependencies)
                    || value.dependencies.iter().any(|&id| {
                        plan.signal(id)
                            .is_none_or(|s| s.kind.is_real() || s.event || s.local.is_some())
                    })
                    || !matches!(
                        function.value(value.result).value_type,
                        super::CfgValueType::FourState { .. } | super::CfgValueType::Integer
                    )
                {
                    return Err("invalid sampled expression");
                }
                continue;
            }
            if ops.is_empty() {
                continue;
            }
            if ops.len() > MAX_OPERATIONS {
                return Err("assertion operand program is too large");
            }
            let mut depth = 0usize;
            for op in ops {
                match *op {
                    PropertyOp::Read(id, sample) => {
                        match sample {
                            Sample::Current => {
                                signal(id)?;
                            }
                            Sample::Past(_) => {
                                if word(id)?.width != 1 {
                                    return Err("a vector history needs an explicit comparison");
                                }
                            }
                            Sample::EqualPast { now, .. } => {
                                word(id)?;
                                word(now)?;
                            }
                            Sample::Rose | Sample::Fell | Sample::Stable => {
                                word(id)?;
                            }
                        }
                        if matches!(sample, Sample::Past(0) | Sample::EqualPast { depth: 0, .. })
                            || sample.history() > usize::from(crate::ast::MAX_PROPERTY_DELAY)
                        {
                            return Err("invalid assertion history depth");
                        }
                        depth += 1;
                    }
                    PropertyOp::Constant(_) => depth += 1,
                    PropertyOp::Not if depth > 0 => {}
                    PropertyOp::And
                    | PropertyOp::Or
                    | PropertyOp::Equal
                    | PropertyOp::CaseEqual
                        if depth >= 2 =>
                    {
                        depth -= 1
                    }
                    _ => return Err("missing assertion operand"),
                }
            }
            if depth != 1 {
                return Err("invalid assertion operand stack");
            }
        }
        if expressions.next().is_some() {
            return Err("unused sampled expression");
        }
        Ok(())
    }
}
