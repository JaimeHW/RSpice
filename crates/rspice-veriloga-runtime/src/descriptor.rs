//! The catalog descriptors of a generated model, and the parameter and
//! stage tables its constructors check and install.

use super::Value;

/// Local absolute limits on a physical node. Absence leaves the host's
/// policy in force. A declared zero requests a purely relative test.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NatureTolerances {
    pub potential: Option<f64>,
    pub flow: Option<f64>,
}

impl NatureTolerances {
    /// Validate untrusted executable metadata before indexing node bindings.
    pub fn valid_layout(
        entries: &[(usize, Self)],
        terminals: usize,
        internals: usize,
        state_nodes: &[usize],
    ) -> bool {
        entries.windows(2).all(|pair| pair[0].0 < pair[1].0)
            && entries.iter().all(|&(node, limits)| {
                let physical = node < terminals
                    || (node - terminals < internals
                        && state_nodes.binary_search(&(node - terminals)).is_err());
                physical && !limits.is_empty() && limits.is_valid()
            })
    }

    pub fn is_empty(self) -> bool {
        self.potential.is_none() && self.flow.is_none()
    }

    pub fn is_valid(self) -> bool {
        [self.potential, self.flow]
            .into_iter()
            .flatten()
            .all(|value| value.is_finite() && value >= 0.0)
    }

    /// Potential and flow can have different governing declarations.
    pub fn tighten(&mut self, other: Self) {
        let merge = |slot: &mut Option<f64>, bound: Option<f64>| {
            if let Some(bound) = bound {
                *slot = Some(slot.map_or(bound, |existing| existing.min(bound)));
            }
        };
        merge(&mut self.potential, other.potential);
        merge(&mut self.flow, other.flow);
    }
}

/// Version of the immutable catalog contract emitted beside generated models.
///
/// This is intentionally independent of checkpoint and stamp-workspace
/// versions: consumers use it to decide whether a persisted schematic binding
/// can be reconstructed from the compiled model catalog.
///
/// Version 6 carries each parameter's units and description from its source.
/// Version 7 carries the module's operating-point outputs.
/// Version 8 carries union and exclusion intervals as declaration clauses.
/// Version 9 carries local physical potential and flow tolerances.
pub const GENERATED_VERILOGA_DESCRIPTOR_ABI_VERSION: u32 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedVerilogAParameterScope {
    Model,
    Instance,
    /// Model-card storage supplies the default and an instance assignment may
    /// override it for one concrete device.
    Dual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedVerilogATerminalDirection {
    Input,
    Output,
    InOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedVerilogATerminalDescriptor {
    pub name: &'static str,
    pub direction: GeneratedVerilogATerminalDirection,
    pub discipline: &'static str,
    /// Canonical operating-point parameter for current entering this terminal.
    pub current_parameter: &'static str,
}

/// A static numeric range endpoint from a Verilog-A parameter declaration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedVerilogAParameterBound {
    pub value: Value,
    pub exclusive: bool,
}

impl GeneratedVerilogAParameterBound {
    #[inline]
    pub const fn inclusive(value: Value) -> Self {
        Self {
            value,
            exclusive: false,
        }
    }

    #[inline]
    pub const fn exclusive(value: Value) -> Self {
        Self {
            value,
            exclusive: true,
        }
    }
}

/// Partial or final membership in the union of `from` intervals minus the
/// union of `exclude` intervals. A missing endpoint is unresolved, while
/// an explicitly unbounded side is represented by signed infinity.
#[derive(Default)]
pub struct ParameterIntervals {
    has_from: bool,
    included: bool,
    excluded: bool,
    empty: Option<(Value, Value)>,
}

pub enum IntervalMatch {
    Allowed,
    Excluded,
    Outside,
    Empty(Value, Value),
}

impl ParameterIntervals {
    pub fn add(
        &mut self,
        value: Value,
        lower: Option<Value>,
        upper: Option<Value>,
        lower_exclusive: bool,
        upper_exclusive: bool,
        excluded: bool,
    ) {
        if let (Some(lo), Some(hi)) = (lower, upper)
            && lo >= hi
        {
            self.empty = Some((lo, hi));
        }
        let inside = lower.is_none_or(|lo| value > lo || (!lower_exclusive && value == lo))
            && upper.is_none_or(|hi| value < hi || (!upper_exclusive && value == hi));
        if excluded {
            self.excluded |= lower.is_some() && upper.is_some() && inside;
        } else {
            self.has_from = true;
            self.included |= inside;
        }
    }

    pub fn outcome(self) -> IntervalMatch {
        if let Some((lo, hi)) = self.empty {
            IntervalMatch::Empty(lo, hi)
        } else if self.excluded {
            IntervalMatch::Excluded
        } else if self.has_from && !self.included {
            IntervalMatch::Outside
        } else {
            IntervalMatch::Allowed
        }
    }

    pub fn validate(self, name: &str, value: Value, clauses: &str) -> Result<(), String> {
        match self.outcome() {
            IntervalMatch::Allowed => Ok(()),
            IntervalMatch::Excluded => Err(format!(
                "parameter '{name}' value {value} is explicitly excluded by {clauses}"
            )),
            IntervalMatch::Outside => Err(format!(
                "parameter '{name}' value {value} is outside {clauses}"
            )),
            IntervalMatch::Empty(lo, hi) => Err(format!(
                "parameter '{name}' has an empty interval with endpoints {lo} and {hi}"
            )),
        }
    }
}

/// Immutable, engine-neutral parameter metadata emitted by the compiler.
///
/// `default` is `None` when the source default is an expression rather than a
/// source-level numeric literal. `has_dynamic_constraints` tells editors that
/// the generated model remains the final authority because at least one range
/// condition depends on another parameter or a compiled expression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedVerilogAParameterDescriptor {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub scope: GeneratedVerilogAParameterScope,
    pub is_integer: bool,
    pub is_array: bool,
    pub default: Option<Value>,
    pub minimum: Option<GeneratedVerilogAParameterBound>,
    pub maximum: Option<GeneratedVerilogAParameterBound>,
    pub excluded_values: &'static [Value],
    /// Full `from` and `exclude` intervals when a single pair of bounds
    /// cannot describe the set. Scalar exclusions remain in excluded_values.
    pub interval_clauses: &'static str,
    pub has_dynamic_constraints: bool,
    /// The declaration's `units` attribute, empty when it has none.
    pub units: &'static str,
    /// The declaration's `desc` attribute, empty when it has none.
    pub description: &'static str,
}

impl GeneratedVerilogAParameterDescriptor {
    const fn with_scope(
        name: &'static str,
        default: Option<Value>,
        scope: GeneratedVerilogAParameterScope,
    ) -> Self {
        Self {
            name,
            aliases: &[],
            scope,
            is_integer: false,
            is_array: false,
            default,
            minimum: None,
            maximum: None,
            excluded_values: &[],
            interval_clauses: "",
            has_dynamic_constraints: false,
            units: "",
            description: "",
        }
    }

    #[inline]
    pub const fn model(name: &'static str, default: Option<Value>) -> Self {
        Self::with_scope(name, default, GeneratedVerilogAParameterScope::Model)
    }

    #[inline]
    pub const fn instance(name: &'static str, default: Option<Value>) -> Self {
        Self::with_scope(name, default, GeneratedVerilogAParameterScope::Instance)
    }

    #[inline]
    pub const fn dual(name: &'static str, default: Option<Value>) -> Self {
        Self::with_scope(name, default, GeneratedVerilogAParameterScope::Dual)
    }

    #[inline]
    pub const fn integer(mut self) -> Self {
        self.is_integer = true;
        self
    }

    /// Mark an unpacked parameter array, which has no scalar default.
    #[inline]
    pub const fn array(mut self) -> Self {
        self.is_array = true;
        self.default = None;
        self
    }

    #[inline]
    pub const fn aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    #[inline]
    pub const fn minimum(mut self, minimum: GeneratedVerilogAParameterBound) -> Self {
        self.minimum = Some(minimum);
        self
    }

    #[inline]
    pub const fn maximum(mut self, maximum: GeneratedVerilogAParameterBound) -> Self {
        self.maximum = Some(maximum);
        self
    }

    #[inline]
    pub const fn excluded_values(mut self, excluded_values: &'static [Value]) -> Self {
        self.excluded_values = excluded_values;
        self
    }

    #[inline]
    pub const fn intervals(mut self, clauses: &'static str) -> Self {
        self.interval_clauses = clauses;
        self
    }

    #[inline]
    pub const fn dynamic_constraints(mut self) -> Self {
        self.has_dynamic_constraints = true;
        self
    }

    /// The units and description the source's attributes give.
    #[inline]
    pub const fn described(mut self, units: &'static str, description: &'static str) -> Self {
        self.units = units;
        self.description = description;
        self
    }
}

/// How an instance's multiplicity scales an operating-point output, as the
/// variable's `multiplicity` attribute says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedVerilogAOutputScaling {
    /// The module's value, whatever the multiplicity.
    Unscaled,
    /// `m` times the module's value: a current, a charge, a conductance.
    Multiply,
    /// A `1/m` share of the module's value: a resistance.
    Divide,
}

/// A module-scope variable the source describes as an operating-point output
/// with `desc` and `units`.
///
/// An instance reports it beside its terminal currents, read from the module
/// at the solution, and a deck reads it by name: `@m1[gm]`, Xyce's `N(m1:gm)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedVerilogAOutputDescriptor {
    /// The variable's name as the source spells it.
    pub name: &'static str,
    /// The declaration's `units` attribute, empty when it has none.
    pub units: &'static str,
    /// The declaration's `desc` attribute, empty when it has none.
    pub description: &'static str,
    /// How the reported value is scaled by the instance's multiplicity.
    pub scaling: GeneratedVerilogAOutputScaling,
}

/// Stable identity and exact external contract for one compiled Verilog-A
/// catalog entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedVerilogAModelDescriptor {
    pub abi_version: u32,
    /// Case-preserving name accepted by the generated model registry.
    pub model_name: &'static str,
    /// Module name written in the Verilog-A source.
    pub module_name: &'static str,
    /// Digest of the preprocessed source closure used for generation.
    pub source_digest: &'static str,
    /// Full BLAKE3 identity of that exact preprocessed source closure.
    pub source_identity: &'static str,
    /// Digest covering the executable instance/checkpoint layout.
    pub checkpoint_identity: &'static str,
    /// Exact shape of accepted dynamic state persisted for this model.
    pub accepted_state_shape_identity: GeneratedVerilogAAcceptedStateShapeIdentity,
    /// External terminals in the exact positional order expected by netlists.
    pub terminals: &'static [GeneratedVerilogATerminalDescriptor],
    pub parameters: &'static [GeneratedVerilogAParameterDescriptor],
    pub total_node_count: usize,
    pub internal_node_names: &'static [&'static str],
    /// Sorted indices into `internal_node_names` occupied by mathematical states.
    /// Hosts must exclude these unknowns from electrical shunts and voltage clamps.
    pub internal_state_nodes: &'static [usize],
    /// Ordered by local node index, terminals before internal nodes.
    pub node_tolerances: &'static [(usize, NatureTolerances)],
    pub branch_count: usize,
    /// Every matrix location and right-hand-side row the model's stamps can
    /// write, whatever its parameters and bias.
    pub stamp_pattern: GeneratedVerilogAStampPattern,
    /// The module's operating-point outputs, in source declaration order.
    pub outputs: &'static [GeneratedVerilogAOutputDescriptor],
}

/// The matrix locations a generated model's stamp calls name, read from the
/// calls themselves.
///
/// Axes are device-local: nodes `0..total_node_count` in the model's own order,
/// then branch unknowns from `total_node_count`. A location is listed when
/// some stamp call can write it, which is a superset of what any one
/// evaluation writes; a location a call writes only with a zero value at a
/// given bias is still listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedVerilogAStampPattern {
    /// `(row, column)` locations the conduction stamp can write at DC: those
    /// of every equation that is not a sum of `ddt()` terms, and the structural
    /// incidence of every source branch.
    pub resistive: &'static [(usize, usize)],
    /// `(row, column)` locations the conduction stamp writes only through a
    /// time derivative: those of the equations whose contribution is a sum of
    /// `ddt()` terms. They are zero at DC and carry the integration companion
    /// in a transient step.
    pub dynamic: &'static [(usize, usize)],
    /// `(row, column)` locations the small-signal reactive stamp can write.
    pub reactive: &'static [(usize, usize)],
    /// Rows the conduction stamp can write on the right-hand side.
    pub rhs_rows: &'static [usize],
}

/// A switch branch whose arm the model and instance parameters choose and
/// whose current nothing but its own equation reads.
///
/// Nodes are device-local, as in [`GeneratedVerilogAStampPattern`]; `None` is
/// ground. The private current on node `state` is an unknown only while the
/// potential arm is on. In the flow arm the branch injects its current into
/// `pos` and `neg` itself, and `state`'s equation reads nothing else, so a
/// host that reads the arm before it builds the matrix may bind `state` to
/// ground. When `shorts` is set the potential arm writes zero, and a host may
/// instead bind `pos` and `neg` to one net and `state` to ground: the
/// current's injections then cancel. The arm can only change with a
/// parameter, and the host must refuse an evaluation whose arm moved off one
/// it fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedPrivateSwitch {
    pub state: usize,
    pub pos: Option<usize>,
    pub neg: Option<usize>,
    pub shorts: bool,
}

impl GeneratedVerilogAStampPattern {
    /// No location at all, for a model whose stamps write nothing.
    pub const EMPTY: Self = Self {
        resistive: &[],
        dynamic: &[],
        reactive: &[],
        rhs_rows: &[],
    };
}

/// Typed BLAKE3 identity of a generated model's accepted-state layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct GeneratedVerilogAAcceptedStateShapeIdentity([u8; 32]);

impl GeneratedVerilogAAcceptedStateShapeIdentity {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn from_hex(value: &str) -> Result<Self, String> {
        if value.len() != 64 {
            return Err(
                "accepted-state shape identity must contain 64 lowercase hex digits".into(),
            );
        }
        let mut bytes = [0u8; 32];
        for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
            let nybble = |byte| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                _ => None,
            };
            let high = nybble(pair[0]).ok_or_else(|| {
                "accepted-state shape identity must contain 64 lowercase hex digits".to_string()
            })?;
            let low = nybble(pair[1]).ok_or_else(|| {
                "accepted-state shape identity must contain 64 lowercase hex digits".to_string()
            })?;
            bytes[index] = high << 4 | low;
        }
        Ok(Self(bytes))
    }
}

impl std::fmt::Display for GeneratedVerilogAAcceptedStateShapeIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Provenance of a parameter assignment applied to a generated Verilog-A model.
///
/// CMC Verilog-A distinguishes model-card parameters from per-instance
/// parameters. Keeping that provenance through the engine boundary is also
/// required for `$param_given`: a value written through the wrong storage
/// class must be rejected rather than silently changing the corresponding
/// given flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedParameterOrigin {
    /// A model-authoring or standalone caller intentionally targets whatever
    /// storage class the Verilog-A declaration assigns to the parameter.
    DeclaredScope,
    /// The assignment came from a SPICE `.model` card.
    ModelCard,
    /// The assignment came from a concrete device instance.
    Instance,
}

/// One numeric parameter assignment supplied to a generated model instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedParameterAssignment<'a> {
    pub name: &'a str,
    pub value: Value,
    pub origin: GeneratedParameterOrigin,
}

impl<'a> GeneratedParameterAssignment<'a> {
    #[inline]
    pub const fn new(name: &'a str, value: Value, origin: GeneratedParameterOrigin) -> Self {
        Self {
            name,
            value,
            origin,
        }
    }

    #[inline]
    pub const fn for_declared_scope(name: &'a str, value: Value) -> Self {
        Self::new(name, value, GeneratedParameterOrigin::DeclaredScope)
    }
}

/// Verilog-AMS 2.4 §3.4.7 forbids mixing names for a parameter in one
/// override, even when the values agree. A model default and an instance
/// override occupy different storage. Keep this table local to one batch
/// and only visit slots with aliases so ordinary assignments need no heap.
#[doc(hidden)]
#[derive(Default)]
pub struct ParameterOverrideNames<'a>(std::collections::BTreeMap<(usize, bool), &'a str>);

impl<'a> ParameterOverrideNames<'a> {
    pub fn record(
        &mut self,
        index: usize,
        model_storage: bool,
        declared: &str,
        written: &'a str,
    ) -> Result<(), String> {
        let previous = *self.0.entry((index, model_storage)).or_insert(written);
        // SPICE cards can repeat the same spelling with different casing.
        if !previous.eq_ignore_ascii_case(written) {
            return Err(format!(
                "parameter '{declared}' is set twice, as '{previous}' and as '{written}'"
            ));
        }
        Ok(())
    }
}

/// Installs one generated invalidation stage into its canonical destination
/// slots. The generator proves the mapping shape, while these checks keep a
/// stale or corrupt generated table from becoming unchecked memory access.
///
/// Kept out of line because installation is cold-path work and duplicating the
/// loop into every model would recreate the compile-time cost this table form
/// removes.
#[doc(hidden)]
#[inline(never)]
pub fn install_generated_stage_values(destination: &mut [f64], values: &[f64], slots: &[u32]) {
    assert_eq!(
        values.len(),
        slots.len(),
        "generated stage value/slot count mismatch"
    );
    for (&value, &slot) in values.iter().zip(slots) {
        let slot = usize::try_from(slot).expect("generated stage slot does not fit usize");
        let destination = destination
            .get_mut(slot)
            .expect("generated stage slot is outside canonical storage");
        *destination = value;
    }
}

/// Look up a lower-case generated parameter name in parallel sorted tables.
#[doc(hidden)]
pub fn find_generated_parameter_index(
    sorted_names: &[&str],
    parameter_indices: &[u16],
    name: &str,
) -> Option<usize> {
    assert_eq!(
        sorted_names.len(),
        parameter_indices.len(),
        "generated parameter lookup table length mismatch"
    );
    let mut left = 0usize;
    let mut right = sorted_names.len();
    while left < right {
        let middle = left + (right - left) / 2;
        if sorted_names[middle] < name {
            left = middle + 1;
        } else {
            right = middle;
        }
    }
    (sorted_names.get(left).copied() == Some(name)).then(|| usize::from(parameter_indices[left]))
}

/// One literal or referenced bound in generated parameter metadata.
#[doc(hidden)]
#[derive(Copy, Clone)]
pub struct GeneratedParameterBound {
    pub value: f64,
    pub label: &'static str,
}

/// Encoded generated parameter-bound index used for the absence sentinel.
///
/// Positive values are one-based indices into a generated bound pool. Keeping
/// the sentinel explicit avoids relying on an enum's undocumented layout.
#[doc(hidden)]
pub const GENERATED_PARAMETER_BOUND_NONE: u16 = 0;

#[doc(hidden)]
pub const GENERATED_PARAMETER_MIN_EXCLUSIVE_FLAG: u8 = 1;
#[doc(hidden)]
pub const GENERATED_PARAMETER_MAX_EXCLUSIVE_FLAG: u8 = 2;

#[doc(hidden)]
pub fn validate_generated_finite_parameter(name: &str, value: f64) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!(
            "parameter '{}' must be finite, got {}",
            name, value
        ));
    }
    Ok(())
}

#[doc(hidden)]
pub fn validate_generated_parameter_bounds(
    name: &str,
    value: f64,
    flags: u8,
    min: Option<GeneratedParameterBound>,
    max: Option<GeneratedParameterBound>,
    excluded: &[GeneratedParameterBound],
) -> Result<(), String> {
    if let Some(min) = min {
        if flags & GENERATED_PARAMETER_MIN_EXCLUSIVE_FLAG != 0 {
            if value <= min.value {
                return Err(format!(
                    "parameter '{}' must be > {}, got {}",
                    name, min.label, value
                ));
            }
        } else if value < min.value {
            return Err(format!(
                "parameter '{}' must be >= {}, got {}",
                name, min.label, value
            ));
        }
    }
    if let Some(max) = max {
        if flags & GENERATED_PARAMETER_MAX_EXCLUSIVE_FLAG != 0 {
            if value >= max.value {
                return Err(format!(
                    "parameter '{}' must be < {}, got {}",
                    name, max.label, value
                ));
            }
        } else if value > max.value {
            return Err(format!(
                "parameter '{}' must be <= {}, got {}",
                name, max.label, value
            ));
        }
    }
    for excluded in excluded {
        if value == excluded.value {
            return Err(format!(
                "parameter '{}' must not equal {}, got {}",
                name, excluded.label, value
            ));
        }
    }
    Ok(())
}

/// Resolve a compact, one-based generated parameter-bound index.
#[doc(hidden)]
#[inline]
pub fn resolve_generated_parameter_bound(
    pool: &[GeneratedParameterBound],
    encoded: u16,
) -> Option<GeneratedParameterBound> {
    if encoded == GENERATED_PARAMETER_BOUND_NONE {
        return None;
    }
    let index = usize::from(encoded - 1);
    Some(
        *pool
            .get(index)
            .expect("generated parameter-bound index is outside its pool"),
    )
}

/// Validate bounds stored as compact indices into a generated per-device pool.
#[doc(hidden)]
pub fn validate_generated_parameter_bound_indices(
    name: &str,
    value: f64,
    flags: u8,
    pool: &[GeneratedParameterBound],
    min: u16,
    max: u16,
    excluded: &[u16],
) -> Result<(), String> {
    validate_generated_parameter_bounds(
        name,
        value,
        flags,
        resolve_generated_parameter_bound(pool, min),
        resolve_generated_parameter_bound(pool, max),
        &[],
    )?;
    for &encoded in excluded {
        let excluded = resolve_generated_parameter_bound(pool, encoded)
            .expect("generated parameter exclusion uses the absence sentinel");
        if value == excluded.value {
            return Err(format!(
                "parameter '{}' must not equal {}, got {}",
                name, excluded.label, value
            ));
        }
    }
    Ok(())
}

/// Allocate a large zeroed generated state array directly on the heap.
#[doc(hidden)]
pub fn boxed_zero_f64_array<const N: usize>() -> Box<[f64; N]> {
    let mut boxed = Box::<[f64; N]>::new_uninit();
    // SAFETY: every bit pattern is written before the box is assumed
    // initialized, and all-zero bytes are valid `0.0` values.
    unsafe {
        std::ptr::write_bytes(boxed.as_mut_ptr(), 0, 1);
        boxed.assume_init()
    }
}

/// Allocate a large false-filled generated state array directly on the heap.
#[doc(hidden)]
pub fn boxed_zero_bool_array<const N: usize>() -> Box<[bool; N]> {
    let mut boxed = Box::<[bool; N]>::new_uninit();
    // SAFETY: every bit pattern is written before the box is assumed
    // initialized, and all-zero bytes are valid `false` values.
    unsafe {
        std::ptr::write_bytes(boxed.as_mut_ptr(), 0, 1);
        boxed.assume_init()
    }
}
