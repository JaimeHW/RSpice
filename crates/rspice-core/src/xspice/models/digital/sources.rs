use super::*;
use crate::Value;
use crate::xspice::{CmError, EvaluationPhase, data_file};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

//=============================================================================
// Digital Source
//=============================================================================

/// Digital stimulus source from file
#[derive(Debug, Default)]
pub struct DigitalSource;

pub(super) const D_SOURCE_NO_ROW: i64 = -1;
const D_SOURCE_BEFORE_FIRST_ROW: i64 = -2;
pub(super) const D_SOURCE_EMITTED_ROW: usize = 0;
pub(super) const D_SOURCE_SCHEDULED_ROW: usize = 1;
const D_SOURCE_ROWS_RESOURCE: &str = "xspice.d_source.rows";
const D_STATE_TABLE_RESOURCE: &str = "xspice.d_state.table";

#[derive(Debug, Clone)]
pub(super) struct DSourceRow {
    pub(super) time: Value,
}

/// A stimulus as rows of output values, each from its own time: d_source's
/// file, or a PSpice STIM program expanded.
#[derive(Debug, Clone)]
pub(super) struct DSourceRows {
    pub(super) width: usize,
    pub(super) rows: Vec<DSourceRow>,
    pub(super) values: Vec<DigitalValue>,
}

impl DSourceRows {
    /// Test-only: production walks rows by index against the cached row count.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn first(&self) -> Option<&DSourceRow> {
        self.rows.first()
    }

    pub(super) fn row_values(&self, index: usize) -> &[DigitalValue] {
        let start = index * self.width;
        &self.values[start..start + self.width]
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.rows
                    .capacity()
                    .saturating_mul(std::mem::size_of::<DSourceRow>()),
            )
            .saturating_add(
                self.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<DigitalValue>()),
            )
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct DSourceCacheKey {
    input_file: String,
    width: usize,
    len: u64,
    modified_nanos: u128,
    content_hash: u64,
    virtual_file: bool,
}

impl DSourceCacheKey {
    fn stamp(&self) -> data_file::DataFileStamp {
        data_file::DataFileStamp {
            len: self.len,
            modified_nanos: self.modified_nanos,
            content_hash: self.content_hash,
            virtual_file: self.virtual_file,
        }
    }
}

/// Limits enforced by the digital file loaders, including on cache hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DigitalFileLimits {
    bytes: usize,
    values: usize,
    cache_bytes: usize,
}

impl From<crate::resource::ResourceLimits> for DigitalFileLimits {
    fn from(limits: crate::resource::ResourceLimits) -> Self {
        Self {
            bytes: limits.max_external_data_bytes,
            values: limits.max_external_data_values,
            cache_bytes: limits.max_shared_cache_bytes,
        }
    }
}

#[derive(Debug, Clone)]
struct DSourceRowsResource {
    revision: Option<u64>,
    limits: DigitalFileLimits,
    width: usize,
    virtual_stamp: Option<data_file::DataFileStamp>,
    rows: Option<Arc<DSourceRows>>,
}

#[derive(Debug, Default)]
struct DSourceCache {
    virtual_epoch: u64,
    entries: crate::resource::BoundedCache<DSourceCacheKey, Arc<DSourceRows>>,
}

impl DSourceCache {
    fn with_entries<R>(
        &mut self,
        operation: impl FnOnce(
            &mut crate::resource::BoundedCache<DSourceCacheKey, Arc<DSourceRows>>,
            &data_file::VirtualDataFileSnapshot<'_>,
        ) -> R,
    ) -> R {
        let virtual_epoch = &mut self.virtual_epoch;
        let entries = &mut self.entries;
        data_file::with_virtual_data_file_snapshot(|snapshot| {
            if snapshot.sync_epoch(virtual_epoch) {
                entries.retain(|key, _| {
                    !key.virtual_file || snapshot.contains(&key.input_file, key.stamp())
                });
            }
            operation(entries, snapshot)
        })
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.virtual_epoch = data_file::virtual_data_file_epoch();
    }
}

fn d_source_cache() -> &'static Mutex<DSourceCache> {
    static CACHE: OnceLock<Mutex<DSourceCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DSourceCache::default()))
}

fn lock_d_source_cache() -> MutexGuard<'static, DSourceCache> {
    d_source_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn d_source_cache_entry_bytes(key: &DSourceCacheKey, rows: &DSourceRows) -> usize {
    crate::resource::estimated_cache_entry_bytes::<DSourceCacheKey, Arc<DSourceRows>>(
        key.input_file.len(),
        rows.retained_bytes(),
    )
}

fn d_source_error(input_file: &str, line: usize, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!(
        "d_source input_file '{}' line {}: {}",
        input_file,
        line,
        message.into()
    ))
}

fn d_source_file_error(input_file: &str, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!(
        "d_source input_file '{}': {}",
        input_file,
        message.into()
    ))
}

fn d_source_width_error(input_file: &str, width: usize, message: impl Into<String>) -> CmError {
    d_source_file_error(
        input_file,
        format!(
            "output vector width {width} is too large: {}",
            message.into()
        ),
    )
}

fn d_source_expected_tokens(input_file: &str, width: usize) -> CmResult<usize> {
    width
        .checked_add(1)
        .ok_or_else(|| d_source_width_error(input_file, width, "token count overflows usize"))
}

fn reserve_d_source_tokens(
    input_file: &str,
    width: usize,
    tokens: &mut Vec<&str>,
    value_limit: usize,
) -> Result<usize, DSourceParseError> {
    let expected = d_source_expected_tokens(input_file, width)?;
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataValues,
        expected,
        value_limit,
    )?;
    tokens.try_reserve_exact(expected).map_err(|err| {
        d_source_width_error(
            input_file,
            width,
            format!("unable to reserve {expected} row tokens: {err}"),
        )
    })?;
    Ok(expected)
}

fn reserve_d_source_row(
    input_file: &str,
    line: usize,
    width: usize,
    rows: &mut Vec<DSourceRow>,
    values: &mut Vec<DigitalValue>,
) -> CmResult<()> {
    rows.try_reserve_exact(1)
        .map_err(|err| d_source_error(input_file, line, format!("unable to reserve row: {err}")))?;
    values.try_reserve_exact(width).map_err(|err| {
        d_source_error(
            input_file,
            line,
            format!("unable to reserve {width} row values: {err}"),
        )
    })
}

fn d_source_cache_key(
    input_file: &str,
    width: usize,
    stamp: data_file::DataFileStamp,
) -> DSourceCacheKey {
    DSourceCacheKey {
        input_file: input_file.to_string(),
        width,
        len: stamp.len,
        modified_nanos: stamp.modified_nanos,
        content_hash: stamp.content_hash,
        virtual_file: stamp.virtual_file,
    }
}

fn is_digital_table_data_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && !trimmed.starts_with('*')
        && !trimmed.starts_with('#')
        && !trimmed.starts_with(';')
        && !trimmed.starts_with('$')
}

fn digital_table_tokens(line: &str) -> impl Iterator<Item = &str> {
    let uncommented = line.split(['#', ';', '$']).next().unwrap_or(line);
    uncommented
        .split(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '=' | '(' | ')' | ','))
        .filter(|token| !token.is_empty())
}

fn tokenize_digital_table_line_bounded<'line>(
    line: &'line str,
    tokens: &mut Vec<&'line str>,
    maximum: usize,
) -> Result<(), std::collections::TryReserveError> {
    tokens.clear();
    for token in digital_table_tokens(line).take(maximum.saturating_add(1)) {
        tokens.try_reserve(1)?;
        tokens.push(token);
    }
    Ok(())
}

#[cfg(test)]
fn tokenize_digital_table_line<'line>(line: &'line str, tokens: &mut Vec<&'line str>) {
    tokens.clear();
    tokens.extend(digital_table_tokens(line));
}

fn digital_table_output_code(token: &str) -> Option<i64> {
    let bytes = token.as_bytes();
    if bytes.len() != 2 {
        return None;
    }
    let state = bytes[0];
    let strength = bytes[1];
    let state_code = match state {
        b'0' => 0,
        b'1' => 1,
        b'u' | b'U' => 2,
        _ => return None,
    };
    let strength_offset = match strength {
        b's' | b'S' => 0,
        b'r' | b'R' => 3,
        b'z' | b'Z' => 6,
        b'u' | b'U' => 9,
        _ => return None,
    };
    Some(strength_offset + state_code)
}

fn digital_table_output_from_code(code: i64) -> Option<DigitalValue> {
    match code {
        0 => Some(DigitalValue::new(
            DigitalState::Zero,
            DigitalStrength::Strong,
        )),
        1 => Some(DigitalValue::new(
            DigitalState::One,
            DigitalStrength::Strong,
        )),
        2 => Some(DigitalValue::new(
            DigitalState::Unknown,
            DigitalStrength::Strong,
        )),
        3 => Some(DigitalValue::new(
            DigitalState::ZeroR,
            DigitalStrength::Resistive,
        )),
        4 => Some(DigitalValue::new(
            DigitalState::OneR,
            DigitalStrength::Resistive,
        )),
        5 => Some(DigitalValue::new(
            DigitalState::UnknownR,
            DigitalStrength::Resistive,
        )),
        6 => Some(DigitalValue::new(
            DigitalState::ZeroZ,
            DigitalStrength::HighZ,
        )),
        7 => Some(DigitalValue::new(
            DigitalState::OneZ,
            DigitalStrength::HighZ,
        )),
        8 => Some(DigitalValue::new(
            DigitalState::UnknownZ,
            DigitalStrength::HighZ,
        )),
        9 => Some(DigitalValue::new(
            DigitalState::Zero,
            DigitalStrength::Undetermined,
        )),
        10 => Some(DigitalValue::new(
            DigitalState::One,
            DigitalStrength::Undetermined,
        )),
        11 => Some(DigitalValue::new(
            DigitalState::Unknown,
            DigitalStrength::Undetermined,
        )),
        _ => None,
    }
}

fn parse_d_source_token(input_file: &str, line: usize, token: &str) -> CmResult<DigitalValue> {
    let Some(code) = digital_table_output_code(token) else {
        return Err(d_source_error(
            input_file,
            line,
            format!("invalid digital token '{token}'"),
        ));
    };
    Ok(digital_table_output_from_code(code).expect("valid digital output code"))
}

/// Test-only unlimited variant; production parses through
/// `parse_d_source_contents_limited` with the run's resource limits.
#[cfg(test)]
fn parse_d_source_contents(
    input_file: &str,
    width: usize,
    contents: &str,
) -> CmResult<DSourceRows> {
    parse_d_source_contents_limited(
        input_file,
        width,
        contents,
        crate::resource::ResourceLimits::default().max_external_data_values,
    )
    .map_err(|error| error.into_cm_error(input_file))
}

#[derive(Debug)]
enum DSourceParseError {
    Model(CmError),
    Resource(crate::resource::ResourceLimitError),
}

impl DSourceParseError {
    /// Test-only: production callers map the variants where they already hold
    /// the file-scoped error context.
    #[cfg(test)]
    fn into_cm_error(self, input_file: &str) -> CmError {
        match self {
            Self::Model(error) => error,
            Self::Resource(error) => d_source_file_error(input_file, error.to_string()),
        }
    }
}

impl From<CmError> for DSourceParseError {
    fn from(error: CmError) -> Self {
        Self::Model(error)
    }
}

impl From<crate::resource::ResourceLimitError> for DSourceParseError {
    fn from(error: crate::resource::ResourceLimitError) -> Self {
        Self::Resource(error)
    }
}

fn parse_d_source_contents_limited(
    input_file: &str,
    width: usize,
    contents: &str,
    value_limit: usize,
) -> Result<DSourceRows, DSourceParseError> {
    let mut rows = Vec::new();
    let mut values = Vec::new();
    let mut previous_time = None;
    let mut tokens = Vec::new();
    let expected = reserve_d_source_tokens(input_file, width, &mut tokens, value_limit)?;

    for (line_idx, line) in contents.lines().enumerate() {
        let line_no = line_idx + 1;
        if !is_digital_table_data_line(line) {
            continue;
        }

        tokenize_digital_table_line_bounded(line, &mut tokens, expected).map_err(|error| {
            d_source_error(
                input_file,
                line_no,
                format!("unable to reserve row token: {error}"),
            )
        })?;
        if tokens.len() != expected {
            return Err(d_source_error(
                input_file,
                line_no,
                format!(
                    "expected {} token(s) for width {}, got {}",
                    expected,
                    width,
                    tokens.len()
                ),
            )
            .into());
        }

        let time = data_file::parse_ngspice_spice_value(tokens[0]);
        if !time.is_finite() {
            return Err(d_source_error(
                input_file,
                line_no,
                format!("time must be finite, got {}", tokens[0]),
            )
            .into());
        }
        if let Some(previous_time) = previous_time
            && time <= previous_time
        {
            return Err(d_source_error(
                input_file,
                line_no,
                "time values must increase monotonically",
            )
            .into());
        }
        previous_time = Some(time);

        let requested_values = rows
            .len()
            .saturating_add(1)
            .saturating_add(values.len())
            .saturating_add(width);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            requested_values,
            value_limit,
        )?;
        reserve_d_source_row(input_file, line_no, width, &mut rows, &mut values)?;
        for token in &tokens[1..] {
            values.push(parse_d_source_token(input_file, line_no, token)?);
        }
        rows.push(DSourceRow { time });
    }

    if rows.is_empty() {
        return Err(d_source_file_error(input_file, "contains no stimulus rows").into());
    }

    Ok(DSourceRows {
        width,
        rows,
        values,
    })
}

/// Test-only unlimited variant; production loads through
/// `load_d_source_rows_limited` with the run's resource limits.
#[cfg(test)]
fn load_d_source_rows(
    input_file: &str,
    width: usize,
) -> (
    Option<data_file::DataFileStamp>,
    CmResult<Option<Arc<DSourceRows>>>,
) {
    load_d_source_rows_limited(
        input_file,
        width,
        crate::resource::ResourceLimits::default(),
    )
}

fn load_d_source_rows_limited(
    input_file: &str,
    width: usize,
    resource_limits: crate::resource::ResourceLimits,
) -> (
    Option<data_file::DataFileStamp>,
    CmResult<Option<Arc<DSourceRows>>>,
) {
    let (contents, stamp) = match data_file::read_to_string_with_stamp_limited(
        input_file,
        resource_limits.max_external_data_bytes,
    ) {
        Ok(file) => file,
        Err(err) => return (None, Err(d_source_file_error(input_file, err))),
    };
    let virtual_stamp = data_file::loaded_virtual_data_file_stamp(stamp);
    let key = d_source_cache_key(input_file, width, stamp);

    {
        let mut guard = lock_d_source_cache();
        let cached = guard.with_entries(|entries, snapshot| {
            entries.enforce_limit(resource_limits.max_shared_cache_bytes);
            if key.virtual_file && !snapshot.contains(&key.input_file, key.stamp()) {
                None
            } else {
                entries.get_cloned(&key)
            }
        });
        if let Some(rows) = cached {
            let retained_values = rows.rows.len().saturating_add(rows.values.len());
            if let Err(error) = crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataValues,
                retained_values,
                resource_limits.max_external_data_values,
            ) {
                return (
                    virtual_stamp,
                    Err(d_source_file_error(input_file, error.to_string())),
                );
            }
            return (virtual_stamp, Ok(Some(rows)));
        }
    }

    let rows = match parse_d_source_contents_limited(
        input_file,
        width,
        &contents,
        resource_limits.max_external_data_values,
    ) {
        Ok(rows) => Arc::new(rows),
        Err(DSourceParseError::Model(err)) => {
            log::warn!("{err}; disabling d_source instance");
            return (virtual_stamp, Ok(None));
        }
        Err(DSourceParseError::Resource(error)) => {
            return (
                virtual_stamp,
                Err(d_source_file_error(input_file, error.to_string())),
            );
        }
    };
    let mut guard = lock_d_source_cache();
    let retained_bytes = d_source_cache_entry_bytes(&key, &rows);
    let rows = guard.with_entries(|entries, snapshot| {
        if key.virtual_file && !snapshot.contains(&key.input_file, key.stamp()) {
            rows
        } else {
            entries.insert_or_get(
                key,
                rows,
                retained_bytes,
                resource_limits.max_shared_cache_bytes,
            )
        }
    });
    (virtual_stamp, Ok(Some(rows)))
}

fn load_d_source_rows_for_context(
    ctx: &mut CmContext,
) -> CmResult<Option<(Arc<DSourceRows>, bool)>> {
    let input_file = d_source_input_file(ctx);
    let revision = ctx.string_param_revision("input_file");
    let width = ctx.port_width("out");
    let policy = ctx.resource_limits();
    let limits = DigitalFileLimits::from(policy);
    let cached = ctx.resource::<DSourceRowsResource>(D_SOURCE_ROWS_RESOURCE);
    let matches = |old: &DSourceRowsResource, stamp| {
        old.revision == revision && old.width == width && old.virtual_stamp == stamp
    };
    if let Some(resource) = &cached
        && resource.limits == limits
        && matches(resource, data_file::virtual_data_file_stamp(input_file))
    {
        return Ok(resource.rows.clone().map(|rows| (rows, false)));
    }

    let (virtual_stamp, load_result) = load_d_source_rows_limited(input_file, width, policy);
    let rows = load_result?;
    let replaced = cached.is_some_and(|old| !matches(&old, virtual_stamp));
    if !replaced || ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_resource(
            D_SOURCE_ROWS_RESOURCE,
            Arc::new(DSourceRowsResource {
                revision,
                limits,
                width,
                virtual_stamp,
                rows: rows.clone(),
            }),
        );
    }
    Ok(rows.map(|rows| (rows, replaced)))
}

/// Where the row search starts: past the row last emitted, if the clock has
/// reached it.
fn d_source_scan_start(rows: &[DSourceRow], ctx: &CmContext, emitted_row: i64) -> usize {
    let Some(index) = usize::try_from(emitted_row)
        .ok()
        .filter(|&index| index < rows.len())
    else {
        return 0;
    };

    if ctx.is_due(rows[index].time) {
        index.saturating_add(1)
    } else {
        0
    }
}

/// The row in force at the current instant and the one after it. A row the
/// clock is within the landing window of is in force
/// ([`CmContext::is_due`]); it is emitted at its own time either way.
pub(super) fn d_source_row_indices(
    rows: &[DSourceRow],
    ctx: &CmContext,
    emitted_row: i64,
) -> (Option<usize>, Option<usize>) {
    let start = d_source_scan_start(rows, ctx, emitted_row);
    let upper = rows[start..].partition_point(|row| ctx.is_due(row.time));
    let next = start + upper;
    (next.checked_sub(1), (next < rows.len()).then_some(next))
}

/// The step may land early or cross several changes at once, especially
/// just after a checkpoint. On a forward step every unseen change since
/// the last accepted point is due. On startup and rewind only the value in
/// force now and the future edges in the landing window are needed.
pub(super) fn due_stimulus_edges(
    ctx: &CmContext,
    emitted: i64,
    last: usize,
    at: impl Fn(usize) -> Value,
) -> std::ops::RangeInclusive<usize> {
    let forward = emitted != D_SOURCE_NO_ROW && emitted < last as i64;
    let mut first = last;
    while first > 0
        && (first - 1) as i64 != emitted
        && (at(first) > ctx.time || (forward && at(first - 1) > ctx.time_prev))
    {
        first -= 1;
    }
    first..=last
}

/// Drive `out` from `rows`: the row in force now, once the clock passes the
/// one last emitted, and the next row ahead of its time, so it lands on its
/// own instant. Before the first row the outputs are unknown. The cursors
/// are not committed during a probe that may be rolled back. Returns the
/// row this pass newly scheduled, if any. A replacement stimulus starts
/// with fresh cursors even if the new table has the same row numbers.
pub(super) fn d_source_play_rows(
    ctx: &mut CmContext,
    rows: &DSourceRows,
    replaced: bool,
) -> CmResult<Option<usize>> {
    let (emitted_row, scheduled_row) = if replaced {
        (D_SOURCE_NO_ROW, D_SOURCE_NO_ROW)
    } else {
        (
            ctx.int_state(D_SOURCE_EMITTED_ROW),
            ctx.int_state(D_SOURCE_SCHEDULED_ROW),
        )
    };
    let (active_idx, next_idx) = d_source_row_indices(&rows.rows, ctx, emitted_row);
    let origin = ctx.stimulus_time_origin();

    if let Some(idx) = active_idx {
        if emitted_row != idx as i64 {
            for edge in due_stimulus_edges(ctx, emitted_row, idx, |i| rows.rows[i].time) {
                // A rollbackable probe must still see the trial row.
                if edge as i64 != scheduled_row
                    || ctx.evaluation_phase() == EvaluationPhase::RollbackableProbe
                {
                    let mut at = rows.rows[edge].time;
                    if replaced {
                        // The new source cannot rewrite an accepted interval.
                        at = at.max(ctx.time);
                    }
                    d_source_set_output(ctx, rows.row_values(edge), at - origin);
                }
            }
            d_source_set_row_state(ctx, D_SOURCE_EMITTED_ROW, idx as i64);
        }
    } else if emitted_row != D_SOURCE_BEFORE_FIRST_ROW {
        d_source_set_unknown_output(ctx, rows.width)?;
        d_source_set_row_state(ctx, D_SOURCE_EMITTED_ROW, D_SOURCE_BEFORE_FIRST_ROW);
    }

    let mut scheduled = None;
    if let Some(idx) = next_idx {
        if scheduled_row != idx as i64 {
            let row = &rows.rows[idx];
            d_source_set_output(ctx, rows.row_values(idx), row.time - origin);
            d_source_set_row_state(ctx, D_SOURCE_SCHEDULED_ROW, idx as i64);
            scheduled = Some(idx);
        }
    } else if replaced || scheduled_row != D_SOURCE_NO_ROW {
        d_source_set_row_state(ctx, D_SOURCE_SCHEDULED_ROW, D_SOURCE_NO_ROW);
    }
    Ok(scheduled)
}

fn d_source_set_output(ctx: &mut CmContext, values: &[DigitalValue], delay: Value) {
    if !values.is_empty() {
        ctx.set_output_digital_vector_from_slice("out", values, delay);
    }
}

fn d_source_set_row_state(ctx: &mut CmContext, index: usize, value: i64) {
    if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_int_state(index, value);
    }
}

fn d_source_set_unknown_output(ctx: &mut CmContext, width: usize) -> CmResult<()> {
    let value = DigitalValue::new(DigitalState::Unknown, DigitalStrength::Undetermined);
    let delay = ctx.time - ctx.stimulus_time_origin();
    ctx.set_output_digital_vector_from_context_fn("out", width, delay, |_, _| value)
}

fn d_source_input_file(ctx: &CmContext) -> &str {
    ctx.string_param("input_file")
        .filter(|path| !path.trim().is_empty())
        .unwrap_or("source.txt")
}

fn d_source_breakpoint_times(
    input_file: &str,
    resource_limits: crate::resource::ResourceLimits,
) -> CmResult<Vec<Value>> {
    let contents =
        data_file::read_to_string_limited(input_file, resource_limits.max_external_data_bytes)
            .map_err(|err| d_source_file_error(input_file, err))?;
    let mut times = Vec::new();
    for line in contents
        .lines()
        .filter(|line| is_digital_table_data_line(line))
    {
        if let Some(time_token) = digital_table_tokens(line).next() {
            let time = data_file::parse_ngspice_spice_value(time_token);
            if time.is_finite() {
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ExternalDataValues,
                    times.len().saturating_add(1),
                    resource_limits.max_external_data_values,
                )
                .map_err(|error| d_source_file_error(input_file, error.to_string()))?;
                times.try_reserve(1).map_err(|error| {
                    d_source_file_error(
                        input_file,
                        format!("unable to reserve breakpoint time: {error}"),
                    )
                })?;
                times.push(time);
            }
        }
    }
    Ok(times)
}

impl CodeModel for DigitalSource {
    fn checkpoint_support(&self, _ctx: &CmContext) -> crate::xspice::XspiceCheckpointSupport {
        crate::xspice::XspiceCheckpointSupport::unsupported(
            "external d_source stimulus rows are not checkpointed",
        )
    }

    fn input_data_file_parameters(&self) -> &[crate::xspice::InputDataFileParameter] {
        &[crate::xspice::InputDataFileParameter {
            name: "input_file",
            trim: false,
            empty_uses_default: true,
        }]
    }

    fn name(&self) -> &str {
        "d_source"
    }
    fn description(&self) -> &str {
        "Digital stimulus from file"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| vec![PortSpec::vector_output("out", PortType::Digital)])
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::string("input_file", "source.txt"),
                ParamSpec::real("input_load", 1e-12),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_int_states(2);
        ctx.set_int_state(D_SOURCE_EMITTED_ROW, D_SOURCE_NO_ROW);
        ctx.set_int_state(D_SOURCE_SCHEDULED_ROW, D_SOURCE_NO_ROW);
        Ok(())
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Some((rows, replaced)) = load_d_source_rows_for_context(ctx)? else {
            return Ok(());
        };
        if rows.first().is_some_and(|row| row.time < 0.0) {
            if replaced || ctx.int_state(D_SOURCE_EMITTED_ROW) != D_SOURCE_BEFORE_FIRST_ROW {
                d_source_set_unknown_output(ctx, rows.width)?;
                d_source_set_row_state(ctx, D_SOURCE_EMITTED_ROW, D_SOURCE_BEFORE_FIRST_ROW);
            }
            d_source_set_row_state(ctx, D_SOURCE_SCHEDULED_ROW, D_SOURCE_NO_ROW);
            return Ok(());
        }
        d_source_play_rows(ctx, &rows, replaced)?;
        Ok(())
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        d_source_breakpoint_times(d_source_input_file(ctx), ctx.resource_limits())
    }
}

/// Digital state machine
#[derive(Debug, Default)]
pub struct DigitalStateMachine;

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct DStateCacheKey {
    state_file: String,
    input_width: usize,
    output_width: usize,
    len: u64,
    modified_nanos: u128,
    content_hash: u64,
    virtual_file: bool,
}

impl DStateCacheKey {
    fn stamp(&self) -> data_file::DataFileStamp {
        data_file::DataFileStamp {
            len: self.len,
            modified_nanos: self.modified_nanos,
            content_hash: self.content_hash,
            virtual_file: self.virtual_file,
        }
    }
}

#[derive(Debug, Clone)]
struct DStateTableResource {
    revision: Option<u64>,
    limits: DigitalFileLimits,
    input_width: usize,
    output_width: usize,
    virtual_stamp: Option<data_file::DataFileStamp>,
    table: Option<Arc<DStateTable>>,
}

#[derive(Debug, Clone)]
struct DStateTransition {
    state: i64,
    wide_inputs: Option<Vec<Option<bool>>>,
    input_mask: u64,
    input_bits: u64,
    next_state: i64,
}

#[derive(Debug, Clone)]
struct DStateTable {
    transitions: Vec<DStateTransition>,
    input_width: usize,
    output_width: usize,
    /// Largest value count checked while parsing and indexing this table.
    required_values: usize,
    output_values: Vec<DigitalValue>,
    state_ranges: HashMap<i64, DStateRange>,
    packed_match_index: Option<DStatePackedMatchIndex>,
}

impl DStateTable {
    fn row_outputs(&self, index: usize) -> Option<&[DigitalValue]> {
        let start = index.checked_mul(self.output_width)?;
        let end = start.checked_add(self.output_width)?;
        self.output_values.get(start..end)
    }

    fn retained_bytes(&self) -> usize {
        let wide_input_bytes = self
            .transitions
            .iter()
            .filter_map(|transition| transition.wide_inputs.as_ref())
            .map(|inputs| {
                inputs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<bool>>())
            })
            .fold(0usize, usize::saturating_add);
        let state_range_bytes = self.state_ranges.capacity().saturating_mul(
            std::mem::size_of::<i64>()
                .saturating_add(std::mem::size_of::<DStateRange>())
                .saturating_add(16),
        );
        let packed_bytes = self.packed_match_index.as_ref().map_or(0, |index| {
            let map_bytes = index.state_entries.capacity().saturating_mul(
                std::mem::size_of::<i64>()
                    .saturating_add(std::mem::size_of::<Box<[Option<usize>]>>())
                    .saturating_add(16),
            );
            index
                .state_entries
                .values()
                .map(|entries| {
                    entries
                        .len()
                        .saturating_mul(std::mem::size_of::<Option<usize>>())
                })
                .fold(map_bytes, usize::saturating_add)
                .saturating_add(
                    index
                        .missing_state_entries
                        .len()
                        .saturating_mul(std::mem::size_of::<Option<usize>>()),
                )
        });
        std::mem::size_of::<Self>()
            .saturating_add(
                self.transitions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<DStateTransition>()),
            )
            .saturating_add(wide_input_bytes)
            .saturating_add(
                self.output_values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<DigitalValue>()),
            )
            .saturating_add(state_range_bytes)
            .saturating_add(packed_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DStateRange {
    Contiguous { start: usize, end: usize },
    NonContiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DStateParseShape {
    header_len: usize,
    header_output_end: usize,
    header_input_start: usize,
    header_next_idx: usize,
    continuation_len: usize,
    continuation_next_idx: usize,
}

#[derive(Debug, Clone)]
struct DStatePackedMatchIndex {
    input_width: usize,
    state_entries: HashMap<i64, Box<[Option<usize>]>>,
    missing_state_entries: Box<[Option<usize>]>,
}

impl DStatePackedMatchIndex {
    fn known_bits_index(&self, known_mask: u64, input_bits: u64) -> Option<usize> {
        let full_mask = if self.input_width == 64 {
            u64::MAX
        } else if self.input_width == 0 {
            0
        } else {
            (1_u64 << self.input_width) - 1
        };
        ((known_mask & full_mask) == full_mask).then_some((input_bits & full_mask) as usize)
    }

    fn row_for_known_inputs(
        &self,
        state: i64,
        state_present: bool,
        known_mask: u64,
        input_bits: u64,
    ) -> Option<Option<usize>> {
        let bits = self.known_bits_index(known_mask, input_bits)?;
        let entries = if state_present {
            self.state_entries.get(&state)?
        } else {
            &self.missing_state_entries
        };
        Some(entries.get(bits).copied().flatten())
    }
}

#[derive(Debug, Default)]
struct DStateCache {
    virtual_epoch: u64,
    entries: crate::resource::BoundedCache<DStateCacheKey, Arc<DStateTable>>,
}

impl DStateCache {
    fn with_entries<R>(
        &mut self,
        operation: impl FnOnce(
            &mut crate::resource::BoundedCache<DStateCacheKey, Arc<DStateTable>>,
            &data_file::VirtualDataFileSnapshot<'_>,
        ) -> R,
    ) -> R {
        let virtual_epoch = &mut self.virtual_epoch;
        let entries = &mut self.entries;
        data_file::with_virtual_data_file_snapshot(|snapshot| {
            if snapshot.sync_epoch(virtual_epoch) {
                entries.retain(|key, _| {
                    !key.virtual_file || snapshot.contains(&key.state_file, key.stamp())
                });
            }
            operation(entries, snapshot)
        })
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.virtual_epoch = data_file::virtual_data_file_epoch();
    }
}

fn d_state_cache() -> &'static Mutex<DStateCache> {
    static CACHE: OnceLock<Mutex<DStateCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DStateCache::default()))
}

fn lock_d_state_cache() -> MutexGuard<'static, DStateCache> {
    d_state_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn d_state_cache_entry_bytes(key: &DStateCacheKey, table: &DStateTable) -> usize {
    crate::resource::estimated_cache_entry_bytes::<DStateCacheKey, Arc<DStateTable>>(
        key.state_file.len(),
        table.retained_bytes(),
    )
}

fn d_state_file_error(state_file: &str, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!(
        "d_state state_file '{}': {}",
        state_file,
        message.into()
    ))
}

fn d_state_error(state_file: &str, line: usize, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!(
        "d_state state_file '{}' line {}: {}",
        state_file,
        line,
        message.into()
    ))
}

fn d_state_shape_error(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    message: impl Into<String>,
) -> CmError {
    d_state_file_error(
        state_file,
        format!(
            "shape {input_width} inputs x {output_width} outputs is too large: {}",
            message.into()
        ),
    )
}

fn d_state_delay(ctx: &CmContext, name: &str, default: Value) -> CmResult<Value> {
    let value = ctx.param_or(name, default);
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("value must be finite, got {value}"),
        });
    }
    Ok(value)
}

fn d_state_integer_param(ctx: &CmContext, name: &str, default: Value) -> CmResult<i64> {
    let value = ctx.param_or(name, default);
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("integer value must be finite, got {value}"),
        });
    }
    Ok(value as i64)
}

fn d_state_cache_key(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    stamp: data_file::DataFileStamp,
) -> DStateCacheKey {
    DStateCacheKey {
        state_file: state_file.to_string(),
        input_width,
        output_width,
        len: stamp.len,
        modified_nanos: stamp.modified_nanos,
        content_hash: stamp.content_hash,
        virtual_file: stamp.virtual_file,
    }
}

fn parse_d_state_input_code(state_file: &str, line: usize, token: &str) -> CmResult<i64> {
    match token {
        "0" => Ok(0),
        "1" => Ok(1),
        "x" | "X" => Ok(2),
        _ => Err(d_state_error(
            state_file,
            line,
            format!("invalid input token '{token}'"),
        )),
    }
}

fn d_state_input_pattern_masks(inputs: &[Option<bool>]) -> (u64, u64) {
    if inputs.len() > 64 {
        return (0, 0);
    }

    let mut mask = 0;
    let mut bits = 0;
    for (index, input) in inputs.iter().enumerate() {
        if let Some(value) = input {
            let bit = 1_u64 << index;
            mask |= bit;
            if *value {
                bits |= bit;
            }
        }
    }
    (mask, bits)
}

const D_STATE_PACKED_INDEX_MAX_WIDTH: usize = 12;

fn d_state_packed_entries_len(input_width: usize) -> Option<usize> {
    if input_width <= D_STATE_PACKED_INDEX_MAX_WIDTH {
        Some(1_usize << input_width)
    } else {
        None
    }
}

fn d_state_full_input_mask(input_width: usize) -> u64 {
    if input_width == 64 {
        u64::MAX
    } else if input_width == 0 {
        0
    } else {
        (1_u64 << input_width) - 1
    }
}

fn d_state_fill_packed_entries(
    entries: &mut [Option<usize>],
    input_width: usize,
    row_index: usize,
    row: &DStateTransition,
) {
    if d_state_packed_entries_len(input_width).is_none() {
        return;
    };

    let full_mask = d_state_full_input_mask(input_width);
    let known_mask = row.input_mask & full_mask;
    let base_bits = row.input_bits & known_mask;
    let free_mask = full_mask & !known_mask;
    let mut free_bits = free_mask;

    loop {
        let bits = (base_bits | free_bits) as usize;
        if let Some(entry) = entries.get_mut(bits)
            && entry.is_none()
        {
            *entry = Some(row_index);
        }

        if free_bits == 0 {
            break;
        }
        free_bits = (free_bits - 1) & free_mask;
    }
}

fn d_state_build_packed_match_index(
    state_file: &str,
    transitions: &[DStateTransition],
    state_ranges: &HashMap<i64, DStateRange>,
    input_width: usize,
    charge: &mut impl FnMut(usize) -> CmResult<()>,
) -> CmResult<Option<DStatePackedMatchIndex>> {
    let Some(entry_len) = d_state_packed_entries_len(input_width) else {
        return Ok(None);
    };
    let mut state_entries = HashMap::new();
    for (&state, range) in state_ranges {
        let DStateRange::Contiguous { start, end } = *range else {
            continue;
        };
        charge(entry_len)?;
        state_entries.try_reserve(1).map_err(|error| {
            d_state_file_error(
                state_file,
                format!("unable to reserve packed state index entry: {error}"),
            )
        })?;
        let mut entries = Vec::new();
        entries.try_reserve_exact(entry_len).map_err(|error| {
            d_state_file_error(
                state_file,
                format!("unable to reserve {entry_len} packed state entries: {error}"),
            )
        })?;
        entries.resize(entry_len, None);
        for row_index in start..=end {
            let Some(row) = transitions.get(row_index) else {
                continue;
            };
            d_state_fill_packed_entries(&mut entries, input_width, row_index, row);
        }
        state_entries.insert(state, entries.into_boxed_slice());
    }

    charge(entry_len)?;
    let mut missing_state_entries = Vec::new();
    missing_state_entries
        .try_reserve_exact(entry_len)
        .map_err(|error| {
            d_state_file_error(
                state_file,
                format!("unable to reserve {entry_len} missing-state entries: {error}"),
            )
        })?;
    missing_state_entries.resize(entry_len, None);
    if let Some(row) = transitions.first() {
        d_state_fill_packed_entries(&mut missing_state_entries, input_width, 0, row);
    }

    Ok(Some(DStatePackedMatchIndex {
        input_width,
        state_entries,
        missing_state_entries: missing_state_entries.into_boxed_slice(),
    }))
}

fn parse_d_state_i64(state_file: &str, line: usize, token: &str) -> CmResult<i64> {
    let value = data_file::parse_ngspice_spice_value(token);
    if value.is_finite() {
        Ok(value as i64)
    } else {
        Err(d_state_error(
            state_file,
            line,
            format!("invalid integer '{token}'"),
        ))
    }
}

fn parse_d_state_output_code(state_file: &str, line: usize, token: &str) -> CmResult<i64> {
    if let Some(code) = digital_table_output_code(token) {
        Ok(code)
    } else {
        Err(d_state_error(
            state_file,
            line,
            format!("invalid d_state output token '{token}'"),
        ))
    }
}

fn d_state_output_from_code(code: i64) -> DigitalValue {
    digital_table_output_from_code(code).unwrap_or_else(DigitalValue::unknown)
}

fn d_state_parse_shape(
    state_file: &str,
    input_width: usize,
    output_width: usize,
) -> CmResult<DStateParseShape> {
    let header_len = output_width
        .checked_add(input_width)
        .and_then(|value| value.checked_add(3))
        .ok_or_else(|| {
            d_state_shape_error(
                state_file,
                input_width,
                output_width,
                "row width overflows usize",
            )
        })?;
    let header_output_end = 1usize.checked_add(output_width).ok_or_else(|| {
        d_state_shape_error(
            state_file,
            input_width,
            output_width,
            "output token range overflows usize",
        )
    })?;
    let header_input_start = header_output_end;
    let header_next_idx = header_len.checked_sub(1).ok_or_else(|| {
        d_state_shape_error(
            state_file,
            input_width,
            output_width,
            "header row has no next-state token",
        )
    })?;
    let continuation_len = input_width.checked_add(2).ok_or_else(|| {
        d_state_shape_error(
            state_file,
            input_width,
            output_width,
            "continuation row width overflows usize",
        )
    })?;
    let continuation_next_idx = continuation_len.checked_sub(1).ok_or_else(|| {
        d_state_shape_error(
            state_file,
            input_width,
            output_width,
            "continuation row has no next-state token",
        )
    })?;

    Ok(DStateParseShape {
        header_len,
        header_output_end,
        header_input_start,
        header_next_idx,
        continuation_len,
        continuation_next_idx,
    })
}

fn d_state_reserve_tokens(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    tokens: &mut Vec<&str>,
    shape: DStateParseShape,
) -> CmResult<()> {
    let capacity = shape.header_len.max(shape.continuation_len);
    tokens.try_reserve_exact(capacity).map_err(|err| {
        d_state_shape_error(
            state_file,
            input_width,
            output_width,
            format!("unable to reserve {capacity} row tokens: {err}"),
        )
    })
}

fn d_state_reserve_row_inputs(
    state_file: &str,
    line: usize,
    input_width: usize,
    inputs: &mut Vec<Option<bool>>,
) -> CmResult<()> {
    inputs.try_reserve_exact(input_width).map_err(|err| {
        d_state_error(
            state_file,
            line,
            format!("unable to reserve {input_width} row inputs: {err}"),
        )
    })
}

fn d_state_reserve_row_outputs(
    state_file: &str,
    line: usize,
    output_width: usize,
    output_values: &mut Vec<DigitalValue>,
) -> CmResult<()> {
    output_values
        .try_reserve_exact(output_width)
        .map_err(|err| {
            d_state_error(
                state_file,
                line,
                format!("unable to reserve {output_width} row outputs: {err}"),
            )
        })
}

/// Test-only unlimited variant; production loads through
/// `load_d_state_table_limited` with the run's resource limits.
#[cfg(test)]
fn parse_d_state_file(
    state_file: &str,
    input_width: usize,
    output_width: usize,
) -> CmResult<DStateTable> {
    let contents =
        data_file::read_to_string(state_file).map_err(|err| d_state_file_error(state_file, err))?;
    parse_d_state_contents(state_file, input_width, output_width, &contents)
}

/// Test-only unlimited variant; production parses through
/// `parse_d_state_contents_limited` with the run's resource limits.
#[cfg(test)]
fn parse_d_state_contents(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    contents: &str,
) -> CmResult<DStateTable> {
    parse_d_state_contents_limited(
        state_file,
        input_width,
        output_width,
        contents,
        crate::resource::ResourceLimits::default().max_external_data_values,
    )
}

fn parse_d_state_contents_limited(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    contents: &str,
    value_limit: usize,
) -> CmResult<DStateTable> {
    let mut transitions = Vec::new();
    let mut output_values = Vec::new();
    let mut last_state = None;
    let mut stale_bit_code = 0;
    let parse_shape = d_state_parse_shape(state_file, input_width, output_width)?;
    let mut tokens = Vec::new();
    let maximum_row_values = parse_shape.header_len.max(parse_shape.continuation_len);
    // A cached table must pass the same checks as a fresh parse, including
    // row tokens and input patterns that later fit into a single mask.
    let mut required_values = 0usize;
    let mut check = |requested| {
        required_values = required_values.max(requested);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            requested,
            value_limit,
        )
        .map_err(|error| d_state_file_error(state_file, error.to_string()))
    };
    let mut retained_values = 0usize;
    check(maximum_row_values)?;
    d_state_reserve_tokens(
        state_file,
        input_width,
        output_width,
        &mut tokens,
        parse_shape,
    )?;

    for (line_idx, line) in contents.lines().enumerate() {
        let line_no = line_idx + 1;
        if !is_digital_table_data_line(line) {
            continue;
        }

        tokenize_digital_table_line_bounded(line, &mut tokens, maximum_row_values).map_err(
            |error| {
                d_state_error(
                    state_file,
                    line_no,
                    format!("unable to reserve row token: {error}"),
                )
            },
        )?;
        retained_values = retained_values
            .saturating_add(1)
            .saturating_add(output_width);
        let with_inputs = retained_values.saturating_add(input_width);
        check(with_inputs)?;
        // A wide row retains its input vector when the next row is read.
        if input_width > 64 {
            retained_values = with_inputs;
        }
        let (state, input_start, next_idx) = if tokens.len() == parse_shape.header_len {
            let state = parse_d_state_i64(state_file, line_no, tokens[0])?;
            d_state_reserve_row_outputs(state_file, line_no, output_width, &mut output_values)?;
            for token in &tokens[1..parse_shape.header_output_end] {
                let code = parse_d_state_output_code(state_file, line_no, token)?;
                stale_bit_code = code;
                output_values.push(d_state_output_from_code(code));
            }
            last_state = Some(state);
            (
                state,
                parse_shape.header_input_start,
                parse_shape.header_next_idx,
            )
        } else if tokens.len() == parse_shape.continuation_len {
            let state = last_state.ok_or_else(|| {
                d_state_error(
                    state_file,
                    line_no,
                    "continuation row appears before any state header",
                )
            })?;
            d_state_reserve_row_outputs(state_file, line_no, output_width, &mut output_values)?;
            output_values.extend(std::iter::repeat_n(
                d_state_output_from_code(stale_bit_code),
                output_width,
            ));
            (state, 0, parse_shape.continuation_next_idx)
        } else {
            return Err(d_state_error(
                state_file,
                line_no,
                format!(
                    "expected {} header token(s) or {} continuation token(s), got {}",
                    parse_shape.header_len,
                    parse_shape.continuation_len,
                    tokens.len()
                ),
            ));
        };

        let mut inputs = Vec::new();
        d_state_reserve_row_inputs(state_file, line_no, input_width, &mut inputs)?;
        let input_end = input_start.checked_add(input_width).ok_or_else(|| {
            d_state_error(
                state_file,
                line_no,
                "input token range overflows usize for row shape",
            )
        })?;
        for token in &tokens[input_start..input_end] {
            let input_code = parse_d_state_input_code(state_file, line_no, token)?;
            stale_bit_code = input_code;
            inputs.push(match input_code {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            });
        }
        let next_state = parse_d_state_i64(state_file, line_no, tokens[next_idx])?;
        let (input_mask, input_bits) = d_state_input_pattern_masks(&inputs);
        let wide_inputs = (input_width > 64).then_some(inputs);
        transitions.try_reserve(1).map_err(|error| {
            d_state_error(
                state_file,
                line_no,
                format!("unable to reserve state transition: {error}"),
            )
        })?;
        transitions.push(DStateTransition {
            state,
            wide_inputs,
            input_mask,
            input_bits,
            next_state,
        });
    }

    if transitions.is_empty() {
        return Err(d_state_file_error(state_file, "contains no state rows"));
    }

    let mut charge_index = |count| {
        retained_values = retained_values.saturating_add(count);
        check(retained_values)
    };
    let state_ranges = d_state_range_index(state_file, &transitions, &mut charge_index)?;
    let packed_match_index = d_state_build_packed_match_index(
        state_file,
        &transitions,
        &state_ranges,
        input_width,
        &mut charge_index,
    )?;

    Ok(DStateTable {
        state_ranges,
        packed_match_index,
        input_width,
        output_width,
        required_values,
        output_values,
        transitions,
    })
}

fn d_state_range_index(
    state_file: &str,
    transitions: &[DStateTransition],
    charge: &mut impl FnMut(usize) -> CmResult<()>,
) -> CmResult<HashMap<i64, DStateRange>> {
    let mut ranges = HashMap::new();

    for (idx, row) in transitions.iter().enumerate() {
        if !ranges.contains_key(&row.state) {
            charge(1)?;
            ranges.try_reserve(1).map_err(|error| {
                d_state_file_error(
                    state_file,
                    format!("unable to reserve state index entry: {error}"),
                )
            })?;
        }
        match ranges.get_mut(&row.state) {
            Some(DStateRange::Contiguous { end, .. }) if idx == *end + 1 => {
                *end = idx;
            }
            Some(DStateRange::Contiguous { .. }) => {
                ranges.insert(row.state, DStateRange::NonContiguous);
            }
            Some(DStateRange::NonContiguous) => {}
            None => {
                ranges.insert(
                    row.state,
                    DStateRange::Contiguous {
                        start: idx,
                        end: idx,
                    },
                );
            }
        }
    }

    Ok(ranges)
}

/// Test-only unlimited variant; production loads through
/// `load_d_state_table_limited` with the run's resource limits.
#[cfg(test)]
fn load_d_state_table(
    state_file: &str,
    input_width: usize,
    output_width: usize,
) -> (
    Option<data_file::DataFileStamp>,
    CmResult<Option<Arc<DStateTable>>>,
) {
    load_d_state_table_limited(
        state_file,
        input_width,
        output_width,
        crate::resource::ResourceLimits::default(),
    )
}

fn load_d_state_table_limited(
    state_file: &str,
    input_width: usize,
    output_width: usize,
    resource_limits: crate::resource::ResourceLimits,
) -> (
    Option<data_file::DataFileStamp>,
    CmResult<Option<Arc<DStateTable>>>,
) {
    let (contents, stamp) = match data_file::read_to_string_with_stamp_limited(
        state_file,
        resource_limits.max_external_data_bytes,
    ) {
        Ok(file) => file,
        Err(err) => return (None, Err(d_state_file_error(state_file, err))),
    };
    let virtual_stamp = data_file::loaded_virtual_data_file_stamp(stamp);
    let key = d_state_cache_key(state_file, input_width, output_width, stamp);

    {
        let mut guard = lock_d_state_cache();
        let cached = guard.with_entries(|entries, snapshot| {
            entries.enforce_limit(resource_limits.max_shared_cache_bytes);
            if key.virtual_file && !snapshot.contains(&key.state_file, key.stamp()) {
                None
            } else {
                entries.get_cloned(&key)
            }
        });
        if let Some(table) = cached {
            if let Err(error) = crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataValues,
                table.required_values,
                resource_limits.max_external_data_values,
            ) {
                return (
                    virtual_stamp,
                    Err(d_state_file_error(state_file, error.to_string())),
                );
            }
            return (virtual_stamp, Ok(Some(table)));
        }
    }

    let table = match parse_d_state_contents_limited(
        state_file,
        input_width,
        output_width,
        &contents,
        resource_limits.max_external_data_values,
    ) {
        Ok(table) => Arc::new(table),
        Err(err) => return (virtual_stamp, Err(err)),
    };
    let mut guard = lock_d_state_cache();
    let retained_bytes = d_state_cache_entry_bytes(&key, &table);
    let table = guard.with_entries(|entries, snapshot| {
        if key.virtual_file && !snapshot.contains(&key.state_file, key.stamp()) {
            table
        } else {
            entries.insert_or_get(
                key,
                table,
                retained_bytes,
                resource_limits.max_shared_cache_bytes,
            )
        }
    });
    (virtual_stamp, Ok(Some(table)))
}

fn load_d_state_table_for_context(ctx: &mut CmContext) -> CmResult<Option<Arc<DStateTable>>> {
    let state_file = ctx
        .string_param("state_file")
        .filter(|path| !path.trim().is_empty())
        .unwrap_or("state.txt");
    let revision = ctx.string_param_revision("state_file");
    let input_width = ctx.port_width("in");
    let output_width = ctx.port_width("out").max(1);
    let policy = ctx.resource_limits();
    let limits = DigitalFileLimits::from(policy);
    if let Some(resource) = ctx.resource::<DStateTableResource>(D_STATE_TABLE_RESOURCE)
        && resource.revision == revision
        && resource.limits == limits
        && resource.input_width == input_width
        && resource.output_width == output_width
        && resource.virtual_stamp == data_file::virtual_data_file_stamp(state_file)
    {
        return Ok(resource.table.clone());
    }

    let (virtual_stamp, table) =
        load_d_state_table_limited(state_file, input_width, output_width, policy);
    let table = table?;
    ctx.set_resource(
        D_STATE_TABLE_RESOURCE,
        Arc::new(DStateTableResource {
            revision,
            limits,
            input_width,
            output_width,
            virtual_stamp,
            table: table.clone(),
        }),
    );
    Ok(table)
}

fn d_state_logic(value: DigitalValue) -> Option<bool> {
    value.state.logic_level()
}

fn d_state_state_code(value: DigitalValue) -> i64 {
    match value.state {
        DigitalState::Zero | DigitalState::ZeroR | DigitalState::ZeroZ => 0,
        DigitalState::One | DigitalState::OneR | DigitalState::OneZ => 1,
        _ => 2,
    }
}

fn d_state_contiguous_range(table: &DStateTable, state: i64) -> Option<(usize, usize)> {
    match table.state_ranges.get(&state) {
        Some(DStateRange::Contiguous { start, end }) => Some((*start, *end)),
        Some(DStateRange::NonContiguous) => None,
        None => (!table.transitions.is_empty()).then_some((0, 0)),
    }
}

fn d_state_outputs(table: &DStateTable, state: i64) -> Option<&[DigitalValue]> {
    let (start, _) = d_state_contiguous_range(table, state)?;
    table.row_outputs(start)
}

fn d_state_input_value_masks(inputs: &[DigitalValue]) -> Option<(u64, u64)> {
    if inputs.len() > 64 {
        return None;
    }

    let mut known_mask = 0;
    let mut bits = 0;
    for (index, input) in inputs.iter().enumerate() {
        if let Some(value) = d_state_logic(*input) {
            let bit = 1_u64 << index;
            known_mask |= bit;
            if value {
                bits |= bit;
            }
        }
    }
    Some((known_mask, bits))
}

fn d_state_transition_matches(
    row: &DStateTransition,
    input_width: usize,
    inputs: &[DigitalValue],
    input_masks: Option<(u64, u64)>,
) -> bool {
    if inputs.len() >= input_width
        && let Some((known_mask, input_bits)) = input_masks
    {
        return (known_mask & row.input_mask) == row.input_mask
            && (input_bits & row.input_mask) == row.input_bits;
    }

    row.wide_inputs.as_ref().is_some_and(|patterns| {
        patterns.iter().zip(inputs.iter()).all(|(pattern, value)| {
            pattern.is_none_or(|expected| d_state_logic(*value) == Some(expected))
        })
    })
}

fn d_state_next(table: &DStateTable, state: i64, inputs: &[DigitalValue]) -> Option<i64> {
    let (start, end) = d_state_contiguous_range(table, state)?;
    let input_masks = d_state_input_value_masks(inputs);
    if inputs.len() >= table.input_width
        && let Some((known_mask, input_bits)) = input_masks
        && let Some(index) = table.packed_match_index.as_ref()
        && let Some(row_index) = index.row_for_known_inputs(
            state,
            table.state_ranges.contains_key(&state),
            known_mask,
            input_bits,
        )
    {
        return row_index.and_then(|row| table.transitions.get(row).map(|row| row.next_state));
    }
    table
        .transitions
        .get(start..=end)?
        .iter()
        .find(|row| d_state_transition_matches(row, table.input_width, inputs, input_masks))
        .map(|row| row.next_state)
}

fn d_state_set_int_state(ctx: &mut CmContext, index: usize, value: i64) {
    if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_int_state(index, value);
    }
}

impl CodeModel for DigitalStateMachine {
    fn input_data_file_parameters(&self) -> &[crate::xspice::InputDataFileParameter] {
        &[crate::xspice::InputDataFileParameter {
            name: "state_file",
            trim: false,
            empty_uses_default: true,
        }]
    }

    fn name(&self) -> &str {
        "d_state"
    }
    fn description(&self) -> &str {
        "Digital state machine"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::vector_input("in", PortType::Digital).nullable(),
                PortSpec::input("clk", PortType::Digital),
                PortSpec::input("reset", PortType::Digital).nullable(),
                PortSpec::vector_output("out", PortType::Digital).with_vector_min_len(1),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("clk_delay", 1.0e-9),
                ParamSpec::real("reset_delay", 1.0e-9),
                ParamSpec::string("state_file", "state.txt"),
                ParamSpec::integer("reset_state", 0),
                ParamSpec::real("input_load", 1.0e-12),
                ParamSpec::real("clk_load", 1.0e-12),
                ParamSpec::real("reset_load", 1.0e-12),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_int_states(4);
        ctx.set_int_state(0, 0); // initialized
        ctx.set_int_state(1, 0); // current_state
        ctx.set_int_state(2, 0); // previous clock state
        ctx.set_int_state(3, 0); // previous reset state
        Ok(())
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Some(table) = load_d_state_table_for_context(ctx)? else {
            return Ok(());
        };
        let reset_state = d_state_integer_param(ctx, "reset_state", 0.0)?;
        let clk_delay = d_state_delay(ctx, "clk_delay", 1.0e-9)?;
        let reset_delay = d_state_delay(ctx, "reset_delay", 1.0e-9)?;

        if ctx.time == 0.0 || ctx.int_state(0) == 0 {
            d_state_set_int_state(ctx, 0, 1);
            d_state_set_int_state(ctx, 1, reset_state);
            d_state_set_int_state(ctx, 2, 0);
            d_state_set_int_state(ctx, 3, 0);
            let Some(outputs) = d_state_outputs(&table, reset_state) else {
                return Ok(());
            };
            ctx.set_output_digital_vector_from_slice("out", outputs, 0.0);
            return Ok(());
        }

        let clk = ctx.input_digital("clk").unwrap_or_default();
        let reset_state_code = ctx
            .input_digital("reset")
            .map(d_state_state_code)
            .unwrap_or(0);
        let clk_state = d_state_state_code(clk);
        let prev_clk = ctx.int_state(2);
        let prev_reset = ctx.int_state(3);
        let mut current_state = ctx.int_state(1);

        if reset_state_code != prev_reset {
            if reset_state_code == 1 {
                current_state = reset_state;
                let cause = latest_input_event_time(ctx, &["reset"]);
                let reset_delay = delay_from_input_event(ctx, cause, reset_delay);
                if let Some(outputs) = d_state_outputs(&table, current_state) {
                    ctx.set_output_digital_vector_from_slice("out", outputs, reset_delay);
                } else {
                    d_state_set_int_state(ctx, 1, current_state);
                    d_state_set_int_state(ctx, 2, clk_state);
                    d_state_set_int_state(ctx, 3, reset_state_code);
                    return Ok(());
                }
            }
        } else if reset_state_code != 1 && clk_state != prev_clk && clk_state == 1 {
            let inputs = ctx.input_digital_vector_values("in").unwrap_or(&[]);
            if let Some(next_state) = d_state_next(&table, current_state, inputs) {
                current_state = next_state;
                let cause = latest_input_event_time(ctx, &["clk"]);
                let clk_delay = delay_from_input_event(ctx, cause, clk_delay);
                if let Some(outputs) = d_state_outputs(&table, current_state) {
                    ctx.set_output_digital_vector_from_slice("out", outputs, clk_delay);
                } else {
                    d_state_set_int_state(ctx, 1, current_state);
                    d_state_set_int_state(ctx, 2, clk_state);
                    d_state_set_int_state(ctx, 3, reset_state_code);
                    return Ok(());
                }
            }
        }

        d_state_set_int_state(ctx, 1, current_state);
        d_state_set_int_state(ctx, 2, clk_state);
        d_state_set_int_state(ctx, 3, reset_state_code);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::context::InputValue;
    use crate::xspice::{DigitalState, DigitalStrength, EvaluationPhase, ParamType, PortDirection};

    fn data_file_test_guard() -> std::sync::MutexGuard<'static, ()> {
        data_file::test_registry_guard()
    }

    fn unregister_test_data_file(path: &str) {
        let _ = data_file::unregister_data_file(path);
    }

    fn poison_d_source_cache_lock() {
        let result = std::panic::catch_unwind(|| {
            let _guard = lock_d_source_cache();
            panic!("poison d_source cache lock for recovery test");
        });
        assert!(result.is_err(), "recovery test must poison the mutex");
    }

    fn poison_d_state_cache_lock() {
        let result = std::panic::catch_unwind(|| {
            let _guard = lock_d_state_cache();
            panic!("poison d_state cache lock for recovery test");
        });
        assert!(result.is_err(), "recovery test must poison the mutex");
    }

    #[test]
    fn d_source_metadata_matches_ngspice46_interface() {
        let ports = DigitalSource.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["out"]
        );
        assert_eq!(ports[0].direction, PortDirection::Out);
        assert_eq!(ports[0].default_type, PortType::Digital);
        assert_eq!(ports[0].allowed_types, vec![PortType::Digital]);
        assert!(ports[0].is_vector);
        assert!(!ports[0].null_allowed);
        assert_eq!(ports[0].vector_min_len, None);

        let params = DigitalSource.parameters();
        assert_eq!(
            params
                .iter()
                .map(|param| (
                    param.name.as_str(),
                    &param.param_type,
                    param.default,
                    param.string_default.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("input_file", &ParamType::String, 0.0, Some("source.txt")),
                ("input_load", &ParamType::Real, 1.0e-12, None),
            ]
        );
    }

    #[test]
    fn d_state_metadata_matches_ngspice46_interface() {
        let ports = DigitalStateMachine.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["in", "clk", "reset", "out"]
        );
        assert_eq!(ports[0].direction, PortDirection::In);
        assert_eq!(ports[0].default_type, PortType::Digital);
        assert!(ports[0].is_vector);
        assert!(ports[0].null_allowed);
        assert_eq!(ports[0].vector_min_len, None);
        assert_eq!(ports[1].direction, PortDirection::In);
        assert_eq!(ports[1].default_type, PortType::Digital);
        assert!(!ports[1].is_vector);
        assert!(!ports[1].null_allowed);
        assert_eq!(ports[2].direction, PortDirection::In);
        assert_eq!(ports[2].default_type, PortType::Digital);
        assert!(!ports[2].is_vector);
        assert!(ports[2].null_allowed);
        assert_eq!(ports[3].direction, PortDirection::Out);
        assert_eq!(ports[3].default_type, PortType::Digital);
        assert!(ports[3].is_vector);
        assert!(!ports[3].null_allowed);
        assert_eq!(ports[3].vector_min_len, Some(1));

        let params = DigitalStateMachine.parameters();
        assert_eq!(
            params
                .iter()
                .map(|param| (
                    param.name.as_str(),
                    &param.param_type,
                    param.default,
                    param.string_default.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("clk_delay", &ParamType::Real, 1.0e-9, None),
                ("reset_delay", &ParamType::Real, 1.0e-9, None),
                ("state_file", &ParamType::String, 0.0, Some("state.txt")),
                ("reset_state", &ParamType::Integer, 0.0, None),
                ("input_load", &ParamType::Real, 1.0e-12, None),
                ("clk_load", &ParamType::Real, 1.0e-12, None),
                ("reset_load", &ParamType::Real, 1.0e-12, None),
            ]
        );
    }

    #[test]
    fn d_state_rejects_nonfinite_event_delays() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/nonfinite-event-delays";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 0 -> 0\n")
            .expect("register virtual d_state table");

        for name in ["clk_delay", "reset_delay"] {
            let model = DigitalStateMachine;
            let mut ctx = CmContext::new();
            ctx.set_port_width("in", 1);
            ctx.set_port_width("out", 1);
            ctx.set_string_param("state_file", state_file);
            ctx.set_param(name, f64::INFINITY);
            model.init(&mut ctx).expect("d_state init");

            let err = model
                .evaluate(&mut ctx)
                .expect_err("nonfinite d_state delay must fail evaluation");
            let message = err.to_string();

            assert!(
                message.contains(name),
                "error should identify {name}, got {message}"
            );
            assert!(
                ctx.take_pending_events().is_empty(),
                "d_state must not queue outputs after rejecting {name}"
            );
        }

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_rejects_nonfinite_reset_state_before_casting() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/nonfinite-reset-state";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 0 -> 0\n")
            .expect("register virtual d_state table");

        let model = DigitalStateMachine;
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_string_param("state_file", state_file);
        ctx.set_param("reset_state", f64::NAN);
        model.init(&mut ctx).expect("d_state init");

        let err = model
            .evaluate(&mut ctx)
            .expect_err("nonfinite d_state reset_state must fail evaluation");
        let message = err.to_string();

        assert!(
            message.contains("reset_state"),
            "error should identify reset_state, got {message}"
        );
        assert!(
            ctx.take_pending_events().is_empty(),
            "d_state must not queue outputs after rejecting reset_state"
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn digital_table_tokenizer_reuses_buffer_for_cnvgettok_separators() {
        let mut tokens = Vec::new();

        tokenize_digital_table_line(" 1n = (1s, 0s) ", &mut tokens);
        assert_eq!(tokens, vec!["1n", "1s", "0s"]);

        tokenize_digital_table_line("2n,Uz", &mut tokens);
        assert_eq!(
            tokens,
            vec!["2n", "Uz"],
            "tokenizing a shorter row must clear stale tokens from the reusable buffer"
        );

        assert!(!is_digital_table_data_line("  * indented comment"));
        tokenize_digital_table_line("3n 1s ; trailing comment", &mut tokens);
        assert_eq!(tokens, vec!["3n", "1s"]);
    }

    #[test]
    fn digital_table_output_tokens_accept_common_case_variants() {
        assert_eq!(digital_table_output_code("0S"), Some(0));
        assert_eq!(digital_table_output_code("ur"), Some(5));
        assert_eq!(digital_table_output_code("UZ"), Some(8));
        assert_eq!(digital_table_output_code("1U"), Some(10));
        assert!(digital_table_output_code("zz").is_none());
    }

    #[test]
    fn digital_file_backed_cache_locks_recover_after_poison() {
        let _guard = data_file_test_guard();
        poison_d_source_cache_lock();
        lock_d_source_cache().clear();

        poison_d_state_cache_lock();
        lock_d_state_cache().clear();
    }

    #[test]
    fn d_source_context_resource_reloads_when_virtual_file_changes() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/context-resource-reload";
        unregister_test_data_file(input_file);
        data_file::register_data_file(input_file, "0 0s\n1n 1s\n")
            .expect("register first virtual d_source data");

        let mut ctx = CmContext::new();
        ctx.set_string_param("input_file", input_file);
        let (first, replaced) = load_d_source_rows_for_context(&mut ctx)
            .expect("load first d_source rows")
            .expect("first d_source data parses");
        assert!(!replaced);
        assert_eq!(first.row_values(1), &[DigitalValue::one()][..]);

        data_file::register_data_file(input_file, "0 0s\n1n 0s\n")
            .expect("replace virtual d_source data");
        let (second, replaced) = load_d_source_rows_for_context(&mut ctx)
            .expect("reload replaced d_source rows")
            .expect("replaced d_source data parses");
        assert!(replaced);
        assert_eq!(second.row_values(1), &[DigitalValue::zero()][..]);

        unregister_test_data_file(input_file);
    }

    #[test]
    fn d_source_replacement_redrives_current_and_future_rows_only_once() {
        let _guard = data_file_test_guard();
        let file = "virtual://d_source/replace-active";
        let other = "virtual://d_source/explicit-path";
        let mut ctx = CmContext::new();
        ctx.set_string_param("input_file", file);
        data_file::register_data_file(file, "0 0s\n2 1s\n").unwrap();
        DigitalSource.init(&mut ctx).unwrap();
        DigitalSource.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.take_pending_events().len(), 2);

        ctx.time = 1.0;
        data_file::register_data_file(file, "0 1s\n3 0s\n").unwrap();
        for phase in [
            EvaluationPhase::RollbackableProbe,
            EvaluationPhase::AcceptedStep,
        ] {
            ctx.set_evaluation_phase(phase);
            DigitalSource.evaluate(&mut ctx).unwrap();
            let events = ctx.take_pending_events();
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].delay, 0.0);
            assert_eq!(events[0].values, [DigitalValue::one()]);
            assert_eq!(events[1].delay, 2.0);
            assert_eq!(events[1].values, [DigitalValue::zero()]);
        }
        DigitalSource.evaluate(&mut ctx).unwrap();
        assert!(ctx.take_pending_events().is_empty());
        data_file::register_data_file(other, "0 0s\n").unwrap();
        ctx.set_string_param("input_file", other);
        DigitalSource.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.take_pending_events()[0].values, [DigitalValue::zero()]);
        assert_eq!(ctx.int_state(D_SOURCE_SCHEDULED_ROW), D_SOURCE_NO_ROW);
        unregister_test_data_file(file);
        unregister_test_data_file(other);
    }

    #[test]
    fn d_source_rechecks_cached_rows_when_limits_change() {
        let _guard = data_file_test_guard();
        let file = "virtual://d_source/lower-limits";
        let contents = "0 0s\n1n 1s\n";
        data_file::register_data_file(file, contents).unwrap();
        let mut ctx = CmContext::new();
        ctx.set_string_param("input_file", file);
        DigitalSource.init(&mut ctx).unwrap();
        DigitalSource.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.take_pending_events().len(), 2);
        for (values, bytes, expected) in [
            (3, contents.len(), "external_data_values"),
            (4, contents.len() - 1, "external_data_bytes"),
        ] {
            let mut limits = ctx.resource_limits();
            limits.max_external_data_bytes = bytes;
            limits.max_external_data_values = values;
            ctx.set_resource_limits(limits);
            let error = DigitalSource.evaluate(&mut ctx).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
        let mut limits = ctx.resource_limits();
        limits.max_external_data_bytes = contents.len();
        ctx.set_resource_limits(limits);
        DigitalSource.evaluate(&mut ctx).unwrap();
        assert!(ctx.take_pending_events().is_empty());
        unregister_test_data_file(file);
    }

    #[test]
    fn d_source_resource_limit_is_not_treated_as_a_compatibility_parse_failure() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/resource-limit";
        unregister_test_data_file(input_file);
        lock_d_source_cache().clear();
        data_file::register_data_file(input_file, "0 0s\n1n 1s\n")
            .expect("register virtual d_source data");
        let mut ctx = CmContext::new();
        let limits = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_external_data_values = 3);
        ctx.set_resource_limits(limits);

        ctx.set_string_param("input_file", input_file);
        let error = load_d_source_rows_for_context(&mut ctx)
            .expect_err("resource exhaustion must fail instead of disabling the instance");
        assert!(
            error
                .to_string()
                .contains("external_data_values limit exceeded")
        );

        unregister_test_data_file(input_file);
        lock_d_source_cache().clear();
    }

    #[test]
    fn digital_loaders_honor_zero_shared_cache_retention() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/zero-cache-retention";
        let state_file = "virtual://d_state/zero-cache-retention";
        unregister_test_data_file(input_file);
        unregister_test_data_file(state_file);
        data_file::register_data_file(input_file, "0 0s\n1n 1s\n")
            .expect("register virtual d_source data");
        data_file::register_data_file(state_file, "0 0s 0 -> 0\n")
            .expect("register virtual d_state data");
        let limits = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_shared_cache_bytes = 0);

        let (_, rows) = load_d_source_rows_limited(input_file, 1, limits);
        assert!(
            rows.expect("d_source load succeeds")
                .expect("d_source data parses")
                .len()
                > 0
        );
        assert!(
            lock_d_source_cache()
                .entries
                .keys()
                .all(|key| key.input_file != input_file)
        );

        let (_, table) = load_d_state_table_limited(state_file, 1, 1, limits);
        assert!(
            table
                .expect("d_state load succeeds")
                .expect("d_state data parses")
                .row_outputs(0)
                .is_some()
        );
        assert!(
            lock_d_state_cache()
                .entries
                .keys()
                .all(|key| key.state_file != state_file)
        );

        unregister_test_data_file(input_file);
        unregister_test_data_file(state_file);
    }

    #[test]
    fn digital_caches_retain_current_entries_across_unrelated_virtual_file_changes() {
        let _guard = data_file_test_guard();
        let retained_input = "virtual://d_source/retained-across-unrelated-change";
        let unrelated_input = "virtual://d_source/unrelated-change";
        let retained_state = "virtual://d_state/retained-across-unrelated-change";
        let unrelated_state = "virtual://d_state/unrelated-change";
        for file in [
            retained_input,
            unrelated_input,
            retained_state,
            unrelated_state,
        ] {
            unregister_test_data_file(file);
        }
        lock_d_source_cache().clear();
        lock_d_state_cache().clear();

        data_file::register_data_file(retained_input, "0 0s\n1n 1s\n")
            .expect("register retained d_source data");
        load_d_source_rows(retained_input, 1)
            .1
            .expect("load retained d_source data")
            .expect("retained d_source data parses");
        data_file::register_data_file(unrelated_input, "0 1s\n1n 0s\n")
            .expect("register unrelated d_source data");
        load_d_source_rows(unrelated_input, 1)
            .1
            .expect("load unrelated d_source data")
            .expect("unrelated d_source data parses");

        data_file::register_data_file(retained_state, "0 0s 0 -> 0\n")
            .expect("register retained d_state data");
        load_d_state_table(retained_state, 1, 1)
            .1
            .expect("load retained d_state data")
            .expect("retained d_state data parses");
        data_file::register_data_file(unrelated_state, "0 1s 0 -> 0\n")
            .expect("register unrelated d_state data");
        load_d_state_table(unrelated_state, 1, 1)
            .1
            .expect("load unrelated d_state data")
            .expect("unrelated d_state data parses");

        assert_eq!(
            lock_d_source_cache()
                .entries
                .keys()
                .filter(|key| key.input_file == retained_input)
                .count(),
            1
        );
        assert_eq!(
            lock_d_state_cache()
                .entries
                .keys()
                .filter(|key| key.state_file == retained_state)
                .count(),
            1
        );

        for file in [
            retained_input,
            unrelated_input,
            retained_state,
            unrelated_state,
        ] {
            unregister_test_data_file(file);
        }
    }

    #[test]
    fn d_state_context_resource_reloads_when_virtual_file_changes() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/context-resource-reload";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 0 -> 0\n")
            .expect("register first virtual d_state table");

        let mut ctx = CmContext::new();
        ctx.set_string_param("state_file", state_file);
        let first = load_d_state_table_for_context(&mut ctx)
            .expect("load first d_state table")
            .expect("first d_state table parses");
        assert_eq!(first.row_outputs(0), Some(&[DigitalValue::zero()][..]));

        data_file::register_data_file(state_file, "0 1s 0 -> 0\n")
            .expect("replace virtual d_state table");
        let second = load_d_state_table_for_context(&mut ctx)
            .expect("reload replaced d_state table")
            .expect("second d_state table parses");
        assert_eq!(second.row_outputs(0), Some(&[DigitalValue::one()][..]));

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_cached_and_fresh_loads_enforce_the_same_value_limits() {
        let _guard = data_file_test_guard();
        let file = "virtual://d_state/row-budgets";
        for (width, rows, required) in [
            (1, 1, 7),    // state ranges and packed index
            (13, 1, 17),  // token buffer
            (13, 3, 19),  // transient row inputs
            (64, 1, 68),  // last width stored in masks
            (65, 1, 69),  // first width stored as a vector
            (65, 2, 135), // both input vectors plus one state range
        ] {
            let contents = format!("0 0s {}-> 0\n", "1 ".repeat(width)).repeat(rows);
            data_file::register_data_file(file, contents).unwrap();
            let load = |limit| {
                let limits = crate::resource::ResourceLimits::default()
                    .with(|limits| limits.max_external_data_values = limit);
                load_d_state_table_limited(file, width, 1, limits).1
            };
            let cold = load(required - 1).unwrap_err().to_string();
            assert!(cold.contains("external_data_values"), "{cold}");
            let table = load(required).unwrap().unwrap();
            assert_eq!(table.required_values, required);
            assert_eq!(load(required - 1).unwrap_err().to_string(), cold);
            assert!(Arc::ptr_eq(&load(required).unwrap().unwrap(), &table));
            unregister_test_data_file(file);
        }
    }

    #[test]
    fn d_state_checks_prior_wide_inputs_before_allocating_another_row() {
        let row = format!("0 0s {}-> 0\n", "1 ".repeat(65));
        let contents = format!("{row}{row}malformed\n");
        let error = parse_d_state_contents_limited("wide", 65, 1, &contents, 100)
            .unwrap_err()
            .to_string();
        assert!(error.contains("requested 134, limit 100"), "{error}");
    }

    #[test]
    fn d_state_rechecks_file_limits_and_applies_replacements_on_edges() {
        let _guard = data_file_test_guard();
        let file = "virtual://d_state/reload-edges";
        data_file::register_data_file(file, "0 0s 1 -> 0\n").unwrap();
        let mut ctx = CmContext::new();
        ctx.set_string_param("state_file", file);
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_input_digital("clk", DigitalValue::zero());
        ctx.set_input_digital("reset", DigitalValue::zero());
        DigitalStateMachine.init(&mut ctx).unwrap();
        DigitalStateMachine.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.take_pending_events()[0].values, [DigitalValue::zero()]);
        for (limit, expected) in [
            (
                ctx.resource_limits()
                    .with(|limits| limits.max_external_data_values = 0),
                "external_data_values",
            ),
            (
                ctx.resource_limits()
                    .with(|limits| limits.max_external_data_bytes = 0),
                "external_data_bytes",
            ),
        ] {
            let mut restricted = ctx.clone();
            restricted.set_resource_limits(limit);
            let error = DigitalStateMachine
                .evaluate(&mut restricted)
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
        }

        // Replacing the file is not a clock or reset edge. On the next
        // rising clock an absent active state uses ngspice's first row.
        ctx.time = 1.0;
        data_file::register_data_file(file, "1 1s 1 -> 1\n").unwrap();
        DigitalStateMachine.evaluate(&mut ctx).unwrap();
        assert!(ctx.take_pending_events().is_empty());
        ctx.set_input_digital("clk", DigitalValue::one());
        DigitalStateMachine.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.int_state(1), 1);
        assert_eq!(ctx.take_pending_events()[0].values, [DigitalValue::one()]);

        ctx.time = 2.0;
        ctx.set_port_width("out", 2);
        assert!(DigitalStateMachine.evaluate(&mut ctx).is_err());
        data_file::register_data_file(file, "0 0s 1s 1 -> 0\n").unwrap();
        ctx.set_input_digital("reset", DigitalValue::one());
        DigitalStateMachine.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.int_state(1), 0);
        assert_eq!(
            ctx.take_pending_events()[0].values,
            [DigitalValue::zero(), DigitalValue::one()]
        );
        unregister_test_data_file(file);
    }

    #[test]
    fn digital_file_backed_caches_retire_replaced_virtual_file_entries() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/cache-retention";
        let state_file = "virtual://d_state/cache-retention";
        unregister_test_data_file(input_file);
        unregister_test_data_file(state_file);
        lock_d_source_cache().clear();
        lock_d_state_cache().clear();

        data_file::register_data_file(input_file, "0 0s\n1n 1s\n")
            .expect("register first virtual d_source data");
        let (_, first_source) = load_d_source_rows(input_file, 1);
        let first_source = first_source
            .expect("load first virtual d_source data")
            .expect("first virtual d_source data parses");
        assert_eq!(first_source.row_values(1), &[DigitalValue::one()][..]);

        data_file::register_data_file(input_file, "0 0s\n1n 0s\n")
            .expect("replace virtual d_source data");
        let (_, second_source) = load_d_source_rows(input_file, 1);
        let second_source = second_source
            .expect("load replaced virtual d_source data")
            .expect("replaced virtual d_source data parses");
        assert_eq!(second_source.row_values(1), &[DigitalValue::zero()][..]);

        data_file::register_data_file(state_file, "0 0s 0 -> 0\n")
            .expect("register first virtual d_state data");
        let (_, first_state) = load_d_state_table(state_file, 1, 1);
        let first_state = first_state
            .expect("load first virtual d_state data")
            .expect("first virtual d_state data parses");
        assert_eq!(
            first_state.row_outputs(0),
            Some(&[DigitalValue::zero()][..])
        );

        data_file::register_data_file(state_file, "0 1s 0 -> 0\n")
            .expect("replace virtual d_state data");
        let (_, second_state) = load_d_state_table(state_file, 1, 1);
        let second_state = second_state
            .expect("load replaced virtual d_state data")
            .expect("replaced virtual d_state data parses");
        assert_eq!(
            second_state.row_outputs(0),
            Some(&[DigitalValue::one()][..])
        );

        let cached_d_source_entries = {
            let guard = lock_d_source_cache();
            guard
                .entries
                .keys()
                .filter(|key| key.input_file == input_file)
                .count()
        };
        assert_eq!(cached_d_source_entries, 1);

        let cached_d_state_entries = {
            let guard = lock_d_state_cache();
            guard
                .entries
                .keys()
                .filter(|key| key.state_file == state_file)
                .count()
        };
        assert_eq!(cached_d_state_entries, 1);

        unregister_test_data_file(input_file);
        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_source_before_first_row_drives_unknown_undetermined_like_ngspice() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/before-first-row";
        unregister_test_data_file(input_file);
        data_file::register_data_file(input_file, "1n 1s\n")
            .expect("register virtual d_source data");

        let model = DigitalSource;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.set_string_param("input_file", input_file);
        model.init(&mut ctx).expect("d_source init");
        model.evaluate(&mut ctx).expect("d_source evaluate");

        let expected = DigitalValue::new(DigitalState::Unknown, DigitalStrength::Undetermined);
        let events = ctx.take_pending_events();
        assert!(
            events
                .iter()
                .any(|event| event.delay == 0.0 && event.values == vec![expected]),
            "ngspice emits UNKNOWN/UNDETERMINED before the first nonzero stimulus row, got {events:?}"
        );

        unregister_test_data_file(input_file);
    }

    #[test]
    fn d_source_malformed_file_fails_closed() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/malformed";
        unregister_test_data_file(input_file);
        data_file::register_data_file(input_file, "0 0s\n1n 1s\n1n 0s\n")
            .expect("register malformed virtual d_source data");

        let model = DigitalSource;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.set_string_param("input_file", input_file);
        model.init(&mut ctx).expect("d_source init");

        model
            .evaluate(&mut ctx)
            .expect("ngspice-compatible malformed d_source disables the instance");
        assert!(
            ctx.take_pending_events().is_empty(),
            "disabled malformed d_source must not emit partial or stale output"
        );

        unregister_test_data_file(input_file);
    }

    #[test]
    fn d_source_zero_width_out_accepts_time_only_rows_like_ngspice() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/zero-width";
        unregister_test_data_file(input_file);
        data_file::register_data_file(input_file, "0\n1n\n")
            .expect("register zero-width virtual d_source data");

        let model = DigitalSource;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 0);
        ctx.set_string_param("input_file", input_file);
        model.init(&mut ctx).expect("d_source init");

        model.evaluate(&mut ctx).expect("d_source evaluate at t=0");
        assert_eq!(ctx.int_state(D_SOURCE_EMITTED_ROW), 0);
        assert_eq!(ctx.int_state(D_SOURCE_SCHEDULED_ROW), 1);
        assert!(
            ctx.take_pending_events().is_empty(),
            "zero-width d_source rows should not fabricate output events"
        );

        ctx.time = 1.0e-9;
        model
            .evaluate(&mut ctx)
            .expect("d_source evaluate at next row");
        assert_eq!(ctx.int_state(D_SOURCE_EMITTED_ROW), 1);
        assert_eq!(ctx.int_state(D_SOURCE_SCHEDULED_ROW), D_SOURCE_NO_ROW);
        assert!(
            ctx.take_pending_events().is_empty(),
            "zero-width d_source rows should remain output-event free"
        );

        unregister_test_data_file(input_file);
    }

    #[test]
    fn d_source_parses_row_values_into_contiguous_storage() {
        let rows =
            parse_d_source_contents("virtual://d_source/flat-values", 2, "0 0s 1s\n1n Us 0r\n")
                .expect("d_source table parses");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows.values.len(), 4);
        assert_eq!(
            rows.row_values(0),
            &[DigitalValue::zero(), DigitalValue::one()][..]
        );
        assert_eq!(
            rows.row_values(1),
            &[
                DigitalValue::unknown(),
                DigitalValue::new(DigitalState::ZeroR, DigitalStrength::Resistive),
            ][..]
        );
    }

    #[test]
    fn d_source_row_lookup_uses_emitted_cursor_when_time_is_monotonic() {
        let rows = vec![
            DSourceRow { time: 0.0 },
            DSourceRow { time: 1.0e-9 },
            DSourceRow { time: 2.0e-9 },
            DSourceRow { time: 3.0e-9 },
        ];

        let at = |time: Value| {
            let mut ctx = CmContext::new();
            ctx.time = time;
            ctx
        };

        assert_eq!(d_source_scan_start(&rows, &at(2.5e-9), 1), 2);
        assert_eq!(
            d_source_row_indices(&rows, &at(2.5e-9), 1),
            (Some(2), Some(3))
        );
        assert_eq!(d_source_row_indices(&rows, &at(4.0e-9), 3), (Some(3), None));
        assert_eq!(d_source_row_indices(&rows, &at(3.5e-9), 0), (Some(3), None));

        assert_eq!(d_source_scan_start(&rows, &at(0.5e-9), 2), 0);
        assert_eq!(
            d_source_row_indices(&rows, &at(0.5e-9), 2),
            (Some(0), Some(1))
        );
        assert_eq!(
            d_source_row_indices(&rows, &at(-1.0e-9), D_SOURCE_BEFORE_FIRST_ROW),
            (None, Some(0))
        );
    }

    #[test]
    fn d_source_emits_all_rows_within_an_early_landing_window_once() {
        let rows =
            parse_d_source_contents("test.stim", 1, "10 0s\n11 1s\n12 0s\n13 1s\n14 0s\n").unwrap();
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.coincidence = 2.0;
        DigitalSource.init(&mut ctx).unwrap();
        assert_eq!(d_source_play_rows(&mut ctx, &rows, false).unwrap(), Some(0));
        assert_eq!(ctx.take_pending_events().len(), 2);
        let mut late = ctx.clone();
        late.time = 15.0;
        assert_eq!(d_source_play_rows(&mut late, &rows, false).unwrap(), None);
        let events = late.take_pending_events();
        let times: Vec<_> = events.iter().map(|event| late.time + event.delay).collect();
        assert_eq!(times, [11.0, 12.0, 13.0, 14.0]);
        ctx.time = 10.0;
        assert_eq!(d_source_play_rows(&mut ctx, &rows, false).unwrap(), Some(3));
        let events = ctx.take_pending_events();
        let times: Vec<_> = events.iter().map(|event| ctx.time + event.delay).collect();
        assert_eq!(times, [11.0, 12.0, 13.0]);
        assert_eq!(d_source_play_rows(&mut ctx, &rows, false).unwrap(), None);
        assert!(ctx.take_pending_events().is_empty());
    }

    #[test]
    fn d_source_rollbackable_probe_does_not_commit_row_cursors() {
        let _guard = data_file_test_guard();
        let input_file = "virtual://d_source/rollback-cursors";
        unregister_test_data_file(input_file);
        data_file::register_data_file(input_file, "0 0s\n1n 1s\n")
            .expect("register virtual d_source data");

        let model = DigitalSource;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.set_string_param("input_file", input_file);
        model.init(&mut ctx).expect("d_source init");
        model.evaluate(&mut ctx).expect("d_source evaluate at t=0");
        let _ = ctx.take_pending_events();

        assert_eq!(ctx.int_state(D_SOURCE_EMITTED_ROW), 0);
        assert_eq!(ctx.int_state(D_SOURCE_SCHEDULED_ROW), 1);

        ctx.time = 1.0e-9;
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        model
            .evaluate(&mut ctx)
            .expect("d_source rollback probe evaluates");
        let events = ctx.take_pending_events();
        assert!(
            events
                .iter()
                .any(|event| event.delay == 0.0 && event.values == vec![DigitalValue::one()]),
            "rollbackable probe should still expose the trial row event, got {events:?}"
        );

        assert_eq!(
            ctx.int_state(D_SOURCE_EMITTED_ROW),
            0,
            "rollbackable probe must not commit emitted-row state"
        );
        assert_eq!(
            ctx.int_state(D_SOURCE_SCHEDULED_ROW),
            1,
            "rollbackable probe must not commit scheduled-row state"
        );

        ctx.set_evaluation_phase(EvaluationPhase::DirectEvaluation);
        model
            .evaluate(&mut ctx)
            .expect("d_source direct evaluation after probe");
        assert_eq!(ctx.int_state(D_SOURCE_EMITTED_ROW), 1);
        assert_eq!(ctx.int_state(D_SOURCE_SCHEDULED_ROW), D_SOURCE_NO_ROW);

        unregister_test_data_file(input_file);
    }

    #[test]
    fn d_state_continuation_outputs_use_stale_bit_value_like_ngspice() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/continuation-stale-bit";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 1s 0 -> 0\n1 -> 0\n0 -> 0\n")
            .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 1, 1).expect("state table parses");

        assert_eq!(table.transitions.len(), 3);
        assert_eq!(table.output_values.len(), 3);
        assert_eq!(table.row_outputs(0), Some(&[DigitalValue::one()][..]));
        assert_eq!(table.row_outputs(1), Some(&[DigitalValue::zero()][..]));
        assert_eq!(table.row_outputs(2), Some(&[DigitalValue::one()][..]));

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_multi_output_continuation_repeats_last_input_bit_like_ngspice() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/multi-output-continuation-stale-bit";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 0s 1 -> 0\n0 -> 0\n")
            .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 1, 2).expect("state table parses");

        assert_eq!(table.transitions.len(), 2);
        assert_eq!(
            table.output_values,
            vec![
                DigitalValue::zero(),
                DigitalValue::zero(),
                DigitalValue::one(),
                DigitalValue::one()
            ]
        );
        assert_eq!(
            table.row_outputs(0),
            Some(&[DigitalValue::zero(), DigitalValue::zero()][..])
        );
        assert_eq!(
            table.row_outputs(1),
            Some(&[DigitalValue::one(), DigitalValue::one()][..])
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_noncontiguous_active_state_returns_without_output_like_ngspice() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/noncontiguous-state";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 1s 0 -> 0\n1 0s 0 -> 1\n0 0s 1 -> 0\n")
            .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 1, 1).expect("state table parses");

        assert_eq!(
            d_state_outputs(&table, 0),
            None,
            "ngspice returns from d_state when active state rows are non-contiguous"
        );
        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::zero()]),
            None,
            "non-contiguous active state rows must not participate in transition matching"
        );
        assert_eq!(
            d_state_outputs(&table, 1),
            Some(&[DigitalValue::zero()][..])
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_missing_active_state_uses_first_row_like_ngspice() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/missing-state-row-zero-fallback";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 1s 0 -> 2\n")
            .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 1, 1).expect("state table parses");

        assert_eq!(d_state_outputs(&table, 1), Some(&[DigitalValue::one()][..]));
        assert_eq!(d_state_next(&table, 1, &[DigitalValue::zero()]), Some(2));

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_table_indexes_contiguous_and_noncontiguous_state_ranges() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/indexed-ranges";
        unregister_test_data_file(state_file);
        data_file::register_data_file(
            state_file,
            "0 1s 0 -> 0\n1 -> 0\n1 0s 0 -> 1\n0 0s 1 -> 0\n",
        )
        .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 1, 1).expect("state table parses");

        assert_eq!(
            table.state_ranges.get(&0),
            Some(&DStateRange::NonContiguous)
        );
        assert_eq!(
            table.state_ranges.get(&1),
            Some(&DStateRange::Contiguous { start: 2, end: 2 })
        );
        assert_eq!(
            d_state_outputs(&table, 2),
            Some(&[DigitalValue::one()][..]),
            "missing states keep ngspice's first-row fallback"
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_cached_input_masks_match_wildcards_and_unknowns() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/masked-inputs";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 1 x -> 1\n1 1 -> 2\nx x -> 3\n")
            .expect("register virtual d_state table");

        let table = parse_d_state_file(state_file, 2, 1).expect("state table parses");

        assert_eq!(table.transitions[0].input_mask, 0b01);
        assert_eq!(table.transitions[0].input_bits, 0b01);
        assert_eq!(table.transitions[1].input_mask, 0b11);
        assert_eq!(table.transitions[1].input_bits, 0b11);
        assert_eq!(table.transitions[2].input_mask, 0);
        assert_eq!(table.transitions[2].input_bits, 0);
        assert!(
            table
                .transitions
                .iter()
                .all(|row| row.wide_inputs.is_none()),
            "normal-width d_state tables should use packed masks without retaining parser vectors"
        );

        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::one(), DigitalValue::unknown()]),
            Some(1),
            "wildcard columns must ignore unknown input values"
        );
        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::unknown(), DigitalValue::one()]),
            Some(3),
            "unknown required inputs must not satisfy a concrete pattern"
        );
        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::one(), DigitalValue::one()]),
            Some(1),
            "mask matching must preserve first-row transition priority"
        );
        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::one()]),
            None,
            "short direct-call inputs must not satisfy a full-width packed transition"
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_packed_match_index_preserves_priority_and_fallbacks() {
        let table = parse_d_state_contents(
            "inline-packed-d-state",
            2,
            1,
            "0 0s x 1 -> 5\n1 1 -> 9\n1 1s 0 0 -> 7\n",
        )
        .expect("packed d_state table parses");
        let packed = table
            .packed_match_index
            .as_ref()
            .expect("small packed d_state table should build a match index");
        let state_zero = packed
            .state_entries
            .get(&0)
            .expect("contiguous state 0 is indexed");

        assert_eq!(
            state_zero[0b11],
            Some(0),
            "earlier wildcard row must keep priority over a later exact match"
        );
        assert_eq!(state_zero[0b10], Some(0));
        assert_eq!(state_zero[0b01], None);

        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::one(), DigitalValue::one()]),
            Some(5),
            "indexed all-known inputs must preserve first-row d_state priority"
        );
        assert_eq!(
            d_state_next(&table, 0, &[DigitalValue::unknown(), DigitalValue::one()]),
            Some(5),
            "unknown inputs must still use wildcard-aware fallback matching"
        );
        assert_eq!(
            d_state_next(&table, 99, &[DigitalValue::zero(), DigitalValue::one()]),
            Some(5),
            "missing states keep ngspice's first-row fallback in the packed index"
        );
        assert_eq!(
            d_state_next(&table, 99, &[DigitalValue::one(), DigitalValue::zero()]),
            None,
            "missing-state fallback should still honor the first row's pattern"
        );
    }

    #[test]
    fn d_state_wide_input_patterns_keep_vector_fallback() {
        let mut contents = String::from("0 0s ");
        for input in 0..65 {
            contents.push_str(if input == 64 { "1 " } else { "x " });
        }
        contents.push_str("-> 7\n");

        let table = parse_d_state_contents("inline-wide-d-state", 65, 1, &contents)
            .expect("wide d_state table parses");

        assert_eq!(table.input_width, 65);
        assert!(
            table.packed_match_index.is_none(),
            "wide d_state tables must keep the vector fallback instead of a packed index"
        );
        assert_eq!(table.transitions[0].input_mask, 0);
        assert_eq!(table.transitions[0].input_bits, 0);
        assert!(
            table.transitions[0].wide_inputs.is_some(),
            "d_state rows wider than u64 masks must retain a fallback pattern"
        );

        let mut inputs = vec![DigitalValue::unknown(); 65];
        inputs[64] = DigitalValue::one();
        assert_eq!(d_state_next(&table, 0, &inputs), Some(7));

        inputs[64] = DigitalValue::zero();
        assert_eq!(d_state_next(&table, 0, &inputs), None);
    }

    #[test]
    fn d_state_invalid_output_token_reports_state_file_context() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/bad-output-token";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 bogus 0 -> 0\n")
            .expect("register malformed virtual d_state table");

        let err = parse_d_state_file(state_file, 1, 1)
            .expect_err("invalid d_state output token should be rejected");
        let message = err.to_string();

        assert!(
            message.contains("d_state state_file"),
            "error should name d_state state_file context, got {message}"
        );
        assert!(
            !message.contains("d_source input_file"),
            "d_state parse errors must not be attributed to d_source, got {message}"
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_ignores_separator_token_like_ngspice() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/malformed";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, " * indented comment\n0 1s bogus 0\n")
            .expect("register malformed virtual d_state data");

        let model = DigitalStateMachine;
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 0);
        ctx.set_port_width("out", 1);
        ctx.set_string_param("state_file", state_file);
        model.init(&mut ctx).expect("d_state init");

        model
            .evaluate(&mut ctx)
            .expect("ngspice ignores the token between input bits and next state");
        assert!(
            !ctx.take_pending_events().is_empty(),
            "accepted d_state row should emit its initial output"
        );

        unregister_test_data_file(state_file);
    }

    #[test]
    fn d_state_rollbackable_probe_does_not_commit_current_state_or_edges() {
        let _guard = data_file_test_guard();
        let state_file = "virtual://d_state/rollback-state";
        unregister_test_data_file(state_file);
        data_file::register_data_file(state_file, "0 0s 1 -> 1\n1 1s 0 -> 0\n")
            .expect("register virtual d_state table");

        let model = DigitalStateMachine;
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_string_param("state_file", state_file);
        ctx.set_param("clk_delay", 2.0e-9);
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_input_digital("clk", DigitalValue::zero());
        ctx.set_input_digital("reset", DigitalValue::zero());
        model.init(&mut ctx).expect("d_state init");

        model.evaluate(&mut ctx).expect("d_state initializes");
        let _ = ctx.take_pending_events();
        assert_eq!(ctx.int_state(1), 0);
        assert_eq!(ctx.int_state(2), 0);

        ctx.time = 1.0e-9;
        ctx.set_input_digital("clk", DigitalValue::one());
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        model
            .evaluate(&mut ctx)
            .expect("d_state rollback probe evaluates");
        let events = ctx.take_pending_events();
        assert!(
            events
                .iter()
                .any(|event| event.delay == 2.0e-9 && event.values == vec![DigitalValue::one()]),
            "rollbackable clock probe should expose the trial transition output, got {events:?}"
        );
        assert_eq!(
            ctx.int_state(1),
            0,
            "rollbackable clock probe must not commit current state"
        );
        assert_eq!(
            ctx.int_state(2),
            0,
            "rollbackable clock probe must not commit previous clock state"
        );

        ctx.set_evaluation_phase(EvaluationPhase::DirectEvaluation);
        model
            .evaluate(&mut ctx)
            .expect("d_state direct evaluation after probe");
        assert_eq!(ctx.int_state(1), 1);
        assert_eq!(ctx.int_state(2), 1);

        unregister_test_data_file(state_file);
    }
}
