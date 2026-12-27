//! Which register holds each SSA value, instruction by instruction.
//!
//! A compact model keeps hundreds of values alive at once, so most of them
//! have to live in memory for a while. A value that ever leaves its register
//! has one stack slot, written once where the value is defined. SSA never
//! changes a value, so the slot stays right for as long as the value lives: a
//! register can be given away without a store, and a load leaves two good
//! copies. The register to give away is the one whose value is needed last.
//!
//! The blocks are walked in layout order, where every edge except a loop's
//! back edge runs forward. A block starts with the registers in which all its
//! predecessors agree; whatever else it needs is in a slot. A loop header
//! starts with none, because its back edge has not been walked yet.
//!
//! Slots are numbered only once the walk is over, because a value defined
//! early may lose its register late.

use super::{
    BlockId, Edge, Instruction, LOGICAL_VALUE_REGISTER_COUNT, NativeOp, Program, RegisterBank,
    ValueId, register_allocation_error, scratch_register_count,
};
use crate::jit::JitResult;

/// How many instructions ahead a value read from its slot must be read again
/// to be worth a register. Past that it is read from the slot both times.
const RELOAD_REACH: usize = 64;
/// The clock of a use that never comes.
const NEVER: usize = usize::MAX;

/// The value each register holds.
pub(super) type Held = [Option<ValueId>; LOGICAL_VALUE_REGISTER_COUNT];

pub(super) fn register_holding(held: &Held, value: ValueId) -> Option<usize> {
    held.iter().position(|holder| *holder == Some(value))
}

/// Where one instruction finds its operands and leaves its result. A place
/// that is no register is the value's slot.
pub(super) struct Placement {
    pub(super) operands: Box<[Option<usize>]>,
    /// The operands to load into a register first, where they stay.
    pub(super) loads: Vec<(ValueId, usize)>,
    pub(super) result: Option<usize>,
    /// The registers whose contents are read by this instruction or after it.
    pub(super) live: u32,
    /// Nothing reads the first operand's register after this instruction.
    pub(super) first_operand_ends: bool,
    /// The instruction stores its operand, and nothing reads its result.
    pub(super) only_publishes: bool,
}

pub(super) struct RegisterPlan {
    pub(super) instructions: Vec<Placement>,
    /// The register of each block parameter.
    pub(super) parameters: Vec<Option<usize>>,
    /// What the registers hold where each block ends.
    pub(super) block_ends: Vec<Held>,
    /// Where each assignment output is when it is published.
    pub(super) outputs: Vec<Option<usize>>,
    /// The values that need their slot.
    pub(super) in_memory: Vec<bool>,
    pub(super) timeline: Timeline,
}

/// Every use of every value, on a clock that runs through the layout.
///
/// Each instruction and each terminator takes two ticks: its operands are read
/// at the first, and an assignment output is published at the second.
pub(super) struct Timeline {
    first_use: Vec<usize>,
    clocks: Vec<usize>,
    /// The first use of each value that has not passed yet.
    next_use: Vec<usize>,
}

impl Timeline {
    pub(super) fn instruction(block: BlockId, instruction: usize) -> usize {
        2 * (instruction + block.index())
    }

    fn for_each_use(
        program: &Program,
        outputs: &[(usize, ValueId)],
        mut visit: impl FnMut(ValueId, usize),
    ) {
        for block in program.blocks() {
            for index in block.instruction_start..block.instruction_end {
                let clock = Self::instruction(block.id, index);
                for operand in &program.instructions[index].operands {
                    visit(*operand, clock);
                }
            }
            let clock = Self::instruction(block.id, block.instruction_end);
            for value in block.terminator.uses() {
                visit(value, clock);
            }
        }
        for &(instruction_end, value) in outputs {
            visit(
                value,
                Self::instruction(program.entry, instruction_end - 1) + 1,
            );
        }
    }

    fn new(program: &Program, outputs: &[(usize, ValueId)]) -> Self {
        let mut first_use = vec![0_usize; program.value_count() + 1];
        Self::for_each_use(program, outputs, |value, _| {
            first_use[value.index() + 1] += 1;
        });
        for index in 1..first_use.len() {
            first_use[index] += first_use[index - 1];
        }
        let mut clocks = vec![0_usize; first_use[program.value_count()]];
        let mut next_use = first_use[..program.value_count()].to_vec();
        Self::for_each_use(program, outputs, |value, clock| {
            clocks[next_use[value.index()]] = clock;
            next_use[value.index()] += 1;
        });
        for index in 0..program.value_count() {
            clocks[first_use[index]..first_use[index + 1]].sort_unstable();
            next_use[index] = first_use[index];
        }
        Self {
            first_use,
            clocks,
            next_use,
        }
    }

    /// The first use of `value` at or after `clock`, which never runs back.
    fn next(&mut self, value: ValueId, clock: usize) -> usize {
        let end = self.first_use[value.index() + 1];
        let next = &mut self.next_use[value.index()];
        while *next < end && self.clocks[*next] < clock {
            *next += 1;
        }
        if *next < end {
            self.clocks[*next]
        } else {
            NEVER
        }
    }

    pub(super) fn last(&self, value: ValueId) -> Option<usize> {
        self.clocks[self.first_use[value.index()]..self.first_use[value.index() + 1]]
            .last()
            .copied()
    }
}

/// Whether `op` only writes its operand somewhere, and passes it on.
pub(super) fn publishes_its_operand(op: NativeOp) -> bool {
    matches!(
        op,
        NativeOp::StoreVariable(_) | NativeOp::StorePreludeSlot(_)
    )
}

/// Whether a backend hands `op`'s operands to its helper in an array, one
/// place at a time, and so needs no register for one that is in memory.
pub(super) fn marshals_its_operands(op: NativeOp) -> bool {
    if let NativeOp::SpiceCall(call) = op {
        return call.passes_an_operand_array();
    }
    matches!(
        op,
        NativeOp::SumProductsDiv(_)
            | NativeOp::TangentProduct(_)
            | NativeOp::TangentCompare(_)
            | NativeOp::ZiState(_)
            | NativeOp::ZiStateDerivative(_)
            | NativeOp::LoadSimParamValue(_)
            | NativeOp::LoadSimParamPresent(_)
            | NativeOp::LoadEvaluationState(_)
            | NativeOp::LoadEvaluationStateDyn
            | NativeOp::AnalogTasksEnabled
            | NativeOp::AnalogTaskGuard
            | NativeOp::AnalogFinish(_)
            | NativeOp::AnalogOutput { .. }
            | NativeOp::RecordAnalogCounter
            | NativeOp::SystemCall { .. }
            | NativeOp::SystemOutput { .. }
            | NativeOp::TableGrid { .. }
    )
}

const fn bit(register: usize) -> u32 {
    1 << register
}

fn registers_in_use(held: &Held) -> u32 {
    held.iter()
        .enumerate()
        .filter(|(_, holder)| holder.is_some())
        .fold(0, |mask, (register, _)| mask | bit(register))
}

struct Scan {
    bank: RegisterBank,
    timeline: Timeline,
    /// The clocks of the calls, and the first that has not passed yet.
    calls: Vec<usize>,
    next_call: usize,
    held: Held,
    in_memory: Vec<bool>,
}

impl Scan {
    /// The first call at or after `clock`, which never runs back.
    fn next_call(&mut self, clock: usize) -> usize {
        while self
            .calls
            .get(self.next_call)
            .is_some_and(|call| *call < clock)
        {
            self.next_call += 1;
        }
        self.calls.get(self.next_call).copied().unwrap_or(NEVER)
    }

    /// Whether `register` still holds `value` at its next use after `clock`,
    /// which a caller-saved one does only up to the next call.
    fn reaches_next_use(&mut self, register: usize, value: ValueId, clock: usize) -> bool {
        self.bank.is_callee_saved(register)
            || self.timeline.next(value, clock) <= self.next_call(clock)
    }

    fn give_up(&mut self, register: usize) {
        if let Some(value) = self.held[register].take() {
            self.in_memory[value.index()] = true;
        }
    }

    /// Empty the registers whose values nothing reads from `clock` on.
    fn release(&mut self, clock: usize) {
        for register in 0..self.bank.count() {
            if let Some(value) = self.held[register]
                && self.timeline.next(value, clock) == NEVER
            {
                self.held[register] = None;
            }
        }
    }

    /// How long the register's value goes unread from `clock` on. One that is
    /// not in its slot yet counts half: giving it up costs the store as well.
    fn idle(&mut self, register: usize, clock: usize) -> Option<usize> {
        let value = self.held[register]?;
        let wait = self.timeline.next(value, clock).saturating_sub(clock);
        Some(if self.in_memory[value.index()] {
            wait
        } else {
            wait / 2
        })
    }

    /// A register for `value` from `clock` on, none of `reserved`: a free one,
    /// or that of a value which waits longer for its next use. A value that is
    /// read after the next call belongs in a callee-saved register.
    fn claim(&mut self, value: ValueId, clock: usize, reserved: u32) -> Option<usize> {
        let count = self.bank.count();
        let outlives_call = self.timeline.last(value).unwrap_or(0) > self.next_call(clock);
        let first = if outlives_call {
            self.bank.callee_saved_base
        } else {
            0
        };
        let mut victim = None;
        let mut longest = self.timeline.next(value, clock).saturating_sub(clock);
        for register in (first..count).chain(0..first) {
            if reserved & bit(register) != 0 || !self.reaches_next_use(register, value, clock) {
                continue;
            }
            match self.idle(register, clock) {
                None => return Some(register),
                Some(wait) if wait > longest => {
                    longest = wait;
                    victim = Some(register);
                }
                Some(_) => {}
            }
        }
        if let Some(register) = victim {
            self.give_up(register);
        }
        victim
    }

    fn block_start(
        &mut self,
        program: &Program,
        block: usize,
        incoming: &[(usize, &Edge)],
        block_ends: &[Held],
        parameters: &mut [Option<usize>],
    ) {
        let clock = Timeline::instruction(
            program.blocks[block].id,
            program.blocks[block].instruction_start,
        );
        let is_loop_header = incoming.iter().any(|(source, _)| *source >= block);
        let forward = || {
            incoming
                .iter()
                .filter(move |(source, _)| *source < block)
                .map(|(source, edge)| (&block_ends[*source], *edge))
        };
        self.held = [None; LOGICAL_VALUE_REGISTER_COUNT];
        if !is_loop_header && let Some((first, _)) = forward().next() {
            self.held = *first;
            for (held, _) in forward().skip(1) {
                for (register, holder) in self.held.iter_mut().enumerate() {
                    if *holder != held[register] {
                        *holder = None;
                    }
                }
            }
        }
        self.release(clock);
        for (held, _) in forward() {
            for value in held.iter().copied().flatten() {
                if register_holding(&self.held, value).is_none()
                    && self.timeline.next(value, clock) != NEVER
                {
                    self.in_memory[value.index()] = true;
                }
            }
        }

        let range = program.blocks[block].parameter_start..program.blocks[block].parameter_end;
        for (position, index) in range.clone().enumerate() {
            let parameter = program.block_parameters[index].value;
            if self.timeline.next(parameter, clock) == NEVER {
                continue;
            }
            // The register one of the arguments is in already saves a move.
            let shared = forward()
                .filter_map(|(held, edge)| register_holding(held, edge.arguments[position]))
                .find(|register| {
                    self.held[*register].is_none()
                        && self.reaches_next_use(*register, parameter, clock)
                });
            match shared.or_else(|| self.claim(parameter, clock, 0)) {
                Some(register) => self.held[register] = Some(parameter),
                None => self.in_memory[parameter.index()] = true,
            }
        }
        // Only now, because a parameter may have had to give way to a later one.
        for index in range {
            parameters[index] = register_holding(&self.held, program.block_parameters[index].value);
        }
    }

    fn instruction(&mut self, instruction: &Instruction, clock: usize) -> JitResult<Placement> {
        let after = clock + 1;
        let result = instruction.result;
        let mut operands: Box<[Option<usize>]> = instruction
            .operands
            .iter()
            .map(|operand| register_holding(&self.held, *operand))
            .collect();
        let unread = self.timeline.next(result, after) == NEVER;
        if unread && publishes_its_operand(instruction.op) {
            let live = registers_in_use(&self.held);
            self.release(after);
            return Ok(Placement {
                result: operands[0],
                operands,
                loads: Vec::new(),
                live,
                first_operand_ends: false,
                only_publishes: true,
            });
        }

        let mut read = operands
            .iter()
            .flatten()
            .fold(0, |mask, register| mask | bit(*register));
        let mut loads = Vec::new();
        let calls = self.bank.calls(instruction);
        if calls {
            for register in 0..self.bank.callee_saved_base {
                if let Some(value) = self.held[register]
                    && self.timeline.next(value, after) != NEVER
                {
                    self.give_up(register);
                }
            }
        } else {
            for (index, operand) in instruction.operands.iter().enumerate() {
                if operands[index].is_some()
                    || self.timeline.next(*operand, after).saturating_sub(clock) > 2 * RELOAD_REACH
                {
                    continue;
                }
                if let Some(register) = self.claim(*operand, after, read) {
                    self.held[register] = Some(*operand);
                    read |= bit(register);
                    loads.push((*operand, register));
                    for (place, other) in operands.iter_mut().zip(&instruction.operands) {
                        if other == operand {
                            *place = Some(register);
                        }
                    }
                }
            }
        }
        self.release(after);

        // The result is written before the second operand is read, so it may
        // take over the first operand's register and no other operand's. A
        // quotient that is written out may need all of them once more.
        let marshals = marshals_its_operands(instruction.op);
        let written_out = self.bank.writes_out(instruction.op);
        let first = operands.first().copied().flatten().filter(|_| !written_out);
        let reserved = if written_out {
            read
        } else if marshals {
            0
        } else {
            operands
                .iter()
                .flatten()
                .filter(|register| Some(**register) != first)
                .fold(0, |mask, register| mask | bit(*register))
        };
        let mut place = if unread {
            None
        } else {
            let reused = first.filter(|register| {
                self.held[*register].is_none() && self.reaches_next_use(*register, result, after)
            });
            let place = reused.or_else(|| self.claim(result, after, reserved));
            match place {
                Some(register) => self.held[register] = Some(result),
                None => self.in_memory[result.index()] = true,
            }
            place
        };
        let first_operand_ends =
            first.is_some_and(|register| self.held[register] != Some(instruction.operands[0]));

        // What the backend loads from memory for this instruction alone, and
        // its scratch registers, have to fit beside everything that is live.
        let mut needed = scratch_register_count(instruction.op);
        if !marshals {
            for (index, operand) in instruction.operands.iter().enumerate().skip(1) {
                if operands[index].is_none() && !instruction.operands[1..index].contains(operand) {
                    needed += 1;
                }
            }
        }
        if place.is_none() && (unread || !first_operand_ends) {
            needed += 1;
        }
        let result_bit = place.map_or(0, bit);
        loop {
            let live = (registers_in_use(&self.held) & !result_bit) | read;
            let occupied = live | result_bit;
            let free = self.bank.reach() - occupied.count_ones() as usize;
            let spare = (0..self.bank.count()).find(|register| occupied & bit(*register) == 0);
            if free >= needed && (!unread || spare.is_some()) {
                if unread {
                    place = spare;
                }
                return Ok(Placement {
                    operands,
                    loads,
                    result: place,
                    live,
                    first_operand_ends,
                    only_publishes: false,
                });
            }
            let mut idlest = None;
            for register in 0..self.bank.count() {
                if (read | result_bit) & bit(register) == 0
                    && let Some(wait) = self.idle(register, after)
                    && idlest.is_none_or(|(longest, _)| wait > longest)
                {
                    idlest = Some((wait, register));
                }
            }
            let Some((_, register)) = idlest else {
                return Err(register_allocation_error(format!(
                    "{:?} needs {needed} free registers beside its operands",
                    instruction.op
                )));
            };
            self.give_up(register);
        }
    }
}

pub(super) fn plan_registers(
    program: &Program,
    bank: RegisterBank,
    outputs: &[(usize, ValueId)],
) -> JitResult<RegisterPlan> {
    let blocks = program.blocks();
    let mut incoming: Vec<Vec<(usize, &Edge)>> = vec![Vec::new(); blocks.len()];
    let mut calls = Vec::new();
    for block in blocks {
        for edge in block.terminator.edges() {
            incoming[edge.target.index()].push((block.id.index(), edge));
        }
        for index in block.instruction_start..block.instruction_end {
            if bank.calls(&program.instructions[index]) {
                calls.push(Timeline::instruction(block.id, index));
            }
        }
    }
    let mut scan = Scan {
        bank,
        timeline: Timeline::new(program, outputs),
        calls,
        next_call: 0,
        held: [None; LOGICAL_VALUE_REGISTER_COUNT],
        in_memory: vec![false; program.value_count()],
    };
    let mut parameters = vec![None; program.block_parameters.len()];
    let mut instructions = Vec::with_capacity(program.instructions.len());
    let mut block_ends: Vec<Held> = Vec::with_capacity(blocks.len());
    let mut output_places = Vec::with_capacity(outputs.len());
    for (index, block) in blocks.iter().enumerate() {
        scan.block_start(
            program,
            index,
            &incoming[index],
            &block_ends,
            &mut parameters,
        );
        for position in block.instruction_start..block.instruction_end {
            let clock = Timeline::instruction(block.id, position);
            instructions.push(scan.instruction(&program.instructions[position], clock)?);
            while let Some((_, value)) = outputs
                .get(output_places.len())
                .filter(|(end, _)| *end == position + 1)
            {
                output_places.push(register_holding(&scan.held, *value));
            }
        }
        block_ends.push(scan.held);
    }
    Ok(RegisterPlan {
        instructions,
        parameters,
        block_ends,
        outputs: output_places,
        in_memory: scan.in_memory,
        timeline: scan.timeline,
    })
}

/// Follow every path of `program` under `allocation`, and fail where an
/// instruction, an edge, a branch or an output reads a place that does not
/// hold its value. Every register an emitter may use for its own purposes
/// counts as lost.
#[cfg(test)]
pub(super) fn assert_places_hold_their_values(
    program: &Program,
    bank: RegisterBank,
    allocation: &super::RegisterAllocation,
    outputs: &[(usize, ValueId)],
) {
    use super::{EdgeMove, Terminator, ValueLocation};
    use std::collections::BTreeSet;

    // The values each place holds: the registers, then the slots.
    type Places = Vec<BTreeSet<ValueId>>;
    let index = |location: ValueLocation| match location {
        ValueLocation::Register(register) => register,
        ValueLocation::Spill(slot) => LOGICAL_VALUE_REGISTER_COUNT + slot,
    };
    let run = |places: &mut Places, moves: &[EdgeMove]| {
        for step in moves {
            places[index(step.to())] = places[index(step.from())].clone();
        }
    };
    let define = |places: &mut Places, value: ValueId, at: &[usize]| {
        for (place, held) in places.iter_mut().enumerate() {
            held.remove(&value);
            if at.contains(&place) {
                *held = BTreeSet::from([value]);
            }
        }
    };
    let walk = |block: &super::BasicBlock, places: &mut Places, check: bool| {
        let expect = |places: &Places, location: ValueLocation, value: ValueId, reader: String| {
            assert!(
                !check || places[index(location)].contains(&value),
                "{reader} reads {value:?} from {location:?}, which holds {:?}",
                places[index(location)]
            );
        };
        for position in block.instruction_start..block.instruction_end {
            let instruction = &program.instructions[position];
            let allocated = &allocation.instructions()[position];
            let reader = || format!("instruction {position}, {:?},", instruction.op);
            for load in allocated.loads() {
                assert!(matches!(load.to(), ValueLocation::Register(_)));
            }
            run(places, allocated.loads());
            for (operand, location) in instruction.operands.iter().zip(allocated.operands()) {
                expect(places, *location, *operand, reader());
            }
            let result = index(allocated.result());
            if allocated.only_publishes() {
                places[result].insert(instruction.result);
            } else {
                let mut kept = allocated.live_register_mask();
                if bank.calls(instruction) {
                    kept &= !((1 << bank.callee_saved_base) - 1);
                }
                if allocated.first_operand_ends()
                    && let ValueLocation::Register(register) = allocated.operands()[0]
                {
                    kept &= !bit(register);
                }
                for (register, held) in places[..LOGICAL_VALUE_REGISTER_COUNT]
                    .iter_mut()
                    .enumerate()
                {
                    if kept & bit(register) == 0 {
                        held.clear();
                    }
                }
                let slot = allocated
                    .result_slot()
                    .map_or(result, |slot| LOGICAL_VALUE_REGISTER_COUNT + slot);
                define(places, instruction.result, &[result, slot]);
            }
            for ((end, value), location) in outputs.iter().zip(allocation.outputs()) {
                if *end == position + 1 {
                    expect(
                        places,
                        *location,
                        *value,
                        format!("the output after {position}"),
                    );
                }
            }
        }
        match &block.terminator {
            Terminator::Branch { condition, .. } => expect(
                places,
                allocation.condition(block.id).expect("allocated condition"),
                *condition,
                format!("the branch of {:?}", block.id),
            ),
            Terminator::Return(value) => {
                expect(places, allocation.result(), *value, "the return".to_owned());
            }
            Terminator::Jump(_) => {}
        }
    };

    let empty: Places =
        vec![BTreeSet::new(); LOGICAL_VALUE_REGISTER_COUNT + allocation.spill_slot_count()];
    let mut entry: Vec<Option<Places>> = vec![None; program.blocks.len()];
    entry[program.entry.index()] = Some(empty);
    loop {
        let mut changed = false;
        for block in &program.blocks {
            let Some(mut places) = entry[block.id.index()].clone() else {
                continue;
            };
            walk(block, &mut places, false);
            for (position, edge) in block.terminator.edges().enumerate() {
                let mut places = places.clone();
                run(
                    &mut places,
                    allocation
                        .edge_moves(block.id, position)
                        .expect("edge moves"),
                );
                let parameters = program.parameters(&program.blocks[edge.target.index()]);
                let mut bound = places.clone();
                for held in &mut bound {
                    held.retain(|value| !parameters.iter().any(|other| other.value == *value));
                }
                for (parameter, argument) in parameters.iter().zip(&edge.arguments) {
                    for (held, before) in bound.iter_mut().zip(&places) {
                        if before.contains(argument) {
                            held.insert(parameter.value);
                        }
                    }
                }
                let target = &mut entry[edge.target.index()];
                let merged = match target.as_ref() {
                    None => bound,
                    Some(known) => known
                        .iter()
                        .zip(&bound)
                        .map(|(left, right)| left & right)
                        .collect(),
                };
                if target.as_ref() != Some(&merged) {
                    *target = Some(merged);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for block in &program.blocks {
        let mut places = entry[block.id.index()].clone().expect("a reachable block");
        walk(block, &mut places, true);
    }
}

/// A program of branches and loops over more values than any bank holds,
/// different for every `seed`. It reads variables 0 to 7.
#[cfg(test)]
pub(crate) fn tangled_program_for_test(seed: u64) -> Program {
    use super::{
        BuilderTerminator, BuilderValue, CompareOp, ProgramBuilder, UnaryMathOp, ValueType,
    };

    struct Tangle {
        state: u64,
        builder: ProgramBuilder,
        /// The values every later block can read.
        known: Vec<BuilderValue>,
        block: usize,
    }
    impl Tangle {
        fn pick(&mut self, bound: usize) -> usize {
            self.state = self
                .state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.state >> 33) as usize % bound
        }
        fn push(&mut self, op: NativeOp, operands: &[BuilderValue]) -> BuilderValue {
            let value = self
                .builder
                .push(op, operands, ValueType::F64)
                .expect("instruction");
            self.known.push(value);
            value
        }
        fn any(&mut self) -> BuilderValue {
            let index = self.pick(self.known.len());
            self.known[index]
        }
        fn begin(&mut self) -> BlockId {
            let block = BlockId::new(self.block).expect("block");
            self.block += 1;
            self.builder.begin_block(block).expect("begin block");
            block
        }
        fn block_at(&self, ahead: usize) -> BlockId {
            BlockId::new(self.block + ahead).expect("block")
        }
        fn end(&mut self, terminator: BuilderTerminator) {
            self.builder.end_block(terminator).expect("end block");
        }
        fn compute(&mut self, count: usize) {
            for _ in 0..count {
                let operands = [self.any(), self.any(), self.any(), self.any(), self.any()];
                let (op, arity) = match self.pick(16) {
                    0..=3 => (NativeOp::Mul, 2),
                    4..=6 => (NativeOp::Add, 2),
                    7 | 8 => (NativeOp::Sub, 2),
                    9 => (NativeOp::Div, 2),
                    10 => (NativeOp::Neg, 1),
                    11 => (NativeOp::DivFromConst(0.75), 1),
                    12 => (NativeOp::IfElse, 3),
                    13 => (NativeOp::Compare(CompareOp::Lt), 2),
                    14 => (NativeOp::SumProductsDiv(2), 5),
                    _ => (NativeOp::UnaryMath(UnaryMathOp::Exp), 1),
                };
                self.push(op, &operands[..arity]);
            }
        }
        fn branch(&mut self, then_target: BlockId, else_target: BlockId) {
            let (left, right) = (self.any(), self.any());
            let condition = self.push(NativeOp::Compare(CompareOp::Lt), &[left, right]);
            self.end(BuilderTerminator::Branch {
                condition,
                then_target,
                then_arguments: Vec::new(),
                else_target,
                else_arguments: Vec::new(),
            });
        }
        /// Two arms and the block they meet in, which is left open.
        fn diamond(&mut self, parameters: usize) {
            self.branch(self.block_at(0), self.block_at(1));
            let join = self.block_at(2);
            for _ in 0..2 {
                self.begin();
                let outside = self.known.len();
                let count = self.pick(12);
                self.compute(count);
                let arguments = (0..parameters).map(|_| self.any()).collect();
                self.known.truncate(outside);
                self.end(BuilderTerminator::Jump {
                    target: join,
                    arguments,
                });
            }
            self.begin();
            self.bind(join, parameters);
        }
        fn bind(&mut self, block: BlockId, parameters: usize) {
            for index in 0..parameters {
                self.known
                    .push(self.builder.parameter(block, index).expect("parameter"));
            }
        }
        /// A loop of three trips, with a diamond or another loop inside, and
        /// the block after it, which is left open.
        fn repeat(&mut self, parameters: usize, inner: Option<bool>) {
            let blocks_inside = match inner {
                None => 1,
                Some(false) => 4,
                Some(true) => 4,
            };
            let header = self.block_at(0);
            let after = self.block_at(1 + blocks_inside);
            let zero = self.push(NativeOp::Const(0.0), &[]);
            let mut arguments = vec![zero];
            arguments.extend((1..parameters).map(|_| self.any()));
            self.end(BuilderTerminator::Jump {
                target: header,
                arguments,
            });
            self.begin();
            self.bind(header, parameters);
            let trip = self.known[self.known.len() - parameters];
            let condition = self.push(NativeOp::CompareConst(CompareOp::Lt, 3.0), &[trip]);
            self.end(BuilderTerminator::Branch {
                condition,
                then_target: self.block_at(0),
                then_arguments: Vec::new(),
                else_target: after,
                else_arguments: Vec::new(),
            });
            let outside = self.known.len();
            self.begin();
            let count = self.pick(10);
            self.compute(count);
            match inner {
                None => {}
                Some(false) => self.diamond(parameters),
                Some(true) => self.repeat(parameters, None),
            }
            let count = self.pick(6);
            self.compute(count);
            let next = self.push(NativeOp::AddConst(1.0), &[trip]);
            let mut arguments = vec![next];
            // The header's own parameters in another order, so that a trip
            // passes some of them round in a circle.
            for index in 1..parameters {
                let value = if self.pick(2) == 0 {
                    self.known[outside - 1 - parameters + (index + 1) % parameters]
                } else {
                    self.any()
                };
                arguments.push(value);
            }
            self.known.truncate(outside);
            self.end(BuilderTerminator::Jump {
                target: header,
                arguments,
            });
            self.begin();
        }
    }

    let shape = |index: u64| (seed >> (3 * index)) & 7;
    let mut parameters: Vec<Vec<ValueType>> = vec![Vec::new()];
    for index in 0..4 {
        let count = 2 + index as usize;
        let bound = || vec![ValueType::F64; count];
        match shape(index) {
            0..=3 => parameters.extend([Vec::new(), Vec::new(), bound()]),
            4 | 5 => parameters.extend([bound(), Vec::new(), Vec::new()]),
            6 => parameters.extend([
                bound(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                bound(),
                Vec::new(),
            ]),
            _ => parameters.extend([
                bound(),
                Vec::new(),
                bound(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ]),
        }
    }
    let last = parameters.len() - 1;
    let mut tangle = Tangle {
        state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        builder: ProgramBuilder::new(&parameters).expect("builder"),
        known: Vec::new(),
        block: 0,
    };
    let entry = tangle.begin();
    for index in 0..8 {
        tangle.push(NativeOp::LoadVariable(index), &[]);
    }
    tangle.compute(20);
    for index in 0..4 {
        let count = 2 + index as usize;
        match shape(index) {
            0..=3 => tangle.diamond(count),
            4 | 5 => tangle.repeat(count, None),
            6 => tangle.repeat(count, Some(false)),
            _ => tangle.repeat(count, Some(true)),
        }
        tangle.compute(12);
    }
    let mut sum = tangle.any();
    for _ in 0..24 {
        let value = tangle.any();
        sum = tangle.push(NativeOp::Add, &[sum, value]);
    }
    tangle.end(BuilderTerminator::Return(sum));
    tangle
        .builder
        .finish(entry, BlockId::new(last).expect("exit"))
        .expect("tangled program")
}

#[cfg(test)]
mod tests {
    use super::super::{
        BlockId, BuilderTerminator, NativeOp, ProgramBuilder, RegisterAllocation, RegisterBank,
        ValueType,
    };
    use super::{assert_places_hold_their_values, tangled_program_for_test};
    use crate::jit::spice::{Knots, SpiceCall, SpiceFunction, TableFunction};

    /// Windows and System V on x64, AArch64, and a small bank.
    const BANKS: [RegisterBank; 4] = [
        RegisterBank::with_callee_saved_from(16, 6)
            .reaching(16)
            .writing_out(),
        RegisterBank::with_callee_saved_from(16, 16)
            .reaching(16)
            .writing_out(),
        RegisterBank::all_caller_saved(15),
        RegisterBank::with_callee_saved_from(10, 6).reaching(10),
    ];

    /// A table's derivative over seven computed knots reads as many values as
    /// x64 has registers, and a call on System V leaves none of them in one.
    #[test]
    fn a_call_on_an_operand_array_needs_no_register_for_each_operand() {
        let function = SpiceFunction::Table(TableFunction::TableDerivative, Knots::Operands);
        let call = SpiceCall::new(function, 16).expect("a value, its derivative and seven knots");
        let entry = BlockId::new(0).expect("block");
        let mut builder = ProgramBuilder::new(&[Vec::new()]).expect("builder");
        builder.begin_block(entry).expect("begin block");
        let mut push = |op, operands: &[_]| {
            builder
                .push(op, operands, ValueType::F64)
                .expect("instruction")
        };
        let operands: Vec<_> = (0..call.arity())
            .map(|index| push(NativeOp::LoadVariable(index), &[]))
            .collect();
        let result = push(NativeOp::SpiceCall(call), &operands);
        builder
            .end_block(BuilderTerminator::Return(result))
            .expect("end block");
        let program = builder.finish(entry, entry).expect("program");
        for bank in BANKS {
            let allocation = RegisterAllocation::build(&program, bank)
                .unwrap_or_else(|error| panic!("{bank:?}: {error}"));
            assert_places_hold_their_values(&program, bank, &allocation, &[]);
        }
    }

    #[test]
    fn every_read_of_a_tangled_program_finds_its_value() {
        for bank in BANKS {
            for seed in 0..512 {
                let program = tangled_program_for_test(seed * 7 + 1);
                let allocation = RegisterAllocation::build(&program, bank)
                    .unwrap_or_else(|error| panic!("{bank:?}, seed {seed}: {error}"));
                assert_places_hold_their_values(&program, bank, &allocation, &[]);
            }
        }
    }
}
