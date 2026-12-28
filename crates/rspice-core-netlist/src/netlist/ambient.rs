//! A caller can select the ambient after parsing. Only a root that actually
//! consumed the automatic TEMP, TEMPER or VT needs its eager values rebound.
//! Use the reading taken at parse time, including its seed and expanded files.

use super::*;
use std::cell::Cell;
use std::fmt::{self, Write};
use std::sync::{Arc, Weak};

thread_local! {
    static READ: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn read() {
    READ.set(true);
}

/// Parser scopes and their temporary parameter contexts share this probe.
/// A nested parse restores the enclosing probe even on cancellation.
pub(super) struct Probe(bool);

impl Drop for Probe {
    fn drop(&mut self) {
        READ.set(self.0);
    }
}

pub(super) type Binding = Weak<dyn Send + Sync + std::panic::RefUnwindSafe>;
pub(super) type Bindings = [Option<Binding>; 10];

#[derive(Debug)]
pub(super) struct Reading {
    options: NetlistParseOptions,
    kelvin: Value,
    bindings: Bindings,
    parsed_statistics: bool,
    stamp: blake3::Hash,
}

impl Probe {
    pub(super) fn begin() -> Self {
        Self(READ.replace(false))
    }

    pub(super) fn finish(
        self,
        root: &mut Netlist,
        options: NetlistParseOptions,
        overrides: &[ParameterOverride],
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        // Study rows already carry their own binding plan.
        if READ.get()
            && overrides.is_empty()
            && !options.default_temperature.is_some_and(|t| t.fixed)
        {
            let parsed_statistics = root.spectre_statistics != Default::default();
            root.ambient = Some(Arc::new(Reading {
                options,
                parsed_statistics,
                bindings: root.params.ambient_bindings(),
                kelvin: root
                    .options
                    .temp
                    .map(crate::constants::celsius_to_kelvin)
                    .unwrap_or(crate::constants::TEMP_REFERENCE),
                stamp: stamp(root, parsed_statistics, abort)?,
            }));
        }
        Ok(())
    }
}

/// Plain passives dominate large decks. Encode their numeric values and
/// terminals directly. 0xff separates UTF-8 fields and cannot occur in the
/// formatted representation used for the other elements.
fn stamp_passive(hash: &mut blake3::Hasher, element: &Element) -> bool {
    let [positive, negative] = &element.nodes[..] else {
        return false;
    };
    if element.provenance != ElementProvenance::Authored {
        return false;
    }
    let (kind, value, expression) = match &element.kind {
        ElementKind::Resistor {
            value,
            value_expr,
            model: None,
            instance_params,
            deferred_params,
        } if instance_params.is_empty() && deferred_params.is_empty() => (b'R', value, value_expr),
        ElementKind::Capacitor {
            value,
            value_expr,
            initial_voltage: None,
            model: None,
            instance_params,
            deferred_params,
        } if instance_params.is_empty() && deferred_params.is_empty() => (b'C', value, value_expr),
        ElementKind::Inductor {
            value,
            value_expr,
            initial_current: None,
            model: None,
            instance_params,
            deferred_params,
        } if instance_params.is_empty() && deferred_params.is_empty() => (b'L', value, value_expr),
        _ => return false,
    };
    hash.update(&[0xff, kind, u8::from(expression.is_some())]);
    hash.update(&value.to_le_bytes());
    for field in [&element.name, positive, negative]
        .into_iter()
        .chain(expression)
    {
        hash.update(field.as_bytes());
        hash.update(&[0xff]);
    }
    true
}

struct Digest<'a> {
    abort: &'a dyn AbortSignal,
    hash: blake3::Hasher,
    written: usize,
}
impl Write for Digest<'_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.written += value.len();
        if self.written >= 8192 {
            self.written = 0;
            if self.abort.is_aborted() {
                return Err(fmt::Error);
            }
        }
        self.hash.update(value.as_bytes());
        Ok(())
    }
}
fn fingerprint(
    item: &impl fmt::Debug,
    abort: &dyn AbortSignal,
) -> Result<blake3::Hash, ParseWithAbortError> {
    let mut digest = Digest {
        abort,
        hash: blake3::Hasher::new(),
        written: 0,
    };
    write!(digest, "{item:?}").map_err(|_| ParseWithAbortError::Aborted)?;
    Ok(digest.hash.finalize())
}

/// Electrical fields remain publicly editable. Stream the guard without
/// allocating a full-deck string or observing any swept parameter reads.
fn stamp(
    root: &Netlist,
    parsed_statistics: bool,
    abort: &dyn AbortSignal,
) -> Result<blake3::Hash, ParseWithAbortError> {
    let mut digest = Digest {
        abort,
        hash: blake3::Hasher::new(),
        written: 0,
    };
    if let Some(source) = &root.source_text {
        digest.hash.update(&source.len().to_le_bytes());
        for chunk in source.as_bytes().chunks(8192) {
            ensure_parse_not_aborted(abort)?;
            digest.hash.update(chunk);
        }
    }
    for (index, element) in root.elements.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        if !stamp_passive(&mut digest.hash, element) {
            write!(digest, "{element:?}").map_err(|_| ParseWithAbortError::Aborted)?;
        }
    }
    write!(
        digest,
        "{:?}{:?}",
        (
            &root.source_path,
            &root.models,
            &root.subcircuits,
            root.params.ambient_policy(),
            &root.options,
            &root.global_nodes,
            &root.initial_conditions,
            &root.device_initial_conditions,
            &root.node_sets,
            &root.bias_files
        ),
        (
            parsed_statistics.then_some(&root.spectre_statistics),
            &root.veriloga_includes,
            &root.connect_rules,
            &root.spef_includes,
            &root.wave_files,
            &root.vector_files,
            &root.analyses,
            &root.measurements,
            &root.assertions
        )
    )
    .map_err(|_| ParseWithAbortError::Aborted)?;
    Ok(digest.hash.finalize())
}

impl Netlist {
    /// Whether the parser deferred values for a statistical plan, even if
    /// the caller subsequently cleared the plan.
    #[doc(hidden)]
    #[inline]
    pub fn has_bound_statistics(&self) -> bool {
        self.bound_statistics.is_some()
    }

    /// A host may change the statistical variables after parsing.
    /// Read with the original and current names in scope, using the same bytes,
    /// parameter overrides and seed. The caller applies the live overlays to
    /// both before comparing them.
    #[doc(hidden)]
    pub fn attached_statistics_readings(
        &self,
        limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Option<[Box<Self>; 2]>, ParseWithAbortError> {
        let current = &self.spectre_statistics;
        if self.bound_statistics.is_none() && current.variations.is_empty() {
            return Ok(None);
        }
        let empty = SpectreStatisticsPlan::default();
        let previous = self.bound_statistics.as_deref().unwrap_or(&empty);
        // A spread or seed changes the draw, but leaves the same expressions
        // deferred. Only compare fields consulted while binding the cards.
        if previous.variations.len() == current.variations.len()
            && previous
                .variations
                .iter()
                .zip(&current.variations)
                .all(|(a, b)| a.parameter.eq_ignore_ascii_case(&b.parameter))
            && previous.model_variations == current.model_variations
            && previous.trial.is_some_and(|trial| trial.mismatch)
                == current.trial.is_some_and(|trial| trial.mismatch)
        {
            return Ok(None);
        }
        let Some(input) = self.source_text.as_deref() else {
            return Ok(None);
        };
        ensure_parse_not_aborted(abort)?;
        let (options, overrides) =
            self.replay_bindings(&self.ast_overlay.parameters, None, None, limits);
        Ok(Some([
            self.replay_cached(input, options, &overrides, Some(previous), abort)?,
            self.replay_cached(
                input,
                options,
                &overrides,
                Some(&self.spectre_statistics),
                abort,
            )?,
        ]))
    }

    /// Restore only cards that the plan would have kept as expressions.
    /// Unrelated typed edits and the caller's statistical coordinate survive.
    #[doc(hidden)]
    pub fn bind_attached_statistics(
        &self,
        [plain, bound]: [Box<Self>; 2],
        abort: &dyn AbortSignal,
    ) -> Result<Box<Self>, ParseWithAbortError> {
        fn conflict() -> ParseWithAbortError {
            ParseError::Syntax {
                line: 0,
                message: "Cannot bind the attached statistics plan across edits to the same cards"
                    .into(),
            }
            .into()
        }
        fn restore<T: fmt::Debug>(
            live: &mut T,
            plain: &T,
            bound: T,
            abort: &dyn AbortSignal,
        ) -> Result<(), ParseWithAbortError> {
            let original = fingerprint(plain, abort)?;
            let replacement = fingerprint(&bound, abort)?;
            if original != replacement {
                let current = fingerprint(live, abort)?;
                if current != original && current != replacement {
                    return Err(conflict());
                }
                *live = bound;
            }
            Ok(())
        }
        ensure_parse_not_aborted(abort)?;
        let mut next = Box::new(self.clone());
        if plain.elements.len() != bound.elements.len() || plain.models.len() != bound.models.len()
        {
            return Err(conflict());
        }
        next.bound_statistics = bound.bound_statistics;
        next.params
            .take_statistical_bindings(&plain.params, bound.params);
        for (index, (before, after)) in plain.elements.iter().zip(bound.elements).enumerate() {
            poll_parse_abort(abort, index)?;
            if before.name != after.name || before.nodes != after.nodes {
                return Err(conflict());
            }
            if let Some(live) = next
                .elements
                .get_mut(index)
                .filter(|live| live.name == before.name)
            {
                restore(&mut live.kind, &before.kind, after.kind, abort)?;
            } else if fingerprint(&before.kind, abort)? != fingerprint(&after.kind, abort)? {
                return Err(conflict());
            }
        }
        // Subcircuit cards already defer their values until instance
        // elaboration. Restore eagerly read model cards at the root only.
        for (index, (before, after)) in plain.models.iter().zip(bound.models).enumerate() {
            poll_parse_abort(abort, index)?;
            if let Some(live) = next
                .models
                .get_mut(index)
                .filter(|live| live.name == before.name)
            {
                restore(live, before, after, abort)?;
            } else if fingerprint(before, abort)? != fingerprint(&after, abort)? {
                return Err(conflict());
            }
        }
        Ok(next)
    }

    /// Ambient in kelvins of the root parser's eager readings, if any.
    #[doc(hidden)]
    pub fn eager_temperature_kelvin(&self) -> Option<Value> {
        self.ambient.as_ref().map(|reading| reading.kelvin)
    }

    /// Retarget a root without reading the filesystem or discarding typed edits.
    #[doc(hidden)]
    pub fn replay_ambient_with_abort(
        &self,
        fixed: Option<Value>,
        fallback: Option<DefaultTemperature>,
        limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Box<Self>, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let refusal = |detail: &str| ParseError::Syntax {
            line: 0,
            message: format!(
                "Cannot change eager TEMP values {detail}. Select the temperature before parsing the deck."
            ),
        };
        let (Some(reading), Some(input)) = (&self.ambient, &self.source_text) else {
            return Err(refusal("without the parsed source").into());
        };
        let unchanged = reading
            .bindings
            .iter()
            .zip(self.params.ambient_bindings())
            .all(|(original, current)| match (original, current) {
                (None, None) => true,
                (Some(original), Some(current)) => Weak::ptr_eq(original, &current),
                _ => false,
            });
        if !unchanged || reading.stamp != stamp(self, reading.parsed_statistics, abort)? {
            return Err(refusal("after the parsed deck has been edited").into());
        }
        // A host can attach a plan to a plain deck and select a trial
        // after parsing. The root text cannot reconstruct those inputs.
        let restore_statistics = |next: &mut Self| -> Result<(), ParseWithAbortError> {
            if !reading.parsed_statistics && self.spectre_statistics != Default::default() {
                if next.spectre_statistics != Default::default()
                    && next.spectre_statistics != self.spectre_statistics
                {
                    return Err(refusal("across conflicting statistics plans").into());
                }
                next.spectre_statistics.clone_from(&self.spectre_statistics);
            }
            next.spectre_statistical_coordinate
                .clone_from(&self.spectre_statistical_coordinate);
            next.spectre_mismatch_override
                .clone_from(&self.spectre_mismatch_override);
            next.tolerance_trial = self.tolerance_trial;
            Ok(())
        };
        let mut options = reading.options;
        options.resource_limits = limits;
        options.default_temperature = fixed
            .map(DefaultTemperature::fixed_for_run)
            .transpose()?
            .or(options.default_temperature)
            .or(fallback);
        let statistics = (!reading.parsed_statistics
            && !self.spectre_statistics.variations.is_empty())
        .then_some(&self.spectre_statistics);
        let mut next = self.replay_cached(input, options, &[], statistics, abort)?;
        restore_statistics(&mut next)?;
        Ok(next)
    }

    pub(super) fn replay_cached(
        &self,
        input: &str,
        options: NetlistParseOptions,
        overrides: &[ParameterOverride],
        statistics: Option<&SpectreStatisticsPlan>,
        abort: &dyn AbortSignal,
    ) -> Result<Box<Self>, ParseWithAbortError> {
        Self::enforce_root_source_limits_with_abort(input, options.resource_limits, abort)?;
        let (Some(source), Some(path)) = (&self.replay_source, &self.source_path) else {
            return Self::parse_with_parameter_overrides_and_abort(
                input, options, overrides, statistics, abort,
            )
            .map(Box::new);
        };
        // The stored expansion owns the include and .lib bytes. A second
        // resolution of external data after parsing could yield different data.
        source.bytes.ensure(options.resource_limits)?;
        let mut next = Box::new(Self::parse_read_source_with_abort(
            source, options, overrides, statistics, abort,
        )?);
        if !next.spef_includes.is_empty()
            || !next.veriloga_includes.is_empty()
            || !next.bias_files.loads.is_empty()
            || !next.nport_files().is_empty()
            || next.device_initial_conditions.as_ref().is_some_and(|card| {
                matches!(card.source, DeviceInitialConditionSource::File { .. })
            })
        {
            return Err(ParseError::Syntax {
                line: 0,
                message: "Cannot rebind the parsed deck without resolving external files again"
                    .into(),
            }
            .into());
        }
        next.normalize_model_string_paths_with_abort(path, abort)?;
        next.normalize_source_file_paths_with_abort(path, abort)?;
        next.normalize_measure_file_paths_with_abort(path, abort)?;
        next.normalize_vector_file_paths(path);
        next.source_text.clone_from(&self.source_text);
        next.source_path.clone_from(&self.source_path);
        next.replay_context.clone_from(&self.replay_context);
        next.replay_source.clone_from(&self.replay_source);
        next.included_source_paths
            .clone_from(&self.included_source_paths);
        next.resolved_includes.clone_from(&self.resolved_includes);
        Ok(next)
    }
}
