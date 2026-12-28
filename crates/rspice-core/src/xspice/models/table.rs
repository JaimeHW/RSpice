//! Official file-backed XSPICE `table2d` and `table3d` code models.

use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, ParamSpec, PortDirection, PortSpec, PortType,
    XspicePeriodicSupport, XspiceSmallSignalDescriptor, data_file,
};
use crate::{Complex64, Value};
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, Weak,
    atomic::{AtomicUsize, Ordering},
};

const BOUNDARY_DERIVATIVE_RAMP_FRACTION: Value = 0.125;
const TABLE2D_RESOURCE: &str = "xspice.table2d.data";
const TABLE3D_RESOURCE: &str = "xspice.table3d.data";
const TABLE2D_EVAL_RESOURCE: &str = "xspice.table2d.eval";
const TABLE3D_EVAL_RESOURCE: &str = "xspice.table3d.eval";
const TABLE_EVAL_SCRATCH_RESOURCE: &str = "xspice.table.eval_scratch";
const AXIS_UNSET_ENO_INDEX: usize = usize::MAX;
const AXIS_CURSOR_LINEAR_STEPS: usize = 8;

#[derive(Debug, Default)]
pub struct Table2D;

#[derive(Debug, Default)]
pub struct Table3D;

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
enum TableKind {
    Table2D,
    Table3D,
}

impl TableKind {
    fn model_name(self) -> &'static str {
        match self {
            TableKind::Table2D => "table2d",
            TableKind::Table3D => "table3d",
        }
    }

    fn default_file(self) -> &'static str {
        match self {
            TableKind::Table2D => "2D-table-model.txt",
            TableKind::Table3D => "3D-table-model.txt",
        }
    }
}

#[derive(Debug)]
struct TableAxis {
    values: Vec<Value>,
    local_diffs: Vec<Value>,
    inverse_spans: Vec<Value>,
    lower_ramp: Value,
    upper_ramp: Value,
    last_eno_index: AtomicUsize,
}

impl Clone for TableAxis {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            local_diffs: self.local_diffs.clone(),
            inverse_spans: self.inverse_spans.clone(),
            lower_ramp: self.lower_ramp,
            upper_ramp: self.upper_ramp,
            last_eno_index: AtomicUsize::new(AXIS_UNSET_ENO_INDEX),
        }
    }
}

impl TableAxis {
    fn new(values: Vec<Value>) -> Self {
        debug_assert!(values.len() >= 2);

        let inverse_spans = values
            .windows(2)
            .map(|window| 1.0 / (window[1] - window[0]))
            .collect();

        let scaled_span = |left: Value, right: Value, scale: Value| {
            let span = right - left;
            if span.is_finite() {
                scale * span
            } else {
                scale * right - scale * left
            }
        };
        let last_index = values.len() - 1;
        let local_diffs = (0..values.len())
            .map(|index| {
                if index == 0 {
                    values[1] - values[0]
                } else if index >= last_index {
                    values[last_index] - values[last_index - 1]
                } else {
                    scaled_span(values[index - 1], values[index + 1], 0.5)
                }
            })
            .collect();

        let lower_ramp = scaled_span(values[0], values[1], BOUNDARY_DERIVATIVE_RAMP_FRACTION);
        let upper_ramp = scaled_span(
            values[last_index - 1],
            values[last_index],
            BOUNDARY_DERIVATIVE_RAMP_FRACTION,
        );

        Self {
            values,
            local_diffs,
            inverse_spans,
            lower_ramp,
            upper_ramp,
            last_eno_index: AtomicUsize::new(AXIS_UNSET_ENO_INDEX),
        }
    }

    fn len(&self) -> usize {
        self.values.len()
    }

    fn values(&self) -> &[Value] {
        &self.values
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.local_diffs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.inverse_spans
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
    }
}

#[derive(Debug, Clone)]
struct TableLine<'a> {
    line: usize,
    header_ignored: bool,
    data_comment: bool,
    tokens: Vec<&'a str>,
}

#[derive(Debug)]
struct TokenCursor<'a> {
    lines: Vec<TableLine<'a>>,
    next: usize,
}

impl<'a> TokenCursor<'a> {
    fn new(lines: Vec<TableLine<'a>>) -> Self {
        Self { lines, next: 0 }
    }

    fn next_line(&mut self, file: &str, model: &str, role: &str) -> CmResult<&TableLine<'a>> {
        self.skip_header_ignored();
        let index = self.next;
        if self.lines.get(index).is_none() {
            return Err(table_file_error(
                model,
                file,
                format!("missing {role}; table file ended early"),
            ));
        }
        self.next += 1;
        Ok(&self.lines[index])
    }

    fn next_data_line_optional(&mut self) -> Option<&TableLine<'a>> {
        loop {
            let index = self.next;
            let line = self.lines.get(index)?;
            self.next += 1;
            if line.data_comment {
                continue;
            }
            return Some(line);
        }
    }

    fn skip_header_ignored(&mut self) {
        while self
            .lines
            .get(self.next)
            .is_some_and(|line| line.header_ignored)
        {
            self.next += 1;
        }
    }

    fn next_dimension(&mut self, file: &str, model: &str, role: &str) -> CmResult<usize> {
        let line = self.next_line(file, model, role)?;
        let token = line.tokens.first().copied().ok_or_else(|| {
            table_line_error(model, file, line.line, format!("missing {role} token"))
        })?;
        let value = parse_table_spice_value(token);
        let truncated = value.trunc();
        if !value.is_finite() || truncated < 2.0 || truncated > usize::MAX as Value {
            return Err(table_line_error(
                model,
                file,
                line.line,
                format!("{role} must truncate to an integer >= 2, got {}", token),
            ));
        }
        Ok(truncated as usize)
    }

    fn reject_extra_tokens(&self, file: &str, model: &str) -> CmResult<()> {
        if let Some(line) = self
            .lines
            .iter()
            .skip(self.next)
            .find(|line| !line.header_ignored)
        {
            let token = line.tokens.first().copied().unwrap_or("");
            return Err(table_line_error(
                model,
                file,
                line.line,
                format!("unexpected extra token '{token}'"),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct Table2DData {
    x: TableAxis,
    y: TableAxis,
    values: Vec<Value>,
}

#[derive(Debug, Clone)]
struct Table3DData {
    x: TableAxis,
    y: TableAxis,
    z: TableAxis,
    values: Vec<Value>,
}

impl Table2DData {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.x.retained_bytes())
            .saturating_add(self.y.retained_bytes())
            .saturating_add(
                self.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
    }
}

impl Table3DData {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.x.retained_bytes())
            .saturating_add(self.y.retained_bytes())
            .saturating_add(self.z.retained_bytes())
            .saturating_add(
                self.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
    }
}

#[derive(Debug, Clone, Copy)]
struct AxisEval {
    lower: usize,
    upper: usize,
    t: Value,
    derivative_scale: Value,
    eno_index: usize,
    eno_offset: Value,
    local_diff: Value,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TableEval2D {
    value: Value,
    dx: Value,
    dy: Value,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TableEval3D {
    value: Value,
    dx: Value,
    dy: Value,
    dz: Value,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct TableCacheKey {
    file: String,
    len: u64,
    modified_nanos: u128,
    content_hash: u64,
    virtual_file: bool,
}

impl TableCacheKey {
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
struct Table2DResource {
    file: data_file::FileInputSignature,
    table: Arc<Table2DData>,
}

#[derive(Debug, Clone)]
struct Table3DResource {
    file: data_file::FileInputSignature,
    table: Arc<Table3DData>,
}

#[derive(Debug, Clone, PartialEq)]
struct Table2DEvalSignature {
    order: usize,
    offset: Value,
    gain: Value,
    inx: Value,
    iny: Value,
}

#[derive(Debug, Clone)]
struct Table2DEvalResource {
    // A second init may replace the table before the next evaluation.
    // Keep its allocation identity alive without retaining its grid.
    table: Weak<Table2DData>,
    signature: Table2DEvalSignature,
    result: TableEval2D,
}

#[derive(Debug, Clone, PartialEq)]
struct Table3DEvalSignature {
    order: usize,
    offset: Value,
    gain: Value,
    inx: Value,
    iny: Value,
    inz: Value,
}

#[derive(Debug, Clone)]
struct Table3DEvalResource {
    table: Weak<Table3DData>,
    signature: Table3DEvalSignature,
    result: TableEval3D,
}

#[derive(Debug, Default)]
struct TableEvalScratch {
    values_along_y: Vec<Value>,
    dx_along_y: Vec<Value>,
    x_scratch: Vec<Value>,
    y_scratch: Vec<Value>,
    values_over_zy: Vec<Value>,
    dx_over_zy: Vec<Value>,
    yz_x_scratch: Vec<Value>,
    yz_y_scratch: Vec<Value>,
}

// The loader charges both the tokenizer's lines and tokens and the final
// grid, which can include implicit zero rows. Retain the larger count so
// a shared hit obeys the same limit as a cold load.
type TableCacheEntry<T> = (Arc<T>, usize);

#[derive(Debug)]
struct TableDataCache<T> {
    virtual_epoch: u64,
    entries: crate::resource::BoundedCache<TableCacheKey, TableCacheEntry<T>>,
}

impl<T> Default for TableDataCache<T> {
    fn default() -> Self {
        Self {
            virtual_epoch: 0,
            entries: crate::resource::BoundedCache::default(),
        }
    }
}

impl<T> TableDataCache<T> {
    fn with_entries<R>(
        &mut self,
        operation: impl FnOnce(
            &mut crate::resource::BoundedCache<TableCacheKey, TableCacheEntry<T>>,
            &data_file::VirtualDataFileSnapshot<'_>,
        ) -> R,
    ) -> R {
        let virtual_epoch = &mut self.virtual_epoch;
        let entries = &mut self.entries;
        data_file::with_virtual_data_file_snapshot(|snapshot| {
            if snapshot.sync_epoch(virtual_epoch) {
                entries.retain(|key, _| {
                    !key.virtual_file || snapshot.contains(&key.file, key.stamp())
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

fn shared_table2d_cache() -> &'static Mutex<TableDataCache<Table2DData>> {
    static CACHE: OnceLock<Mutex<TableDataCache<Table2DData>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TableDataCache::default()))
}

fn shared_table3d_cache() -> &'static Mutex<TableDataCache<Table3DData>> {
    static CACHE: OnceLock<Mutex<TableDataCache<Table3DData>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TableDataCache::default()))
}

fn lock_shared_table2d_cache() -> MutexGuard<'static, TableDataCache<Table2DData>> {
    shared_table2d_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_shared_table3d_cache() -> MutexGuard<'static, TableDataCache<Table3DData>> {
    shared_table3d_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
thread_local! {
    /// One test's private table caches, installed by [`TableCacheScope`].
    ///
    /// # Why thread-local, and not the shared caches
    ///
    /// `cargo test` runs a binary's tests concurrently in one process, so a
    /// test that asserts what a table cache retains is really asserting over
    /// every other test's table activity as well. A sibling that clears a
    /// cache, or that loads through a smaller shared-cache budget, evicts the
    /// entry under assertion, and the test then fails on the scheduler instead
    /// of on the retention policy it exists to pin. A thread-local cache is
    /// private to the test that installed it, under both `--test-threads=1`
    /// and the default.
    ///
    /// The policy under test is the same code either way — [`TableDataCache`]
    /// and the [`crate::resource::BoundedCache`] beneath it — and only the
    /// storage differs, so scoping costs no coverage. The shared caches' locks
    /// keep their own test in `table_cache_locks_recover_after_poison`.
    static SCOPED_TABLE2D_CACHE: std::cell::RefCell<Option<TableDataCache<Table2DData>>> =
        const { std::cell::RefCell::new(None) };

    /// The 3-D half of [`SCOPED_TABLE2D_CACHE`]; one [`TableCacheScope`]
    /// installs both, because a table test can load through either loader.
    static SCOPED_TABLE3D_CACHE: std::cell::RefCell<Option<TableDataCache<Table3DData>>> =
        const { std::cell::RefCell::new(None) };
}

/// Table caches private to one test, for the lifetime of the returned value.
/// Loads on this thread retain into them and never touch the shared caches.
#[cfg(test)]
struct TableCacheScope;

#[cfg(test)]
impl TableCacheScope {
    fn install() -> Self {
        SCOPED_TABLE2D_CACHE.with(install_scoped_table_cache);
        SCOPED_TABLE3D_CACHE.with(install_scoped_table_cache);
        Self
    }
}

#[cfg(test)]
impl Drop for TableCacheScope {
    fn drop(&mut self) {
        SCOPED_TABLE2D_CACHE.with(|scope| *scope.borrow_mut() = None);
        SCOPED_TABLE3D_CACHE.with(|scope| *scope.borrow_mut() = None);
    }
}

#[cfg(test)]
fn install_scoped_table_cache<T>(scope: &std::cell::RefCell<Option<TableDataCache<T>>>) {
    let mut scope = scope.borrow_mut();
    assert!(
        scope.is_none(),
        "one table cache scope per test: this thread already installed one"
    );
    let mut cache = TableDataCache::default();
    cache.clear();
    *scope = Some(cache);
}

/// Run `operation` against the 2-D table cache this thread loads through.
fn with_table2d_cache<R>(operation: impl FnOnce(&mut TableDataCache<Table2DData>) -> R) -> R {
    #[cfg(test)]
    {
        if SCOPED_TABLE2D_CACHE.with(|scope| scope.borrow().is_some()) {
            return SCOPED_TABLE2D_CACHE.with(|scope| {
                operation(
                    scope
                        .borrow_mut()
                        .as_mut()
                        .expect("a scoped table cache stays installed for its whole scope"),
                )
            });
        }
    }

    operation(&mut lock_shared_table2d_cache())
}

/// Run `operation` against the 3-D table cache this thread loads through.
fn with_table3d_cache<R>(operation: impl FnOnce(&mut TableDataCache<Table3DData>) -> R) -> R {
    #[cfg(test)]
    {
        if SCOPED_TABLE3D_CACHE.with(|scope| scope.borrow().is_some()) {
            return SCOPED_TABLE3D_CACHE.with(|scope| {
                operation(
                    scope
                        .borrow_mut()
                        .as_mut()
                        .expect("a scoped table cache stays installed for its whole scope"),
                )
            });
        }
    }

    operation(&mut lock_shared_table3d_cache())
}

fn table_cache_entry_bytes<T>(key: &TableCacheKey, retained_value_bytes: usize) -> usize {
    crate::resource::estimated_cache_entry_bytes::<TableCacheKey, TableCacheEntry<T>>(
        key.file.len(),
        retained_value_bytes,
    )
}

fn table_file_error(model: &str, file: &str, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("{model} file '{}': {}", file, message.into()))
}

fn table_line_error(model: &str, file: &str, line: usize, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!(
        "{model} file '{}' line {}: {}",
        file,
        line,
        message.into()
    ))
}

fn table_eval_error(message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("table interpolation: {}", message.into()))
}

fn resize_table_scratch<T: Clone + From<Value>>(
    context: &str,
    values: &mut Vec<T>,
    len: usize,
) -> CmResult<()> {
    crate::xspice::context::try_reserve_to_len(values, len).map_err(|err| {
        table_eval_error(format!(
            "{context}: unable to reserve {len} value(s): {err}"
        ))
    })?;
    values.resize(len, T::from(0.0));
    Ok(())
}

fn invalid_table_param(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn parse_table_spice_value(token: &str) -> Value {
    data_file::parse_ngspice_spice_value(token)
}

fn table_cache_key(file: &str, stamp: data_file::DataFileStamp) -> TableCacheKey {
    TableCacheKey {
        file: file.to_string(),
        len: stamp.len,
        modified_nanos: stamp.modified_nanos,
        content_hash: stamp.content_hash,
        virtual_file: stamp.virtual_file,
    }
}

fn table_line_data(line: &str) -> (&str, bool, bool) {
    let data_comment = line.starts_with('*');
    let header_ignored = line.is_empty() || data_comment;
    let data = if data_comment { "" } else { line.trim() };
    (data, header_ignored, data_comment)
}

fn tokenize_table_contents_limited<'a>(
    model: &str,
    file: &str,
    contents: &'a str,
    item_limit: usize,
) -> CmResult<(Vec<TableLine<'a>>, usize)> {
    let mut lines = Vec::new();
    let mut parsed_items = 0usize;

    for (line_idx, line) in contents.lines().enumerate() {
        parsed_items = parsed_items.saturating_add(1);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            parsed_items,
            item_limit,
        )
        .map_err(|error| table_file_error(model, file, error.to_string()))?;
        let line_no = line_idx + 1;
        let (data, header_ignored, data_comment) = table_line_data(line);
        let mut tokens = Vec::new();
        if !header_ignored {
            for token in
                data.split(|ch: char| ch.is_whitespace() || matches!(ch, '=' | '(' | ')' | ','))
            {
                if token.is_empty() {
                    continue;
                }
                parsed_items = parsed_items.saturating_add(1);
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ExternalDataValues,
                    parsed_items,
                    item_limit,
                )
                .map_err(|error| table_file_error(model, file, error.to_string()))?;
                tokens.try_reserve(1).map_err(|error| {
                    table_file_error(
                        model,
                        file,
                        format!("unable to reserve token on line {line_no}: {error}"),
                    )
                })?;
                tokens.push(token);
            }
        }
        lines.try_reserve(1).map_err(|error| {
            table_file_error(
                model,
                file,
                format!("unable to reserve parsed line {line_no}: {error}"),
            )
        })?;
        lines.push(TableLine {
            line: line_no,
            header_ignored,
            data_comment,
            tokens,
        });
    }

    if !lines.iter().any(|line| !line.header_ignored) {
        return Err(table_file_error(model, file, "contains no table data"));
    }

    Ok((lines, parsed_items))
}

fn parse_axis(
    cursor: &mut TokenCursor<'_>,
    file: &str,
    model: &str,
    role: &str,
    len: usize,
) -> CmResult<TableAxis> {
    let row = cursor.next_line(file, model, role)?;
    if row.tokens.len() > len {
        return Err(table_line_error(
            model,
            file,
            row.line,
            format!("too many numbers in {role} row"),
        ));
    }
    if row.tokens.len() < len {
        return Err(table_line_error(
            model,
            file,
            row.line,
            format!("not enough numbers in {role} row"),
        ));
    }

    let mut axis = Vec::new();
    axis.try_reserve_exact(len).map_err(|err| {
        table_file_error(
            model,
            file,
            format!("unable to reserve {len} {role} axis value(s): {err}"),
        )
    })?;
    for (index, token) in row.tokens.iter().copied().enumerate() {
        let value = parse_table_spice_value(token);
        if !value.is_finite() {
            return Err(table_line_error(
                model,
                file,
                row.line,
                format!("{role}[{index}] must be finite, got {token}"),
            ));
        }
        if let Some(previous) = axis.last()
            && value <= *previous
        {
            return Err(table_file_error(
                model,
                file,
                format!("{role} axis values must be strictly increasing"),
            ));
        }
        axis.push(value);
    }
    Ok(TableAxis::new(axis))
}

fn checked_table_value_count(model: &str, file: &str, dimensions: &[usize]) -> CmResult<usize> {
    dimensions
        .iter()
        .try_fold(1usize, |count, dimension| count.checked_mul(*dimension))
        .ok_or_else(|| {
            let shape = dimensions
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(" x ");
            table_file_error(
                model,
                file,
                format!("table dimensions {shape} exceed addressable memory"),
            )
        })
}

fn reserve_table_values(
    values: &mut Vec<Value>,
    model: &str,
    file: &str,
    additional: usize,
) -> CmResult<()> {
    values.try_reserve_exact(additional).map_err(|err| {
        table_file_error(
            model,
            file,
            format!("unable to reserve table storage for {additional} values: {err}"),
        )
    })
}

fn parse_table2d_values(
    cursor: &mut TokenCursor<'_>,
    file: &str,
    model: &str,
    x_len: usize,
    y_len: usize,
) -> CmResult<Vec<Value>> {
    let table_len = checked_table_value_count(model, file, &[x_len, y_len])?;
    let mut values = Vec::new();
    reserve_table_values(&mut values, model, file, table_len)?;
    for row in 0..y_len {
        let Some(table_row) = cursor.next_data_line_optional() else {
            let missing = checked_table_value_count(model, file, &[x_len, y_len - row])?;
            reserve_table_values(&mut values, model, file, missing)?;
            let new_len = values.len().checked_add(missing).ok_or_else(|| {
                table_file_error(model, file, "table dimensions exceed addressable memory")
            })?;
            values.resize(new_len, 0.0);
            break;
        };
        if table_row.tokens.len() > x_len {
            return Err(table_line_error(
                model,
                file,
                table_row.line,
                format!("too many numbers in y row no. {}", row + 1),
            ));
        }
        if table_row.tokens.len() < x_len {
            return Err(table_line_error(
                model,
                file,
                table_row.line,
                format!("not enough numbers in y row no. {}", row + 1),
            ));
        }
        for (column, token) in table_row.tokens.iter().copied().enumerate() {
            let value = parse_table_spice_value(token);
            if !value.is_finite() {
                return Err(table_line_error(
                    model,
                    file,
                    table_row.line,
                    format!(
                        "table value row {row} column {column} must be finite, got {}",
                        token
                    ),
                ));
            }
            values.push(value);
        }
    }
    Ok(values)
}

fn parse_table3d_values(
    cursor: &mut TokenCursor<'_>,
    file: &str,
    model: &str,
    x_len: usize,
    y_len: usize,
    z_len: usize,
) -> CmResult<Vec<Value>> {
    let table_len = checked_table_value_count(model, file, &[x_len, y_len, z_len])?;
    let mut values = Vec::new();
    reserve_table_values(&mut values, model, file, table_len)?;
    for z in 0..z_len {
        for y in 0..y_len {
            let table_row = cursor.next_data_line_optional().ok_or_else(|| {
                table_file_error(
                    model,
                    file,
                    format!("missing table {z} row {y}; table file ended early"),
                )
            })?;
            if table_row.tokens.len() > x_len {
                return Err(table_line_error(
                    model,
                    file,
                    table_row.line,
                    format!("too many numbers in y row no. {y} of table {z}"),
                ));
            }
            if table_row.tokens.len() < x_len {
                return Err(table_line_error(
                    model,
                    file,
                    table_row.line,
                    format!("not enough numbers in y row no. {y} of table {z}"),
                ));
            }
            for (x, token) in table_row.tokens.iter().copied().enumerate() {
                let value = parse_table_spice_value(token);
                if !value.is_finite() {
                    return Err(table_line_error(
                        model,
                        file,
                        table_row.line,
                        format!(
                            "table value z {z} row {y} column {x} must be finite, got {}",
                            token
                        ),
                    ));
                }
                values.push(value);
            }
        }
    }
    Ok(values)
}

/// Test-only unlimited variant; production parses through
/// `parse_table2d_contents_limited` with the run's resource limits.
#[cfg(test)]
fn parse_table2d_contents(file: &str, contents: &str) -> CmResult<Table2DData> {
    parse_table2d_contents_limited(
        file,
        contents,
        crate::resource::ResourceLimits::default().max_external_data_values,
    )
    .map(|(table, _)| table)
}

fn parse_table2d_contents_limited(
    file: &str,
    contents: &str,
    value_limit: usize,
) -> CmResult<(Table2DData, usize)> {
    let model = TableKind::Table2D.model_name();
    let (lines, parsed_items) =
        tokenize_table_contents_limited(model, file, contents, value_limit)?;
    let mut cursor = TokenCursor::new(lines);
    let x_len = cursor.next_dimension(file, model, "x dimension")?;
    let y_len = cursor.next_dimension(file, model, "y dimension")?;
    let retained_values = checked_table_value_count(model, file, &[x_len, y_len])?
        .saturating_add(x_len)
        .saturating_add(y_len);
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataValues,
        retained_values,
        value_limit,
    )
    .map_err(|error| table_file_error(model, file, error.to_string()))?;
    let x = parse_axis(&mut cursor, file, model, "x", x_len)?;
    let y = parse_axis(&mut cursor, file, model, "y", y_len)?;
    let values = parse_table2d_values(&mut cursor, file, model, x_len, y_len)?;
    cursor.reject_extra_tokens(file, model)?;
    Ok((
        Table2DData { x, y, values },
        parsed_items.max(retained_values),
    ))
}

/// Test-only unlimited variant; production parses through
/// `parse_table3d_contents_limited` with the run's resource limits.
#[cfg(test)]
fn parse_table3d_contents(file: &str, contents: &str) -> CmResult<Table3DData> {
    parse_table3d_contents_limited(
        file,
        contents,
        crate::resource::ResourceLimits::default().max_external_data_values,
    )
    .map(|(table, _)| table)
}

fn parse_table3d_contents_limited(
    file: &str,
    contents: &str,
    value_limit: usize,
) -> CmResult<(Table3DData, usize)> {
    let model = TableKind::Table3D.model_name();
    let (lines, parsed_items) =
        tokenize_table_contents_limited(model, file, contents, value_limit)?;
    let mut cursor = TokenCursor::new(lines);
    let x_len = cursor.next_dimension(file, model, "x dimension")?;
    let y_len = cursor.next_dimension(file, model, "y dimension")?;
    let z_len = cursor.next_dimension(file, model, "z dimension")?;
    let retained_values = checked_table_value_count(model, file, &[x_len, y_len, z_len])?
        .saturating_add(x_len)
        .saturating_add(y_len)
        .saturating_add(z_len);
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataValues,
        retained_values,
        value_limit,
    )
    .map_err(|error| table_file_error(model, file, error.to_string()))?;
    let x = parse_axis(&mut cursor, file, model, "x", x_len)?;
    let y = parse_axis(&mut cursor, file, model, "y", y_len)?;
    let z = parse_axis(&mut cursor, file, model, "z", z_len)?;
    let values = parse_table3d_values(&mut cursor, file, model, x_len, y_len, z_len)?;
    Ok((
        Table3DData { x, y, z, values },
        parsed_items.max(retained_values),
    ))
}

fn table_order(ctx: &CmContext) -> CmResult<usize> {
    let order = ctx.param("order");
    if !order.is_finite() || (order.round() - order).abs() > 1.0e-12 {
        return Err(invalid_table_param("order", "must be a finite integer"));
    }
    let order = order.round().max(2.0) as usize;
    // Every ENO grid check first computes 2 * order - 2. Reject an
    // unaddressable window before computing it or opening the table.
    if order > usize::MAX / 2 {
        return Err(invalid_table_param(
            "order",
            "interpolation window is too large",
        ));
    }
    Ok(order)
}

fn table_scale_param(ctx: &CmContext, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(invalid_table_param(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value)
}

fn table_scale_params(ctx: &CmContext) -> CmResult<(Value, Value)> {
    Ok((
        table_scale_param(ctx, "offset")?,
        table_scale_param(ctx, "gain")?,
    ))
}

fn validate_table2d_order(table: &Table2DData, order: usize) -> CmResult<()> {
    let y_window = 2 * order - 2;
    if order > table.x.len() || y_window > table.y.len() {
        return Err(invalid_table_param(
            "order",
            format!(
                "order {order} exceeds table2d grid: requires at least {order} x-points and {y_window} y-points, got {} x {}",
                table.x.len(),
                table.y.len()
            ),
        ));
    }
    Ok(())
}

fn validate_table3d_order(table: &Table3DData, order: usize) -> CmResult<()> {
    let yz_window = 2 * order - 2;
    if order > table.x.len() || yz_window > table.y.len() || yz_window > table.z.len() {
        return Err(invalid_table_param(
            "order",
            format!(
                "order {order} exceeds table3d grid: requires at least {order} x-points and {yz_window} y/z-points, got {} x {} x {}",
                table.x.len(),
                table.y.len(),
                table.z.len()
            ),
        ));
    }
    Ok(())
}

/// Test-only unlimited variant; production loads through `load_table2d_limited`
/// with the run's resource limits.
#[cfg(test)]
fn load_table2d(file: &str) -> CmResult<(Arc<Table2DData>, Option<data_file::DataFileStamp>)> {
    load_table2d_limited(file, crate::resource::ResourceLimits::default())
}

fn load_table2d_limited(
    file: &str,
    resource_limits: crate::resource::ResourceLimits,
) -> CmResult<(Arc<Table2DData>, Option<data_file::DataFileStamp>)> {
    let model = TableKind::Table2D.model_name();
    let (contents, stamp) =
        data_file::read_to_string_with_stamp_limited(file, resource_limits.max_external_data_bytes)
            .map_err(|err| table_file_error(model, file, err))?;
    let virtual_stamp = data_file::loaded_virtual_data_file_stamp(stamp);
    let key = table_cache_key(file, stamp);
    let cached = with_table2d_cache(|cache| {
        cache.with_entries(|entries, snapshot| {
            entries.enforce_limit(resource_limits.max_shared_cache_bytes);
            (!key.virtual_file || snapshot.contains(&key.file, key.stamp()))
                .then(|| entries.get_cloned(&key))
                .flatten()
        })
    });
    if let Some((table, required_values)) = cached {
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            required_values,
            resource_limits.max_external_data_values,
        )
        .map_err(|error| table_file_error(model, file, error.to_string()))?;
        return Ok((table, virtual_stamp));
    }

    let (table, required_values) =
        parse_table2d_contents_limited(file, &contents, resource_limits.max_external_data_values)?;
    let retained_bytes = table_cache_entry_bytes::<Table2DData>(&key, table.retained_bytes());
    let entry = (Arc::new(table), required_values);
    let (table, _) = with_table2d_cache(|cache| {
        cache.with_entries(|entries, snapshot| {
            if key.virtual_file && !snapshot.contains(&key.file, key.stamp()) {
                entry
            } else {
                entries.insert_or_get(
                    key,
                    entry,
                    retained_bytes,
                    resource_limits.max_shared_cache_bytes,
                )
            }
        })
    });
    Ok((table, virtual_stamp))
}

/// Test-only unlimited variant; production loads through `load_table3d_limited`
/// with the run's resource limits.
#[cfg(test)]
fn load_table3d(file: &str) -> CmResult<(Arc<Table3DData>, Option<data_file::DataFileStamp>)> {
    load_table3d_limited(file, crate::resource::ResourceLimits::default())
}

fn load_table3d_limited(
    file: &str,
    resource_limits: crate::resource::ResourceLimits,
) -> CmResult<(Arc<Table3DData>, Option<data_file::DataFileStamp>)> {
    let model = TableKind::Table3D.model_name();
    let (contents, stamp) =
        data_file::read_to_string_with_stamp_limited(file, resource_limits.max_external_data_bytes)
            .map_err(|err| table_file_error(model, file, err))?;
    let virtual_stamp = data_file::loaded_virtual_data_file_stamp(stamp);
    let key = table_cache_key(file, stamp);
    let cached = with_table3d_cache(|cache| {
        cache.with_entries(|entries, snapshot| {
            entries.enforce_limit(resource_limits.max_shared_cache_bytes);
            (!key.virtual_file || snapshot.contains(&key.file, key.stamp()))
                .then(|| entries.get_cloned(&key))
                .flatten()
        })
    });
    if let Some((table, required_values)) = cached {
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            required_values,
            resource_limits.max_external_data_values,
        )
        .map_err(|error| table_file_error(model, file, error.to_string()))?;
        return Ok((table, virtual_stamp));
    }

    let (table, required_values) =
        parse_table3d_contents_limited(file, &contents, resource_limits.max_external_data_values)?;
    let retained_bytes = table_cache_entry_bytes::<Table3DData>(&key, table.retained_bytes());
    let entry = (Arc::new(table), required_values);
    let (table, _) = with_table3d_cache(|cache| {
        cache.with_entries(|entries, snapshot| {
            if key.virtual_file && !snapshot.contains(&key.file, key.stamp()) {
                entry
            } else {
                entries.insert_or_get(
                    key,
                    entry,
                    retained_bytes,
                    resource_limits.max_shared_cache_bytes,
                )
            }
        })
    });
    Ok((table, virtual_stamp))
}

fn table2d_resource(ctx: &CmContext, file: &str) -> Option<Arc<Table2DData>> {
    let resource = ctx.resource::<Table2DResource>(TABLE2D_RESOURCE)?;
    let virtual_stamp = data_file::virtual_data_file_stamp(file);
    (resource.file == data_file::FileInputSignature::new(ctx, virtual_stamp))
        .then(|| Arc::clone(&resource.table))
}

fn table3d_resource(ctx: &CmContext, file: &str) -> Option<Arc<Table3DData>> {
    let resource = ctx.resource::<Table3DResource>(TABLE3D_RESOURCE)?;
    let virtual_stamp = data_file::virtual_data_file_stamp(file);
    (resource.file == data_file::FileInputSignature::new(ctx, virtual_stamp))
        .then(|| Arc::clone(&resource.table))
}

fn ensure_table_eval_scratch(ctx: &mut CmContext) {
    if ctx
        .resource::<TableEvalScratch>(TABLE_EVAL_SCRATCH_RESOURCE)
        .is_none()
    {
        ctx.set_resource(
            TABLE_EVAL_SCRATCH_RESOURCE,
            Arc::new(TableEvalScratch::default()),
        );
    }
}

fn with_table_eval_scratch_mut<R>(
    ctx: &mut CmContext,
    order: usize,
    evaluate: impl FnOnce(&mut TableEvalScratch) -> R,
) -> R {
    if order == 2 {
        return evaluate(&mut TableEvalScratch::default());
    }
    ensure_table_eval_scratch(ctx);
    if let Some(scratch) = ctx.resource_mut::<TableEvalScratch>(TABLE_EVAL_SCRATCH_RESOURCE) {
        return evaluate(scratch);
    }

    let mut scratch = TableEvalScratch::default();
    evaluate(&mut scratch)
}

fn load_table2d_for_context(ctx: &mut CmContext) -> CmResult<Arc<Table2DData>> {
    let file = table_file_param(ctx, TableKind::Table2D);
    if let Some(table) = table2d_resource(ctx, file) {
        return Ok(table);
    }

    let (table, virtual_stamp) = load_table2d_limited(file, ctx.resource_limits())?;
    ctx.set_resource(
        TABLE2D_RESOURCE,
        Arc::new(Table2DResource {
            file: data_file::FileInputSignature::new(ctx, virtual_stamp),
            table: Arc::clone(&table),
        }),
    );
    Ok(table)
}

fn load_table3d_for_context(ctx: &mut CmContext) -> CmResult<Arc<Table3DData>> {
    let file = table_file_param(ctx, TableKind::Table3D);
    if let Some(table) = table3d_resource(ctx, file) {
        return Ok(table);
    }

    let (table, virtual_stamp) = load_table3d_limited(file, ctx.resource_limits())?;
    ctx.set_resource(
        TABLE3D_RESOURCE,
        Arc::new(Table3DResource {
            file: data_file::FileInputSignature::new(ctx, virtual_stamp),
            table: Arc::clone(&table),
        }),
    );
    Ok(table)
}

fn load_table2d_from_context(ctx: &CmContext, file: &str) -> CmResult<Arc<Table2DData>> {
    table2d_resource(ctx, file).map_or_else(
        || load_table2d_limited(file, ctx.resource_limits()).map(|(table, _)| table),
        Ok,
    )
}

fn load_table3d_from_context(ctx: &CmContext, file: &str) -> CmResult<Arc<Table3DData>> {
    table3d_resource(ctx, file).map_or_else(
        || load_table3d_limited(file, ctx.resource_limits()).map(|(table, _)| table),
        Ok,
    )
}

fn axis_eno_contains(values: &[Value], index: usize, clamped: Value) -> bool {
    debug_assert!(index < values.len());
    let last_index = values.len() - 1;
    if index >= last_index {
        clamped >= values[last_index]
    } else {
        values[index] <= clamped && clamped < values[index + 1]
    }
}

fn axis_eno_index_binary(values: &[Value], clamped: Value) -> usize {
    values
        .partition_point(|value| *value <= clamped)
        .saturating_sub(1)
        .min(values.len() - 1)
}

fn axis_eno_index_with_cursor(axis: &TableAxis, clamped: Value) -> usize {
    let values = axis.values();
    let last_index = values.len() - 1;
    let mut index = axis.last_eno_index.load(Ordering::Relaxed);

    if index == AXIS_UNSET_ENO_INDEX || index > last_index {
        index = axis_eno_index_binary(values, clamped);
        axis.last_eno_index.store(index, Ordering::Relaxed);
        return index;
    }

    if axis_eno_contains(values, index, clamped) {
        return index;
    }

    let mut steps = 0;
    if index < last_index && clamped >= values[index + 1] {
        while index < last_index && clamped >= values[index + 1] && steps < AXIS_CURSOR_LINEAR_STEPS
        {
            index += 1;
            steps += 1;
        }
    } else {
        while index > 0 && clamped < values[index] && steps < AXIS_CURSOR_LINEAR_STEPS {
            index -= 1;
            steps += 1;
        }
    }

    if !axis_eno_contains(values, index, clamped) {
        index = axis_eno_index_binary(values, clamped);
    }
    axis.last_eno_index.store(index, Ordering::Relaxed);
    index
}

fn axis_eval(axis: &TableAxis, input: Value) -> AxisEval {
    let values = axis.values();
    let last_index = values.len() - 1;
    let first = values[0];
    let last = values[last_index];

    let taper = |input: Value, endpoint: Value, width: Value| {
        if width == 0.0 {
            return 0.0;
        }
        let start = endpoint - width;
        if start.is_finite() {
            ((input - start) / width).clamp(0.0, 1.0)
        } else {
            (1.0 - (endpoint - input) / width).clamp(0.0, 1.0)
        }
    };
    let derivative_scale = if input < first {
        taper(input, first, axis.lower_ramp)
    } else if input > last {
        taper(-input, -last, axis.upper_ramp)
    } else {
        1.0
    };

    let clamped = input.clamp(first, last);
    let eno_index = axis_eno_index_with_cursor(axis, clamped);
    let eno_offset = clamped - values[eno_index];
    let local_diff = axis.local_diffs[eno_index];

    if clamped <= first {
        return AxisEval {
            lower: 0,
            upper: 1,
            t: 0.0,
            derivative_scale,
            eno_index,
            eno_offset,
            local_diff,
        };
    }
    if clamped >= last {
        return AxisEval {
            lower: last_index - 1,
            upper: last_index,
            t: 1.0,
            derivative_scale,
            eno_index,
            eno_offset,
            local_diff,
        };
    }

    let lower = eno_index.min(last_index - 1);
    AxisEval {
        lower,
        upper: lower + 1,
        t: (clamped - values[lower]) * axis.inverse_spans[lower],
        derivative_scale,
        eno_index,
        eno_offset,
        local_diff,
    }
}

fn table2d_value(table: &Table2DData, x_index: usize, y_index: usize) -> Value {
    table.values[y_index * table.x.len() + x_index]
}

fn table2d_row(table: &Table2DData, y_index: usize) -> &[Value] {
    let x_len = table.x.len();
    let start = y_index * x_len;
    &table.values[start..start + x_len]
}

fn table3d_value(table: &Table3DData, x_index: usize, y_index: usize, z_index: usize) -> Value {
    table.values[(z_index * table.y.len() + y_index) * table.x.len() + x_index]
}

fn table3d_x_row(table: &Table3DData, y_index: usize, z_index: usize) -> &[Value] {
    let x_len = table.x.len();
    let start = (z_index * table.y.len() + y_index) * x_len;
    &table.values[start..start + x_len]
}

#[derive(Debug, Clone, Copy)]
struct Eno1dEval {
    value: Value,
    derivative: Value,
}

#[derive(Debug, Clone, Copy)]
struct Eno2dEval {
    value: Value,
    dx: Value,
    dy: Value,
}

#[derive(Debug, Clone, Copy)]
struct Eno3dEval {
    dx: Value,
    dy: Value,
    dz: Value,
}

fn eno_window_start(index: usize, order: usize, len: usize) -> usize {
    let window = 2 * order - 2;
    debug_assert!(window <= len);
    if index + 2 < order {
        0
    } else if index + order > len {
        len - window
    } else {
        index + 2 - order
    }
}

/// Test-only allocating variant; production evaluates through
/// `eno1d_eval_with_scratch` against the per-instance scratch buffers.
#[cfg(test)]
fn eno1d_eval(samples: &[Value], order: usize, index: usize, offset: Value) -> CmResult<Eno1dEval> {
    let mut scratch = Vec::new();
    eno1d_eval_with_scratch(samples, order, index, offset, &mut scratch)
}

fn eno_starts(len: usize, order: usize, index: usize) -> (usize, usize) {
    let hi = index.min(len - order);
    (hi.min(index.saturating_sub(order - 2)), hi)
}

fn eno_row_offset(degree: usize, width: usize) -> usize {
    degree * width - degree.saturating_sub(1) * degree / 2
}

impl Eno1dEval {
    const OVERFLOW: Self = Self {
        value: Value::NAN,
        derivative: Value::NAN,
    };
}

// Order 3 uses either one or two neighboring quadratics. Keep the
// forward differences in registers and average tied stencils in order.
fn quadratic_eno(samples: &[Value], index: usize, offset: Value) -> Eno1dEval {
    let coefficients = |start: usize| {
        let first = samples[start + 1] - samples[start];
        (
            samples[start],
            first,
            (samples[start + 2] - samples[start + 1]) - first,
        )
    };
    let (lo, hi) = eno_starts(samples.len(), 3, index);
    let left = coefficients(lo);
    let right = coefficients(hi);
    // An overflow can make a smoother stencil appear rougher.
    if !left.2.is_finite() || !right.2.is_finite() {
        return Eno1dEval::OVERFLOW;
    }
    let smoothness = left.2.abs().min(right.2.abs());
    let mut value = 0.0;
    let mut derivative = 0.0;
    let mut count = 0;
    for (start, (base, first, second)) in [(lo, left), (hi, right)] {
        if second.abs() > smoothness {
            continue;
        }
        let relative = offset + (index - start) as Value;
        value += base;
        value += relative * first;
        value += relative * ((relative - 1.0) * 0.5) * second;
        derivative += first;
        derivative += (relative + (relative - 1.0)) * 0.5 * second;
        count += 1;
        if lo == hi {
            break;
        }
    }
    let scale = if count == 2 { 0.5 } else { 1.0 };
    Eno1dEval {
        value: value * scale,
        derivative: derivative * scale,
    }
}

fn eno1d_eval_with_scratch(
    samples: &[Value],
    order: usize,
    index: usize,
    offset: Value,
    scratch: &mut Vec<Value>,
) -> CmResult<Eno1dEval> {
    debug_assert!(order >= 2);
    debug_assert!(order <= samples.len());
    debug_assert!(index < samples.len());

    if order == 3 {
        return Ok(quadratic_eno(samples, index, offset));
    }
    let (start_lo, start_hi) = eno_starts(samples.len(), order, index);
    let window_end = start_hi + order;
    let window_len = window_end - start_lo;
    let row_offset = |degree| eno_row_offset(degree, window_len);
    let total_len = row_offset(order);
    resize_table_scratch("1-D ENO scratch", scratch, total_len)?;
    scratch[..window_len].copy_from_slice(&samples[start_lo..window_end]);
    for degree in 1..order {
        let previous = row_offset(degree - 1);
        let current = row_offset(degree);
        let row_len = window_len - degree;
        for i in 0..row_len {
            scratch[current + i] = scratch[previous + i + 1] - scratch[previous + i];
        }
    }

    let highest_order = row_offset(order - 1);
    let mut smoothness = Value::INFINITY;
    for &highest in &scratch[highest_order..] {
        if !highest.is_finite() {
            return Ok(Eno1dEval::OVERFLOW);
        }
        smoothness = smoothness.min(highest.abs());
    }

    let mut value = 0.0;
    let mut derivative = 0.0;
    let mut stencil_count = 0_usize;

    for start in start_lo..=start_hi {
        let local_start = start - start_lo;
        if scratch[highest_order + local_start].abs() > smoothness {
            continue;
        }
        stencil_count += 1;

        let relative = offset + (index - start) as Value;
        let mut basis = 1.0;
        let mut basis_derivative = 0.0;

        for degree in 0..order {
            let divided_difference = scratch[row_offset(degree) + local_start];
            value += basis * divided_difference;
            derivative += basis_derivative * divided_difference;

            let degree = degree as Value;
            let denominator = degree + 1.0;
            basis_derivative = (basis + basis_derivative * (relative - degree)) / denominator;
            basis *= (relative - degree) / denominator;
        }
    }

    let scale = 1.0 / stencil_count.max(1) as Value;
    Ok(Eno1dEval {
        value: value * scale,
        derivative: derivative * scale,
    })
}

// The usual ENO kernel only needs binary64. Retry an overflowing
// stencil with retained exponents, taking one partial at a time. The
// innermost axis is X, and each axis reuses one packed table of differences.
#[cold]
fn wide_eno_partials<const N: usize>(
    order: usize,
    axes: [(&TableAxis, AxisEval, Value); N],
    sample: impl Fn([usize; 3]) -> Value,
) -> CmResult<[Value; N]> {
    use rspice_veriloga_runtime::arithmetic::ScaledValue as Wide;
    fn evaluate(
        axes: &[(usize, usize, Wide)],
        order: usize,
        mut indices: [usize; 3],
        target: usize,
        sample: &dyn Fn([usize; 3]) -> Value,
        scratch: &mut [Vec<Wide>],
    ) -> CmResult<Wide> {
        let Some((rows, lower)) = scratch.split_last_mut() else {
            return Ok(Wide::new(sample(indices)));
        };
        let dim = lower.len();
        let (len, index, offset) = axes[dim];
        let (lo, hi) = eno_starts(len, order, index);
        let width = hi - lo + order;
        // The validated table admits a window of at most 2*order-2 samples.
        let size = order
            .checked_mul(width)
            .ok_or_else(|| table_eval_error("ENO window overflow"))?;
        resize_table_scratch("scaled ENO scratch", rows, size - order * (order - 1) / 2)?;
        for (slot, value) in rows[..width].iter_mut().enumerate() {
            indices[dim] = lo + slot;
            *value = evaluate(axes, order, indices, target, sample, lower)?;
        }
        for degree in 1..order {
            let previous = eno_row_offset(degree - 1, width);
            let current = eno_row_offset(degree, width);
            for i in 0..width - degree {
                rows[current + i] = rows[previous + i + 1].plus(rows[previous + i].negated());
            }
        }
        let magnitude = |x: Wide| if x.parts()[0] < 0.0 { x.negated() } else { x };
        let highest = &rows[eno_row_offset(order - 1, width)..];
        let mut best = magnitude(highest[0]);
        for &diff in highest {
            let size = magnitude(diff);
            if size.plus(best.negated()).parts()[0] < 0.0 {
                best = size;
            }
        }
        let mut total = Wide::new(0.0);
        let mut count = 0_usize;
        for (start, &diff) in highest.iter().enumerate() {
            if !magnitude(diff).plus(best.negated()).is_zero() {
                continue;
            }
            count += 1;
            let relative = offset.plus(Wide::new((index - lo - start) as Value));
            let mut basis = Wide::new(1.0);
            let mut derivative = Wide::new(0.0);
            for degree in 0..order {
                let weight = if dim == target { derivative } else { basis };
                total = total.plus(weight.multiply(rows[eno_row_offset(degree, width) + start]));
                let step = relative.plus(Wide::new(-(degree as Value)));
                let divisor = Wide::new((degree + 1) as Value);
                derivative = basis.plus(derivative.multiply(step)).divide(divisor);
                basis = basis.multiply(step.divide(divisor));
            }
        }
        Ok(total.multiply(Wide::new(1.0 / count as Value)))
    }

    let grid = axes.map(|(axis, at, input)| {
        let input = input.clamp(axis.values[at.lower], axis.values[at.upper]);
        let offset = Wide::new(input).plus(Wide::new(-axis.values[at.eno_index]));
        (axis.len(), at.eno_index, offset)
    });
    let mut scratch: [Vec<Wide>; N] = std::array::from_fn(|_| Vec::new());
    let mut result = [0.0; N];
    for (target, (axis, at, _)) in axes.into_iter().enumerate() {
        if at.derivative_scale == 0.0 {
            continue;
        }
        let (left, right, scale) = at.local_range(axis);
        let span = Wide::new(axis.values[right])
            .plus(Wide::new(-axis.values[left]))
            .multiply(Wide::new(scale));
        result[target] = evaluate(&grid, order, [0; 3], target, &sample, &mut scratch)?
            .divide(span)
            .multiply_binary64(at.derivative_scale);
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn eno2d_eval_grid_with_scratch<'a, F>(
    row_count: usize,
    row_at: &mut F,
    order: usize,
    x_index: usize,
    y_index: usize,
    x_offset: Value,
    y_offset: Value,
    values_along_y: &mut Vec<Value>,
    dx_along_y: &mut Vec<Value>,
    x_scratch: &mut Vec<Value>,
    y_scratch: &mut Vec<Value>,
) -> CmResult<Eno2dEval>
where
    F: FnMut(usize) -> &'a [Value],
{
    let y_window_start = eno_window_start(y_index, order, row_count);
    let y_window = 2 * order - 2;
    let y_local_index = y_index - y_window_start;

    resize_table_scratch("2-D ENO value scratch", values_along_y, y_window)?;
    resize_table_scratch("2-D ENO dx scratch", dx_along_y, y_window)?;
    for (slot, row_index) in (y_window_start..y_window_start + y_window).enumerate() {
        let row = row_at(row_index);
        let eval = eno1d_eval_with_scratch(row, order, x_index, x_offset, x_scratch)?;
        values_along_y[slot] = eval.value;
        dx_along_y[slot] = eval.derivative;
    }

    let y_eval =
        eno1d_eval_with_scratch(values_along_y, order, y_local_index, y_offset, y_scratch)?;
    let dx_eval = eno1d_eval_with_scratch(dx_along_y, order, y_local_index, y_offset, y_scratch)?;
    Ok(Eno2dEval {
        value: y_eval.value,
        dx: dx_eval.value,
        dy: y_eval.derivative,
    })
}

fn table2d_eno_derivatives_with_scratch(
    table: &Table2DData,
    order: usize,
    x_axis: AxisEval,
    y_axis: AxisEval,
    scratch: &mut TableEvalScratch,
) -> CmResult<Eno2dEval> {
    eno2d_eval_grid_with_scratch(
        table.y.len(),
        &mut |y| table2d_row(table, y),
        order,
        x_axis.eno_index,
        y_axis.eno_index,
        x_axis.eno_offset,
        y_axis.eno_offset,
        &mut scratch.values_along_y,
        &mut scratch.dx_along_y,
        &mut scratch.x_scratch,
        &mut scratch.y_scratch,
    )
}

fn table3d_eno_derivatives_with_scratch(
    table: &Table3DData,
    order: usize,
    x_axis: AxisEval,
    y_axis: AxisEval,
    z_axis: AxisEval,
    scratch: &mut TableEvalScratch,
) -> CmResult<Eno3dEval> {
    let yz_window = 2 * order - 2;
    let y_window_start = eno_window_start(y_axis.eno_index, order, table.y.len());
    let z_window_start = eno_window_start(z_axis.eno_index, order, table.z.len());
    let y_local_index = y_axis.eno_index - y_window_start;
    let z_local_index = z_axis.eno_index - z_window_start;

    let yz_len = yz_window * yz_window;
    resize_table_scratch(
        "3-D ENO yz value scratch",
        &mut scratch.values_over_zy,
        yz_len,
    )?;
    resize_table_scratch("3-D ENO yz dx scratch", &mut scratch.dx_over_zy, yz_len)?;
    for (z_slot, z) in (z_window_start..z_window_start + yz_window).enumerate() {
        for (y_slot, y) in (y_window_start..y_window_start + yz_window).enumerate() {
            let eval = eno1d_eval_with_scratch(
                table3d_x_row(table, y, z),
                order,
                x_axis.eno_index,
                x_axis.eno_offset,
                &mut scratch.x_scratch,
            )?;
            let slot = z_slot * yz_window + y_slot;
            scratch.values_over_zy[slot] = eval.value;
            scratch.dx_over_zy[slot] = eval.derivative;
        }
    }

    let yz_eval = eno2d_eval_grid_with_scratch(
        yz_window,
        &mut |row| {
            let start = row * yz_window;
            &scratch.values_over_zy[start..start + yz_window]
        },
        order,
        y_local_index,
        z_local_index,
        y_axis.eno_offset,
        z_axis.eno_offset,
        &mut scratch.values_along_y,
        &mut scratch.dx_along_y,
        &mut scratch.yz_x_scratch,
        &mut scratch.yz_y_scratch,
    )?;
    let dx_eval = eno2d_eval_grid_with_scratch(
        yz_window,
        &mut |row| {
            let start = row * yz_window;
            &scratch.dx_over_zy[start..start + yz_window]
        },
        order,
        y_local_index,
        z_local_index,
        y_axis.eno_offset,
        z_axis.eno_offset,
        &mut scratch.values_along_y,
        &mut scratch.dx_along_y,
        &mut scratch.yz_x_scratch,
        &mut scratch.yz_y_scratch,
    )?;

    Ok(Eno3dEval {
        dx: dx_eval.value,
        dy: yz_eval.dx,
        dz: yz_eval.dy,
    })
}

// The order-2 ENO stencil is the active pair on each axis. The offsets
// use input units. The output interpolation has its own normalized fractions.
fn linear_eno_plane([[a, b], [c, d]]: [[Value; 2]; 2], x: Value, y: Value) -> Eno2dEval {
    let dx0 = b - a;
    let dx1 = d - c;
    let low = a + x * dx0;
    let high = c + x * dx1;
    let dy = high - low;
    Eno2dEval {
        value: low + y * dy,
        dx: dx0 + y * (dx1 - dx0),
        dy,
    }
}

impl AxisEval {
    fn local_range(self, axis: &TableAxis) -> (usize, usize, Value) {
        let first = self.eno_index.saturating_sub(1);
        let last = (self.eno_index + 1).min(axis.len() - 1);
        let scale = if last - first == 2 { 0.5 } else { 1.0 };
        (first, last, scale)
    }

    fn linear_offset(self) -> Value {
        if self.eno_index == self.upper {
            1.0
        } else {
            self.eno_offset
        }
    }

    // Expand the linear basis into the indexed sample and two signed
    // differences. Even the offset itself can overflow for finite inputs.
    #[cold]
    fn linear_terms(self, axis: &TableAxis, input: Value) -> [(usize, Value); 5] {
        let anchor = axis.values[self.eno_index];
        let input = input.clamp(axis.values[self.lower], axis.values[self.upper]);
        [
            (self.eno_index, 1.0),
            (self.lower, -input),
            (self.lower, anchor),
            (self.upper, input),
            (self.upper, -anchor),
        ]
    }

    #[cold]
    fn linear_partial(
        self,
        axis: &TableAxis,
        u: &[(usize, Value)],
        v: &[(usize, Value)],
        sample: &dyn Fn(usize, usize, usize) -> Value,
    ) -> Value {
        use rspice_veriloga_runtime::arithmetic::ScaledValue;

        if self.derivative_scale == 0.0 {
            return 0.0;
        }
        let (first, last, scale) = self.local_range(axis);
        let terms = u.iter().flat_map(|&(j, a)| {
            v.iter().flat_map(move |&(k, b)| {
                [
                    [sample(self.upper, j, k), a, b],
                    [-sample(self.lower, j, k), a, b],
                ]
            })
        });
        let span = [
            [axis.values[last], scale, 1.0],
            [-axis.values[first], scale, 1.0],
        ];
        ScaledValue::sum_triple_products_ratio(
            terms.map(|term| term.map(ScaledValue::new)),
            span.into_iter().map(|term| term.map(ScaledValue::new)),
        )
        .map_or(Value::NAN, |slope| {
            slope.multiply_binary64(self.derivative_scale)
        })
    }

    // The precomputed weight may lose a small distance from either knot.
    // An exact knot has a zero ENO offset and needs no recovery.
    fn extreme_weight(self) -> bool {
        self.eno_offset != 0.0
            && !(Value::EPSILON.sqrt()..=1.0 - Value::EPSILON.sqrt()).contains(&self.t)
    }

    fn interpolator(self, axis: &TableAxis, input: Value) -> impl Fn(Value, Value) -> Value + Copy {
        let low = axis.values[self.lower];
        let high = axis.values[self.upper];
        crate::numerics::segment_interpolator(low, high, input.clamp(low, high))
    }
}

fn evaluate_table2d_data(
    table: &Table2DData,
    order: usize,
    x: Value,
    y: Value,
) -> CmResult<TableEval2D> {
    let mut scratch = TableEvalScratch::default();
    evaluate_table2d_data_with_scratch(table, order, x, y, &mut scratch)
}

fn evaluate_table2d_data_with_scratch(
    table: &Table2DData,
    order: usize,
    x: Value,
    y: Value,
    scratch: &mut TableEvalScratch,
) -> CmResult<TableEval2D> {
    let x_axis = axis_eval(&table.x, x);
    let y_axis = axis_eval(&table.y, y);
    let x0 = x_axis.lower;
    let x1 = x_axis.upper;
    let y0 = y_axis.lower;
    let y1 = y_axis.upper;
    let tx = x_axis.t;
    let ty = y_axis.t;

    let v00 = table2d_value(table, x0, y0);
    let v10 = table2d_value(table, x1, y0);
    let v01 = table2d_value(table, x0, y1);
    let v11 = table2d_value(table, x1, y1);

    let one_minus_tx = 1.0 - tx;
    let one_minus_ty = 1.0 - ty;
    let mut value = one_minus_tx * one_minus_ty * v00
        + tx * one_minus_ty * v10
        + one_minus_tx * ty * v01
        + tx * ty * v11;

    if !value.is_finite()
        || value.abs() < Value::EPSILON.sqrt() * (v00.abs() + v10.abs() + v01.abs() + v11.abs())
        || x_axis.extreme_weight()
        || y_axis.extreme_weight()
    {
        let ix = x_axis.interpolator(&table.x, x);
        let iy = y_axis.interpolator(&table.y, y);
        value = iy(ix(v00, v10), ix(v01, v11));
    }
    let derivatives = if order == 2 {
        linear_eno_plane(
            [[v00, v10], [v01, v11]],
            x_axis.linear_offset(),
            y_axis.linear_offset(),
        )
    } else {
        table2d_eno_derivatives_with_scratch(table, order, x_axis, y_axis, scratch)?
    };
    let mut dx = derivatives.dx / x_axis.local_diff * x_axis.derivative_scale;
    let mut dy = derivatives.dy / y_axis.local_diff * y_axis.derivative_scale;
    if !(dx.is_finite()
        && dy.is_finite()
        && x_axis.local_diff.is_finite()
        && y_axis.local_diff.is_finite())
    {
        if order == 2 {
            let unit = [(0, 1.0)];
            dx = x_axis.linear_partial(
                &table.x,
                &y_axis.linear_terms(&table.y, y),
                &unit,
                &|i, j, _| table2d_value(table, i, j),
            );
            dy = y_axis.linear_partial(
                &table.y,
                &x_axis.linear_terms(&table.x, x),
                &unit,
                &|j, i, _| table2d_value(table, i, j),
            );
        } else {
            [dx, dy] = wide_eno_partials(
                order,
                [(&table.x, x_axis, x), (&table.y, y_axis, y)],
                |[i, j, _]| table2d_value(table, i, j),
            )?;
        }
    }

    Ok(TableEval2D { value, dx, dy })
}

fn evaluate_table3d_data(
    table: &Table3DData,
    order: usize,
    x: Value,
    y: Value,
    z: Value,
) -> CmResult<TableEval3D> {
    let mut scratch = TableEvalScratch::default();
    evaluate_table3d_data_with_scratch(table, order, x, y, z, &mut scratch)
}

fn evaluate_table3d_data_with_scratch(
    table: &Table3DData,
    order: usize,
    x: Value,
    y: Value,
    z: Value,
    scratch: &mut TableEvalScratch,
) -> CmResult<TableEval3D> {
    let x_axis = axis_eval(&table.x, x);
    let y_axis = axis_eval(&table.y, y);
    let z_axis = axis_eval(&table.z, z);
    let x_indices = [x_axis.lower, x_axis.upper];
    let y_indices = [y_axis.lower, y_axis.upper];
    let z_indices = [z_axis.lower, z_axis.upper];
    let wx = [1.0 - x_axis.t, x_axis.t];
    let wy = [1.0 - y_axis.t, y_axis.t];
    let wz = [1.0 - z_axis.t, z_axis.t];

    let mut corners = [[[0.0; 2]; 2]; 2];
    for zi in 0..2 {
        for yi in 0..2 {
            for xi in 0..2 {
                corners[zi][yi][xi] =
                    table3d_value(table, x_indices[xi], y_indices[yi], z_indices[zi]);
            }
        }
    }

    let mut value = 0.0;
    let mut magnitude = 0.0;
    for zi in 0..2 {
        for yi in 0..2 {
            for xi in 0..2 {
                let term = wx[xi] * wy[yi] * wz[zi] * corners[zi][yi][xi];
                value += term;
                magnitude += term.abs();
            }
        }
    }

    if !value.is_finite()
        || value.abs() < Value::EPSILON.sqrt() * magnitude
        || x_axis.extreme_weight()
        || y_axis.extreme_weight()
        || z_axis.extreme_weight()
    {
        let ix = x_axis.interpolator(&table.x, x);
        let iy = y_axis.interpolator(&table.y, y);
        let iz = z_axis.interpolator(&table.z, z);
        let layer = |[[a, b], [c, d]]: [[Value; 2]; 2]| iy(ix(a, b), ix(c, d));
        value = iz(layer(corners[0]), layer(corners[1]));
    }
    let derivatives = if order == 2 {
        let tx = x_axis.linear_offset();
        let ty = y_axis.linear_offset();
        let tz = z_axis.linear_offset();
        let [low, high] = corners.map(|layer| linear_eno_plane(layer, tx, ty));
        Eno3dEval {
            dx: low.dx + tz * (high.dx - low.dx),
            dy: low.dy + tz * (high.dy - low.dy),
            dz: high.value - low.value,
        }
    } else {
        table3d_eno_derivatives_with_scratch(table, order, x_axis, y_axis, z_axis, scratch)?
    };
    let mut dx = derivatives.dx / x_axis.local_diff * x_axis.derivative_scale;
    let mut dy = derivatives.dy / y_axis.local_diff * y_axis.derivative_scale;
    let mut dz = derivatives.dz / z_axis.local_diff * z_axis.derivative_scale;
    if !(dx.is_finite()
        && dy.is_finite()
        && dz.is_finite()
        && x_axis.local_diff.is_finite()
        && y_axis.local_diff.is_finite()
        && z_axis.local_diff.is_finite())
    {
        if order == 2 {
            let xt = x_axis.linear_terms(&table.x, x);
            let yt = y_axis.linear_terms(&table.y, y);
            let zt = z_axis.linear_terms(&table.z, z);
            dx =
                x_axis.linear_partial(&table.x, &yt, &zt, &|i, j, k| table3d_value(table, i, j, k));
            dy =
                y_axis.linear_partial(&table.y, &xt, &zt, &|j, i, k| table3d_value(table, i, j, k));
            dz =
                z_axis.linear_partial(&table.z, &xt, &yt, &|k, i, j| table3d_value(table, i, j, k));
        } else {
            [dx, dy, dz] = wide_eno_partials(
                order,
                [
                    (&table.x, x_axis, x),
                    (&table.y, y_axis, y),
                    (&table.z, z_axis, z),
                ],
                |[i, j, k]| table3d_value(table, i, j, k),
            )?;
        }
    }
    Ok(TableEval3D { value, dx, dy, dz })
}

fn table_file_param(ctx: &CmContext, kind: TableKind) -> &str {
    ctx.string_param("file")
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| kind.default_file())
}

fn table2d_eval_signature(
    order: usize,
    offset: Value,
    gain: Value,
    inx: Value,
    iny: Value,
) -> Table2DEvalSignature {
    Table2DEvalSignature {
        order,
        offset,
        gain,
        inx,
        iny,
    }
}

fn table3d_eval_signature(
    order: usize,
    offset: Value,
    gain: Value,
    point: Table3DPoint,
) -> Table3DEvalSignature {
    let Table3DPoint { inx, iny, inz } = point;
    Table3DEvalSignature {
        order,
        offset,
        gain,
        inx,
        iny,
        inz,
    }
}

fn scale_table2d_eval(raw: TableEval2D, offset: Value, gain: Value) -> TableEval2D {
    TableEval2D {
        value: gain.mul_add(raw.value, offset),
        dx: gain * raw.dx,
        dy: gain * raw.dy,
    }
}

fn scaled_table2d_eval_from_parts_with_scratch(
    table: &Table2DData,
    order: usize,
    inx: Value,
    iny: Value,
    offset: Value,
    gain: Value,
    scratch: &mut TableEvalScratch,
) -> CmResult<TableEval2D> {
    let raw = evaluate_table2d_data_with_scratch(table, order, inx, iny, scratch)?;
    Ok(scale_table2d_eval(raw, offset, gain))
}

fn scaled_table2d_eval_from_parts(
    table: &Table2DData,
    order: usize,
    inx: Value,
    iny: Value,
    offset: Value,
    gain: Value,
) -> CmResult<TableEval2D> {
    let raw = evaluate_table2d_data(table, order, inx, iny)?;
    Ok(scale_table2d_eval(raw, offset, gain))
}

fn scaled_table2d_eval(ctx: &CmContext) -> CmResult<TableEval2D> {
    let file = table_file_param(ctx, TableKind::Table2D);
    let table = load_table2d_from_context(ctx, file)?;
    let order = table_order(ctx)?;
    validate_table2d_order(&table, order)?;
    let (offset, gain) = table_scale_params(ctx)?;
    let inx = ctx.input("inx");
    let iny = ctx.input("iny");
    let signature = table2d_eval_signature(order, offset, gain, inx, iny);
    if let Some(resource) = ctx.resource::<Table2DEvalResource>(TABLE2D_EVAL_RESOURCE)
        && resource.table.as_ptr() == Arc::as_ptr(&table)
        && resource.signature == signature
    {
        return Ok(resource.result);
    }
    scaled_table2d_eval_from_parts(table.as_ref(), order, inx, iny, offset, gain)
}

fn scaled_table2d_eval_cached(ctx: &mut CmContext) -> CmResult<TableEval2D> {
    let table = load_table2d_for_context(ctx)?;
    let order = table_order(ctx)?;
    validate_table2d_order(&table, order)?;
    let (offset, gain) = table_scale_params(ctx)?;
    let inx = ctx.input("inx");
    let iny = ctx.input("iny");
    let signature = table2d_eval_signature(order, offset, gain, inx, iny);
    if let Some(resource) = ctx.resource::<Table2DEvalResource>(TABLE2D_EVAL_RESOURCE)
        && resource.table.as_ptr() == Arc::as_ptr(&table)
        && resource.signature == signature
    {
        return Ok(resource.result);
    }
    let result = with_table_eval_scratch_mut(ctx, order, |scratch| {
        scaled_table2d_eval_from_parts_with_scratch(
            table.as_ref(),
            order,
            inx,
            iny,
            offset,
            gain,
            scratch,
        )
    })?;
    ctx.set_resource(
        TABLE2D_EVAL_RESOURCE,
        Arc::new(Table2DEvalResource {
            table: Arc::downgrade(&table),
            signature,
            result,
        }),
    );
    Ok(result)
}

fn scale_table3d_eval(raw: TableEval3D, offset: Value, gain: Value) -> TableEval3D {
    TableEval3D {
        value: gain.mul_add(raw.value, offset),
        dx: gain * raw.dx,
        dy: gain * raw.dy,
        dz: gain * raw.dz,
    }
}

/// The point a 3-D table is sampled at.
#[derive(Clone, Copy)]
struct Table3DPoint {
    inx: Value,
    iny: Value,
    inz: Value,
}

fn scaled_table3d_eval_from_parts_with_scratch(
    table: &Table3DData,
    order: usize,
    point: Table3DPoint,
    offset: Value,
    gain: Value,
    scratch: &mut TableEvalScratch,
) -> CmResult<TableEval3D> {
    let Table3DPoint { inx, iny, inz } = point;
    let raw = evaluate_table3d_data_with_scratch(table, order, inx, iny, inz, scratch)?;
    Ok(scale_table3d_eval(raw, offset, gain))
}

fn scaled_table3d_eval_from_parts(
    table: &Table3DData,
    order: usize,
    point: Table3DPoint,
    offset: Value,
    gain: Value,
) -> CmResult<TableEval3D> {
    let Table3DPoint { inx, iny, inz } = point;
    let raw = evaluate_table3d_data(table, order, inx, iny, inz)?;
    Ok(scale_table3d_eval(raw, offset, gain))
}

fn scaled_table3d_eval(ctx: &CmContext) -> CmResult<TableEval3D> {
    let file = table_file_param(ctx, TableKind::Table3D);
    let table = load_table3d_from_context(ctx, file)?;
    let order = table_order(ctx)?;
    validate_table3d_order(&table, order)?;
    let (offset, gain) = table_scale_params(ctx)?;
    let inx = ctx.input("inx");
    let iny = ctx.input("iny");
    let inz = ctx.input("inz");
    let signature = table3d_eval_signature(order, offset, gain, Table3DPoint { inx, iny, inz });
    if let Some(resource) = ctx.resource::<Table3DEvalResource>(TABLE3D_EVAL_RESOURCE)
        && resource.table.as_ptr() == Arc::as_ptr(&table)
        && resource.signature == signature
    {
        return Ok(resource.result);
    }
    scaled_table3d_eval_from_parts(
        table.as_ref(),
        order,
        Table3DPoint { inx, iny, inz },
        offset,
        gain,
    )
}

fn scaled_table3d_eval_cached(ctx: &mut CmContext) -> CmResult<TableEval3D> {
    let table = load_table3d_for_context(ctx)?;
    let order = table_order(ctx)?;
    validate_table3d_order(&table, order)?;
    let (offset, gain) = table_scale_params(ctx)?;
    let inx = ctx.input("inx");
    let iny = ctx.input("iny");
    let inz = ctx.input("inz");
    let signature = table3d_eval_signature(order, offset, gain, Table3DPoint { inx, iny, inz });
    if let Some(resource) = ctx.resource::<Table3DEvalResource>(TABLE3D_EVAL_RESOURCE)
        && resource.table.as_ptr() == Arc::as_ptr(&table)
        && resource.signature == signature
    {
        return Ok(resource.result);
    }
    let result = with_table_eval_scratch_mut(ctx, order, |scratch| {
        scaled_table3d_eval_from_parts_with_scratch(
            table.as_ref(),
            order,
            Table3DPoint { inx, iny, inz },
            offset,
            gain,
            scratch,
        )
    })?;
    ctx.set_resource(
        TABLE3D_EVAL_RESOURCE,
        Arc::new(Table3DEvalResource {
            table: Arc::downgrade(&table),
            signature,
            result,
        }),
    );
    Ok(result)
}

fn table_input_port(name: &str) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction: PortDirection::In,
        default_type: PortType::Voltage,
        allowed_types: vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
            PortType::VoltageName,
        ],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: "Table input".to_string(),
    }
}

fn table_output_port() -> PortSpec {
    PortSpec {
        name: "out".to_string(),
        direction: PortDirection::Out,
        default_type: PortType::Current,
        allowed_types: vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: "Table output".to_string(),
    }
}

fn table_params(kind: TableKind) -> &'static [ParamSpec] {
    static TABLE2D_PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    static TABLE3D_PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    let params = || {
        vec![
            ParamSpec::integer("order", 3)
                .with_description("Interpolation order, clamped to the official minimum"),
            ParamSpec::integer("verbose", 0).with_description(
                "Verbose level, accepted outside the official range like ngspice",
            ),
            ParamSpec::real("offset", 0.0),
            ParamSpec::real("gain", 1.0),
            ParamSpec::string("file", kind.default_file()),
        ]
    };
    match kind {
        TableKind::Table2D => TABLE2D_PARAMS.get_or_init(params),
        TableKind::Table3D => TABLE3D_PARAMS.get_or_init(params),
    }
}

impl CodeModel for Table2D {
    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::AffineAc)
    }

    /// The output and its partials are the table at the present inputs; the
    /// per-input cache only spares a repeated lookup.
    fn periodic_support(&self, _ctx: &CmContext) -> XspicePeriodicSupport {
        XspicePeriodicSupport::Memoryless
    }

    fn input_data_file_parameters(&self) -> &[crate::xspice::InputDataFileParameter] {
        &[crate::xspice::InputDataFileParameter {
            name: "file",
            trim: false,
            empty_uses_default: true,
        }]
    }

    fn name(&self) -> &str {
        "table2d"
    }

    fn description(&self) -> &str {
        "File-backed two-dimensional lookup table"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                table_input_port("inx"),
                table_input_port("iny"),
                table_output_port(),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        table_params(TableKind::Table2D)
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let order = table_order(ctx)?;
        table_scale_params(ctx)?;
        let table = load_table2d_for_context(ctx)?;
        validate_table2d_order(&table, order)
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let eval = scaled_table2d_eval_cached(ctx)?;
        ctx.set_output_with_partial("out", eval.value, 0.0);
        Ok(())
    }

    fn ac_gain(&self, ctx: &CmContext) -> Vec<Value> {
        match scaled_table2d_eval(ctx) {
            Ok(eval) => vec![eval.dx, eval.dy],
            Err(_) => vec![0.0, 0.0],
        }
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        match scaled_table2d_eval(ctx) {
            Ok(eval) => vec![("inx".to_string(), eval.dx), ("iny".to_string(), eval.dy)],
            Err(_) => Vec::new(),
        }
    }
}

impl CodeModel for Table3D {
    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::AffineAc)
    }

    /// The output and its partials are the table at the present inputs; the
    /// per-input cache only spares a repeated lookup.
    fn periodic_support(&self, _ctx: &CmContext) -> XspicePeriodicSupport {
        XspicePeriodicSupport::Memoryless
    }

    fn input_data_file_parameters(&self) -> &[crate::xspice::InputDataFileParameter] {
        &[crate::xspice::InputDataFileParameter {
            name: "file",
            trim: false,
            empty_uses_default: true,
        }]
    }

    fn name(&self) -> &str {
        "table3d"
    }

    fn description(&self) -> &str {
        "File-backed three-dimensional lookup table"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                table_input_port("inx"),
                table_input_port("iny"),
                table_input_port("inz"),
                table_output_port(),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        table_params(TableKind::Table3D)
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let order = table_order(ctx)?;
        table_scale_params(ctx)?;
        let table = load_table3d_for_context(ctx)?;
        validate_table3d_order(&table, order)
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let eval = scaled_table3d_eval_cached(ctx)?;
        ctx.set_output_with_partial("out", eval.value, 0.0);
        Ok(())
    }

    fn ac_gain(&self, ctx: &CmContext) -> Vec<Value> {
        match scaled_table3d_eval(ctx) {
            Ok(eval) => vec![eval.dx, eval.dy, eval.dz],
            Err(_) => vec![0.0, 0.0, 0.0],
        }
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        match scaled_table3d_eval(ctx) {
            Ok(eval) => vec![
                ("inx".to_string(), eval.dx),
                ("iny".to_string(), eval.dy),
                ("inz".to_string(), eval.dz),
            ],
            Err(_) => Vec::new(),
        }
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        _frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        match scaled_table3d_eval(ctx) {
            Ok(eval) => vec![
                ("inx".to_string(), Complex64::new(eval.dx, 0.0)),
                ("iny".to_string(), Complex64::new(eval.dy, 0.0)),
                ("inz".to_string(), Complex64::new(eval.dz, 0.0)),
            ],
            Err(_) => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_file_test_guard() -> std::sync::MutexGuard<'static, ()> {
        data_file::test_registry_guard()
    }

    fn table2d_context(file: &str) -> CmContext {
        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        ctx.set_param("order", 2.0);
        ctx.set_param("offset", 0.0);
        ctx.set_param("gain", 1.0);
        ctx.set_input_analog("inx", 0.5);
        ctx.set_input_analog("iny", 0.5);
        ctx.init_output("out", PortType::Current);
        ctx
    }

    fn table3d_context(file: &str) -> CmContext {
        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        ctx.set_param("order", 2.0);
        ctx.set_param("offset", 0.0);
        ctx.set_param("gain", 1.0);
        ctx.set_input_analog("inx", 0.5);
        ctx.set_input_analog("iny", 0.5);
        ctx.set_input_analog("inz", 0.5);
        ctx.init_output("out", PortType::Current);
        ctx
    }

    fn poison_table2d_cache_lock() {
        let result = std::panic::catch_unwind(|| {
            let _guard = lock_shared_table2d_cache();
            panic!("poison table2d cache lock for recovery test");
        });
        assert!(result.is_err(), "recovery test must poison the mutex");
    }

    fn poison_table3d_cache_lock() {
        let result = std::panic::catch_unwind(|| {
            let _guard = lock_shared_table3d_cache();
            panic!("poison table3d cache lock for recovery test");
        });
        assert!(result.is_err(), "recovery test must poison the mutex");
    }

    /// This is the one test that must reach the shared caches: the locks it
    /// recovers are the shared caches' own. Clearing them is safe because
    /// every test that asserts over cache contents installs a
    /// [`TableCacheScope`] instead of sharing these.
    #[test]
    fn table_cache_locks_recover_after_poison() {
        poison_table2d_cache_lock();
        lock_shared_table2d_cache().clear();

        poison_table3d_cache_lock();
        lock_shared_table3d_cache().clear();
    }

    #[test]
    fn table2d_parser_accepts_column_zero_comments() {
        let table = parse_table2d_contents(
            "inline-table2d",
            "\
* header comment
2
2
0 1
0 1
3 4
* gap comment
5 6
",
        )
        .expect("table2d should parse commented table data");

        assert_eq!(table.values, vec![3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn table3d_missing_value_row_reports_coordinates() {
        let err = parse_table3d_contents(
            "inline-table3d",
            "\
2
2
2
0 1
0 1
0 1
10 11
12 13
20 21
",
        )
        .expect_err("short table3d data must report the missing row");
        let message = err.to_string();

        assert!(
            message.contains("missing table 1 row 1; table file ended early"),
            "missing table3d row error should include z/y coordinates, got {message}"
        );
    }

    #[test]
    fn table3d_ignores_trailing_tokens_after_declared_grid() {
        let table = parse_table3d_contents(
            "inline-table3d",
            "\
2
2
2
0 1
0 1
0 1
10 11
12 13
20 21
22 23
999
",
        )
        .expect("table3d ignores trailing tokens after its declared data grid");
        assert_eq!(
            table.values,
            vec![10.0, 11.0, 12.0, 13.0, 20.0, 21.0, 22.0, 23.0]
        );
    }

    #[test]
    fn higher_order_eno_preserves_finite_partials_when_differences_overflow() {
        let axis = TableAxis::new(vec![0.0, 2.0, 4.0, 6.0]);
        let row = [-1e308, 1e308, 1e308, -1e308];
        for stride in [1, 4, 16] {
            let table = Table3DData {
                x: axis.clone(),
                y: axis.clone(),
                z: axis.clone(),
                values: (0..64).map(|i| row[(i / stride) % 4]).collect(),
            };
            let point = evaluate_table3d_data(&table, 3, 0.0, 0.0, 0.0).unwrap();
            let expected = [1, 4, 16].map(|d| if d == stride { 1.5e308 } else { 0.0 });
            assert_eq!([point.dx, point.dy, point.dz], expected);
        }
        // Overflowing the first difference can hide the smoother stencil.
        let table = Table2DData {
            x: axis.clone(),
            y: axis,
            values: [-1.0, 0.125, 0.75, 0.75]
                .repeat(4)
                .into_iter()
                .map(|v| v * Value::MAX)
                .collect(),
        };
        let point = evaluate_table2d_data(&table, 3, 2.25, 1.0).unwrap();
        assert_eq!(point.dx, 0.375 * Value::MAX);
    }

    #[test]
    fn higher_order_eno_preserves_finite_partials_at_large_grid_offsets() {
        let table = Table2DData {
            x: TableAxis::new(vec![0.0, 1e155, 2e155, 3e155]),
            y: TableAxis::new(vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]),
            values: [0.0, 1.0, 4.0, 9.0].repeat(6),
        };
        for order in [3, 4] {
            let point = evaluate_table2d_data(&table, order, 5e154, 1.0).unwrap();
            assert_eq!([point.dx, point.dy], [1.0, 0.0]);
        }
    }

    #[test]
    fn quadratic_eno_selects_smoother_stencils_and_averages_ties() {
        for (row, expected) in [
            ([0.0, 0.0, 2.0, -2.0], [0.3125, 1.5]),
            ([-6.0, 0.0, 2.0, 2.0], [0.6875, 2.5]),
            ([0.0, 0.0, 2.0, 2.0], [0.5, 2.0]),
        ] {
            let result = eno1d_eval(&row, 3, 1, 0.25).unwrap();
            assert_eq!([result.value, result.derivative], expected);
        }
    }

    #[test]
    fn eno1d_eval_reconstructs_quadratic_from_local_window() {
        let samples: Vec<Value> = (0..64)
            .map(|index| {
                let x = index as Value;
                0.5 * x * x + 2.0 * x + 1.0
            })
            .collect();

        let eval = eno1d_eval(&samples, 3, 31, 0.25).expect("1-D ENO evaluates");
        let x = 31.25;
        let expected_value = 0.5 * x * x + 2.0 * x + 1.0;
        let expected_derivative = x + 2.0;

        assert!((eval.value - expected_value).abs() < 1.0e-12);
        assert!((eval.derivative - expected_derivative).abs() < 1.0e-12);
    }

    #[test]
    fn eno1d_eval_overwrites_dirty_reused_scratch() {
        let samples: Vec<Value> = (0..16)
            .map(|index| {
                let x = index as Value;
                x * x + 0.5 * x
            })
            .collect();
        let mut scratch = vec![Value::NAN; 128];

        let fast = eno1d_eval_with_scratch(&samples, 4, 7, 0.25, &mut scratch)
            .expect("1-D ENO evaluates with dirty scratch");
        let expected = eno1d_eval(&samples, 4, 7, 0.25).expect("1-D ENO evaluates");

        assert!(fast.value.is_finite());
        assert!(fast.derivative.is_finite());
        assert_eq!(fast.value, expected.value);
        assert_eq!(fast.derivative, expected.derivative);
    }

    #[test]
    fn table_order_rejects_unaddressable_windows_before_grid_checks() {
        let mut ctx = CmContext::new();
        for order in [(usize::MAX / 2 + 1) as Value, 1e30, Value::MAX] {
            ctx.set_param("order", order);
            for model in [&Table2D as &dyn CodeModel, &Table3D] {
                let error = model.init(&mut ctx).unwrap_err();
                assert!(matches!(error, CmError::InvalidParameter { name, .. } if name == "order"));
            }
        }
        ctx.set_param("order", 1.0);
        assert_eq!(table_order(&ctx).unwrap(), 2);
        ctx.set_param("order", 3.0);
        assert_eq!(table_order(&ctx).unwrap(), 3);
    }

    #[test]
    fn eno_offsets_survive_at_nonzero_grid_indices() {
        let table = Table2DData {
            x: TableAxis::new(vec![-1.0, 0.0, 1.0]),
            y: TableAxis::new(vec![0.0, 1.0]),
            values: vec![0.0, 0.0, 0.0, 0.0, 0.0, 1e18],
        };
        let eval = evaluate_table2d_data(&table, 2, 1e-17, 0.5).unwrap();
        assert_eq!([eval.value, eval.dy], [5.0, 10.0]);

        let quadratic = eno1d_eval(&[0.0, 0.0, 1e18, 2e18], 3, 1, 1e-17).unwrap();
        assert_eq!(quadratic.value, 10.0);
    }

    #[test]
    fn linear_eno_keeps_input_offsets_on_nonunit_axes() {
        let table = Table3DData {
            x: TableAxis::new(vec![0.0, 2.0]),
            y: TableAxis::new(vec![0.0, 4.0]),
            z: TableAxis::new(vec![-1.0, 1.0]),
            values: vec![0.0, 2.0, 4.0, 10.0, 1.0, 4.0, 2.0, 7.0],
        };
        let middle = evaluate_table3d_data(&table, 2, 1.0, 2.0, 0.0).unwrap();
        assert_eq!(
            [middle.value, middle.dx, middle.dy, middle.dz],
            [3.75, 3.5, 0.75, -4.0]
        );
        let end = evaluate_table3d_data(&table, 2, 2.0, 4.0, 1.0).unwrap();
        assert_eq!([end.value, end.dx, end.dy, end.dz], [7.0, 2.5, 0.75, -1.5]);
    }

    #[test]
    fn linear_eno_partials_retain_finite_ratios_when_differences_overflow() {
        let unit = TableAxis::new(vec![0.0, 1.0]);
        let wide = TableAxis::new(vec![-1e308, 1e308]);
        for input in [-1.125e308, 1.125e308] {
            assert!((axis_eval(&wide, input).derivative_scale - 0.5).abs() < 1e-14);
        }
        for (axis, input, slope) in [
            (vec![0.0, 2.0], 1.0, 1e308),
            (vec![0.0, 1.0], -0.0625, 1e308),
            (vec![-1e308, 1e308], 0.0, 1.0),
            (vec![-1e308, 1e308], 9e307, 1.0),
        ] {
            let x = TableAxis::new(axis);
            let table = Table2DData {
                x: x.clone(),
                y: unit.clone(),
                values: vec![-1e308, 1e308, -1e308, 1e308],
            };
            let eval = evaluate_table2d_data(&table, 2, input, 0.5).unwrap();
            assert_eq!([eval.dx, eval.dy], [slope, 0.0]);
            let transposed = Table2DData {
                x: unit.clone(),
                y: x.clone(),
                values: vec![-1e308, -1e308, 1e308, 1e308],
            };
            let eval = evaluate_table2d_data(&transposed, 2, 0.5, input).unwrap();
            assert_eq!([eval.dx, eval.dy], [0.0, slope]);
            let table = Table3DData {
                x: unit.clone(),
                y: unit.clone(),
                z: x,
                values: vec![-1e308, -1e308, -1e308, -1e308, 1e308, 1e308, 1e308, 1e308],
            };
            let eval = evaluate_table3d_data(&table, 2, 0.5, 0.75, input).unwrap();
            assert_eq!([eval.dx, eval.dy, eval.dz], [0.0, 0.0, slope]);
        }
    }

    #[test]
    fn table_axis_precomputes_evaluation_metadata() {
        let axis = TableAxis::new(vec![0.0, 1.0, 3.0, 6.0]);

        assert_eq!(axis.local_diffs, vec![1.0, 1.5, 2.5, 3.0]);
        assert_eq!(axis.inverse_spans, vec![1.0, 0.5, 1.0 / 3.0]);
        assert_eq!(
            axis.last_eno_index.load(Ordering::Relaxed),
            AXIS_UNSET_ENO_INDEX
        );

        let middle = axis_eval(&axis, 2.0);
        assert_eq!(middle.lower, 1);
        assert_eq!(middle.upper, 2);
        assert_eq!(middle.t, 0.5);
        assert_eq!(middle.local_diff, 1.5);
        assert_eq!(middle.derivative_scale, 1.0);
        assert_eq!(axis.last_eno_index.load(Ordering::Relaxed), 1);

        let exact = axis_eval(&axis, 3.0);
        assert_eq!(exact.lower, 2);
        assert_eq!(exact.upper, 3);
        assert_eq!(exact.t, 0.0);
        assert_eq!(
            exact.eno_index, 2,
            "exact interior knots must keep the original partition-point semantics"
        );
        assert_eq!(axis.last_eno_index.load(Ordering::Relaxed), 2);

        let near_upper = axis_eval(&axis, 6.25);
        assert_eq!(near_upper.lower, 2);
        assert_eq!(near_upper.upper, 3);
        assert_eq!(near_upper.t, 1.0);
        assert!((near_upper.derivative_scale - (1.0 / 3.0)).abs() < 1.0e-12);
        assert_eq!(axis.last_eno_index.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn table_axis_cursor_falls_back_for_large_input_jumps() {
        let axis = TableAxis::new((1..=24).map(|value| value as Value).collect());

        let low = axis_eval(&axis, 2.5);
        assert_eq!(low.eno_index, 1);
        assert_eq!(axis.last_eno_index.load(Ordering::Relaxed), 1);

        let high = axis_eval(&axis, 22.5);
        assert_eq!(high.eno_index, 21);
        assert_eq!(
            axis.last_eno_index.load(Ordering::Relaxed),
            21,
            "large non-local axis jumps should land on the binary-search bracket"
        );
    }

    #[test]
    fn table_values_keep_narrow_intervals_and_small_residuals() {
        for (a, b, low, high, x, expected) in [
            (0., 1e-310, 0., 1e-310, 5e-311, 5e-311),
            (-1e308, 1e308, 0., 1., 0., 0.5),
            (0., 1e308, 0., 1e308, 1e-300, 1e-300),
            (-1., 1., -1., 1., 1e-18, 1e-18),
            (
                0.,
                3.,
                1e30,
                1.,
                3f64.next_down(),
                1. + (3. - 3f64.next_down()) / 3. * 1e30,
            ),
        ] {
            let table = Table2DData {
                x: TableAxis::new(vec![a, b]),
                y: TableAxis::new(vec![0., 1.]),
                values: vec![low, high, low, high],
            };
            assert_eq!(
                evaluate_table2d_data(&table, 2, x, 0.5).unwrap().value,
                expected
            );
            let volume = Table3DData {
                x: table.x,
                y: table.y.clone(),
                z: table.y,
                values: table.values.repeat(2),
            };
            assert_eq!(
                evaluate_table3d_data(&volume, 2, x, 0.5, 0.75)
                    .unwrap()
                    .value,
                expected
            );
        }
    }

    #[test]
    fn table2d_eval_overwrites_dirty_reused_scratch() {
        let axis = vec![0.0, 1.0, 2.0, 3.0, 4.0];
        let mut values = Vec::new();
        for &y in &axis {
            for &x in &axis {
                values.push(x * x + y * y + x * y);
            }
        }
        let table = Table2DData {
            x: TableAxis::new(axis.clone()),
            y: TableAxis::new(axis),
            values,
        };
        let mut scratch = TableEvalScratch {
            values_along_y: vec![Value::NAN; 32],
            dx_along_y: vec![Value::NAN; 32],
            x_scratch: vec![Value::NAN; 64],
            y_scratch: vec![Value::NAN; 64],
            ..TableEvalScratch::default()
        };

        let fast = evaluate_table2d_data_with_scratch(&table, 3, 1.4, 2.2, &mut scratch)
            .expect("table2d evaluates with dirty scratch");
        let expected = evaluate_table2d_data(&table, 3, 1.4, 2.2).expect("table2d evaluates");

        assert!(fast.value.is_finite());
        assert!(fast.dx.is_finite());
        assert!(fast.dy.is_finite());
        assert_eq!(fast.value, expected.value);
        assert_eq!(fast.dx, expected.dx);
        assert_eq!(fast.dy, expected.dy);
    }

    #[test]
    fn table3d_eval_overwrites_dirty_reused_scratch() {
        let axis = vec![0.0, 1.0, 2.0, 3.0, 4.0];
        let mut values = Vec::new();
        for &z in &axis {
            for &y in &axis {
                for &x in &axis {
                    values.push(x * x + y * y + z * z + x * y + y * z);
                }
            }
        }
        let table = Table3DData {
            x: TableAxis::new(axis.clone()),
            y: TableAxis::new(axis.clone()),
            z: TableAxis::new(axis),
            values,
        };
        let mut scratch = TableEvalScratch {
            values_along_y: vec![Value::NAN; 32],
            dx_along_y: vec![Value::NAN; 32],
            x_scratch: vec![Value::NAN; 64],
            y_scratch: vec![Value::NAN; 64],
            values_over_zy: vec![Value::NAN; 64],
            dx_over_zy: vec![Value::NAN; 64],
            yz_x_scratch: vec![Value::NAN; 64],
            yz_y_scratch: vec![Value::NAN; 64],
        };

        let fast = evaluate_table3d_data_with_scratch(&table, 3, 1.4, 2.2, 0.7, &mut scratch)
            .expect("table3d evaluates with dirty scratch");
        let expected = evaluate_table3d_data(&table, 3, 1.4, 2.2, 0.7).expect("table3d evaluates");

        assert!(fast.value.is_finite());
        assert!(fast.dx.is_finite());
        assert!(fast.dy.is_finite());
        assert!(fast.dz.is_finite());
        assert_eq!(fast.value, expected.value);
        assert_eq!(fast.dx, expected.dx);
        assert_eq!(fast.dy, expected.dy);
        assert_eq!(fast.dz, expected.dz);
    }

    #[test]
    fn table2d_eval_cache_reuses_current_result_until_signature_changes() {
        let _guard = data_file_test_guard();
        let file = "virtual://table2d/eval-cache";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(
            file,
            "\
2
2
0 1
0 1
1 2
3 4
",
        )
        .expect("register virtual table2d data");

        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        ctx.set_param("order", 2.0);
        ctx.set_param("offset", 0.0);
        ctx.set_param("gain", 1.0);
        ctx.set_input_analog("inx", 0.25);
        ctx.set_input_analog("iny", 0.5);
        ctx.init_output("out", PortType::Current);

        Table2D.init(&mut ctx).expect("table2d init");
        let initial = scaled_table2d_eval_cached(&mut ctx).expect("table2d eval caches");
        assert!(initial.value.is_finite());

        let cached = ctx
            .resource::<Table2DEvalResource>(TABLE2D_EVAL_RESOURCE)
            .expect("table2d cached eval")
            .clone();
        let sentinel = TableEval2D {
            value: 123.0,
            dx: 7.0,
            dy: 11.0,
        };
        ctx.set_resource(
            TABLE2D_EVAL_RESOURCE,
            Arc::new(Table2DEvalResource {
                table: cached.table.clone(),
                signature: cached.signature.clone(),
                result: sentinel,
            }),
        );

        assert_eq!(
            scaled_table2d_eval(&ctx).expect("read-only table2d eval reuses cache"),
            sentinel
        );
        assert_eq!(Table2D.ac_gain(&ctx), vec![7.0, 11.0]);
        assert_eq!(
            Table2D.output_input_partials(&ctx, "out"),
            vec![("inx".to_string(), 7.0), ("iny".to_string(), 11.0)]
        );

        ctx.set_input_analog("inx", 0.75);
        let changed_input = scaled_table2d_eval(&ctx).expect("changed input invalidates cache");
        assert_ne!(changed_input, sentinel);

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn consecutive_table_replacements_without_evaluation_cannot_reuse_old_values() {
        let _guard = data_file_test_guard();
        let file = "virtual://table/consecutive-replacements";
        for (model, mut ctx, axes, rows) in [
            (
                &Table2D as &dyn CodeModel,
                table2d_context(file),
                "2\n2\n0 1\n0 1\n",
                2,
            ),
            (
                &Table3D,
                table3d_context(file),
                "2\n2\n2\n0 1\n0 1\n0 1\n",
                4,
            ),
        ] {
            ctx.set_resource_limits(
                ctx.resource_limits()
                    .with(|limits| limits.max_shared_cache_bytes = 0),
            );
            for value in 1..=5 {
                let contents = format!("{axes}{}", format!("{value} {value}\n").repeat(rows));
                data_file::register_data_file(file, contents).unwrap();
                model.init(&mut ctx).unwrap();
                if value % 2 == 1 {
                    model.evaluate(&mut ctx).unwrap();
                    assert_eq!(ctx.output("out"), f64::from(value));
                } else if rows == 2 {
                    let cached = ctx
                        .resource::<Table2DEvalResource>(TABLE2D_EVAL_RESOURCE)
                        .unwrap();
                    assert!(cached.table.upgrade().is_none());
                } else {
                    let cached = ctx
                        .resource::<Table3DEvalResource>(TABLE3D_EVAL_RESOURCE)
                        .unwrap();
                    assert!(cached.table.upgrade().is_none());
                }
            }
        }
        data_file::unregister_data_file(file).unwrap();
    }

    #[test]
    fn table_models_recheck_inputs_before_using_cached_results() {
        let _guard = data_file_test_guard();
        let _cache_scope = TableCacheScope::install();
        let file = "virtual://table/recheck";
        for (model, mut ctx, contents, count) in [
            (
                &Table2D as &dyn CodeModel,
                table2d_context(file),
                "2\n2\n0 1\n0 1\n1 2\n3 4\n",
                16,
            ),
            (
                &Table3D,
                table3d_context(file),
                "2\n2\n2\n0 1\n0 1\n0 1\n1 2\n3 4\n5 6\n7 8\n",
                27,
            ),
            (
                &Table2D,
                table2d_context(file),
                "5\n6\n0 1 2 3 4\n0 1 2 3 4 5\n",
                41,
            ),
        ] {
            data_file::register_data_file(file, contents).unwrap();
            model.init(&mut ctx).unwrap();
            model.evaluate(&mut ctx).unwrap();
            for (bytes, values, message) in [
                (contents.len() - 1, count, "external_data_bytes"),
                (contents.len(), count - 1, "external_data_values"),
            ] {
                let mut trial = ctx.clone();
                trial.set_resource_limits(ctx.resource_limits().with(|limits| {
                    limits.max_external_data_bytes = bytes;
                    limits.max_external_data_values = values;
                }));
                assert!(model.output_input_partials(&trial, "out").is_empty());
                let error = model.evaluate(&mut trial).unwrap_err();
                assert!(error.to_string().contains(message), "{error}");
            }
            assert!(!model.output_input_partials(&ctx, "out").is_empty());
            ctx.set_resource_limits(ctx.resource_limits().with(|limits| {
                limits.max_external_data_values = count;
            }));
            model.evaluate(&mut ctx).unwrap();
            ctx.set_string_param("file", file);
            assert!(table2d_resource(&ctx, file).is_none());
            assert!(table3d_resource(&ctx, file).is_none());
            model.evaluate(&mut ctx).unwrap();
        }
        data_file::unregister_data_file(file).unwrap();
    }

    #[test]
    fn table_loader_honors_zero_shared_cache_retention() {
        let _guard = data_file_test_guard();
        let _cache_scope = TableCacheScope::install();
        let file = "virtual://table2d/zero-cache-retention";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(
            file,
            "\
2
2
0 1
0 1
1 2
3 4
",
        )
        .expect("register virtual table2d data");
        let limits = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_shared_cache_bytes = 0);

        let (table, _) = load_table2d_limited(file, limits)
            .expect("zero-retention policy still returns parsed table data");
        assert_eq!(table.values.len(), 4);
        with_table2d_cache(|cache| {
            assert!(cache.entries.keys().all(|key| key.file != file));
        });

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn table_cache_retains_current_entry_across_unrelated_virtual_file_changes() {
        let _guard = data_file_test_guard();
        let _cache_scope = TableCacheScope::install();
        let retained_file = "virtual://table2d/retained-across-unrelated-change";
        let unrelated_file = "virtual://table2d/unrelated-change";
        let _ = data_file::unregister_data_file(retained_file);
        let _ = data_file::unregister_data_file(unrelated_file);

        let contents = "\
2
2
0 1
0 1
1 1
1 1
";
        data_file::register_data_file(retained_file, contents)
            .expect("register retained virtual table2d data");
        load_table2d(retained_file).expect("cache retained virtual table2d data");

        data_file::register_data_file(unrelated_file, contents)
            .expect("register unrelated virtual table2d data");
        load_table2d(unrelated_file).expect("cache unrelated virtual table2d data");

        with_table2d_cache(|cache| {
            assert_eq!(
                cache
                    .entries
                    .keys()
                    .filter(|key| key.file == retained_file)
                    .count(),
                1
            );
        });

        let _ = data_file::unregister_data_file(retained_file);
        let _ = data_file::unregister_data_file(unrelated_file);
    }

    #[test]
    fn table3d_eval_cache_reuses_current_result_until_signature_changes() {
        let _guard = data_file_test_guard();
        let file = "virtual://table3d/eval-cache";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(
            file,
            "\
2
2
2
0 1
0 1
0 1
1 2
3 4
5 6
7 8
",
        )
        .expect("register virtual table3d data");

        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        ctx.set_param("order", 2.0);
        ctx.set_param("offset", 0.0);
        ctx.set_param("gain", 1.0);
        ctx.set_input_analog("inx", 0.25);
        ctx.set_input_analog("iny", 0.5);
        ctx.set_input_analog("inz", 0.75);
        ctx.init_output("out", PortType::Current);

        Table3D.init(&mut ctx).expect("table3d init");
        let initial = scaled_table3d_eval_cached(&mut ctx).expect("table3d eval caches");
        assert!(initial.value.is_finite());

        let cached = ctx
            .resource::<Table3DEvalResource>(TABLE3D_EVAL_RESOURCE)
            .expect("table3d cached eval")
            .clone();
        let sentinel = TableEval3D {
            value: 456.0,
            dx: 13.0,
            dy: 17.0,
            dz: 19.0,
        };
        ctx.set_resource(
            TABLE3D_EVAL_RESOURCE,
            Arc::new(Table3DEvalResource {
                table: cached.table.clone(),
                signature: cached.signature.clone(),
                result: sentinel,
            }),
        );

        assert_eq!(
            scaled_table3d_eval(&ctx).expect("read-only table3d eval reuses cache"),
            sentinel
        );
        assert_eq!(Table3D.ac_gain(&ctx), vec![13.0, 17.0, 19.0]);
        assert_eq!(
            Table3D.output_input_partials(&ctx, "out"),
            vec![
                ("inx".to_string(), 13.0),
                ("iny".to_string(), 17.0),
                ("inz".to_string(), 19.0)
            ]
        );
        assert_eq!(
            Table3D.output_input_ac_partials(&ctx, "out", 1.0e3),
            vec![
                ("inx".to_string(), Complex64::new(13.0, 0.0)),
                ("iny".to_string(), Complex64::new(17.0, 0.0)),
                ("inz".to_string(), Complex64::new(19.0, 0.0))
            ]
        );

        ctx.set_param("gain", 2.0);
        let changed_gain = scaled_table3d_eval(&ctx).expect("changed gain invalidates cache");
        assert_ne!(changed_gain, sentinel);

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn table_scaling_rounds_after_applying_the_offset() {
        let x = 1.0_f64.next_up();
        let eps = Value::EPSILON;
        let raw = TableEval2D {
            value: x,
            dx: 0.0,
            dy: 0.0,
        };
        assert_eq!(
            scale_table2d_eval(raw, -(1.0 + 2.0 * eps), x).value,
            eps * eps
        );
        let raw = TableEval3D {
            value: 1e308,
            dx: 0.0,
            dy: 0.0,
            dz: 0.0,
        };
        assert_eq!(scale_table3d_eval(raw, -1e308, 2.0).value, 1e308);
    }

    #[test]
    fn table_models_reject_nonfinite_scale_params() {
        let _guard = data_file_test_guard();
        let table2d_file = "virtual://table2d/nonfinite-scale-params";
        let table3d_file = "virtual://table3d/nonfinite-scale-params";
        let _ = data_file::unregister_data_file(table2d_file);
        let _ = data_file::unregister_data_file(table3d_file);
        data_file::register_data_file(
            table2d_file,
            "\
2
2
0 1
0 1
1 2
3 4
",
        )
        .expect("register virtual table2d data");
        data_file::register_data_file(
            table3d_file,
            "\
2
2
2
0 1
0 1
0 1
1 2
3 4
5 6
7 8
",
        )
        .expect("register virtual table3d data");

        let mut ctx = table2d_context(table2d_file);
        ctx.set_param("offset", f64::NAN);
        let err = Table2D
            .init(&mut ctx)
            .expect_err("table2d must reject nonfinite offset during init");
        assert!(
            matches!(&err, CmError::InvalidParameter { .. }),
            "table2d offset produced {err:?}"
        );
        assert!(
            err.to_string().contains("offset"),
            "table2d error should name rejected offset: {err}"
        );

        let mut ctx = table3d_context(table3d_file);
        ctx.set_param("gain", f64::INFINITY);
        let err = Table3D
            .init(&mut ctx)
            .expect_err("table3d must reject nonfinite gain during init");
        assert!(
            matches!(&err, CmError::InvalidParameter { .. }),
            "table3d gain produced {err:?}"
        );
        assert!(
            err.to_string().contains("gain"),
            "table3d error should name rejected gain: {err}"
        );

        let mut ctx = table2d_context(table2d_file);
        Table2D.init(&mut ctx).expect("table2d initializes");
        ctx.set_param("gain", f64::NEG_INFINITY);
        Table2D
            .evaluate(&mut ctx)
            .expect_err("mutated nonfinite table2d gain must fail during evaluation");

        let mut ctx = table3d_context(table3d_file);
        Table3D.init(&mut ctx).expect("table3d initializes");
        ctx.set_param("offset", f64::INFINITY);
        Table3D
            .evaluate(&mut ctx)
            .expect_err("mutated nonfinite table3d offset must fail during evaluation");

        let _ = data_file::unregister_data_file(table2d_file);
        let _ = data_file::unregister_data_file(table3d_file);
    }

    #[test]
    fn table2d_context_resource_reloads_when_virtual_file_changes() {
        let _guard = data_file_test_guard();
        let file = "virtual://table2d/context-resource-reload";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(
            file,
            "\
2
2
0 1
0 1
1 1
1 1
",
        )
        .expect("register first virtual table2d data");

        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        ctx.set_param("order", 2.0);
        ctx.set_param("offset", 0.0);
        ctx.set_param("gain", 1.0);
        ctx.set_input_analog("inx", 0.5);
        ctx.set_input_analog("iny", 0.5);

        Table2D.init(&mut ctx).expect("table2d init");
        Table2D.evaluate(&mut ctx).expect("table2d evaluate");
        assert!((ctx.output("out") - 1.0).abs() < 1.0e-12);

        data_file::register_data_file(
            file,
            "\
2
2
0 1
0 1
5 5
5 5
",
        )
        .expect("replace virtual table2d data");
        Table2D
            .evaluate(&mut ctx)
            .expect("table2d reevaluates after virtual replace");
        assert!((ctx.output("out") - 5.0).abs() < 1.0e-12);

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn table_caches_retire_replaced_virtual_file_entries() {
        let _guard = data_file_test_guard();
        let _cache_scope = TableCacheScope::install();
        let table2d_file = "virtual://table2d/cache-retention";
        let table3d_file = "virtual://table3d/cache-retention";
        let _ = data_file::unregister_data_file(table2d_file);
        let _ = data_file::unregister_data_file(table3d_file);

        data_file::register_data_file(
            table2d_file,
            "\
2
2
0 1
0 1
1 1
1 1
",
        )
        .expect("register first virtual table2d data");
        let (first2d, _) = load_table2d(table2d_file).expect("load first virtual table2d data");
        assert_eq!(first2d.values, vec![1.0, 1.0, 1.0, 1.0]);

        data_file::register_data_file(
            table2d_file,
            "\
2
2
0 1
0 1
5 5
5 5
",
        )
        .expect("replace virtual table2d data");
        let (second2d, _) = load_table2d(table2d_file).expect("load replaced virtual table2d data");
        assert_eq!(second2d.values, vec![5.0, 5.0, 5.0, 5.0]);

        data_file::register_data_file(
            table3d_file,
            "\
2
2
2
0 1
0 1
0 1
1 1
1 1
1 1
1 1
",
        )
        .expect("register first virtual table3d data");
        let (first3d, _) = load_table3d(table3d_file).expect("load first virtual table3d data");
        assert_eq!(first3d.values, vec![1.0; 8]);

        data_file::register_data_file(
            table3d_file,
            "\
2
2
2
0 1
0 1
0 1
3 3
3 3
3 3
3 3
",
        )
        .expect("replace virtual table3d data");
        let (second3d, _) = load_table3d(table3d_file).expect("load replaced virtual table3d data");
        assert_eq!(second3d.values, vec![3.0; 8]);

        let cached_table2d_entries = with_table2d_cache(|cache| {
            cache
                .entries
                .keys()
                .filter(|key| key.file == table2d_file)
                .count()
        });
        assert_eq!(cached_table2d_entries, 1);

        let cached_table3d_entries = with_table3d_cache(|cache| {
            cache
                .entries
                .keys()
                .filter(|key| key.file == table3d_file)
                .count()
        });
        assert_eq!(cached_table3d_entries, 1);

        let _ = data_file::unregister_data_file(table2d_file);
        let _ = data_file::unregister_data_file(table3d_file);
    }
}
