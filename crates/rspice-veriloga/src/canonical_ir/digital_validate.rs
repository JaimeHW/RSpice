//! Integrity checks at the digital artifact boundary; never run per event.

use std::collections::{BTreeMap, HashSet};

use super::digital::*;
use super::{
    CANONICAL_IR_SCHEMA_VERSION, CfgTerminator, CfgValueKind, CfgValueType, CompilerPhase,
    DigitalWait, IrDiagnostic, IrValidationResult,
};

fn error(message: impl Into<String>) -> Vec<IrDiagnostic> {
    vec![IrDiagnostic::global_error(CompilerPhase::Artifact, message)]
}

/// Validate source bounds independently from normalized linked storage.
fn valid_frame_slots(
    slots: &[CfgValueType],
    slot: u32,
    index: Option<super::cfg::DigitalSlotIndex>,
    ty: CfgValueType,
) -> bool {
    valid_frame_range(slots, slot, index.map_or(1, |at| at.len), ty)
}

fn valid_frame_range(slots: &[CfgValueType], slot: u32, len: u32, ty: CfgValueType) -> bool {
    let Some(end) = slot.checked_add(len) else {
        return false;
    };
    len != 0
        && slots
            .get(slot as usize..end as usize)
            .is_some_and(|declarations| declarations.iter().all(|t| *t == ty))
}

/// An ordinary select describes the entire input. A packed member may
/// describe a smaller range, but every bit must be backed by the object.
fn fits_storage(
    function: &super::CfgFunction,
    bounds: (i64, i64),
    origin: super::digital::IndexedOrigin,
    width: u32,
) -> bool {
    use super::digital::IndexedOrigin;
    let Some(size) = bounds.0.abs_diff(bounds.1).checked_add(1) else {
        return false;
    };
    match origin {
        IndexedOrigin::Whole => size == u64::from(width),
        IndexedOrigin::Fixed(offset) => width
            .checked_sub(offset)
            .is_some_and(|room| size <= u64::from(room)),
        IndexedOrigin::Field {
            row,
            offset,
            width: bits,
            stride,
        } => {
            let extent = if stride == 0 { width } else { stride };
            extent != 0
                && width.is_multiple_of(extent)
                && offset.checked_add(bits).is_some_and(|end| end <= extent)
                && size <= u64::from(bits)
                && u64::from(bits).is_multiple_of(size)
                && function.value(row).value_type == (CfgValueType::FourState { width: 64 })
        }
        IndexedOrigin::Dynamic(id) => {
            size <= u64::from(width)
                && u64::from(width).is_multiple_of(size)
                && function.value(id).value_type == (CfgValueType::FourState { width: 64 })
        }
    }
}

fn packed_write_type(
    function: &super::CfgFunction,
    signal: &DigitalSignal,
    bounds: (i64, i64),
    select: DigitalArrayWriteSelect,
) -> Result<CfgValueType, Vec<IrDiagnostic>> {
    if !signal.procedurally_assignable {
        return Err(error(
            "digital packed write must target a declared variable",
        ));
    }
    if !signal.kind.is_real() {
        let authored = super::VectorBounds {
            msb: bounds.0,
            lsb: bounds.1,
        };
        let actual = signal.declared_range();
        let normalized = super::VectorBounds {
            msb: i64::from(signal.width) - 1,
            lsb: 0,
        };
        if !fits_storage(function, bounds, select.origin(), signal.width)
            || (select.origin() == super::digital::IndexedOrigin::Whole
                && actual != authored
                && actual != normalized)
        {
            return Err(error(
                "digital packed write has inconsistent authored bounds",
            ));
        }
    }
    packed_selection_type(
        function,
        signal.kind.is_real(),
        signal.width,
        bounds,
        select,
    )
}

/// Selection typing shared by stored writes and pure four-state updates.
fn packed_selection_type(
    function: &super::CfgFunction,
    real: bool,
    width: u32,
    bounds: (i64, i64),
    select: DigitalArrayWriteSelect,
) -> Result<CfgValueType, Vec<IrDiagnostic>> {
    Ok(match select {
        DigitalArrayWriteSelect::Whole => {
            if real {
                CfgValueType::Real
            } else {
                CfgValueType::FourState { width }
            }
        }
        DigitalArrayWriteSelect::Bit { index, .. } => {
            if real
                || !matches!(
                    function.value(index).value_type,
                    CfgValueType::Real | CfgValueType::Integer | CfgValueType::FourState { .. }
                )
            {
                return Err(error(
                    "digital bit write requires integral storage and a numeric selector",
                ));
            }
            CfgValueType::FourState { width: 1 }
        }
        DigitalArrayWriteSelect::Part { msb, lsb } => {
            let width = DigitalWriteSelect::Part { msb, lsb }.checked_width(super::VectorBounds {
                msb: bounds.0,
                lsb: bounds.1,
            });
            if real || width.is_none() {
                return Err(error(
                    "digital packed part write has an invalid element type, width or direction",
                ));
            }
            CfgValueType::FourState {
                width: width.unwrap(),
            }
        }
        DigitalArrayWriteSelect::Indexed { base, width, .. } => {
            if real
                || width == 0
                || width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                || !matches!(
                    function.value(base).value_type,
                    CfgValueType::Real | CfgValueType::Integer | CfgValueType::FourState { .. }
                )
            {
                return Err(error(
                    "digital indexed part write requires integral storage, a numeric base and a positive width",
                ));
            }
            CfgValueType::FourState { width }
        }
    })
}

/// Fixed procedural/driver selections are part of the artifact, not SSA data.
fn fixed_write_type(
    signal: &DigitalSignal,
    select: &DigitalWriteSelect,
) -> Result<CfgValueType, Vec<IrDiagnostic>> {
    if signal.kind.is_real() {
        return if *select == DigitalWriteSelect::Whole {
            Ok(CfgValueType::Real)
        } else {
            Err(error(
                "digital fixed write cannot select bits of real storage",
            ))
        };
    }
    let width = select
        .checked_width(signal.declared_range())
        .ok_or_else(|| error("digital fixed write has an invalid selection width or direction"))?;
    Ok(CfgValueType::FourState { width })
}

fn check_fixed_write(
    signal: &DigitalSignal,
    select: &DigitalWriteSelect,
    effect: CfgValueType,
    rhs: CfgValueType,
) -> IrValidationResult {
    let expected = fixed_write_type(signal, select)?;
    // Fixed writes resize four-state/32-bit integer data at execution. Real
    // conversion is explicit in the CFG and cannot be inferred from a target.
    let valid_rhs = if expected == CfgValueType::Real {
        rhs == CfgValueType::Real
    } else {
        matches!(rhs, CfgValueType::Integer)
            || matches!(rhs, CfgValueType::FourState { width }
                if width > 0 && width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH)
    };
    if effect != CfgValueType::Effect || !valid_rhs {
        return Err(error(
            "digital fixed write has an invalid effect or RHS type",
        ));
    }
    Ok(())
}

impl CanonicalDigitalPlan {
    pub(super) fn seal(mut self) -> Result<Self, Vec<IrDiagnostic>> {
        super::digital_sensitivity::populate(&mut self).map_err(error)?;
        self.validate_structure()?;
        self.content_identity = self.compute_identity()?;
        Ok(self)
    }

    /// Add real-net connections to an already validated plan, then validate the
    /// combined driver ownership and refresh its artifact identity.
    pub fn with_real_aliases(
        mut self,
        aliases: impl IntoIterator<Item = super::digital::DigitalRealAlias>,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        self.validate()?;
        self.real_aliases.extend(aliases);
        self.seal()
    }

    /// Record where each signal was declared and where each process, each
    /// system call and each timing check was written, from the byte offset
    /// of its span in the
    /// source the plan was compiled from, then reseal.
    ///
    /// The lowering sees only spans; the source map that turns an offset in
    /// the preprocessed text into an original file and line belongs to the
    /// compile that owns the text, which calls this once.
    pub fn locate_sources(
        mut self,
        locate: impl Fn(super::SourceSpanRef) -> Option<DigitalSourceLine>,
    ) -> Result<Self, Vec<IrDiagnostic>> {
        if self.signals.is_empty()
            && self.processes.is_empty()
            && self.system_calls.is_empty()
            && self.elaboration_messages.is_empty()
            && self.delays.checks.is_empty()
            && self.properties.is_empty()
        {
            return Ok(self);
        }
        for signal in &mut self.signals {
            signal.origin = locate(signal.span);
        }
        for process in &mut self.processes {
            process.origin = locate(process.span);
        }
        for message in &mut self.elaboration_messages {
            message.origin = locate(message.span);
        }
        for site in &mut self.system_calls {
            site.origin = locate(site.span);
        }
        for property in &mut self.properties {
            property.origin = locate(property.span);
        }
        for check in &mut self.delays.checks {
            check.origin = locate(check.span);
        }
        self.seal()
    }

    /// Validate decoded or edited plans before sharing them with a runtime.
    /// The runtime may then compare the stored identity at constant cost.
    pub fn validate(&self) -> IrValidationResult {
        self.validate_structure()?;
        super::digital_sensitivity::validate(self).map_err(error)?;
        self.validate_delays()?;
        if self.content_identity != self.compute_identity()? {
            return Err(error("digital plan content identity is stale"));
        }
        Ok(())
    }

    pub(super) fn compute_identity(&self) -> Result<[u8; 32], Vec<IrDiagnostic>> {
        if self.is_empty() {
            return Ok([0; 32]);
        }
        // JSON emits punctuation, keys and literals in separate writes. Batch
        // those writes for BLAKE3 without retaining a second copy of the plan.
        // A zero-capacity BufWriter passes through without a heap allocation.
        let capacity = if self.signals.len() <= 2 && self.processes.len() <= 1 {
            0
        } else {
            16 * 1024
        };
        self.hash_fields(capacity)
    }

    fn hash_fields(&self, capacity: usize) -> Result<[u8; 32], Vec<IrDiagnostic>> {
        let mut writer = std::io::BufWriter::with_capacity(
            capacity,
            blake3::Hasher::new_derive_key("RSpice canonical digital plan"),
        );
        serde_json::to_writer(
            &mut writer,
            &(
                CANONICAL_IR_SCHEMA_VERSION,
                &self.timing,
                &self.elaboration_parameters,
                &self.signals,
                &self.arrays,
                &self.bit_aliases,
                &self.real_aliases,
                &self.processes,
                &self.drivers,
                &self.analog_probes,
                &self.absdelta,
                &self.scopes,
                &self.system_calls,
                &self.observers,
                &self.routines,
                // A plan whose nets resolve through different functions is a
                // different plan: a checkpoint taken under one of them must
                // not be accepted against another, since the net's value is
                // whatever its function answers. Grouped with the three
                // below because a tuple is serialized up to sixteen wide.
                (
                    &self.overrides,
                    &self.analog_event_expressions,
                    &self.strength,
                    &self.delays,
                    &self.real_resolvers,
                    &self.properties,
                    &self.clocking,
                    &self.elaboration_messages,
                    &self.package_variables,
                ),
            ),
        )
        .map_err(|detail| error(format!("cannot hash digital plan: {detail}")))?;
        // Flush the final partial block before appending the real constants.
        let mut hasher = writer
            .into_inner()
            .map_err(|detail| error(format!("cannot hash digital plan: {detail}")))?;
        // JSON maps all non-finite floats to null. Preserve the exact real
        // constant bits as well, including NaN payloads and signed zero.
        for function in self
            .processes
            .iter()
            .map(|process| &process.function)
            .chain(self.observers.iter().map(|observer| &observer.function))
            .chain(
                self.analog_event_expressions
                    .iter()
                    .map(|expr| &expr.value.evaluator.function),
            )
            .chain(
                self.properties
                    .iter()
                    .flat_map(|p| &p.expressions)
                    .map(|value| &value.evaluator.function),
            )
            .chain(
                self.delays
                    .expressions
                    .iter()
                    .map(|site| &site.evaluator.function),
            )
            .chain(self.routines.iter().map(|routine| &routine.function))
            .chain(self.real_resolvers.iter().flat_map(|resolver| {
                std::iter::once(&resolver.function)
                    .chain(resolver.routines.iter().map(|routine| &routine.function))
            }))
            .chain(
                self.overrides
                    .iter()
                    .filter_map(|site| site.value.as_ref())
                    .map(|value| &value.evaluator.function),
            )
        {
            for function in process_functions(function) {
                for value in &function.values {
                    if let CfgValueKind::RealConstant(number) = value.kind {
                        hasher.update(&number.to_bits().to_le_bytes());
                    }
                }
            }
        }
        Ok(*hasher.finalize().as_bytes())
    }

    fn validate_structure(&self) -> IrValidationResult {
        self.timing.validate().map_err(error)?;
        super::digital_properties::validate(self).map_err(error)?;
        super::digital_clocking::validate(self).map_err(error)?;
        let mut bindings = HashSet::new();
        let mut objects = HashSet::new();
        let mut initializers = HashSet::new();
        for object in &self.package_variables {
            if !bindings.insert(&object.name)
                || !objects.insert(object.signal)
                || !object
                    .name
                    .split_once("::")
                    .is_some_and(|(scope, name)| !scope.is_empty() && !name.is_empty())
                || !self.signal(object.signal).is_some_and(|s| {
                    s.procedurally_assignable && s.local.is_none() && !s.input_variable
                })
                || object.initializer.is_some_and(|id| {
                    !initializers.insert(id)
                        || self.processes.get(usize::from(id)).is_none_or(|p| {
                            p.kind != DigitalProcessKind::StaticInitializer
                                || !p.function.values.iter().any(|v| {
                                    matches!(&v.kind,
                                            CfgValueKind::DigitalBlockingWrite { target, .. }
                                                if target.signal == object.signal)
                                })
                        })
                })
            {
                return Err(error("invalid package storage or declaration initializer"));
            }
        }
        let mut parameter_names = HashSet::new();
        for parameter in &self.elaboration_parameters {
            if parameter.value.width() == 0
                || parameter.value.width() > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                || parameter
                    .bounds
                    .is_some_and(|bounds| bounds.width() != parameter.value.width())
                || std::iter::once(&parameter.name)
                    .chain(&parameter.aliases)
                    .any(|name| name.is_empty() || !parameter_names.insert(name))
            {
                return Err(error(
                    "digital elaboration parameters require bounded packed values and unique nonempty names and aliases",
                ));
            }
        }
        for process in &self.processes {
            process.time_scale.validate().map_err(error)?;
            if process.time_scale.precision_exponent() < self.timing.precision_exponent {
                return Err(error(
                    "digital design precision is coarser than a process's module precision",
                ));
            }
        }
        if !self.start_order.is_empty() {
            let mut started = vec![false; self.processes.len()];
            for process in &self.start_order {
                match started.get_mut(usize::from(*process)) {
                    Some(seen) if !*seen => *seen = true,
                    _ => {
                        return Err(error(
                            "a digital start order must name every process exactly once",
                        ));
                    }
                }
            }
            if started.contains(&false) {
                return Err(error(
                    "a digital start order must name every process exactly once",
                ));
            }
        }
        let mut names = HashSet::new();
        let mut local_declarations = HashSet::new();
        for (index, signal) in self.signals.iter().enumerate() {
            if usize::from(signal.id) != index
                || signal.name.is_empty()
                || !names.insert(&signal.name)
            {
                return Err(error(
                    "digital signals must have dense IDs and unique nonempty names",
                ));
            }
            if let Some(local) = &signal.local {
                if !signal.procedurally_assignable
                    || local.name.is_empty()
                    || self.process(local.process).is_none()
                    || (local.element.is_none()
                        && !local_declarations.insert((local.process, local.declaration)))
                {
                    return Err(error(
                        "digital local storage requires a unique declaration and valid owning process",
                    ));
                }
            }
            let valid_width = if signal.kind.is_real() {
                signal.width == 0 && signal.bounds.is_none()
            } else {
                let declared = signal
                    .bounds
                    .map_or(Some(1), |(msb, lsb)| msb.abs_diff(lsb).checked_add(1));
                signal.width > 0
                    && signal.width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                    && declared == Some(u64::from(signal.width))
            };
            if signal.sv_word && (signal.kind.is_real() || signal.bounds.is_none()) {
                return Err(error("a SystemVerilog word requires a packed range"));
            }
            if let Some(layout) = &signal.sv_layout {
                if signal.kind.is_real() || signal.event || (!signal.sv_word && signal.width != 1) {
                    return Err(error("incompatible packed waveform metadata"));
                }
                layout.validate(signal.width).map_err(error)?;
            }
            if signal.input_variable
                && (!signal.procedurally_assignable
                    || signal.event
                    || signal.kind.is_real()
                    || signal.initial_value.is_some()
                    || signal.local.is_some())
            {
                return Err(error("input variable has incompatible digital storage"));
            }
            if signal.nettype && (signal.procedurally_assignable || signal.event) {
                return Err(error(
                    "a user-defined net cannot use variable or event storage",
                ));
            }
            if signal.kind.is_two_state()
                && ((!signal.procedurally_assignable && !signal.nettype) || signal.event)
            {
                return Err(error(format!(
                    "two-state signal '{}' requires variable storage or a user-defined net",
                    signal.name
                )));
            }
            if signal.integer
                && (signal.kind.is_real()
                    || !signal.signed
                    || !signal.procedurally_assignable
                    || signal.width != 32
                    || signal.bounds != Some((31, 0)))
            {
                return Err(error(format!(
                    "digital integer '{}' must be a signed [31:0] variable",
                    signal.name
                )));
            }
            if let Some(value) = &signal.initial_value {
                let valid = signal.procedurally_assignable
                    && match value {
                        super::digital::DigitalInitialValue::FourState(value) => {
                            !signal.kind.is_real()
                                && value.width() == signal.width
                                && !(signal.kind.is_two_state() && value.has_unknown())
                        }
                        super::digital::DigitalInitialValue::Real(value) => {
                            signal.kind.is_real() && value.is_finite()
                        }
                    };
                if !valid {
                    return Err(error(format!(
                        "digital signal '{}' has an incompatible declaration initializer",
                        signal.name
                    )));
                }
            }
            if !valid_width {
                return Err(error(format!(
                    "digital signal '{}' has invalid width or bounds",
                    signal.name
                )));
            }
            // A net of a real nettype resolves through the plan's own entry
            // for its resolution function, so the identity it carries has to
            // name one (IEEE 1800-2017 section 6.6.7).
            if let DigitalSignalKind::Real(DigitalRealResolution::Function(id))
            | DigitalSignalKind::ResolvedIntegral { resolver: id, .. } = signal.kind
            {
                let resolver = self.real_resolver(id);
                let Some(result) = resolver
                    .and_then(|resolver| resolver.routines.first())
                    .and_then(|routine| routine.result.as_ref())
                else {
                    return Err(error(format!(
                        "digital signal '{}' resolves through a function this plan does not hold",
                        signal.name
                    )));
                };
                let matches = if signal.kind.is_real() {
                    result.value_type == CfgValueType::Real
                } else {
                    signal.nettype
                        && !signal.procedurally_assignable
                        && result.value_type
                            == (CfgValueType::FourState {
                                width: signal.width,
                            })
                        && result.two_state == signal.kind.is_two_state()
                        && result.signed == signal.signed
                };
                if !matches || resolver.and_then(|r| r.record.as_deref()) != signal.record_layout()
                {
                    return Err(error(format!(
                        "resolution function type disagrees with digital signal '{}'",
                        signal.name
                    )));
                }
            }
        }
        for alias in &self.bit_aliases {
            for endpoint in [alias.left, alias.right] {
                let Some(signal) = self.signal(endpoint.signal) else {
                    return Err(error("digital bit alias names an unknown signal"));
                };
                if signal.kind.is_real()
                    || signal.nettype
                    || signal.procedurally_assignable
                    || endpoint.bit >= signal.width
                {
                    return Err(error(
                        "digital bit alias requires an in-range four-state wire bit",
                    ));
                }
            }
        }

        let real_representatives = self.real_net_representatives().map_err(error)?;

        let mut arrays = HashSet::new();
        let mut array_cells = vec![false; self.signals.len()];
        for array in &self.arrays {
            let layout = array
                .layout()
                .map_err(|_| error("digital array has an invalid multidimensional shape"))?;
            if layout.len() != array.storage.len as usize
                || (!array.dimensions.is_empty()
                    && (array.dimensions.len() < 2
                        || array.bounds != (0, i64::from(array.storage.len) - 1)))
            {
                return Err(error("digital array dimensions disagree with flat storage"));
            }
            let range = array
                .storage
                .cell_range()
                .ok_or_else(|| error("digital array has invalid storage extent"))?;
            if array.name.is_empty()
                || !names.insert(&array.name)
                || array.bounds.0.min(array.bounds.1) != array.storage.lower
                || array.bounds.0.abs_diff(array.bounds.1).checked_add(1)
                    != Some(u64::from(array.storage.len))
                || !arrays.insert(array.storage)
            {
                return Err(error(
                    "digital arrays require unique names, storage and matching declared bounds",
                ));
            }
            let first = self
                .signal(array.storage.base)
                .ok_or_else(|| error("digital array names absent storage"))?;
            if let Some(local) = &first.local {
                if !local_declarations.insert((local.process, local.declaration)) {
                    return Err(error(
                        "digital local arrays require unique declaration identities",
                    ));
                }
            }
            for slot in range {
                let cell = self
                    .signal(super::ids::DigitalSignalId::new(slot))
                    .ok_or_else(|| error("digital array exceeds declared signal storage"))?;
                let occupied = &mut array_cells[slot as usize];
                let index = array.storage.lower + i64::from(slot - array.storage.base.index());
                let local_matches = match (&first.local, &cell.local) {
                    (None, None) => true,
                    (Some(first), Some(local)) => {
                        local.process == first.process
                            && local.declaration == first.declaration
                            && local.name == first.name
                            && local.element == Some(index)
                    }
                    _ => false,
                };
                if !local_matches {
                    return Err(error(
                        "digital array cells have inconsistent local ownership or indices",
                    ));
                }
                if *occupied
                    || cell.procedurally_assignable != first.procedurally_assignable
                    || (cell.local.is_some() && !cell.procedurally_assignable)
                    || Some(&cell.name)
                        != array
                            .element_name_with_layout(
                                &layout,
                                (slot - array.storage.base.index()) as usize,
                            )
                            .as_ref()
                    || (
                        cell.kind,
                        cell.width,
                        cell.bounds,
                        cell.signed,
                        cell.integer,
                    ) != (
                        first.kind,
                        first.width,
                        first.bounds,
                        first.signed,
                        first.integer,
                    )
                {
                    return Err(error(
                        "digital array cells must be distinct, consistently named variables of one element type",
                    ));
                }
                *occupied = true;
            }
        }
        if self.signals.iter().enumerate().any(|(slot, signal)| {
            signal
                .local
                .as_ref()
                .is_some_and(|local| local.element.is_some())
                && !array_cells[slot]
        }) {
            return Err(error("digital local array element has no owning array"));
        }
        for (index, probe) in self.analog_probes.iter().enumerate() {
            if usize::from(probe.id) != index
                || probe.access.is_empty()
                || match &probe.target {
                    super::digital::DigitalAnalogProbeTarget::Nodes { positive, negative } => {
                        positive.is_empty() || negative.as_ref().is_some_and(|name| name.is_empty())
                    }
                    super::digital::DigitalAnalogProbeTarget::Branch { name }
                    | super::digital::DigitalAnalogProbeTarget::Variable { name } => {
                        name.is_empty()
                    }
                    super::digital::DigitalAnalogProbeTarget::External { path } => path.is_empty(),
                }
            {
                return Err(error(
                    "digital analog probes must have dense IDs and nonempty access/net names",
                ));
            }
        }
        enum WaitSite {
            Process,
            Update(Option<super::DigitalSignalId>),
        }
        let clock_events: HashSet<_> = self.clocking.iter().map(|b| b.event).collect();
        let clock_outputs: BTreeMap<_, _> = self
            .clocking
            .iter()
            .flat_map(|b| b.outputs.iter().map(move |o| (o.storage, b.event)))
            .collect();
        let mut event_signals = HashSet::new();
        for probe in &self.analog_probes {
            use super::digital::{DigitalAnalogProbeTarget, DigitalAnalogQuantity};
            if let Some(signal) = probe.event_signal {
                let valid_signal = self.signal(signal).is_some_and(|signal| {
                    !signal.kind.is_real()
                        && signal.width == 32
                        && signal.local.is_none()
                        && matches!(
                            &signal.initial_value,
                            Some(super::digital::DigitalInitialValue::FourState(value))
                                if value.to_u64() == Some(0)
                        )
                });
                if probe.quantity != DigitalAnalogQuantity::IntegerVariable
                    || !probe.retained
                    || !event_signals.insert(signal)
                    || !valid_signal
                    || self.drivers_of(signal).next().is_some()
                {
                    return Err(error(
                        "analog event subscription requires an independent initialized 32-bit occurrence signal",
                    ));
                }
            }
            let variable = matches!(
                probe.quantity,
                DigitalAnalogQuantity::RealVariable | DigitalAnalogQuantity::IntegerVariable
            );
            if probe.retained && !variable {
                return Err(error(
                    "only an analog variable can retain a last-assigned value",
                ));
            }
            if variable != matches!(probe.target, DigitalAnalogProbeTarget::Variable { .. }) {
                return Err(error("analog read quantity does not match its target kind"));
            }
        }
        for update in &self.driver_updates {
            let counter = self.signal(update.counter).is_some_and(|signal| {
                !signal.kind.is_real() && signal.width == 32 && signal.local.is_none()
            });
            if !counter
                || !event_signals.insert(update.counter)
                || self.drivers_of(update.counter).next().is_some()
                || self
                    .signal(update.port)
                    .is_none_or(|signal| signal.kind.is_real() || signal.width != 1)
            {
                return Err(error(
                    "driver_update requires an independent counter signal and a scalar discrete port",
                ));
            }
        }
        for observer in &self.absdelta {
            observer.time_scale.validate().map_err(error)?;
            let valid = self.signal(observer.signal).is_some_and(|signal| {
                !signal.kind.is_real() && signal.width == 32 && signal.local.is_none()
                    && matches!(&signal.initial_value, Some(super::digital::DigitalInitialValue::FourState(value)) if value.to_u64() == Some(0))
            });
            if !valid
                || !event_signals.insert(observer.signal)
                || self.drivers_of(observer.signal).next().is_some()
                || (observer.enable_outside && observer.enable_bounds.is_empty())
                || observer
                    .operands
                    .iter()
                    .chain(observer.enable_bounds.iter().map(|(id, _)| id))
                    .any(|id| {
                        self.analog_probe(*id).is_none_or(|probe| {
                            probe.retained
                                || probe.event_signal.is_some()
                                || probe.quantity
                                    != super::digital::DigitalAnalogQuantity::RealVariable
                                || !matches!(
                                    probe.target,
                                    super::digital::DigitalAnalogProbeTarget::Variable { .. }
                                )
                        })
                    })
            {
                return Err(error(
                    "absdelta requires an independent initialized occurrence signal, five operand probes and valid enable bounds",
                ));
            }
        }
        let mut drivers = BTreeMap::new();
        let mut driver_counts = vec![0u32; self.signals.len()];
        let mut real_driver_counts = vec![0usize; self.signals.len()];
        for driver in &self.drivers {
            let Some(signal) = self.signal(driver.id.signal) else {
                return Err(error("digital driver names an undeclared signal"));
            };
            fixed_write_type(signal, &driver.target.select)?;
            let count = &mut driver_counts[usize::from(signal.id)];
            if driver.target.signal != signal.id
                || signal.procedurally_assignable
                || driver.id.index != *count
                || self
                    .process(driver.process)
                    .is_none_or(|p| p.kind != DigitalProcessKind::ContinuousAssign)
                || ((signal.kind.is_real() || signal.nettype)
                    && driver.target.select != DigitalWriteSelect::Whole)
                || (signal.requires_single_driver() && *count != 0)
            {
                return Err(error(
                    "digital driver has inconsistent target, index, process, or resolution",
                ));
            }
            *count += 1;
            if signal.kind.is_real() {
                let representative = real_representatives[usize::from(signal.id)];
                let real_count = &mut real_driver_counts[usize::from(representative)];
                *real_count += 1;
                if signal.kind == DigitalSignalKind::Real(DigitalRealResolution::Single)
                    && *real_count > 1
                {
                    return Err(error(
                        "connected single-driver real net has multiple independent drivers",
                    ));
                }
            }
            drivers.insert(driver.id, driver);
        }
        let check_terms = |terms: &[DigitalSensitivityTerm]| {
            if terms.iter().any(|term| self.signal(term.signal).is_none()) {
                Err(error("digital sensitivity names an undeclared signal"))
            } else if terms
                .iter()
                .any(|term| term.edge.is_some() && self.signal(term.signal).unwrap().kind.is_real())
            {
                Err(error("digital edge sensitivity requires integral storage"))
            } else if terms
                .iter()
                .any(|term| !term.valid_selection(self.signal(term.signal).unwrap()))
            {
                Err(error("digital sensitivity selects an invalid bit range"))
            } else {
                Ok(())
            }
        };
        let mut written_drivers = HashSet::new();
        for (index, routine) in self.routines.iter().enumerate() {
            if routine.id.index() != index {
                return Err(error("digital routines must have dense IDs"));
            }
            self.check_routine(routine)?;
        }
        for (index, resolver) in self.real_resolvers.iter().enumerate() {
            if let Some(layout) = &resolver.record {
                let Some(CfgValueType::FourState { width }) = resolver
                    .routines
                    .first()
                    .and_then(|r| r.result.as_ref())
                    .map(|result| result.value_type)
                else {
                    return Err(error("record resolver requires a fixed-width result"));
                };
                if !matches!(
                    layout.kind,
                    rspice_veriloga_runtime::packed_word::PackedKind::Record(_)
                ) {
                    return Err(error("record resolver requires record layout metadata"));
                }
                layout.validate(width).map_err(error)?;
            }
            if resolver.id.index() != index || resolver.name.is_empty() {
                return Err(error(
                    "a nettype's resolution functions must have dense IDs and names",
                ));
            }
            // Its routines are its own, numbered from zero, and each keeps its
            // variables in a frame: the kernel may enter the function again
            // while it is settling a net, so nothing of one call survives
            // into the next.
            for (index, routine) in resolver.routines.iter().enumerate() {
                if routine.id.index() != index || !routine.automatic {
                    return Err(error(format!(
                        "the resolution function `{}` must hold its own routines, numbered \
                         from zero, each keeping its variables in a frame",
                        resolver.name
                    )));
                }
            }
            // The value its call answers has to be one of its entry
            // function's, or reading the answer indexes past that function's
            // values. A plan read back from an artifact is checked here and
            // nowhere else, so an id outside the table would otherwise reach
            // the interpreter.
            if !matches!(
                (resolver.function.values.get(usize::from(resolver.result)),
                 resolver.routines.first().and_then(|routine| routine.result.as_ref())),
                (Some(value), Some(result)) if value.value_type == result.value_type
            ) {
                return Err(error(format!(
                    "the resolution function `{}` must answer one of its own values",
                    resolver.name
                )));
            }
        }
        let mut stand_ins = HashSet::new();
        for external in &self.external_routines {
            if external.routine.index() >= self.routines.len()
                || !stand_ins.insert(external.routine)
            {
                return Err(error(
                    "a digital routine standing for another top-level module's must be one of \
                     the plan's, named once",
                ));
            }
        }
        if self
            .signal_aliases
            .iter()
            .any(|alias| self.signal(alias.signal).is_none())
        {
            return Err(error("a digital port alias names an undeclared signal"));
        }
        let mut slots = HashSet::new();
        for site in &self.analog_event_expressions {
            let value = &site.value;
            let function = &value.evaluator.function;
            function.validate().map_err(|e| error(e.to_string()))?;
            if site.slots.is_empty()
                || site.slots.iter().any(|id| {
                    !slots.insert(*id)
                        || self
                            .signal(*id)
                            .is_none_or(|s| !s.synthetic || s.width != 1)
                })
                || super::digital_event_calls::dependencies(function, value.result, &self.routines)
                    .map_err(error)?
                    != value.dependencies
                || value
                    .dependencies
                    .iter()
                    .any(|id| self.signal(*id).is_none())
            {
                return Err(error(
                    "invalid analog event expression slots or dependencies",
                ));
            }
        }
        let owners = self
            .processes
            .iter()
            .map(|process| (Some(process), &process.function))
            .chain(
                self.routines
                    .iter()
                    .map(|routine| (None, &routine.function)),
            )
            .chain(
                self.analog_event_expressions
                    .iter()
                    .map(|e| (None, &e.value.evaluator.function)),
            )
            .chain(
                self.properties
                    .iter()
                    .flat_map(|p| &p.expressions)
                    .map(|value| (None, &value.evaluator.function)),
            )
            .chain(
                self.delays
                    .expressions
                    .iter()
                    .map(|site| (None, &site.evaluator.function)),
            );
        for (index, (process, root)) in owners.enumerate() {
            if let Some(process) = process
                && usize::from(process.id) != index
            {
                return Err(error("digital processes must have dense IDs"));
            }
            let frame_slots = match process {
                Some(_) => &[][..],
                None => self
                    .routines
                    .get(index - self.processes.len())
                    .map_or(&[][..], |r| r.frame_slots.as_slice()),
            };
            for function in process_functions(root) {
                function
                    .validate()
                    .map_err(|detail| error(format!("digital process {}: {detail}", index)))?;
                if !function.block(function.entry).params.is_empty() {
                    return Err(error("digital process entry must not take arguments"));
                }
                if let Some(sensitivity) =
                    process.and_then(|process| process.static_sensitivity.as_ref())
                {
                    check_terms(&sensitivity.terms)?;
                }
                let check_wait = |wait: &DigitalWait, site: WaitSite| -> IrValidationResult {
                    let wait = if let DigitalWait::Repeat {
                        count,
                        event,
                        cycle,
                    } = wait
                    {
                        use super::DigitalRepeatMode;
                        if *cycle != DigitalRepeatMode::Event {
                            let valid = |signal| match (cycle, site) {
                                (DigitalRepeatMode::CycleDelay, WaitSite::Process) => {
                                    clock_events.contains(&signal)
                                }
                                (
                                    DigitalRepeatMode::ClockingDrive,
                                    WaitSite::Update(Some(target)),
                                ) => clock_outputs.get(&target) == Some(&signal),
                                _ => false,
                            };
                            if !matches!(event.as_ref(), DigitalWait::Event(terms)
                                if terms.len()==1 && terms[0].edge.is_none() && terms[0].bits.is_none()
                                && valid(terms[0].signal))
                            {
                                return Err(error(
                                    "a cycle delay requires its own clocking block event",
                                ));
                            }
                        }
                        if !matches!(
                            function.value(*count).value_type,
                            CfgValueType::FourState { .. }
                        ) {
                            return Err(error(
                                "repeat event count must be normalized four-state data",
                            ));
                        }
                        if !matches!(
                            event.as_ref(),
                            DigitalWait::Event(_) | DigitalWait::Expressions(_)
                        ) {
                            return Err(error("repeat must contain one event control"));
                        }
                        event.as_ref()
                    } else {
                        wait
                    };
                    match wait {
                        // A legal implicit control can have no signal to wake it.
                        DigitalWait::Event(terms) => check_terms(terms),
                        DigitalWait::Expressions(terms) => {
                            check_expressions(function, terms, self, &event_signals, frame_slots)
                        }
                        DigitalWait::Delay(value) => {
                            if !matches!(
                                function.value(*value).value_type,
                                CfgValueType::Integer | CfgValueType::FourState { .. }
                            ) {
                                return Err(error(
                                    "digital delay must contain converted integer ticks",
                                ));
                            }
                            Ok(())
                        }
                        DigitalWait::Call { routine, args } => {
                            self.check_routine_call(function, *routine, args, true)
                        }
                        DigitalWait::Fork { branches } => {
                            if branches.iter().any(|branch| {
                                function
                                    .blocks
                                    .get(usize::from(*branch))
                                    .is_none_or(|block| !block.params.is_empty())
                            }) {
                                return Err(error(
                                    "a fork branch must be a block that takes no arguments",
                                ));
                            }
                            Ok(())
                        }
                        DigitalWait::Disable { target } => self.check_disable_target(*target),
                        DigitalWait::Startup => {
                            Err(error("a startup boundary cannot control an assignment"))
                        }
                        DigitalWait::Repeat { .. } => unreachable!("nested repeat rejected"),
                    }
                };
                let mut startup = None;
                for block in &function.blocks {
                    match &block.terminator {
                        CfgTerminator::Wait { .. }
                            if process.is_some_and(|p| {
                                p.kind == DigitalProcessKind::StaticInitializer
                            }) =>
                        {
                            return Err(error("a module initializer cannot suspend"));
                        }
                        CfgTerminator::Wait {
                            wait: DigitalWait::Startup,
                            ..
                        } => {
                            let root_process = process
                                .is_some_and(|p| p.kind != DigitalProcessKind::ContinuousAssign)
                                && std::ptr::eq(function, root);
                            if !root_process || startup.replace(block.id).is_some() {
                                return Err(error("invalid or repeated process startup boundary"));
                            }
                        }
                        CfgTerminator::Wait { wait, .. } => check_wait(wait, WaitSite::Process)?,
                        CfgTerminator::Branch { condition, .. }
                            if !matches!(
                                function.value(*condition).value_type,
                                CfgValueType::FourState { .. }
                            ) =>
                        {
                            return Err(error("digital branch must have a four-state condition"));
                        }
                        _ => {}
                    }
                }
                if let Some(stop) = startup {
                    check_startup(function, stop)?;
                }
                for value in &function.values {
                    let kind = &value.kind;
                    let writes_event = match kind {
                        CfgValueKind::DigitalBlockingWrite { target, .. }
                        | CfgValueKind::DigitalNonblockingWrite { target, .. }
                        | CfgValueKind::DigitalDriverWrite { target, .. } => {
                            event_signals.contains(&target.signal)
                        }
                        CfgValueKind::DigitalPackedBlockingWrite { signal, .. }
                        | CfgValueKind::DigitalPackedNonblockingWrite { signal, .. } => {
                            event_signals.contains(signal)
                        }
                        CfgValueKind::DigitalArrayBlockingWrite { array, .. }
                        | CfgValueKind::DigitalArrayNonblockingWrite { array, .. } => {
                            array.cell_range().is_some_and(|range| {
                                range
                                    .map(super::ids::DigitalSignalId::new)
                                    .any(|signal| event_signals.contains(&signal))
                            })
                        }
                        _ => false,
                    };
                    if writes_event {
                        return Err(error(
                            "digital process cannot write an analog occurrence signal",
                        ));
                    }
                    if !kind.is_digital()
                        && !matches!(
                            kind,
                            CfgValueKind::RealConstant(_) | CfgValueKind::BlockParameter
                        )
                    {
                        return Err(error("analog value kind in digital process"));
                    }
                    if matches!(
                        value.value_type,
                        CfgValueType::Boolean | CfgValueType::Lanes(_)
                    ) {
                        return Err(error("analog value type in digital process"));
                    }
                    match kind {
                        CfgValueKind::DigitalExpression {
                            function: expression,
                            result,
                        } => {
                            expression
                                .validate()
                                .map_err(|detail| error(format!("event expression: {detail}")))?;
                            expression_dependencies(expression, *result).map_err(error)?;
                            super::digital_event_calls::check_calls(expression, &self.routines)
                                .map_err(error)?;
                            for operand in &expression.values {
                                if let CfgValueKind::FrameSlotRead { slot, index } = operand.kind
                                    && !valid_frame_slots(
                                        frame_slots,
                                        slot,
                                        index,
                                        operand.value_type,
                                    )
                                {
                                    return Err(error(
                                        "event expression reads an invalid activation slot",
                                    ));
                                }
                            }
                            if value.value_type != expression.value(*result).value_type {
                                return Err(error(
                                    "event expression result has the wrong value domain or width",
                                ));
                            }
                        }
                        CfgValueKind::DigitalRealSelect {
                            condition,
                            then_value,
                            else_value,
                        } if value.value_type != CfgValueType::Real
                            || !matches!(
                                function.value(*condition).value_type,
                                CfgValueType::FourState { .. }
                            )
                            || function.value(*then_value).value_type != CfgValueType::Real
                            || function.value(*else_value).value_type != CfgValueType::Real =>
                        {
                            return Err(error("real selection has inconsistent value domains"));
                        }
                        CfgValueKind::DigitalRepeatCount { input, .. } => {
                            let expected = match function.value(*input).value_type {
                                CfgValueType::FourState { width } => {
                                    CfgValueType::FourState { width }
                                }
                                CfgValueType::Integer | CfgValueType::Real => {
                                    CfgValueType::FourState { width: 32 }
                                }
                                _ => return Err(error("repeat count has the wrong value domain")),
                            };
                            if value.value_type != expected {
                                return Err(error("repeat count has the wrong output width"));
                            }
                        }
                        CfgValueKind::DigitalDelayTicks { input, .. }
                            if value.value_type != (CfgValueType::FourState { width: 64 })
                                || !matches!(
                                    function.value(*input).value_type,
                                    CfgValueType::Integer
                                        | CfgValueType::Real
                                        | CfgValueType::FourState { .. }
                                ) =>
                        {
                            return Err(error(
                                "digital delay conversion has the wrong value domain or width",
                            ));
                        }
                        CfgValueKind::DigitalBitSelect {
                            input,
                            index,
                            bounds,
                            ..
                        } => {
                            let width = bounds.0.abs_diff(bounds.1).checked_add(1);
                            if value.value_type != (CfgValueType::FourState { width: 1 })
                                || !matches!(
                                    function.value(*index).value_type,
                                    CfgValueType::FourState { .. }
                                        | CfgValueType::Integer
                                        | CfgValueType::Real
                                )
                                || !matches!(function.value(*input).value_type, CfgValueType::FourState { width: w } if Some(u64::from(w)) == width)
                            {
                                return Err(error(
                                    "digital bit select has inconsistent input, index or declared bounds",
                                ));
                            }
                        }
                        CfgValueKind::DigitalIndexedPartSelect {
                            input,
                            base,
                            bounds,
                            width,
                            origin,
                            ..
                        } if *width == 0
                            || *width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                            || value.value_type != (CfgValueType::FourState { width: *width })
                            || !matches!(
                                function.value(*base).value_type,
                                CfgValueType::FourState { .. }
                                    | CfgValueType::Integer
                                    | CfgValueType::Real
                            )
                            || !matches!(
                                function.value(*input).value_type,
                                CfgValueType::FourState { width: w }
                                    if fits_storage(function, *bounds, *origin, w)
                            ) =>
                        {
                            return Err(error(
                                "digital indexed part-select has inconsistent input, base, width or declared bounds",
                            ));
                        }
                        CfgValueKind::DigitalPackedUpdate {
                            input,
                            bounds,
                            select,
                            value: rhs,
                        } => {
                            let input_type = function.value(*input).value_type;
                            let CfgValueType::FourState { width } = input_type else {
                                return Err(error(
                                    "digital packed update requires a four-state input",
                                ));
                            };
                            if width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                                || !fits_storage(function, *bounds, select.origin(), width)
                                || value.value_type != input_type
                            {
                                return Err(error(
                                    "digital packed update has inconsistent input/output type or bounds",
                                ));
                            }
                            let selected =
                                packed_selection_type(function, false, width, *bounds, *select)?;
                            if function.value(*rhs).value_type != selected {
                                return Err(error(
                                    "digital packed update has an incompatible replacement type",
                                ));
                            }
                        }
                        CfgValueKind::DigitalIntegerToReal { input, .. }
                            if value.value_type != CfgValueType::Real
                                || !matches!(
                                    function.value(*input).value_type,
                                    CfgValueType::Integer | CfgValueType::FourState { .. }
                                ) =>
                        {
                            return Err(error(
                                "integer-to-real conversion has inconsistent value domains",
                            ));
                        }
                        CfgValueKind::DigitalRealToInteger { input, width }
                            if *width == 0
                                || *width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                                || value.value_type
                                    != (CfgValueType::FourState { width: *width })
                                || function.value(*input).value_type != CfgValueType::Real =>
                        {
                            return Err(error(
                                "real-to-integer conversion has inconsistent value domains or width",
                            ));
                        }
                        CfgValueKind::DigitalTime { query }
                            if value.value_type != query.value_type() =>
                        {
                            return Err(error(
                                "digital time query has the wrong value domain or width",
                            ));
                        }
                        CfgValueKind::DigitalDriverQuery {
                            query, port, index, ..
                        } if value.value_type
                            != (CfgValueType::FourState {
                                width: query.bit_width(),
                            })
                            || !matches!(
                                function.value(*index).value_type,
                                CfgValueType::FourState { .. } | CfgValueType::Integer
                            )
                            || self
                                .signal(*port)
                                .is_none_or(|signal| signal.kind.is_real()) =>
                        {
                            return Err(error(
                                "driver access query has the wrong value domain or names no \
                                 discrete signal",
                            ));
                        }
                        CfgValueKind::DigitalArrayOffset {
                            dimensions,
                            indices,
                        } if dimensions.len() != indices.len()
                            || crate::array_index::UnpackedArrayLayout::new(
                                dimensions,
                                crate::semantic::max_array_elements(),
                            )
                            .is_err()
                            || value.value_type != (CfgValueType::FourState { width: 64 })
                            || indices.iter().any(|(index, _)| {
                                !matches!(
                                    function.value(*index).value_type,
                                    CfgValueType::Real
                                        | CfgValueType::Integer
                                        | CfgValueType::FourState { .. }
                                )
                            }) =>
                        {
                            return Err(error(
                                "digital array coordinates require a bounded shape, one numeric operand per dimension, and a 64-bit result",
                            ));
                        }
                        CfgValueKind::DigitalArrayRead { array, index, .. }
                        | CfgValueKind::DigitalArrayBlockingWrite { array, index, .. }
                        | CfgValueKind::DigitalArrayNonblockingWrite { array, index, .. } => {
                            if !arrays.contains(array) {
                                return Err(error(
                                    "digital array operation must name a declared array's complete storage",
                                ));
                            }
                            if !matches!(
                                function.value(*index).value_type,
                                CfgValueType::Real
                                    | CfgValueType::Integer
                                    | CfgValueType::FourState { .. }
                            ) {
                                return Err(error(
                                    "digital array operation has an invalid index type",
                                ));
                            }
                            let signal = self.signal(array.base).expect("validated array storage");
                            let element_type = if signal.kind.is_real() {
                                CfgValueType::Real
                            } else {
                                CfgValueType::FourState {
                                    width: signal.width,
                                }
                            };
                            match kind {
                                CfgValueKind::DigitalArrayRead { .. } => {
                                    if value.value_type != element_type {
                                        return Err(error(
                                            "digital array read has the wrong element type",
                                        ));
                                    }
                                }
                                CfgValueKind::DigitalArrayBlockingWrite {
                                    value: rhs,
                                    select,
                                    bounds,
                                    ..
                                }
                                | CfgValueKind::DigitalArrayNonblockingWrite {
                                    value: rhs,
                                    select,
                                    bounds,
                                    ..
                                } => {
                                    let expected =
                                        packed_write_type(function, signal, *bounds, *select)?;
                                    if value.value_type != CfgValueType::Effect
                                        || function.value(*rhs).value_type != expected
                                    {
                                        return Err(error(
                                            "digital array write has the wrong effect or element type",
                                        ));
                                    }
                                }
                                _ => unreachable!(),
                            }
                            if let CfgValueKind::DigitalArrayNonblockingWrite {
                                region, wait, ..
                            } = kind
                            {
                                if *region != DigitalSchedulingRegion::NonBlockingAssign {
                                    return Err(error(
                                        "digital array nonblocking write has the wrong scheduling region",
                                    ));
                                }
                                if let Some(wait) = wait {
                                    check_wait(wait, WaitSite::Update(None))?;
                                }
                            }
                        }
                        CfgValueKind::DigitalSignalRead { signal }
                        | CfgValueKind::DigitalRealSignalRead { signal } => {
                            let Some(signal) = self.signal(*signal) else {
                                return Err(error("digital read names an undeclared signal"));
                            };
                            let expected = if signal.kind.is_real() {
                                CfgValueType::Real
                            } else {
                                CfgValueType::FourState {
                                    width: signal.width,
                                }
                            };
                            if value.value_type != expected
                                || signal.kind.is_real()
                                    != matches!(kind, CfgValueKind::DigitalRealSignalRead { .. })
                            {
                                return Err(error(
                                    "digital signal read has the wrong value domain or width",
                                ));
                            }
                        }
                        CfgValueKind::DigitalAnalogVariable { probe, array_index } => {
                            use super::digital::DigitalAnalogQuantity;
                            let Some(declaration) = self.analog_probe(*probe) else {
                                return Err(error(
                                    "digital read names an undeclared analog variable",
                                ));
                            };
                            let expected = match declaration.quantity {
                                DigitalAnalogQuantity::RealVariable => CfgValueType::Real,
                                DigitalAnalogQuantity::IntegerVariable => {
                                    CfgValueType::FourState { width: 32 }
                                }
                                _ => {
                                    return Err(error(
                                        "digital variable read names a physical probe",
                                    ));
                                }
                            };
                            if value.value_type != expected {
                                return Err(error(
                                    "digital analog variable read has the wrong type",
                                ));
                            }
                            if let Some(selection) = array_index {
                                if selection.len == 0
                                    || u64::from(selection.len)
                                        > crate::semantic::max_array_elements() as u64
                                    || selection
                                        .lower
                                        .checked_add(i64::from(selection.len) - 1)
                                        .is_none()
                                    || !matches!(
                                        function.value(selection.index).value_type,
                                        CfgValueType::Real
                                            | CfgValueType::Integer
                                            | CfgValueType::FourState { .. }
                                    )
                                {
                                    return Err(error(
                                        "digital analog array read has an invalid index or extent",
                                    ));
                                }
                                let DigitalAnalogProbeTarget::Variable { name } =
                                    &declaration.target
                                else {
                                    return Err(error(
                                        "digital analog array read requires variable probes",
                                    ));
                                };
                                let dimensions = if selection.dimensions.is_empty() {
                                    vec![(
                                        selection.lower,
                                        selection
                                            .lower
                                            .checked_add(i64::from(selection.len) - 1)
                                            .expect("bounds checked above"),
                                    )]
                                } else {
                                    if selection.dimensions.len() < 2 || selection.lower != 0 {
                                        return Err(error(
                                            "digital analog array read has an invalid coordinate layout",
                                        ));
                                    }
                                    selection.dimensions.clone()
                                };
                                let layout = crate::array_index::UnpackedArrayLayout::new(&dimensions, crate::semantic::max_array_elements())
                                    .map_err(|_| error("digital analog array read has an invalid coordinate layout"))?;
                                if layout.len() != selection.len as usize {
                                    return Err(error(
                                        "digital analog array read shape disagrees with its extent",
                                    ));
                                }
                                let suffix = crate::array_index::element_name("", &layout, 0);
                                let Some(name) = name.strip_suffix(&suffix) else {
                                    return Err(error(
                                        "digital analog array read has an inconsistent lower bound",
                                    ));
                                };
                                let base = usize::from(*probe);
                                let Some(end) = base.checked_add(selection.len as usize) else {
                                    return Err(error(
                                        "digital analog array probe range overflows",
                                    ));
                                };
                                let Some(probes) = self.analog_probes.get(base..end) else {
                                    return Err(error(
                                        "digital analog array read exceeds its probe table",
                                    ));
                                };
                                for (offset, element) in probes.iter().enumerate() {
                                    let expected_name =
                                        crate::array_index::element_name(name, &layout, offset);
                                    if element.quantity != declaration.quantity
                                        || !matches!(&element.target, DigitalAnalogProbeTarget::Variable { name } if name == &expected_name)
                                    {
                                        return Err(error(
                                            "digital analog array read has inconsistent element bindings",
                                        ));
                                    }
                                }
                            }
                        }
                        CfgValueKind::DigitalAnalogPotential { probe }
                        | CfgValueKind::DigitalAnalogFlow { probe } => {
                            let Some(probe) = self.analog_probe(*probe) else {
                                return Err(error("digital read names an undeclared analog probe"));
                            };
                            let expected =
                                if matches!(kind, CfgValueKind::DigitalAnalogPotential { .. }) {
                                    super::digital::DigitalAnalogQuantity::Potential
                                } else {
                                    super::digital::DigitalAnalogQuantity::Flow
                                };
                            if probe.quantity != expected || value.value_type != CfgValueType::Real
                            {
                                return Err(error(
                                    "digital analog read has the wrong physical quantity or value type",
                                ));
                            }
                        }
                        CfgValueKind::DigitalPackedBlockingWrite {
                            signal,
                            select,
                            bounds,
                            value: rhs,
                        }
                        | CfgValueKind::DigitalPackedNonblockingWrite {
                            signal,
                            select,
                            bounds,
                            value: rhs,
                            ..
                        } => {
                            let Some(signal) = self.signal(*signal) else {
                                return Err(error(
                                    "digital packed write names an undeclared signal",
                                ));
                            };
                            // Whole and constant-part writes have their own fixed-target kinds.
                            if !matches!(
                                select,
                                DigitalArrayWriteSelect::Bit { .. }
                                    | DigitalArrayWriteSelect::Indexed { .. }
                            ) {
                                return Err(error(
                                    "digital packed write requires a run-time selection",
                                ));
                            }
                            let expected = packed_write_type(function, signal, *bounds, *select)?;
                            if value.value_type != CfgValueType::Effect
                                || function.value(*rhs).value_type != expected
                            {
                                return Err(error(
                                    "digital packed write has the wrong effect or value type",
                                ));
                            }
                            if let CfgValueKind::DigitalPackedNonblockingWrite {
                                region,
                                wait,
                                ..
                            } = kind
                            {
                                if *region != DigitalSchedulingRegion::NonBlockingAssign {
                                    return Err(error(
                                        "digital packed nonblocking write has the wrong scheduling region",
                                    ));
                                }
                                if let Some(wait) = wait {
                                    check_wait(wait, WaitSite::Update(None))?;
                                }
                            }
                        }
                        CfgValueKind::DigitalBlockingWrite { target, value: rhs }
                        | CfgValueKind::DigitalNonblockingWrite {
                            target, value: rhs, ..
                        } => {
                            let signal = self
                                .signal(target.signal)
                                .filter(|signal| signal.procedurally_assignable)
                                .ok_or_else(|| {
                                    error(
                                        "digital procedural write must target a declared variable",
                                    )
                                })?;
                            check_fixed_write(
                                signal,
                                &target.select,
                                value.value_type,
                                function.value(*rhs).value_type,
                            )?;
                            if let CfgValueKind::DigitalNonblockingWrite {
                                wait: Some(wait), ..
                            } = kind
                            {
                                let output = (target.select == DigitalWriteSelect::Whole)
                                    .then_some(target.signal);
                                check_wait(wait, WaitSite::Update(output))?;
                            }
                            if let CfgValueKind::DigitalNonblockingWrite { region, .. } = kind
                                && *region != DigitalSchedulingRegion::NonBlockingAssign
                            {
                                return Err(error(
                                    "digital nonblocking write has the wrong scheduling region",
                                ));
                            }
                        }
                        CfgValueKind::DigitalDriverWrite {
                            driver,
                            target,
                            value: rhs,
                            enable,
                        } => {
                            let gated = self
                                .strength
                                .gates
                                .iter()
                                .any(|gate| gate.driver == *driver);
                            if gated != enable.is_some()
                                || enable.is_some_and(|enable| {
                                    function.value(enable).value_type
                                        != CfgValueType::FourState { width: 1 }
                                })
                            {
                                return Err(error(
                                    "digital driver write's enable does not match the gate table",
                                ));
                            }
                            if drivers.get(driver).is_none_or(|declared| {
                                process.is_none_or(|process| declared.process != process.id)
                                    || declared.target != *target
                            }) {
                                return Err(error(
                                    "digital driver write does not match its declaration",
                                ));
                            }
                            let signal = self.signal(target.signal).ok_or_else(|| {
                                error("digital driver names an undeclared signal")
                            })?;
                            check_fixed_write(
                                signal,
                                &target.select,
                                value.value_type,
                                function.value(*rhs).value_type,
                            )?;
                            written_drivers.insert(*driver);
                        }
                        CfgValueKind::DigitalSystemTask { .. }
                        | CfgValueKind::DigitalSystemFunction { .. }
                        | CfgValueKind::DigitalCallOutput { .. }
                        | CfgValueKind::DigitalPure { .. } => {
                            self.check_call_value(function, value, false)?;
                        }
                        CfgValueKind::DigitalCall { routine, args } => {
                            self.check_routine_call(function, *routine, args, false)?;
                            let callee = &self.routines[routine.index()];
                            let expected = callee
                                .result
                                .as_ref()
                                .map_or(CfgValueType::Effect, |result| result.value_type);
                            if expected != value.value_type {
                                return Err(error(
                                    "digital function call has the wrong result type",
                                ));
                            }
                        }
                        CfgValueKind::FrameSlotRead { slot, index }
                            if !valid_frame_slots(frame_slots, *slot, *index, value.value_type) =>
                        {
                            return Err(error("digital frame slot read names no slot of its type"));
                        }
                        CfgValueKind::FrameSlotWrite {
                            slot,
                            index,
                            value: rhs,
                        } if !valid_frame_slots(
                            frame_slots,
                            *slot,
                            *index,
                            function.value(*rhs).value_type,
                        ) || value.value_type != CfgValueType::Effect =>
                        {
                            return Err(error(
                                "digital frame slot write names no slot of its type",
                            ));
                        }
                        CfgValueKind::DigitalRoutineCompleted
                            if value.value_type != (CfgValueType::FourState { width: 1 }) =>
                        {
                            return Err(error("task completion must be one bit"));
                        }
                        CfgValueKind::DigitalOverride { site }
                            if value.value_type != CfgValueType::Effect
                                || self
                                    .overrides
                                    .get(site.index())
                                    .is_none_or(|entry| entry.id != *site) =>
                        {
                            return Err(error("digital override node names no override site"));
                        }
                        CfgValueKind::DigitalUnwinding { scope } => {
                            if value.value_type != (CfgValueType::FourState { width: 1 }) {
                                return Err(error("an unwinding test must be one bit"));
                            }
                            self.check_disable_target(super::cfg::DigitalDisableTarget::Block(
                                *scope,
                            ))?;
                        }
                        _ => {}
                    }
                }
            }
        }
        if written_drivers.len() != self.drivers.len() {
            return Err(error("digital driver has no corresponding write"));
        }
        super::digital_ownership::validate(self)?;
        self.validate_system_calls()
    }

    /// A routine's storage names declared signals of its type or slots of its
    /// frame, and a function has a result where a task has none.
    fn check_routine(&self, routine: &super::digital::DigitalRoutine) -> IrValidationResult {
        use super::digital::{DigitalRoutineKind, DigitalRoutineStorage};
        if self.scopes.get(routine.scope.index()).is_none() {
            return Err(error("digital routine names an undeclared scope"));
        }
        if (routine.kind == DigitalRoutineKind::Function) != routine.result.is_some() {
            return Err(error("only a non-void digital function has a result"));
        }
        for param in routine.params.iter().chain(&routine.result) {
            let valid = match param.storage {
                DigitalRoutineStorage::Signal(signal) => {
                    !routine.automatic
                        && self.signal(signal).is_some_and(|signal| {
                            signal.procedurally_assignable
                                && signal.kind.is_two_state() == param.two_state
                                && match param.value_type {
                                    CfgValueType::Real => signal.kind.is_real(),
                                    CfgValueType::FourState { width } => {
                                        !signal.kind.is_real() && signal.width == width
                                    }
                                    _ => false,
                                }
                        })
                }
                DigitalRoutineStorage::Slot(slot) => {
                    routine.automatic
                        && routine.slot_is_two_state(slot) == param.two_state
                        && routine.frame_slots.get(slot as usize) == Some(&param.value_type)
                }
            };
            if !valid {
                return Err(error(format!(
                    "digital routine `{}` argument `{}` has invalid storage",
                    routine.name, param.name
                )));
            }
        }
        if !routine.two_state_slots.is_empty()
            && (routine.two_state_slots.len() != routine.frame_slots.len()
                || routine
                    .two_state_slots
                    .iter()
                    .zip(&routine.frame_slots)
                    .any(|(&two, ty)| two && !matches!(ty, CfgValueType::FourState { .. })))
        {
            return Err(error(
                "invalid two-state domain for automatic routine storage",
            ));
        }
        if routine
            .frame_slots
            .iter()
            .any(|slot| !matches!(slot, CfgValueType::Real | CfgValueType::FourState { .. }))
        {
            return Err(error("digital frame slots hold four-state or real values"));
        }
        Ok(())
    }

    /// A `disable` names a named block's scope or a task.
    fn check_disable_target(&self, target: super::cfg::DigitalDisableTarget) -> IrValidationResult {
        use super::cfg::DigitalDisableTarget;
        use super::digital::{DigitalRoutineKind, DigitalScopeKind};
        let valid = match target {
            DigitalDisableTarget::Block(scope) => self
                .scopes
                .get(scope.index())
                .is_some_and(|scope| scope.kind == DigitalScopeKind::Block),
            DigitalDisableTarget::Task(routine) => self
                .routine(routine)
                .is_some_and(|routine| routine.kind == DigitalRoutineKind::Task),
        };
        if valid {
            Ok(())
        } else {
            Err(error("`disable` names neither a named block nor a task"))
        }
    }

    /// A call names a routine of the right kind with one operand per input,
    /// each of the input's type.
    fn check_routine_call(
        &self,
        function: &super::CfgFunction,
        routine: super::digital::DigitalRoutineId,
        args: &[super::ids::ValueId],
        task: bool,
    ) -> IrValidationResult {
        let Some(callee) = self.routine(routine) else {
            return Err(error("digital call names an undeclared routine"));
        };
        if (callee.kind == super::digital::DigitalRoutineKind::Task) != task {
            return Err(error(
                "a task is enabled as a statement and a function is called in an expression",
            ));
        }
        let inputs: Vec<_> = callee.inputs().collect();
        if inputs.len() != args.len()
            || inputs
                .iter()
                .zip(args)
                .any(|(param, arg)| function.value(*arg).value_type != param.value_type)
        {
            return Err(error(format!(
                "digital call of `{}` does not match its arguments",
                callee.name
            )));
        }
        Ok(())
    }

    /// The call node and its site agree: the site exists, the operand count
    /// is the site's, a function's type is its result, an output names a call
    /// in the same function with that many outputs, and an observer kind's
    /// arguments arrive only in its observer function.
    fn check_call_value(
        &self,
        function: &super::CfgFunction,
        value: &super::CfgValue,
        in_observer: bool,
    ) -> IrValidationResult {
        use super::digital::{DigitalSystemArgument, DigitalValueClass};
        use super::digital_value::DigitalPureFunction;
        let class_type = |class: DigitalValueClass| match class {
            DigitalValueClass::FourState { width, .. } => CfgValueType::FourState { width },
            DigitalValueClass::Real => CfgValueType::Real,
        };
        match &value.kind {
            CfgValueKind::DigitalSystemTask { site, args }
            | CfgValueKind::DigitalSystemFunction { site, args } => {
                let Some(entry) = self.system_calls.get(site.index()) else {
                    return Err(error("digital call names an undeclared system call site"));
                };
                let task = matches!(value.kind, CfgValueKind::DigitalSystemTask { .. });
                let operands = entry
                    .arguments
                    .iter()
                    .filter(|argument| {
                        matches!(
                            argument,
                            DigitalSystemArgument::Value { .. }
                                | DigitalSystemArgument::MemoryWord { .. }
                                | DigitalSystemArgument::RealTime { .. }
                                | DigitalSystemArgument::Output {
                                    operand: Some(_),
                                    ..
                                }
                        )
                    })
                    .count();
                let expected_operands = if entry.kind.is_observer() && !in_observer {
                    0
                } else {
                    operands
                };
                let expected_type = if task {
                    Some(CfgValueType::Effect)
                } else {
                    entry.result.map(class_type)
                };
                if entry.id != *site
                    || args.len() != expected_operands
                    || Some(value.value_type) != expected_type
                    || (!task && !entry.kind.is_function())
                    || (in_observer && !entry.kind.is_observer())
                {
                    return Err(error(
                        "digital system call disagrees with its site's arguments or result",
                    ));
                }
                for argument in &entry.arguments {
                    let (operand, class) = match argument {
                        DigitalSystemArgument::Value { operand, class }
                        | DigitalSystemArgument::MemoryWord { operand, class, .. } => {
                            (*operand, *class)
                        }
                        DigitalSystemArgument::RealTime { operand } => {
                            (*operand, DigitalValueClass::Real)
                        }
                        DigitalSystemArgument::Output {
                            operand: Some(operand),
                            class,
                            ..
                        } => (*operand, *class),
                        _ => continue,
                    };
                    if expected_operands == 0 {
                        break;
                    }
                    let Some(argument) = args.get(operand as usize) else {
                        return Err(error("digital system call operand index is out of range"));
                    };
                    let actual = function.value(*argument).value_type;
                    if actual != class_type(class)
                        && !matches!(
                            (class, actual),
                            (DigitalValueClass::FourState { .. }, CfgValueType::Integer)
                        )
                    {
                        return Err(error(
                            "digital system call operand has the wrong value domain or width",
                        ));
                    }
                }
            }
            CfgValueKind::DigitalCallOutput { call, index } => {
                let (CfgValueKind::DigitalSystemTask { site, .. }
                | CfgValueKind::DigitalSystemFunction { site, .. }) = &function.value(*call).kind
                else {
                    return Err(error("digital call output names no system call"));
                };
                let entry = self
                    .system_calls
                    .get(site.index())
                    .ok_or_else(|| error("digital call output names an undeclared site"))?;
                let class = entry.arguments.iter().find_map(|argument| match argument {
                    DigitalSystemArgument::Output { output, class, .. } if output == index => {
                        Some(*class)
                    }
                    _ => None,
                });
                if *index >= entry.outputs || class.map(class_type) != Some(value.value_type) {
                    return Err(error(
                        "digital call output disagrees with its site's outputs",
                    ));
                }
            }
            CfgValueKind::DigitalPure {
                function: pure,
                args,
            } => {
                let valid = match pure {
                    DigitalPureFunction::SignExtend { .. }
                    | DigitalPureFunction::Replicate { .. } => {
                        matches!(args.as_slice(), [input] if function.value(*input).value_type.width()
                            .and_then(|from| pure.widening_width(from))
                            .is_some_and(|width| value.value_type == CfgValueType::FourState { width }))
                    }
                    DigitalPureFunction::Reduce(_) => {
                        value.value_type == (CfgValueType::FourState { width: 1 })
                            && matches!(args.as_slice(), [input]
                                if matches!(function.value(*input).value_type,
                                    CfgValueType::FourState { width: 1..=crate::semantic::MAX_DIGITAL_VECTOR_WIDTH }))
                    }
                    DigitalPureFunction::ShortRealArithmetic(_) => {
                        args.len() == 2
                            && value.value_type == CfgValueType::Real
                            && args
                                .iter()
                                .all(|arg| function.value(*arg).value_type == CfgValueType::Real)
                    }
                    DigitalPureFunction::ShortRealToBits { integer_signed } => {
                        args.len() == 1
                            && value.value_type == (CfgValueType::FourState { width: 32 })
                            && match integer_signed {
                                None => function.value(args[0]).value_type == CfgValueType::Real,
                                Some(_) => matches!(
                                    function.value(args[0]).value_type,
                                    CfgValueType::FourState { width: 1.. }
                                ),
                            }
                    }
                    DigitalPureFunction::BitsToShortReal => {
                        args.len() == 1
                            && value.value_type == CfgValueType::Real
                            && function.value(args[0]).value_type
                                == (CfgValueType::FourState { width: 32 })
                    }
                    DigitalPureFunction::EnumStep { table, .. } => {
                        matches!(args.as_slice(), [value_id, count]
                            if function.value(*value_id).value_type == value.value_type
                            && function.value(*count).value_type == (CfgValueType::FourState { width: 32 })
                            && matches!(value.value_type, CfgValueType::FourState {width} if table.valid(width)))
                    }
                    DigitalPureFunction::BitQuery(query) => {
                        query.accepts(args.len())
                            && value.value_type
                                == (CfgValueType::FourState {
                                    width: query.width(),
                                })
                            && args.iter().all(|arg| {
                                matches!(
                                    function.value(*arg).value_type,
                                    CfgValueType::FourState { .. }
                                )
                            })
                    }
                    DigitalPureFunction::Math(math) => {
                        args.len() == math.arity()
                            && value.value_type == CfgValueType::Real
                            && args
                                .iter()
                                .all(|arg| function.value(*arg).value_type == CfgValueType::Real)
                    }
                    DigitalPureFunction::Clog2 => {
                        args.len() == 1
                            && value.value_type == (CfgValueType::FourState { width: 32 })
                            && matches!(
                                function.value(args[0]).value_type,
                                CfgValueType::FourState { .. }
                            )
                    }
                };
                if !valid {
                    return Err(error(
                        "digital pure function has the wrong arity or domains",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The scope, site and observer tables are dense and agree with each
    /// other, and every observer function is a straight-line evaluation that
    /// ends in its own site's call.
    fn validate_system_calls(&self) -> IrValidationResult {
        use super::digital::{DigitalSystemArgument, DigitalValueClass};
        for (index, scope) in self.scopes.iter().enumerate() {
            scope.time_scale.validate().map_err(error)?;
            if scope.id.index() != index
                || scope.path.is_empty()
                || scope.parent.is_some_and(|parent| parent.index() >= index)
            {
                return Err(error(
                    "digital scopes must be dense, named, and follow their parents",
                ));
            }
        }
        if self
            .elaboration_messages
            .iter()
            .any(|item| item.scope.index() >= self.scopes.len())
        {
            return Err(error("elaboration diagnostic references an invalid scope"));
        }
        if self.dump_parameters.iter().any(|parameter| {
            parameter.scope.index() >= self.scopes.len() || parameter.name.is_empty()
        }) {
            return Err(error(
                "a dumped parameter must be named and belong to one of the plan's scopes",
            ));
        }
        let mut observed = vec![false; self.observers.len()];
        for (index, site) in self.system_calls.iter().enumerate() {
            site.time_scale.validate().map_err(error)?;
            if site.id.index() != index || site.scope.index() >= self.scopes.len() {
                return Err(error(
                    "digital system call sites must be dense and name a declared scope",
                ));
            }
            // A function enabled as a task has no result; a task never has one.
            if matches!(site.kind, DigitalSystemCallKind::DeferredReport { .. })
                && !matches!(site.arguments.as_slice(), [DigitalSystemArgument::String(message)] if !message.contains('%'))
            {
                return Err(error(
                    "a deferred assertion report needs a fixed literal message",
                ));
            }
            if site.result.is_some() && !site.kind.is_function() {
                return Err(error("digital system call result disagrees with its kind"));
            }
            if site.level.is_some_and(|level| level > 2)
                || site.level.is_some() != site.kind.halts()
            {
                return Err(error(
                    "digital system call finish level is invalid for its kind",
                ));
            }
            let nested = site
                .arguments
                .iter()
                .any(|arg| matches!(arg, DigitalSystemArgument::Format { .. }));
            if nested {
                let start = site
                    .kind
                    .format_start()
                    .ok_or_else(|| error("nested formatting requires an output call"))?;
                let mut literal = Vec::new();
                for (n, arg) in site.arguments.iter().enumerate() {
                    if let DigitalSystemArgument::Format { inputs } = arg {
                        let at = literal
                            .len()
                            .checked_sub(*inputs as usize)
                            .ok_or_else(|| error("nested format input count is out of range"))?;
                        if literal.get(at) != Some(&true) {
                            return Err(error("nested formatting needs a literal format string"));
                        }
                        literal.truncate(at);
                    }
                    if n >= start {
                        literal.push(matches!(arg, DigitalSystemArgument::String(_)));
                    }
                }
            }
            let mut outputs = 0u32;
            for argument in &site.arguments {
                match argument {
                    DigitalSystemArgument::Output { output, .. } => {
                        if *output != outputs {
                            return Err(error(
                                "digital system call outputs must be numbered in order",
                            ));
                        }
                        outputs += 1;
                    }
                    DigitalSystemArgument::MemoryWord { array, .. } => {
                        if site.kind != DigitalSystemCallKind::Dumpvars
                            || !self
                                .arrays
                                .iter()
                                .any(|declared| declared.storage == *array)
                        {
                            return Err(error("invalid digital memory word reference"));
                        }
                    }
                    DigitalSystemArgument::Array { array, class } => {
                        let cells = self
                            .arrays
                            .iter()
                            .find(|declared| declared.storage == *array)
                            .and_then(|declared| self.signal(declared.storage.base));
                        let valid = cells.is_some_and(|cell| match class {
                            DigitalValueClass::Real => cell.kind.is_real(),
                            DigitalValueClass::FourState { width, .. } => {
                                !cell.kind.is_real() && cell.width == *width
                            }
                        });
                        if !valid {
                            return Err(error(
                                "digital system call array argument names no declared array",
                            ));
                        }
                    }
                    DigitalSystemArgument::Scope(scope) => {
                        if scope.index() >= self.scopes.len() {
                            return Err(error("digital system call names an undeclared scope"));
                        }
                    }
                    DigitalSystemArgument::Signal(signal) => {
                        if self.signal(*signal).is_none() {
                            return Err(error("digital system call names an undeclared signal"));
                        }
                    }
                    DigitalSystemArgument::Alias(alias) => {
                        if *alias as usize >= self.signal_aliases.len() {
                            return Err(error(
                                "digital system call names an undeclared port alias",
                            ));
                        }
                    }
                    DigitalSystemArgument::RealTime { .. } => {
                        if !site.kind.formats() {
                            return Err(error(
                                "a bare `$realtime` argument belongs to a formatting call",
                            ));
                        }
                    }
                    DigitalSystemArgument::Empty
                    | DigitalSystemArgument::String(_)
                    | DigitalSystemArgument::Format { .. }
                    | DigitalSystemArgument::Value { .. } => {}
                }
            }
            if outputs != site.outputs {
                return Err(error("digital system call output count disagrees"));
            }
            match (site.kind.is_observer(), site.observer) {
                (true, Some(observer)) => {
                    let Some(slot) = observed.get_mut(observer as usize) else {
                        return Err(error("digital system call names an undeclared observer"));
                    };
                    if std::mem::replace(slot, true)
                        || self.observers[observer as usize].site != site.id
                    {
                        return Err(error("digital observer and system call site disagree"));
                    }
                }
                (false, None) => {}
                _ => return Err(error("digital observer kind and function disagree")),
            }
        }
        if observed.iter().any(|seen| !seen) {
            return Err(error("digital observer has no system call site"));
        }
        for observer in &self.observers {
            let function = &observer.function;
            function
                .validate()
                .map_err(|detail| error(format!("digital observer: {detail}")))?;
            if self.process(observer.process).is_none()
                || !function.block(function.entry).params.is_empty()
                || !observer
                    .dependencies
                    .windows(2)
                    .all(|pair| pair[0] < pair[1])
                || observer
                    .dependencies
                    .iter()
                    .any(|signal| self.signal(*signal).is_none())
            {
                return Err(error(
                    "digital observer has an invalid process, entry or dependency list",
                ));
            }
            let mut calls = 0;
            event_flow(function, None).map_err(error)?;
            super::digital_event_calls::check_calls(function, &self.routines).map_err(error)?;
            for value in &function.values {
                if !value.kind.is_digital()
                    && !matches!(
                        value.kind,
                        CfgValueKind::RealConstant(_) | CfgValueKind::BlockParameter
                    )
                {
                    return Err(error("analog value kind in digital observer"));
                }
                match &value.kind {
                    CfgValueKind::DigitalSystemTask { site, .. } => {
                        if *site != observer.site {
                            return Err(error("digital observer calls a site other than its own"));
                        }
                        calls += 1;
                        self.check_call_value(function, value, true)?;
                    }
                    CfgValueKind::DigitalSystemFunction { .. }
                    | CfgValueKind::DigitalCallOutput { .. }
                    | CfgValueKind::DigitalBlockingWrite { .. }
                    | CfgValueKind::DigitalNonblockingWrite { .. }
                    | CfgValueKind::DigitalDriverWrite { .. }
                    | CfgValueKind::DigitalPackedBlockingWrite { .. }
                    | CfgValueKind::DigitalPackedNonblockingWrite { .. }
                    | CfgValueKind::DigitalArrayBlockingWrite { .. }
                    | CfgValueKind::DigitalArrayNonblockingWrite { .. } => {
                        return Err(error("digital observer must only read and report"));
                    }
                    CfgValueKind::DigitalSignalRead { signal }
                    | CfgValueKind::DigitalRealSignalRead { signal }
                        if self.signal(*signal).is_none() =>
                    {
                        return Err(error("digital observer reads an undeclared signal"));
                    }
                    CfgValueKind::DigitalPure { .. } => {
                        self.check_call_value(function, value, true)?;
                    }
                    _ => {}
                }
            }
            if calls != 1 {
                return Err(error(
                    "digital observer must report through exactly one call",
                ));
            }
        }
        self.validate_overrides()
    }

    /// Each delay names a declared four-state driver or net once, on a grid
    /// this design's precision divides.
    fn validate_delays(&self) -> IrValidationResult {
        use super::digital::{DigitalScopeKind, DigitalTimingTarget};
        for site in &self.delays.sites {
            if self
                .scopes
                .get(site.scope.index())
                .is_none_or(|scope| scope.kind != DigitalScopeKind::Module)
            {
                return Err(error("digital timing site names no module scope"));
            }
            let valid = match &site.target {
                DigitalTimingTarget::Output { pin, signal } => {
                    !pin.is_empty() && usize::from(*signal) < self.signals.len()
                }
                DigitalTimingTarget::Port { index, pin } => {
                    !pin.is_empty()
                        && self.delays.paths.get(*index as usize).is_some_and(|path| {
                            !path.delayed_signal
                                && !path.parallel
                                && path.source != path.destination
                                && path.condition.is_none()
                                && path.edge.is_none()
                        })
                }
                DigitalTimingTarget::Path {
                    index,
                    source,
                    destination,
                    condition,
                } => {
                    !source.is_empty()
                        && !destination.is_empty()
                        && self.delays.paths.get(*index as usize).is_some_and(|path| {
                            !path.delayed_signal
                                && (condition.is_none() || path.condition.is_some())
                        })
                }
                DigitalTimingTarget::Check {
                    index,
                    reference,
                    data,
                } => {
                    !reference.is_empty()
                        && self
                            .delays
                            .checks
                            .get(*index as usize)
                            .is_some_and(|check| check.data.is_some() == data.is_some())
                }
            };
            if !valid {
                return Err(error(
                    "digital timing site disagrees with its path or check",
                ));
            }
        }
        let precision = self.timing.precision_exponent;
        for expression in &self.delays.expressions {
            expression.evaluator.time_scale.validate().map_err(error)?;
            let function = &expression.evaluator.function;
            if !(1..=3).contains(&expression.components.len()) {
                return Err(error("a transition delay requires one to three components"));
            }
            for &result in &expression.components {
                expression_dependencies(function, result).map_err(error)?;
                if !matches!(
                    function.value(result).kind,
                    CfgValueKind::DigitalDelayTicks { .. }
                ) {
                    return Err(error("a transition delay must return ticks"));
                }
            }
        }
        let valid = |delay: super::digital::DigitalTransitionDelay| {
            delay.ticks_at(precision).is_some()
                && delay.expression.is_none_or(|id| {
                    (id as usize) < self.delays.expressions.len()
                        && (delay.rise, delay.fall, delay.turn_off) == (0, 0, 0)
                })
        };
        let mut drivers = HashSet::new();
        for delayed in &self.delays.drivers {
            let declared = self
                .drivers
                .iter()
                .any(|driver| driver.id == delayed.driver);
            if !declared || !drivers.insert(delayed.driver) {
                return Err(error(
                    "digital driver delay names an undeclared or twice-delayed driver",
                ));
            }
            let delay = delayed.delay;
            if self
                .signal(delayed.driver.signal)
                .is_some_and(|signal| signal.kind.is_real())
                && (delay.rise != delay.fall
                    || delay.fall != delay.turn_off
                    || delay
                        .expression
                        .and_then(|id| self.delays.expressions.get(id as usize))
                        .is_some_and(|expr| expr.components.len() != 1))
            {
                return Err(error("a real driver requires a single delay"));
            }
            if !valid(delayed.delay) {
                return Err(error(
                    "digital driver delay has an invalid expression or time grid",
                ));
            }
        }
        let mut nets = HashSet::new();
        for delayed in &self.delays.nets {
            let net = self
                .signal(delayed.signal)
                .is_some_and(|signal| !signal.kind.is_real() && !signal.procedurally_assignable);
            if !net || !nets.insert(delayed.signal) {
                return Err(error(
                    "digital net delay names an undeclared, real or twice-delayed net",
                ));
            }
            if !valid(delayed.delay) {
                return Err(error(
                    "digital net delay has an invalid expression or time grid",
                ));
            }
        }
        for path in &self.delays.paths {
            let four_state = |signal| {
                self.signal(signal)
                    .is_some_and(|signal: &DigitalSignal| !signal.kind.is_real())
            };
            let destination = self
                .signal(path.destination)
                .is_some_and(|signal| !signal.kind.is_real() && !signal.procedurally_assignable);
            if !destination
                || nets.contains(&path.destination)
                || !four_state(path.source)
                || path
                    .condition
                    .is_some_and(|condition| !four_state(condition))
            {
                return Err(error(
                    "digital module path names an undeclared, real or net-delayed destination, \
                     or an undeclared or real source or condition",
                ));
            }
            if path.parallel {
                let source = &self.signals[usize::from(path.source)];
                let target = &self.signals[usize::from(path.destination)];
                if path.delayed_signal
                    || source.width <= 1
                    || source.width != target.width
                    || source.record_layout().is_some()
                    || target.record_layout().is_some()
                {
                    return Err(error(
                        "parallel module path requires equal-width packed vectors",
                    ));
                }
            }
            if path.delay.ticks_at(precision).is_none() {
                return Err(error(
                    "digital module path delay is off the design's time grid",
                ));
            }
            if path
                .pulse_limits
                .is_some_and(|[reject, shown]| reject > shown)
            {
                return Err(error(
                    "digital module path rejects pulses wider than it shows as x",
                ));
            }
        }
        for check in &self.delays.checks {
            let four_state = |signal| {
                self.signal(signal)
                    .is_some_and(|signal: &DigitalSignal| !signal.kind.is_real())
            };
            // Section 15.6: a condition reads its signal's least significant
            // bit.
            let reads =
                |condition: &super::digital::DigitalCheckCondition| four_state(condition.signal);
            // A.7.5.3: a select names bits the signal has.
            let selects = |event: &super::digital::DigitalCheckEvent| {
                event.bits.is_none_or(|bits| {
                    bits.width > 0
                        && self.signal(event.signal).is_some_and(|signal| {
                            bits.low
                                .checked_add(bits.width)
                                .is_some_and(|end| end <= signal.width)
                        })
                })
            };
            if !std::iter::once(&check.reference)
                .chain(&check.data)
                .all(|event| {
                    four_state(event.signal)
                        && event.condition.as_ref().is_none_or(reads)
                        && selects(event)
                })
                || !check.timestamp_condition.iter().all(reads)
                || !check.timecheck_condition.iter().all(reads)
                || check.notifier.is_some_and(|notifier| {
                    !self.signal(notifier).is_some_and(|signal| {
                        !signal.kind.is_real() && signal.procedurally_assignable
                    })
                })
                || check.exponent < precision
            {
                return Err(error(
                    "digital timing check names an undeclared or real signal, bits its signal \
                     does not have, a notifier that is no variable, or limits finer than the \
                     design's time grid",
                ));
            }
            // Section 15.3: only `$timeskew` and `$fullskew` take the flags,
            // and their limits are not negative.
            let skew = matches!(
                check.kind,
                super::digital::DigitalTimingCheckKind::TimeSkew
                    | super::digital::DigitalTimingCheckKind::FullSkew
            );
            if ((check.event_based || check.remain_active) && !skew)
                || (skew && check.limits.iter().any(|limit| *limit < 0))
            {
                return Err(error(
                    "digital timing check carries a skew flag it takes none of, or a negative \
                     skew limit",
                ));
            }
            // Section 15.5.1: delays that leave both limits non-negative
            // between the delayed signals, and none for other checks.
            let [first, second] = check.limits;
            let window = match check.kind {
                super::digital::DigitalTimingCheckKind::SetupHold => Some((first, second)),
                super::digital::DigitalTimingCheckKind::RecRem => Some((second, first)),
                _ => None,
            };
            let [reference, data] = check.delays;
            let fits = match window {
                Some((before, after)) => {
                    reference >= 0
                        && data >= 0
                        && (before.saturating_neg()..=after)
                            .contains(&reference.saturating_sub(data))
                }
                None => {
                    check.delays == [0, 0]
                        && check.timestamp_condition.is_none()
                        && check.timecheck_condition.is_none()
                }
            };
            if !fits {
                return Err(error(
                    "digital timing check delays its delayed signals by a negative amount, or so \
                     that a limit stays negative between them, or is neither `$setuphold` nor \
                     `$recrem` and has delays or timestamp and timecheck conditions",
                ));
            }
        }
        Ok(())
    }

    /// The override table is dense; each target is a variable or net the
    /// kind may name; and each right-hand side is a straight-line evaluation
    /// that only reads signals and leaves a value of the targets' width.
    fn validate_overrides(&self) -> IrValidationResult {
        use crate::ast::ProceduralContinuousKind;
        for (index, site) in self.overrides.iter().enumerate() {
            if site.id.index() != index || site.targets.is_empty() {
                return Err(error("digital override table must be dense and non-empty"));
            }
            let mut real = false;
            for target in &site.targets {
                let Some(signal) = self.signal(target.target.signal) else {
                    return Err(error("digital override names an undeclared signal"));
                };
                let variable_only = matches!(
                    site.kind,
                    ProceduralContinuousKind::Assign | ProceduralContinuousKind::Deassign
                );
                let width = if signal.kind.is_real() {
                    real = true;
                    (target.target.select == DigitalWriteSelect::Whole).then_some(0)
                } else {
                    target.target.select.checked_width(signal.declared_range())
                };
                if width != Some(target.width) || (variable_only && !signal.procedurally_assignable)
                {
                    return Err(error(format!(
                        "digital {} names an invalid target",
                        site.kind.keyword()
                    )));
                }
            }
            if real && site.targets.len() != 1 {
                return Err(error("a real override target cannot be concatenated"));
            }
            match (&site.value, site.kind.installs()) {
                (None, false) => {}
                (Some(value), true) => {
                    let function = &value.evaluator.function;
                    function
                        .validate()
                        .map_err(|detail| error(format!("digital override: {detail}")))?;
                    let expected = if real {
                        CfgValueType::Real
                    } else {
                        CfgValueType::FourState {
                            width: site.width(),
                        }
                    };
                    if !function.block(function.entry).params.is_empty()
                        || function
                            .values
                            .get(usize::from(value.result))
                            .is_none_or(|result| result.value_type != expected)
                        || !value.dependencies.windows(2).all(|pair| pair[0] < pair[1])
                        || value
                            .dependencies
                            .iter()
                            .any(|signal| self.signal(*signal).is_none())
                    {
                        return Err(error(
                            "digital override has an invalid entry, result or dependency list",
                        ));
                    }
                    if function.blocks.iter().any(|block| {
                        !matches!(
                            block.terminator,
                            CfgTerminator::Return
                                | CfgTerminator::Jump { .. }
                                | CfgTerminator::Branch { .. }
                        )
                    }) {
                        return Err(error("digital override function must not suspend"));
                    }
                    for entry in &function.values {
                        if !entry.kind.is_digital()
                            && !matches!(
                                entry.kind,
                                CfgValueKind::RealConstant(_) | CfgValueKind::BlockParameter
                            )
                        {
                            return Err(error("analog value kind in digital override"));
                        }
                        match &entry.kind {
                            CfgValueKind::DigitalSignalRead { signal }
                            | CfgValueKind::DigitalRealSignalRead { signal }
                                if value.dependencies.binary_search(signal).is_err() =>
                            {
                                return Err(error(
                                    "digital override reads a signal outside its dependencies",
                                ));
                            }
                            CfgValueKind::DigitalPure { .. } => {
                                self.check_call_value(function, entry, true)?;
                            }
                            CfgValueKind::DigitalSystemTask { .. }
                            | CfgValueKind::DigitalSystemFunction { .. }
                            | CfgValueKind::DigitalCallOutput { .. }
                            | CfgValueKind::DigitalBlockingWrite { .. }
                            | CfgValueKind::DigitalNonblockingWrite { .. }
                            | CfgValueKind::DigitalDriverWrite { .. }
                            | CfgValueKind::DigitalPackedBlockingWrite { .. }
                            | CfgValueKind::DigitalPackedNonblockingWrite { .. }
                            | CfgValueKind::DigitalArrayBlockingWrite { .. }
                            | CfgValueKind::DigitalArrayNonblockingWrite { .. }
                            | CfgValueKind::DigitalOverride { .. }
                            | CfgValueKind::FrameSlotRead { .. }
                            | CfgValueKind::FrameSlotWrite { .. } => {
                                return Err(error(
                                    "a digital override's right-hand side must only read signals",
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {
                    return Err(error(
                        "digital override has a right-hand side exactly when it installs one",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Trace only the expression graph. A process's writes and resume parameters
/// must never be replayed while observing an event. Uses an explicit stack so
/// source-controlled expression depth cannot exhaust the host stack.
pub(crate) fn event_expression_schedule(
    function: &super::CfgFunction,
    root: super::ids::ValueId,
) -> Result<(Vec<super::ids::ValueId>, Vec<super::ids::DigitalSignalId>), String> {
    // Mixed implicit waits can contain many direct signal reads. Avoid
    // allocating a full-function traversal map for each leaf.
    if let Some(value) = function.values.get(usize::from(root))
        && value.value_type != CfgValueType::Effect
    {
        match value.kind {
            CfgValueKind::DigitalSignalRead { signal }
            | CfgValueKind::DigitalRealSignalRead { signal } => {
                return Ok((vec![root], vec![signal]));
            }
            CfgValueKind::FrameSlotRead { index: None, .. } => return Ok((vec![root], Vec::new())),
            _ => {}
        }
    }
    let mut states = vec![0u8; function.values.len()];
    let mut stack = vec![(root, false)];
    let mut order = Vec::new();
    let mut dependencies = std::collections::BTreeSet::new();
    while let Some((id, finish)) = stack.pop() {
        let index = usize::from(id);
        let Some(value) = function.values.get(index) else {
            return Err("event expression names an absent value".into());
        };
        if finish {
            states[index] = 2;
            order.push(id);
            continue;
        }
        match states[index] {
            2 => continue,
            1 => return Err("event expression contains a value cycle".into()),
            _ => {}
        }
        if value.value_type == CfgValueType::Effect
            || matches!(
                value.kind,
                CfgValueKind::BlockParameter
                    | CfgValueKind::DigitalSystemTask { .. }
                    | CfgValueKind::DigitalSystemFunction { .. }
                    | CfgValueKind::DigitalCallOutput { .. }
                    | CfgValueKind::DigitalArrayBlockingWrite { .. }
                    | CfgValueKind::DigitalPackedBlockingWrite { .. }
                    | CfgValueKind::DigitalPackedNonblockingWrite { .. }
                    | CfgValueKind::DigitalArrayNonblockingWrite { .. }
                    | CfgValueKind::DigitalAnalogPotential { .. }
                    | CfgValueKind::DigitalAnalogFlow { .. }
                    | CfgValueKind::DigitalAnalogVariable { .. }
            )
            || !(value.kind.is_digital() || matches!(value.kind, CfgValueKind::RealConstant(_)))
        {
            return Err(
                "event expression needs event bindings for process-local or analog-owned storage"
                    .into(),
            );
        }
        if let CfgValueKind::DigitalSignalRead { signal }
        | CfgValueKind::DigitalRealSignalRead { signal } = value.kind
        {
            dependencies.insert(signal);
        }
        if let CfgValueKind::DigitalArrayRead { array, .. } = value.kind {
            let range = array
                .cell_range()
                .ok_or("event expression has invalid array storage")?;
            dependencies.extend(range.map(super::ids::DigitalSignalId::new));
        }
        if let CfgValueKind::DigitalExpression { function, result } = &value.kind {
            function.validate().map_err(|error| error.to_string())?;
            dependencies.extend(expression_dependencies(function, *result)?);
        }
        states[index] = 1;
        stack.push((id, true));
        for operand in value.kind.operands().into_iter().rev() {
            stack.push((operand, false));
        }
    }
    Ok((order, dependencies.into_iter().collect()))
}

// Initializers may branch, but every path must finish at the same boundary.
// A procedure cannot jump back into this region on a later activation.
fn check_startup(function: &super::CfgFunction, stop: super::ids::BlockId) -> IrValidationResult {
    let mut region = vec![None; function.blocks.len()];
    let mut pending = vec![(function.entry, false)];
    while let Some((id, leaving)) = pending.pop() {
        let visit = &mut region[usize::from(id)];
        if leaving || id == stop {
            *visit = Some(true);
        } else if *visit == Some(false) {
            return Err(error("cycle in static variable initialization"));
        } else if visit.is_none() {
            let block = function.block(id);
            if !matches!(
                block.terminator,
                CfgTerminator::Jump { .. } | CfgTerminator::Branch { .. }
            ) {
                return Err(error("process bypasses static variable initialization"));
            }
            *visit = Some(false);
            pending.push((id, true));
            pending.extend(block.successors().into_iter().map(|next| (next, false)));
        }
    }
    let inside = |id| region[usize::from(id)].is_some();
    for block in &function.blocks {
        if block.id != stop && inside(block.id) {
            continue;
        }
        if block.successors().into_iter().any(inside)
            || matches!(&block.terminator, CfgTerminator::Wait { wait: DigitalWait::Fork { branches }, .. } if branches.iter().copied().any(inside))
        {
            return Err(error("process re-enters static variable initialization"));
        }
    }
    Ok(())
}

fn check_expressions(
    function: &super::CfgFunction,
    terms: &[DigitalEventExpression],
    plan: &CanonicalDigitalPlan,
    event_signals: &HashSet<super::ids::DigitalSignalId>,
    frame_slots: &[CfgValueType],
) -> IrValidationResult {
    if terms.is_empty() {
        return Err(error("event expression list must not be empty"));
    }
    for term in terms {
        event_expression_schedule(function, term.value).map_err(error)?;
        if let Some(count) = term.frame_count {
            let root = function.value(term.value);
            if term.edge.is_some()
                || term.assignment.is_some()
                || !matches!(
                root.kind, CfgValueKind::FrameSlotRead { slot, index: None }
                    if valid_frame_range(frame_slots, slot, count.get(), root.value_type))
            {
                return Err(error(
                    "implicit event array must be a valid contiguous frame range",
                ));
            }
        }
        if let Some(selection) = term.assignment {
            if term.edge.is_some()
                || !plan
                    .arrays
                    .iter()
                    .any(|array| array.storage == selection.array)
                || !selection.array.cell_range().is_some_and(|range| {
                    range.map(super::ids::DigitalSignalId::new).all(|id| {
                        event_signals.contains(&id)
                            || plan.signal(id).is_some_and(|signal| signal.event)
                    })
                })
            {
                return Err(error(
                    "event selection requires an occurrence array without an edge qualifier",
                ));
            }
        }
        if term.edge.is_some() && function.value(term.value).value_type == CfgValueType::Real {
            return Err(error("edge event expression must have a bit-valued result"));
        }
    }
    Ok(())
}

/// Embedded expression functions have one level of independent SSA scope.
/// Nested embedded functions are rejected before walking their contents.
pub(super) fn process_functions(
    function: &super::CfgFunction,
) -> impl Iterator<Item = &super::CfgFunction> {
    std::iter::once(function).chain(
        function
            .values
            .iter()
            .filter_map(|value| match &value.kind {
                CfgValueKind::DigitalExpression { function, .. } => Some(function.as_ref()),
                _ => None,
            }),
    )
}

/// Validate pure, acyclic observation and collect every possible signal input,
/// including inputs of branches that are currently inactive. Selection changes
/// can make any of them relevant on the next observation.
pub(super) fn expression_dependencies(
    function: &super::CfgFunction,
    result: super::ids::ValueId,
) -> Result<Vec<super::ids::DigitalSignalId>, String> {
    let Some(output) = function.values.get(usize::from(result)) else {
        return Err("event expression names an absent result".into());
    };
    if !matches!(
        output.value_type,
        CfgValueType::Real | CfgValueType::Integer | CfgValueType::FourState { .. }
    ) {
        return Err("event expression must return scalar data".into());
    }
    if !function.block(function.entry).params.is_empty() {
        return Err("event expression must not capture process arguments".into());
    }
    let mut dependencies = std::collections::BTreeSet::new();
    pure_reads(function, false, &mut dependencies)?;
    let definition = event_flow(function, Some(result))?;
    // Every return must have passed the result's definition. Constants may be
    // unplaced leaves; all other results have a defining block checked above.
    if let Some(definition) = definition {
        let mut seen = vec![false; function.blocks.len()];
        let mut pending = vec![function.entry];
        while let Some(block) = pending.pop() {
            if block == definition || std::mem::replace(&mut seen[usize::from(block)], true) {
                continue;
            }
            if matches!(function.block(block).terminator, CfgTerminator::Return) {
                return Err("event expression result is not defined on every return path".into());
            }
            pending.extend(function.block(block).successors());
        }
    } else if !matches!(
        output.kind,
        CfgValueKind::RealConstant(_)
            | CfgValueKind::IntegerConstant(_)
            | CfgValueKind::FourStateConstant(_)
    ) {
        return Err("event expression result has no definition".into());
    }
    Ok(dependencies.into_iter().collect())
}

pub(super) fn pure_reads(
    function: &super::CfgFunction,
    routine: bool,
    dependencies: &mut std::collections::BTreeSet<super::ids::DigitalSignalId>,
) -> Result<(), String> {
    for value in &function.values {
        if routine
            && matches!(
                value.kind,
                CfgValueKind::FrameSlotRead { .. } | CfgValueKind::FrameSlotWrite { .. }
            )
        {
            continue;
        }
        if matches!(
            value.kind,
            CfgValueKind::DigitalExpression { .. }
                | CfgValueKind::DigitalSystemTask { .. }
                | CfgValueKind::DigitalSystemFunction { .. }
                | CfgValueKind::DigitalCallOutput { .. }
                | CfgValueKind::DigitalArrayBlockingWrite { .. }
                | CfgValueKind::DigitalPackedBlockingWrite { .. }
                | CfgValueKind::DigitalPackedNonblockingWrite { .. }
                | CfgValueKind::DigitalArrayNonblockingWrite { .. }
                | CfgValueKind::DigitalBlockingWrite { .. }
                | CfgValueKind::DigitalNonblockingWrite { .. }
                | CfgValueKind::DigitalDriverWrite { .. }
                | CfgValueKind::DigitalAnalogPotential { .. }
                | CfgValueKind::DigitalAnalogFlow { .. }
                | CfgValueKind::DigitalAnalogVariable { .. }
        ) || !matches!(
            value.value_type,
            CfgValueType::Real | CfgValueType::Integer | CfgValueType::FourState { .. }
        ) || !(value.kind.is_digital()
            || matches!(
                value.kind,
                CfgValueKind::RealConstant(_) | CfgValueKind::BlockParameter
            ))
        {
            return Err("event expression must be pure and needs supported event bindings".into());
        }
        if let CfgValueKind::DigitalSignalRead { signal }
        | CfgValueKind::DigitalRealSignalRead { signal } = value.kind
        {
            dependencies.insert(signal);
        }
        if let CfgValueKind::DigitalArrayRead { array, .. } = value.kind {
            let range = array
                .cell_range()
                .ok_or("event expression has invalid array storage")?;
            dependencies.extend(range.map(super::ids::DigitalSignalId::new));
        }
    }
    Ok(())
}

pub(super) fn event_flow(
    function: &super::CfgFunction,
    result: Option<super::ids::ValueId>,
) -> Result<Option<super::ids::BlockId>, String> {
    let mut incoming = vec![0usize; function.blocks.len()];
    let mut returns = 0;
    let mut definition = None;
    for block in &function.blocks {
        match &block.terminator {
            CfgTerminator::Return => returns += 1,
            CfgTerminator::Jump { .. } | CfgTerminator::Branch { .. } => {}
            _ => return Err("event expression must not suspend".into()),
        }
        if result.is_some_and(|result| {
            block.params.contains(&result) || block.instructions.iter().any(|i| i.result == result)
        }) {
            definition = Some(block.id);
        }
        for successor in block.successors() {
            incoming[usize::from(successor)] += 1;
        }
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n == 0).then_some(super::ids::BlockId::from(i)))
        .collect();
    let mut visited = 0;
    while let Some(block) = ready.pop() {
        visited += 1;
        for successor in function.block(block).successors() {
            let count = &mut incoming[usize::from(successor)];
            *count -= 1;
            if *count == 0 {
                ready.push(successor);
            }
        }
    }
    if visited != function.blocks.len() || returns == 0 {
        return Err("event expression control flow must be acyclic and return a value".into());
    }
    Ok(definition)
}

#[cfg(test)]
#[test]
fn buffered_plan_identity_preserves_origins_and_real_bits() {
    for count in [1, 64] {
        let mut source = "module tb;\n".to_owned();
        for index in 0..count {
            source.push_str(&format!("real r{index}; initial r{index} = 1.25;\n"));
        }
        source.push_str("endmodule\n");
        let mut plan = crate::VerilogACompiler::new(crate::CompilerOptions::default())
            .compile_canonical_ir(&source)
            .unwrap()
            .digital;
        assert_eq!(plan.processes.len(), count);
        let original = plan.content_identity;
        assert_eq!(original, plan.hash_fields(0).unwrap());
        assert_eq!(original, plan.hash_fields(16 * 1024).unwrap());

        plan = plan
            .locate_sources(|_| {
                Some(DigitalSourceLine {
                    file: "moved/tb.v".into(),
                    line: 7,
                })
            })
            .unwrap();
        assert_ne!(original, plan.content_identity);
        assert_eq!(plan.content_identity, plan.hash_fields(0).unwrap());
        assert_eq!(plan.content_identity, plan.hash_fields(16 * 1024).unwrap());

        // Both NaNs serialize as JSON null. Only the exact real suffix differs.
        let mut hashes = Vec::new();
        for payload in [1, 2] {
            let value = plan.processes[0]
                .function
                .values
                .iter_mut()
                .find(|value| matches!(value.kind, CfgValueKind::RealConstant(_)))
                .unwrap();
            value.kind =
                CfgValueKind::RealConstant(f64::from_bits(0x7ff8_0000_0000_0000 | payload));
            let hash = plan.hash_fields(0).unwrap();
            assert_eq!(hash, plan.hash_fields(16 * 1024).unwrap());
            hashes.push(hash);
        }
        assert_ne!(hashes[0], hashes[1]);
    }
}
