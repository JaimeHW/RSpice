//! Modules whose equations are linear in the unknowns, and the stamp of one
//! no step changes.
//!
//! The stamp of a linear equation is the same wherever it is evaluated: its
//! derivatives are the coefficients, and its source is the value it has where
//! every unknown is zero. A module that neither integrates nor reads the time
//! keeps that stamp from step to step, so it is evaluated once, at zero, and
//! the circuit adds the entries again for as long as [`FixedStampInputs`]
//! stand.

use super::VerilogADevice;
use super::model_facts::ModelFacts;
use crate::codegen::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use crate::vm::{Shared, VmError};
use rspice_veriloga_runtime::{AnalogAnalysisPhase, GeneratedSimulationParameters};
use std::sync::Arc;

/// What the proof that a module's equations are linear in its unknowns found
/// their coefficients and sources to depend on besides what the instance is
/// set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinearEquations {
    /// A `ddt` or `idt`: they are those of one step, its rule and its history.
    pub integrates: bool,
    /// `$abstime`: they are those of one time point.
    pub reads_time: bool,
    /// Some variable of the module follows an unknown, so an instance holds
    /// its value only where it was evaluated.
    pub variable_follows_unknown: bool,
}

/// How a value depends on the unknowns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    /// Not at all.
    Fixed,
    /// As a sum of unknowns times fixed values, and a fixed value.
    Linear,
}

/// The proof, by the instructions known to keep a value linear. Any other
/// instruction on a value that follows an unknown ends it, as does a choice
/// or a loop that depends on one.
struct Proof {
    variables: Vec<Order>,
    integrates: bool,
    reads_time: bool,
}

impl LinearEquations {
    pub(super) fn prove(model: &CompiledModel, facts: &ModelFacts) -> Option<Self> {
        if !facts.plain_evaluation(model) || model.row_charges.is_some() {
            return None;
        }
        let mut proof = Proof {
            variables: vec![Order::Fixed; model.num_variables.max(model.variable_names.len())],
            integrates: false,
            reads_time: false,
        };
        proof.steps(&model.assignment_steps)?;
        for stamp in &model.stamp_programs {
            if let Some(condition) = &stamp.static_condition {
                proof.fixed(condition)?;
            }
            proof.order(&stamp.value_program)?;
            for derivative in &stamp.jacobian_programs {
                proof.fixed(&derivative.program)?;
            }
        }
        Some(Self {
            integrates: proof.integrates,
            reads_time: proof.reads_time,
            variable_follows_unknown: proof.variables.contains(&Order::Linear),
        })
    }
}

/// The stack of a point two ways may reach; `None` for a way that does not.
fn meet(one: Option<Vec<Order>>, other: Option<Vec<Order>>) -> Option<Vec<Order>> {
    match (one, other) {
        (Some(one), Some(other)) => (one.len() == other.len()).then(|| {
            std::iter::zip(one, other)
                .map(|(one, other)| one.max(other))
                .collect()
        }),
        (one, other) => one.or(other),
    }
}

impl Proof {
    fn steps(&mut self, steps: &[AssignmentStep]) -> Option<()> {
        for step in steps {
            match step {
                // Runs before the analysis, on no unknown.
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(_) => return None,
                AssignmentStep::Assign(assignment) => {
                    if assignment.occurrence_source.is_some() {
                        return None;
                    }
                    let order = self.order(&assignment.program)?;
                    *self.variables.get_mut(assignment.var_index)? = order;
                }
                // What such an assignment may leave as it was keeps its order.
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    self.fixed(index)?;
                    self.fixed(value)?;
                }
                AssignmentStep::Loop { condition, body } => {
                    self.fixed(condition)?;
                    self.fixed_steps(body)?;
                }
            }
        }
        Some(())
    }

    /// The body of a loop, which may run any number of times: every value in
    /// it is fixed, and a variable it assigns keeps the order it had.
    fn fixed_steps(&mut self, steps: &[AssignmentStep]) -> Option<()> {
        for step in steps {
            match step {
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(_) => return None,
                AssignmentStep::Assign(assignment) => {
                    if assignment.occurrence_source.is_some() {
                        return None;
                    }
                    self.fixed(&assignment.program)?;
                }
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    self.fixed(index)?;
                    self.fixed(value)?;
                }
                AssignmentStep::Loop { condition, body } => {
                    self.fixed(condition)?;
                    self.fixed_steps(body)?;
                }
            }
        }
        Some(())
    }

    fn fixed(&mut self, program: &BytecodeProgram) -> Option<()> {
        (self.order(program)? == Order::Fixed).then_some(())
    }

    fn order(&mut self, program: &BytecodeProgram) -> Option<Order> {
        for instruction in &program.instructions {
            self.integrates |= matches!(
                instruction,
                Instruction::DdtState(_)
                    | Instruction::DdtDerivativeState(_)
                    | Instruction::RowIntegratedDdt
                    | Instruction::RowIntegratedDdtDerivative
                    | Instruction::IdtState(_)
                    | Instruction::IdtDerivativeState(_)
                    | Instruction::IdtJacobian
            );
            self.reads_time |= matches!(instruction, Instruction::PushTime);
        }
        // The same fixed values give the same fixed value on every path.
        if !program
            .instructions
            .iter()
            .any(|instruction| self.follows_an_unknown(instruction))
        {
            return Some(Order::Fixed);
        }
        // What reaches each instruction by the jumps to it, all forward, and
        // by the one before it, unless that is a jump.
        let mut arriving: Vec<Option<Vec<Order>>> = vec![None; program.instructions.len() + 1];
        let mut falling: Option<Vec<Order>> = Some(Vec::new());
        for (at, instruction) in program.instructions.iter().enumerate() {
            let mut stack = meet(falling.take(), arriving[at].take())?;
            let order = match instruction {
                Instruction::JumpIfFalse(skip) => {
                    if stack.pop()? == Order::Linear {
                        return None;
                    }
                    let target = arriving.get_mut(at + 1 + skip)?;
                    *target = Some(meet(target.take(), Some(stack.clone()))?);
                    falling = Some(stack);
                    continue;
                }
                Instruction::Jump(skip) => {
                    let target = arriving.get_mut(at + 1 + skip)?;
                    *target = Some(meet(target.take(), Some(stack))?);
                    continue;
                }
                Instruction::PushConst(_)
                | Instruction::PushParam(_)
                | Instruction::PushParamGiven(_)
                | Instruction::PushTemperature
                | Instruction::PushVt
                | Instruction::PushVtPerKelvin
                | Instruction::PushTime
                | Instruction::PushMfactor
                | Instruction::PushSimParamValue(_)
                | Instruction::PushSimParamPresent(_)
                | Instruction::PushPortConnected(_)
                | Instruction::Analysis(_) => Order::Fixed,
                Instruction::PushVoltage(..)
                | Instruction::PushInternalVoltage(_)
                | Instruction::PushBranchCurrent(_) => Order::Linear,
                Instruction::PushVariable(variable) => *self.variables.get(*variable)?,
                Instruction::Add | Instruction::Sub => stack.pop()?.max(stack.pop()?),
                Instruction::Neg | Instruction::DdtState(_) => stack.pop()?,
                Instruction::Mul => match (stack.pop()?, stack.pop()?) {
                    (Order::Linear, Order::Linear) => return None,
                    (right, left) => right.max(left),
                },
                Instruction::Div => match (stack.pop()?, stack.pop()?) {
                    (Order::Linear, _) => return None,
                    (Order::Fixed, dividend) => dividend,
                },
                Instruction::IfElse => {
                    let (otherwise, then) = (stack.pop()?, stack.pop()?);
                    if stack.pop()? == Order::Linear {
                        return None;
                    }
                    then.max(otherwise)
                }
                // A noise source is zero in every equation a stamp is made of.
                Instruction::WhiteNoise => {
                    stack.pop()?;
                    Order::Fixed
                }
                Instruction::FlickerNoise => {
                    stack.pop()?;
                    stack.pop()?;
                    Order::Fixed
                }
                Instruction::Gt
                | Instruction::Lt
                | Instruction::Ge
                | Instruction::Le
                | Instruction::Eq
                | Instruction::Ne
                | Instruction::And
                | Instruction::Or
                | Instruction::Pow
                | Instruction::FnPow
                | Instruction::Min
                | Instruction::Max => match (stack.pop()?, stack.pop()?) {
                    (Order::Fixed, Order::Fixed) => Order::Fixed,
                    _ => return None,
                },
                Instruction::Not
                | Instruction::Abs
                | Instruction::Sqrt
                | Instruction::Exp
                | Instruction::Log => match stack.pop()? {
                    Order::Fixed => Order::Fixed,
                    Order::Linear => return None,
                },
                _ => return None,
            };
            stack.push(order);
            falling = Some(stack);
        }
        match meet(falling, arriving.pop()?)?.as_slice() {
            [order] => Some(*order),
            _ => None,
        }
    }

    fn follows_an_unknown(&self, instruction: &Instruction) -> bool {
        let any = |base: usize, len: usize| {
            self.variables
                .get(base..base + len)
                .is_none_or(|run| run.contains(&Order::Linear))
        };
        match *instruction {
            Instruction::PushVoltage(..)
            | Instruction::PushInternalVoltage(_)
            | Instruction::PushBranchCurrent(_)
            | Instruction::PushCurrent(..) => true,
            Instruction::PushVariable(variable) => any(variable, 1),
            Instruction::PushVariableDyn { base, len, .. }
            | Instruction::PushDiscreteVariableDyn { base, len, .. }
            | Instruction::PushPackedVariableDyn { base, len, .. } => any(base, len),
            _ => false,
        }
    }
}

/// Everything the stamp of a linear module that integrates nothing is made
/// from. The stamp stands exactly as long as this does.
///
/// The proof admits no instruction that reads anything else, so a new source
/// of a fixed value has to be admitted there and held here together:
///
/// - `parameters`, `param_given`: a `.step`, a sweep over a parameter, a Monte
///   Carlo draw, `.alter` and an instance's own bindings all write them. The
///   hold on each allocation makes the writer take one of its own, so the same
///   address is the same content.
/// - `temperature` and `thermal_voltage_per_kelvin`: `.temp`, a temperature
///   sweep, an instance's `dtemp`, and the dialect's constants.
/// - `simulation_parameters`: every `$simparam`, among them `gmin`, the scale
///   of the sources under source stepping, and the step's own.
/// - `analysis`, `phase`, `initial_step`, `final_step`: what `analysis()`
///   answers. Only a transient step's stamp is kept, so the operating point
///   and the small-signal, noise, harmonic-balance and other static
///   evaluations are never answered from here.
/// - `multiplicity`: `$mfactor`, and the scale of every current entry.
/// - `port_connected`, `tables`: `$port_connected` and `$table_model`.
/// - `program_active`, `branch_active`, `places`: which contributions stand
///   and where their entries go, for an instance rebuilt or connected anew.
///
/// The time is not here because a module that reads `$abstime` is never kept.
/// Nor are the step's length, its rule, its order and the accepted history: a
/// module with a `ddt` or an `idt`, which alone reads them, is never kept, so
/// an order trial, a rejected step, the step after a breakpoint and a resumed
/// run evaluate it as they always have. And nothing here is for a checkpoint
/// to carry: a resumed run evaluates every kept stamp once more, from the same
/// inputs to the same bits.
#[derive(Debug, Clone)]
pub struct FixedStampInputs {
    parameters: Shared<Vec<f64>>,
    param_given: Shared<Vec<u8>>,
    temperature: u64,
    thermal_voltage_per_kelvin: u64,
    simulation_parameters: GeneratedSimulationParameters,
    analysis: u8,
    phase: AnalogAnalysisPhase,
    initial_step: bool,
    final_step: bool,
    multiplicity: u64,
    port_connected: Shared<Vec<u8>>,
    tables: Shared<Vec<crate::codegen::LookupTable>>,
    program_active: Shared<Vec<bool>>,
    branch_active: Shared<Vec<bool>>,
    places: Arc<super::MatrixIndices>,
}

impl VerilogADevice {
    /// What the module's equations depend on besides the unknowns, where they
    /// are proven linear in those.
    pub fn linear_equations(&self) -> Option<LinearEquations> {
        self.facts.linear_equations(&self.model)
    }

    /// Whether a time step stamps this instance with what
    /// [`Self::try_fixed_stamp`] finds, wherever it is stamped, while
    /// [`FixedStampInputs`] stand.
    ///
    /// A module one of whose variables follows an unknown is evaluated
    /// instead: a reader of the variable expects it as it is at the solution.
    pub fn stamp_is_fixed(&self) -> bool {
        self.takes_time_step()
            && self.linear_equations().is_some_and(|found| {
                !found.integrates && !found.reads_time && !found.variable_follows_unknown
            })
            && !self.facts.has_initialization
            && !self.context.records_tasks()
            && self.context.periodic_frame.is_none()
            && self.context.small_signal_tape.is_none()
    }

    /// The matrix entries and sources of this instance, whose
    /// [`Self::stamp_is_fixed`], from one evaluation where every unknown is
    /// zero. `zero` is a solution of zeros.
    ///
    /// The instance itself is evaluated, so its variables hold what they do at
    /// every point of the step.
    pub fn try_fixed_stamp(
        &mut self,
        zero: &[f64],
        matrix_add: impl FnMut(usize, usize, f64),
        rhs_add: impl FnMut(usize, f64),
    ) -> Result<(), VmError> {
        self.try_stamp_with_mode(
            zero,
            matrix_add,
            rhs_add,
            crate::vm::VerilogAEvaluationMode::NewtonLimited,
        )
    }

    pub fn fixed_stamp_inputs(&self) -> FixedStampInputs {
        let context = &self.context;
        FixedStampInputs {
            parameters: context.parameters.clone(),
            param_given: context.param_given.clone(),
            temperature: context.temperature.to_bits(),
            thermal_voltage_per_kelvin: context.thermal_voltage_per_kelvin.to_bits(),
            simulation_parameters: context.simulation_parameters,
            analysis: context.analysis_type,
            phase: context.analysis_phase,
            initial_step: context.analysis_initial_step,
            final_step: context.analysis_final_step,
            multiplicity: context.multiplicity.to_bits(),
            port_connected: context.port_connected.clone(),
            tables: context.lookup_tables.clone(),
            program_active: self.program_active.clone(),
            branch_active: self.branch_active.clone(),
            places: self.matrix_indices.clone(),
        }
    }

    /// Whether this instance's stamp is still the one made from `inputs`.
    pub fn stands_on(&self, inputs: &FixedStampInputs) -> bool {
        let context = &self.context;
        let FixedStampInputs {
            parameters,
            param_given,
            temperature,
            thermal_voltage_per_kelvin,
            simulation_parameters,
            analysis,
            phase,
            initial_step,
            final_step,
            multiplicity,
            port_connected,
            tables,
            program_active,
            branch_active,
            places,
        } = inputs;
        context.parameters.is_held_by(parameters)
            && context.param_given.is_held_by(param_given)
            && context.temperature.to_bits() == *temperature
            && context.thermal_voltage_per_kelvin.to_bits() == *thermal_voltage_per_kelvin
            && context.analysis_type == *analysis
            && context.analysis_phase == *phase
            && context.analysis_initial_step == *initial_step
            && context.analysis_final_step == *final_step
            && context.multiplicity.to_bits() == *multiplicity
            && context.port_connected.is_held_by(port_connected)
            && context.lookup_tables.is_held_by(tables)
            && self.program_active.is_held_by(program_active)
            && self.branch_active.is_held_by(branch_active)
            && Arc::ptr_eq(&self.matrix_indices, places)
            && context.simulation_parameters == *simulation_parameters
    }

    /// What an evaluation at `solution` stamps otherwise than the entries
    /// `matrix` and `sources` kept from [`Self::try_fixed_stamp`]: any other
    /// coefficient, a source further off than the rounding of the currents it
    /// is the difference of, or another value of a variable. `None` as well
    /// where the instance has no value there.
    #[cfg(debug_assertions)]
    pub fn fixed_stamp_disagreement(
        &self,
        solution: &[f64],
        matrix: &[(usize, usize, f64)],
        sources: &[(usize, f64)],
    ) -> Option<String> {
        let (mut entries, mut values) = (Vec::new(), Vec::new());
        let mut evaluated = self.clone();
        evaluated
            .try_stamp_with_mode(
                solution,
                |row, column, value| entries.push((row, column, value)),
                |row, value| values.push((row, value)),
                crate::vm::VerilogAEvaluationMode::NewtonLimited,
            )
            .ok()?;
        let same_variables =
            std::iter::zip(&*evaluated.context.variables, &*self.context.variables)
                .all(|(evaluated, kept)| evaluated.to_bits() == kept.to_bits());
        let coefficients = |entries: &[(usize, usize, f64)]| {
            entries
                .iter()
                .map(|&(row, column, value)| (row, column, value.to_bits()))
                .collect::<Vec<_>>()
        };
        let same_sources = values.len() == sources.len()
            && values
                .iter()
                .zip(sources)
                .all(|(&(row, evaluated), &(kept_row, kept))| {
                    let terms = entries
                        .iter()
                        .filter(|entry| entry.0 == row)
                        .map(|&(_, column, value)| (value * solution[column]).abs())
                        .sum::<f64>();
                    let rounding = 16.0 * f64::EPSILON * (terms + kept.abs());
                    row == kept_row && (evaluated - kept).abs() <= rounding
                });
        let stands =
            coefficients(&entries) == coefficients(matrix) && same_sources && same_variables;
        (!stands).then(|| {
            format!(
                "evaluated {entries:?} and {values:?}, kept {matrix:?} and {sources:?}, at {solution:?}"
            )
        })
    }
}
