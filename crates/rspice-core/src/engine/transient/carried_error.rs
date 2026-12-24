//! Takes a nested `ddt` off the trapezoid once its error is one the trapezoid
//! keeps.
//!
//! The trapezoid forms a rate from the rate of the step before, so an error in
//! it changes its sign every step and never decays. Where a second `ddt`
//! differentiates that rate, its charge alternates by the error and its own
//! rate by four times the error over the step: a shorter step makes it larger,
//! and the truncation estimate, which asks for a shorter step, never lets the
//! run out. The two steps of [`super::trapezoid_step`] end one such
//! alternation, but the next change of the step length leaves a new one.
//!
//! So the outer `ddt` and the one whose rate it differentiates leave the
//! trapezoid and go on by Gear's rule, which takes no rate from the step
//! before. Every other charge of the circuit stays on the trapezoid.
//!
//! # What shows the error
//!
//! A charge that alternates by `e`, seen at four points, has a third
//! difference of its own; divided by the weight an alternation gets there, the
//! difference is the size of `e` ([`CarriedErrors::note`] reads it off the
//! charges the truncation estimate already has). A smooth charge has a third
//! difference too, and it may be the larger one. The second difference of
//! three such readings, over six points, leaves the alternation whole and of
//! the smooth part only what goes with the fifth power of the step.
//!
//! A step that changes nothing but the sign shows `e, -e, e, …`. An offset the
//! charge takes once passes through the six points as `+1, -4, +6, -4, +1` and
//! a single stray point as `+1, -5, +10, -10, +5, -1`. A turn is a change of
//! sign between two errors of like size, within a factor of two: the first
//! makes two in a row and the second three, so the fourth ([`TURNS`]) is the
//! first that neither can make.
//!
//! What the error does to the result shows in the charge's own rate, which is
//! what the charge puts into the circuit: the trapezoid adds `4e/h` to the
//! rate's alternation at every step. It is an error to act on once that
//! alternation, read in the same way, is more than the truncation estimate
//! allows the charge: TRTOL times its tolerance.
//!
//! And it has to come from within. One of the rates in the charge must
//! alternate, and not the charge it is the rate of. A charge that alternates
//! by itself is a motion of the circuit, and Gear's rule would damp it; and an
//! outer `ddt` that leaves the trapezoid without the inner one still
//! differentiates the inner one's error.
//!
//! # Where nothing but rounding is left
//!
//! The outer charge is a difference over the step, so its rounding grows as
//! the step gets shorter. Where the input comes to rest that rounding is all
//! there is of it, and the estimate would shorten the step without an end.
//! Such a charge is told by those the nest starts from, whose rates it holds:
//! where the error the last four points show of them is within their own last
//! bits ([`VerilogADevice::charge_rounding`]), no step is too long for a rate
//! of theirs, and the outer charge does not bound it.
//!
//! [`VerilogADevice::charge_rounding`]: rspice_veriloga::device::VerilogADevice::charge_rounding
//!
//! # When the trapezoid comes back
//!
//! Gear's rule damps, so a resonance that a switched `ddt` belongs to would
//! lose its amplitude. What was seen speaks only for steps as long as the
//! steps it was seen on: a mode the run was stepping over turns in the same
//! way, and once the step is short enough to resolve it, it is no error. So
//! the shortest step of the turns is kept, and an accepted step below half of
//! it, the factor of a turn's like size, puts every `ddt` back on the
//! trapezoid. The kept step only ever gets shorter: where the error has shown
//! itself on short steps, no step of that length brings the trapezoid back.
//!
//! Once it is back, the run resolves what it had stepped over, and a turn on
//! steps shorter than the kept one is not that error any more. Where the input
//! comes to rest it is the rounding of values that had been many orders
//! larger, and Gear's rule would shorten its steps for that without an end.
//! So from then on a turn counts only on steps no shorter than the kept one.
//! A run that goes on to work on shorter steps throughout is not looked after
//! any more, and what the trapezoid makes of its nested `ddt`s then stays.
//!
//! A run that starts anew from the end of another, as each period of a
//! periodic steady state does, knows nothing of its errors and starts on the
//! trapezoid.

use crate::Value;
#[cfg(feature = "veriloga")]
use crate::{
    SimulationError, circuit::CircuitData, engine::transient::truncation::TruncationStep,
    numerics::integration::IntegrationMethod,
};

/// Turns in a row that neither one offset nor one stray point can make.
#[cfg(feature = "veriloga")]
const TURNS: u8 = 4;

/// Accepted steps for which a charge that has just left the trapezoid does
/// not bound the step: its third difference reads four points, and the last
/// one that the trapezoid's error moved leaves it after three.
#[cfg(feature = "veriloga")]
const PASSED_OVER: u8 = 3;

/// Accepted steps before the one being tried that two readings in a row, over
/// six points each, span.
const SPANNED: usize = 5;

/// What the last points show of a quantity's alternation, with its sign. It is
/// only held against another such reading or a tolerance, and in single
/// precision the record of a charge keeps to one line of the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Alternation {
    /// Its size as four points show it: at the step being tried, and at the
    /// last two accepted ones, the later first.
    read: [f32; 3],
    /// What six points left of it at the last accepted step.
    accepted: f32,
    /// Turns in a row, up to the last accepted step.
    turns: u8,
}

#[cfg(feature = "veriloga")]
impl Alternation {
    /// What six points leave of it at the step being tried.
    #[inline]
    fn now(&self) -> f32 {
        let [now, before, older] = self.read;
        0.25 * (now - 2.0 * before + older)
    }

    /// Whether the step being tried turns the last accepted one.
    #[inline]
    fn turns_again(&self) -> bool {
        let (now, before) = (self.now(), self.accepted);
        (now * before < 0.0) & (now.abs() <= 2.0 * before.abs()) & (before.abs() <= 2.0 * now.abs())
    }

    /// Whether the step being tried makes `turns` in a row.
    #[inline]
    fn makes(&self, turns: u8) -> bool {
        self.turns >= turns - 1 && self.turns_again()
    }

    /// The step being tried was accepted.
    #[inline]
    fn accept(&mut self) {
        self.turns = if self.turns_again() {
            self.turns.saturating_add(1)
        } else {
            0
        };
        self.accepted = self.now();
        self.read = [0.0, self.read[0], self.read[1]];
    }
}

/// What the walks noted of one charge. Every step reads and writes the record
/// of every charge.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Noted {
    /// The alternation of the charge.
    charge: Alternation,
    /// The alternation of its rate.
    rate: Alternation,
    /// The shortest step the charge's turns in a row were read on.
    shortest: Value,
    /// Accepted steps left for which the charge does not bound the step.
    passed_over: u8,
}

#[cfg(feature = "veriloga")]
impl Noted {
    /// The record with every turn forgotten.
    fn without_turns(&self) -> Self {
        Self {
            passed_over: self.passed_over,
            ..Self::default()
        }
    }
}

/// A nested `ddt` that is off the trapezoid.
#[derive(Debug, Clone, Default, PartialEq)]
struct Nest {
    /// Its charge.
    outer: usize,
    /// The charges it starts from: their rates are in the outer one, and no
    /// rate is in them.
    inner: Vec<usize>,
}

/// `ddt` slots by the instance they are of.
#[cfg(feature = "veriloga")]
type InstanceSlots = Vec<(usize, Vec<usize>)>;

/// A carried error the walk found on the step being tried.
#[cfg(feature = "veriloga")]
pub(super) struct Found {
    /// The charge that shows it.
    index: usize,
    /// The shortest step it was seen on.
    shortest: Value,
    /// The nests the charge belongs to, and the slots of their `ddt`s.
    nests: Vec<Nest>,
    slots: InstanceSlots,
}

/// The alternation of every charge of the runtime Verilog-A instances, in the
/// order the truncation estimate walks them.
#[derive(Debug, Default)]
pub(super) struct CarriedErrors {
    charges: Vec<Noted>,
    /// The lengths of the last accepted steps, the latest first; zero where
    /// there was none.
    steps: [Value; SPANNED],
    /// Accepted steps in a row that the trapezoid took at order two.
    plain_steps: u8,
    /// The shortest step any switch was made on; zero before the first.
    kept: Value,
    /// The nested `ddt`s that are off the trapezoid.
    nests: Vec<Nest>,
    /// The step being tried, once the walk has begun on it.
    #[cfg(feature = "veriloga")]
    trial: Option<Trial>,
    /// The charges whose error the walk found to alternate and to matter.
    #[cfg(feature = "veriloga")]
    suspected: Vec<usize>,
    /// The charges off the trapezoid whose error the walk found to be within
    /// their rounding.
    #[cfg(feature = "veriloga")]
    resting: Vec<usize>,
    /// The outer charges of the nests, and the steps their estimates ask for.
    #[cfg(feature = "veriloga")]
    waiting: Vec<(usize, Value)>,
    /// Whether any `ddt` is off the trapezoid.
    #[cfg(feature = "veriloga")]
    switched: bool,
}

/// The step being tried.
#[cfg(feature = "veriloga")]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Trial {
    /// Whether the circuit takes it by the trapezoid.
    plain: bool,
    /// Its length.
    step: Value,
    /// The reciprocals of its length and of the two accepted ones before it.
    reciprocal: [Value; 3],
    /// What the earlier second difference is weighted by against the later.
    earlier: Value,
    /// What turns the difference of the two into the size of an alternation.
    size: Value,
}

#[cfg(feature = "veriloga")]
impl Trial {
    fn new(plain: bool, steps: [Value; 3]) -> Self {
        let [h, hp, hpp] = steps;
        Self {
            plain,
            step: h,
            reciprocal: steps.map(|step| 1.0 / step),
            earlier: (h + hp) / (hp + hpp),
            // For e, -e, e, -e the bracket of `alternation` is
            //   2e (1/h + 1/hp) + (h + hp)/(hp + hpp) 2e (1/hp + 1/hpp)
            //   = 2e (h + hp)(h + hpp)/(h hp hpp),
            // of which this makes e.
            size: h / (2.0 * (1.0 + h / hp) * (1.0 + h / hpp)),
        }
    }

    /// The size of the alternation in the last four values of a quantity whose
    /// slopes between them are `slopes`, the latest first.
    #[inline]
    fn alternation(&self, [first, second, third]: [Value; 3]) -> Value {
        self.size * ((first - second) - self.earlier * (second - third))
    }
}

#[cfg(feature = "veriloga")]
impl CarriedErrors {
    /// Nothing noted yet of the charges of `circuit`.
    pub(super) fn new(circuit: &CircuitData) -> Self {
        let charges = (circuit.veriloga_analog_devices())
            .map(|device| device.dynamic_charge_count())
            .sum();
        Self {
            charges: vec![Noted::default(); charges],
            ..Self::default()
        }
    }

    /// A walk over the charges begins, on a try of `step` after two accepted
    /// steps of the lengths `before`, the later first.
    pub(super) fn begin(&mut self, step: &TruncationStep, before: [Value; 2]) {
        let trapezoid = step.method == IntegrationMethod::Trapezoidal
            && step.coeff.coeff_i_n == 1.0
            && step.coeff.coeff_v_n_minus_1 == 0.0;
        self.trial =
            (step.trap_order >= 2).then(|| Trial::new(trapezoid, [step.dt, before[0], before[1]]));
        // An event inside the last try may have cut it short before what its
        // walk found was asked for.
        self.suspected.clear();
        self.resting.clear();
        self.waiting.clear();
    }

    /// Note the charge `index` of the walk, whose estimate asks for a step of
    /// `limit`. `allowed` tells the error the estimate allows a rate of the
    /// size it is given, and `rounding` how far the charge may be off by
    /// rounding. Returns the step it is to ask for; that of a nest's outer
    /// charge comes with [`Self::nested_limit`].
    pub(super) fn note(
        &mut self,
        index: usize,
        charge: &rspice_veriloga::device::RuntimeDynamicCharge,
        limit: Value,
        allowed: impl FnOnce(Value) -> Value,
        rounding: impl FnOnce() -> Value,
    ) -> Value {
        let Some(trial) = &self.trial else {
            return limit;
        };
        let noted = &mut self.charges[index];
        if noted.passed_over > 0 {
            return Value::INFINITY;
        }
        if !trial.plain {
            return limit;
        }
        let [r0, r1, r2] = trial.reciprocal;
        let slopes = [
            (charge.current - charge.previous) * r0,
            (charge.previous - charge.older) * r1,
            (charge.older - charge.third_back) * r2,
        ];
        let error = trial.alternation(slopes);
        if charge.on_gear {
            if self.nests.iter().any(|nest| nest.outer == index) {
                self.waiting.push((index, limit));
                return Value::INFINITY;
            }
            // An alternation is what this reads best: from four values that
            // are each off by so much at the most, it is off by no more.
            if error.abs() <= rounding() {
                self.resting.push(index);
            }
            return limit;
        }
        noted.charge.read[0] = error as f32;
        let last = charge.companion_previous;
        if self.plain_steps >= 2 {
            // The trapezoid's own identity gives the two older rates back:
            // over each of its steps the two rates average to the secant.
            let older = 2.0 * slopes[1] - last;
            let oldest = 2.0 * slopes[2] - older;
            let error = trial.alternation([
                (charge.companion - last) * r0,
                (last - older) * r1,
                (older - oldest) * r2,
            ]);
            noted.rate.read[0] = error as f32;
        }
        if noted.charge.makes(TURNS) {
            let rate = charge.companion.abs().max(last.abs());
            let ring = Value::from(noted.rate.now().abs());
            if ring > allowed(rate) {
                self.suspected.push(index);
            }
        }
        limit
    }

    /// The step the outer charges of the nests ask for, once the walk has seen
    /// every charge.
    pub(super) fn nested_limit(&self) -> Value {
        let rests = |outer: usize| {
            self.nests.iter().any(|nest| {
                nest.outer == outer && nest.inner.iter().all(|inner| self.resting.contains(inner))
            })
        };
        self.waiting
            .iter()
            .filter(|&&(outer, _)| !rests(outer))
            .fold(Value::INFINITY, |step, &(_, limit)| step.min(limit))
    }

    /// The first carried error of the step being tried, which ends at `time`.
    /// The step is then to be taken again, once [`Self::switch`] has its
    /// `ddt`s off the trapezoid.
    pub(super) fn find(&self, circuit: &CircuitData, time: Value) -> Option<Found> {
        let step = self.trial.as_ref()?.step;
        self.suspected.iter().find_map(|&index| {
            let shortest = self.charges[index].shortest.min(step);
            // The trapezoid came back on shorter steps than the kept one.
            if !self.switched && shorter(shortest, self.kept, time) {
                return None;
            }
            let (slots, nests) = self.nests_of(circuit, index)?;
            Some(Found {
                index,
                shortest,
                nests,
                slots,
            })
        })
    }

    /// Take the nested `ddt`s of `found` off the trapezoid. The instances hold
    /// that with the state of their last accepted step, so a rejected try has
    /// to be undone before. Returns the names of the instances it touches.
    pub(super) fn switch(&mut self, found: Found, circuit: &mut CircuitData) -> Vec<String> {
        let Found {
            index,
            shortest,
            nests,
            slots,
        } = found;
        self.kept = if self.kept > 0.0 {
            self.kept.min(shortest)
        } else {
            shortest
        };
        log::debug!(
            "carried error: charge {index} on {shortest:.3e} s: {slots:?} to Gear, kept {:.3e}",
            self.kept
        );
        let mut names: Vec<String> = Vec::new();
        for (at, slots) in slots {
            let Some(device) = circuit.veriloga_analog_device_mut(at) else {
                continue;
            };
            if device.put_ddt_on_gear(&slots) && !names.iter().any(|name| *name == device.name) {
                names.push(device.name.to_string());
            }
        }
        for nest in &nests {
            let outer = &mut self.charges[nest.outer];
            *outer = Noted {
                passed_over: PASSED_OVER,
                ..outer.without_turns()
            };
        }
        // Where a nest starts from no charge of its module, its outer one is
        // judged by itself.
        self.nests
            .retain(|old| nests.iter().all(|new| new.outer != old.outer));
        self.nests
            .extend(nests.into_iter().filter(|nest| !nest.inner.is_empty()));
        self.switched = true;
        names
    }

    /// The nests the charge `index` belongs to, and the slots of their `ddt`s,
    /// or `None` where no rate in the charge alternates.
    ///
    /// The module's own expressions name the rates its charge holds, and every
    /// other charge that holds one of them, or the rate of this one, is of the
    /// same nest. Where they name none, the rate comes through a node, from
    /// this instance or another, and only its alternation tells which `ddt`
    /// forms it.
    fn nests_of(&self, circuit: &CircuitData, index: usize) -> Option<(InstanceSlots, Vec<Nest>)> {
        let mut slots = InstanceSlots::new();
        let mut through_nodes = Nest {
            outer: index,
            inner: Vec::new(),
        };
        let mut first = 0;
        for (at, device) in circuit.veriloga_analog_devices().enumerate() {
            let count = device.dynamic_charge_count();
            if (first..first + count).contains(&index) {
                let own = device.charge_ddt_slots(index - first);
                let held = rates_held(device, &own);
                if !held.is_empty() {
                    let shown = (0..count).any(|charge| {
                        shares(&device.charge_ddt_slots(charge), &held)
                            && self.rate_alternates(first + charge)
                    });
                    return shown.then(|| {
                        let (slots, nests) = nests_within(device, first, index - first);
                        (vec![(at, slots)], nests)
                    });
                }
                slots.push((at, own));
            }
            for charge in (0..count)
                .filter(|&charge| first + charge != index && self.rate_alternates(first + charge))
            {
                slots.push((at, device.charge_ddt_slots(charge)));
                through_nodes.inner.push(first + charge);
            }
            first += count;
        }
        (!through_nodes.inner.is_empty()).then(|| (slots, vec![through_nodes]))
    }

    /// Whether the rate of the charge `index` carries an alternation of its
    /// own, not one its charge has too. One turn less than of the charge that
    /// holds the rate names it: the two are read off the same points, and
    /// either may have come within its factor of two a step later.
    fn rate_alternates(&self, index: usize) -> bool {
        self.charges
            .get(index)
            .is_some_and(|noted| noted.rate.makes(TURNS - 1) && !noted.charge.makes(TURNS - 1))
    }

    /// Give the switched `ddt`s Gear's rule for a step of `dt` that the
    /// trapezoidal method takes at order two, or `None` for the circuit's own.
    pub(super) fn install_rule(
        &self,
        circuit: &mut CircuitData,
        rule: Option<crate::numerics::integration::CompanionCoefficients>,
        dt: Value,
    ) -> Result<(), SimulationError> {
        if !self.switched {
            return Ok(());
        }
        let rule = rule
            .map(|coefficients| {
                crate::circuit::XspiceCompanionPolicy {
                    coefficients: &coefficients,
                    xyce_one_step_order2: false,
                }
                .veriloga_rules(dt)
                .map(|rules| rules.coefficients().0)
            })
            .transpose()
            .map_err(SimulationError::Circuit)?;
        for index in switched_devices(circuit) {
            if let Some(device) = circuit.veriloga_analog_device_mut(index) {
                device.set_gear_rule(rule);
            }
        }
        Ok(())
    }

    /// The step of the length `dt` to `time` was accepted.
    pub(super) fn accept(&mut self, circuit: &mut CircuitData, time: Value, dt: Value) {
        if self.charges.is_empty() {
            return;
        }
        // A step no walk looked at, or one by another rule, ends every run.
        let plain = self.trial.take().is_some_and(|trial| trial.plain);
        self.suspected.clear();
        let spanned = (self.steps.into_iter())
            .filter(|&step| step > 0.0)
            .fold(dt, Value::min);
        for noted in &mut self.charges {
            noted.passed_over = noted.passed_over.saturating_sub(1);
            if plain {
                noted.charge.accept();
                noted.rate.accept();
                noted.shortest = match noted.charge.turns {
                    0 => 0.0,
                    1 => spanned,
                    _ => noted.shortest.min(dt),
                };
            } else {
                *noted = noted.without_turns();
            }
        }
        self.steps.rotate_right(1);
        self.steps[0] = dt;
        self.plain_steps = if plain {
            self.plain_steps.saturating_add(1)
        } else {
            0
        };
        if self.switched && shorter(dt, 0.5 * self.kept, time) {
            self.switched = false;
            self.nests.clear();
            log::debug!("carried errors released at t = {time:.6e} s on {dt:.3e} s");
            release(circuit);
        }
    }

    /// Go on from a checkpoint, whose instances `circuit` already holds.
    pub(super) fn resume(
        &mut self,
        saved: &SavedErrors,
        circuit: &CircuitData,
    ) -> Result<(), String> {
        let saved = Self::from_saved(&saved.0)?;
        let charges = self.charges.len();
        let named = (saved.nests.iter())
            .flat_map(|nest| nest.inner.iter().chain([&nest.outer]))
            .map(|&charge| charge + 1);
        let noted = named.chain([saved.charges.len()]).max().unwrap_or(0);
        if noted > charges {
            return Err(format!(
                "the checkpoint notes {noted} charges of runtime Verilog-A instances, and the \
                 circuit has {charges}"
            ));
        }
        *self = saved;
        self.charges.resize(charges, Noted::default());
        self.switched = !switched_devices(circuit).is_empty();
        Ok(())
    }
}

/// Put every `ddt` of the circuit back on the trapezoid.
#[cfg(feature = "veriloga")]
pub(super) fn release(circuit: &mut CircuitData) {
    for index in switched_devices(circuit) {
        if let Some(device) = circuit.veriloga_analog_device_mut(index) {
            device.release_ddt_from_gear();
        }
    }
}

/// Whether `step`, one of a run that has come to `time`, is shorter than
/// `other` by more than rounding. The times at the two ends of a step are each
/// off by half of their last bit at the most, and so are those of `other`.
#[cfg(feature = "veriloga")]
fn shorter(step: Value, other: Value, time: Value) -> bool {
    step + 2.0 * Value::EPSILON * time < other
}

/// The `ddt` slots whose rates the operands of the slots `slots` hold.
#[cfg(feature = "veriloga")]
fn rates_held(device: &rspice_veriloga::device::VerilogADevice, slots: &[usize]) -> Vec<usize> {
    (device.nested_derivatives().iter())
        .filter(|nested| slots.contains(&(nested.slot as usize)))
        .flat_map(|nested| nested.rates.iter().map(|&rate| rate as usize))
        .collect()
}

/// Whether the two lists of slots have one in common.
#[cfg(feature = "veriloga")]
fn shares(some: &[usize], others: &[usize]) -> bool {
    some.iter().any(|slot| others.contains(slot))
}

/// The nests that `device` itself makes with its charge `charge`, and the slots
/// of all their `ddt`s. The charges of the instance begin at `first`.
#[cfg(feature = "veriloga")]
fn nests_within(
    device: &rspice_veriloga::device::VerilogADevice,
    first: usize,
    charge: usize,
) -> (Vec<usize>, Vec<Nest>) {
    let charges: Vec<(Vec<usize>, Vec<usize>)> = (0..device.dynamic_charge_count())
        .map(|charge| {
            let slots = device.charge_ddt_slots(charge);
            let rates = rates_held(device, &slots);
            (slots, rates)
        })
        .collect();
    let (slots, rates) = &charges[charge];
    let shown = [slots.as_slice(), rates].concat();
    let mut all = Vec::new();
    let mut nests = Vec::new();
    for (outer, (slots, rates)) in charges.iter().enumerate() {
        if shares(rates, &shown) {
            all.extend(slots.iter().chain(rates));
            let inner = (charges.iter().enumerate())
                .filter(|(_, (slots, held))| held.is_empty() && shares(slots, rates))
                .map(|(inner, _)| first + inner)
                .collect();
            nests.push(Nest {
                outer: first + outer,
                inner,
            });
        }
    }
    (all, nests)
}

/// The instances that have a `ddt` off the trapezoid.
#[cfg(feature = "veriloga")]
fn switched_devices(circuit: &CircuitData) -> Vec<usize> {
    circuit
        .veriloga_analog_devices()
        .enumerate()
        .filter(|(_, device)| device.has_ddt_on_gear())
        .map(|(index, _)| index)
        .collect()
}

/// The values a charge takes in a checkpoint.
const SAVED_PER_CHARGE: usize = 10;

/// What a checkpoint holds of [`CarriedErrors`], as a list of numbers. The
/// step being tried is no part of it, and neither is whether a `ddt` is off
/// the trapezoid, which its instance holds.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SavedErrors(Vec<Value>);

impl SavedErrors {
    /// The numbers of [`Self::values`], once they are read back.
    pub(super) fn from_values(values: Vec<Value>) -> Result<Self, String> {
        CarriedErrors::from_saved(&values)?;
        Ok(Self(values))
    }

    pub(super) fn values(&self) -> &[Value] {
        &self.0
    }
}

impl CarriedErrors {
    /// What a checkpoint holds.
    pub(super) fn save(&self) -> SavedErrors {
        let [last_step, older_steps @ ..] = self.steps;
        let mut saved = vec![last_step, Value::from(self.plain_steps), self.kept];
        saved.extend(older_steps);
        saved.push(self.nests.len() as Value);
        for nest in &self.nests {
            saved.extend([nest.outer as Value, nest.inner.len() as Value]);
            saved.extend(nest.inner.iter().map(|&inner| inner as Value));
        }
        for noted in &self.charges {
            for Alternation {
                read: [_, last, older],
                accepted,
                turns,
            } in [noted.charge, noted.rate]
            {
                saved.extend([last, older, accepted, turns.into()].map(Value::from));
            }
            saved.extend([noted.shortest, Value::from(noted.passed_over)]);
        }
        SavedErrors(saved)
    }

    /// Read [`Self::save`] back.
    // Without the runtime there is nothing in it but what a checkpoint holds.
    #[cfg_attr(not(feature = "veriloga"), allow(clippy::needless_update))]
    fn from_saved(saved: &[Value]) -> Result<Self, String> {
        let count = |value: Value| {
            (value >= 0.0 && value <= Value::from(u8::MAX) && value.fract() == 0.0)
                .then_some(value as u8)
                .ok_or_else(|| format!("invalid count {value} among the noted charge errors"))
        };
        let length = |value: Value| {
            (value.is_finite() && value >= 0.0)
                .then_some(value)
                .ok_or_else(|| format!("invalid step {value} among the noted charge errors"))
        };
        // No list is longer than what is saved.
        let index = |value: Value| {
            (value >= 0.0 && value < Value::from(u32::MAX) && value.fract() == 0.0)
                .then_some(value as usize)
                .ok_or_else(|| format!("invalid charge {value} among the noted charge errors"))
        };
        let short = || "the noted charge errors are cut short".to_string();
        let [last_step, plain_steps, kept, saved @ ..] = saved else {
            return Err(short());
        };
        let Some((older_steps, [nests, charges @ ..])) = saved.split_first_chunk() else {
            return Err(short());
        };
        let older_steps: &[Value; SPANNED - 1] = older_steps;
        let mut steps = [*last_step; SPANNED];
        steps[1..].copy_from_slice(older_steps);
        for step in steps {
            length(step)?;
        }
        let mut charges = charges;
        let mut read = Vec::new();
        for _ in 0..index(*nests)? {
            let [outer, count, rest @ ..] = charges else {
                return Err(short());
            };
            let (inner, rest) = rest.split_at_checked(index(*count)?).ok_or_else(short)?;
            read.push(Nest {
                outer: index(*outer)?,
                inner: inner
                    .iter()
                    .map(|&inner| index(inner))
                    .collect::<Result<_, _>>()?,
            });
            charges = rest;
        }
        if charges.len() % SAVED_PER_CHARGE != 0 {
            return Err(short());
        }
        let charges = charges
            .chunks_exact(SAVED_PER_CHARGE)
            .map(|saved| {
                let alternation = |saved: &[Value]| {
                    Ok::<_, String>(Alternation {
                        read: [0.0, saved[0] as f32, saved[1] as f32],
                        accepted: saved[2] as f32,
                        turns: count(saved[3])?,
                    })
                };
                Ok(Noted {
                    charge: alternation(&saved[..4])?,
                    rate: alternation(&saved[4..8])?,
                    shortest: length(saved[8])?,
                    passed_over: count(saved[9])?,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            charges,
            steps,
            plain_steps: count(*plain_steps)?,
            kept: length(*kept)?,
            nests: read,
            ..Self::default()
        })
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod tests {
    use super::*;

    /// An event may cut a try short after its walk found a carried error. The
    /// next walk speaks for the next try alone.
    #[test]
    fn what_a_try_showed_ends_with_it() {
        const STEP: Value = 1.0e-9;
        const ERROR: Value = 1.0e-15;
        const RING: f32 = 1.0e-5;
        let alternating = |size: f32| Alternation {
            read: [0.0, -size, size],
            accepted: -size,
            turns: TURNS - 1,
        };
        let mut carried = CarriedErrors {
            charges: vec![Noted {
                charge: alternating(ERROR as f32),
                rate: alternating(RING),
                shortest: STEP,
                ..Noted::default()
            }],
            ..CarriedErrors::default()
        };
        // The charge at the last four points, the latest first, on `step`.
        let mut walk = |step: Value, [current, previous, older, third_back]: [Value; 4]| {
            let method = IntegrationMethod::Trapezoidal;
            carried.begin(&TruncationStep::by_method(method, 2, step, STEP), [STEP; 2]);
            let charge = rspice_veriloga::device::RuntimeDynamicCharge {
                current,
                previous,
                older,
                third_back,
                companion_previous: 0.0,
                index: 0,
                companion: 0.0,
                on_gear: false,
            };
            carried.note(0, &charge, step, |_| 0.1 * Value::from(RING), || 0.0);
            carried.suspected.clone()
        };
        let alternating_by = |error: Value| [error, -error, error, -error];
        assert_eq!(walk(STEP, alternating_by(ERROR)), [0]);
        // Six points leave nothing of this one, after the last two.
        assert!(walk(0.5 * STEP, alternating_by(-3.0 * ERROR)).is_empty());
    }
}
