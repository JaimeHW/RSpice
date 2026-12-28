//! Official XSPICE transfer-function code models.

use crate::{
    Complex64, Value,
    numerics::scaled_product::ScaledProduct,
    xspice::{
        AnalysisType, CmContext, CmError, CmResult, CodeModel, CodeModelDeclaration, ParamSpec,
        PortDirection, PortSpec, PortType, XspiceSmallSignalDescriptor, data_file,
    },
};
use std::f64::consts::PI;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

const XFER_TABLE_RESOURCE: &str = "xspice.xfer.table";
const XFER_UNSET_UPPER_INDEX: usize = usize::MAX;
const XFER_CURSOR_LINEAR_STEPS: usize = 8;

#[derive(Debug, Clone)]
struct XferPoint {
    frequency: Value,
    gain: Complex64,
}

#[derive(Debug)]
struct XferTableData {
    points: Vec<XferPoint>,
    strictly_increasing_frequency: bool,
    last_upper_index: AtomicUsize,
}

#[derive(Debug, Clone, PartialEq)]
struct XferTableSignature {
    file: data_file::FileInputSignature,
    table_revision: Option<u64>,
    table_provided: bool,
    r_i: Value,
    r_i_provided: bool,
    db: Value,
    db_provided: bool,
    rad: Value,
    rad_provided: bool,
    span: Value,
    offset: Value,
}

#[derive(Debug, Clone)]
struct XferTableResource {
    signature: XferTableSignature,
    result: CmResult<Arc<XferTableData>>,
}

fn transfer_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec {
                name: "in".to_string(),
                direction: PortDirection::In,
                default_type: PortType::Voltage,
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
                description: "Small-signal input".to_string(),
            },
            PortSpec {
                name: "out".to_string(),
                direction: PortDirection::Out,
                default_type: PortType::Voltage,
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
                description: "Small-signal output".to_string(),
            },
        ]
    })
}

fn xfer_params() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real_vector("table", vec![0.0, 0.0, 0.0])
                .with_vector_min_len(3)
                .with_description("Frequency/value/value table, selected by span and offset"),
            ParamSpec::string("file", "").with_description("Touchstone-format data file"),
            ParamSpec::boolean("r_i", false)
                .with_description("Interpret table values as real/imaginary pairs"),
            ParamSpec::boolean("db", true)
                .with_description("Interpret table magnitude values as dB"),
            ParamSpec::boolean("rad", false).with_description("Interpret phase values as radians"),
            ParamSpec::integer("span", 3)
                .with_description("Number of values per source row, clamped to at least 3"),
            ParamSpec::integer("offset", 1).with_description(
                "One-based offset of the selected value pair, clamped to at least 1",
            ),
        ]
    })
}

fn s_xfer_params() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("in_offset", 0.0).with_description("Input offset"),
        ParamSpec::real("gain", 1.0).with_description("Transfer-function gain"),
        ParamSpec::real_vector("num_coeff", Vec::new())
            .required()
            .with_vector_min_len(1)
            .with_description("Numerator coefficients in descending powers of s"),
        ParamSpec::real_vector("den_coeff", Vec::new())
            .required()
            .with_vector_min_len(1)
            .with_description("Denominator coefficients in descending powers of s"),
        ParamSpec::real_vector("int_ic", Vec::new()).with_description(
            "Integrator initial conditions, defaulting missing states to official 0.0",
        ),
        ParamSpec::real("denormalized_freq", 1.0)
            .with_description("Coefficient denormalization frequency in radians/second"),
    ]
}

fn xfer_error(message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: "xfer".to_string(),
        message: message.into(),
    }
}

fn reserve_xfer_points(source: &str, row_count: usize) -> CmResult<Vec<XferPoint>> {
    let mut points = Vec::new();
    points.try_reserve_exact(row_count).map_err(|err| {
        xfer_error(format!(
            "{source} has {row_count} row(s), unable to reserve transfer points: {err}"
        ))
    })?;
    Ok(points)
}

fn xfer_param_error(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn s_xfer_error(message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: "s_xfer".to_string(),
        message: message.into(),
    }
}

fn s_xfer_param_error(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn xfer_complex_value(a: Value, b: Value, ri: bool, db: bool, rad: bool) -> CmResult<Complex64> {
    if !a.is_finite() || !b.is_finite() {
        return Err(xfer_error("table values must be finite"));
    }

    if ri {
        return Ok(Complex64::new(a, b));
    }

    let magnitude = if db { 10.0_f64.powf(a / 20.0) } else { a };
    let phase = if rad { b } else { b * PI / 180.0 };
    if !magnitude.is_finite() || !phase.is_finite() {
        return Err(xfer_error(
            "table values must produce finite magnitude and phase",
        ));
    }

    let gain = Complex64::from_polar(magnitude, phase);
    if !gain.re.is_finite() || !gain.im.is_finite() {
        return Err(xfer_error("table values must produce finite gain"));
    }
    Ok(gain)
}

fn xfer_bool_param(ctx: &CmContext, name: &str) -> CmResult<bool> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(xfer_param_error(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value > 0.5)
}

fn xfer_int_param(ctx: &CmContext, name: &str, min: Value) -> CmResult<usize> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(xfer_param_error(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    let rounded = value.round().max(min);
    // On 64-bit hosts usize::MAX rounds up to 2^64 in binary64.
    if rounded >= (usize::MAX as u128 + 1) as Value {
        return Err(xfer_param_error(
            name,
            format!("value is too large to index a table row, got {value}"),
        ));
    }
    Ok(rounded as usize)
}

fn xfer_effective_span_offset(ctx: &CmContext) -> CmResult<(usize, usize)> {
    let span = xfer_int_param(ctx, "span", 3.0)?;
    let offset = xfer_int_param(ctx, "offset", 1.0)?;
    Ok((span, offset))
}

fn xfer_table_from_model(ctx: &CmContext) -> CmResult<Vec<XferPoint>> {
    let table = ctx.real_vector_param("table").unwrap_or(&[]);
    if table.is_empty() {
        return Err(xfer_error(
            "table parameter is required when file is not provided",
        ));
    }

    let (span, offset) = xfer_effective_span_offset(ctx)?;
    if offset > span - 2 {
        return Ok(Vec::new());
    }
    if !table.len().is_multiple_of(span) {
        return Ok(Vec::new());
    }

    let ri = xfer_bool_param(ctx, "r_i")?;
    let db = xfer_bool_param(ctx, "db")?;
    let rad = xfer_bool_param(ctx, "rad")?;
    let row_count = table.len() / span;
    let mut points = reserve_xfer_points("table parameter", row_count)?;
    let mut last_frequency = None;
    for row in table.chunks_exact(span) {
        let frequency = row[0];
        if !frequency.is_finite() {
            return Err(xfer_error("table frequencies must be finite"));
        }
        if row_count > 1 && frequency < 0.0 {
            return Ok(Vec::new());
        }
        if let Some(previous) = last_frequency
            && frequency < previous
        {
            return Ok(Vec::new());
        }
        let gain = xfer_complex_value(row[offset], row[offset + 1], ri, db, rad)?;
        points.push(XferPoint { frequency, gain });
        last_frequency = Some(frequency);
    }

    if points.is_empty() {
        return Err(xfer_error("table must contain at least one row"));
    }
    Ok(points)
}

fn parse_touchstone_options(line: &str) -> (bool, bool) {
    let mut ri = false;
    let mut db = false;

    for token in line.trim_start_matches('#').split_whitespace() {
        match token {
            "RI" => ri = true,
            "DB" => db = true,
            _ => {}
        }
    }

    (ri, db)
}

fn parse_touchstone_numbers(line: &str) -> Vec<Value> {
    let mut numbers = Vec::new();
    let mut input = line;

    while numbers.len() < 9 {
        input = input.trim_start();
        let Some((value, consumed)) = data_file::parse_numeric_prefix_len(input) else {
            break;
        };
        numbers.push(value);
        input = &input[consumed..];
    }

    numbers
}

fn parse_touchstone_rows(
    contents: &str,
    span: usize,
    offset: usize,
    value_limit: usize,
) -> CmResult<Vec<[Value; 3]>> {
    let mut rows = Vec::new();
    let mut current = [0.0; 3];
    let mut current_len = 0usize;
    let mut skip = 0usize;
    let mut want = 0u8;

    for line in contents.lines() {
        let data = line.split('!').next().unwrap_or("").trim();
        if data.is_empty() || data.starts_with('#') {
            continue;
        }
        let numbers = parse_touchstone_numbers(data);
        if span == 9 && numbers.len() == 5 {
            break;
        }
        let mut index = if skip > 0 {
            if numbers.len() > skip {
                let index = skip;
                skip = 0;
                index
            } else {
                skip -= numbers.len();
                continue;
            }
        } else {
            0
        };

        while index < numbers.len() {
            let requested_values = rows
                .len()
                .saturating_mul(3)
                .saturating_add(current_len)
                .saturating_add(1);
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ExternalDataValues,
                requested_values,
                value_limit,
            )
            .map_err(|error| xfer_error(error.to_string()))?;
            current[current_len] = numbers[index];
            current_len += 1;
            if current_len == current.len() {
                rows.try_reserve(1).map_err(|error| {
                    xfer_error(format!("unable to reserve Touchstone row: {error}"))
                })?;
                rows.push(current);
                current_len = 0;
            }
            match want {
                0 => {
                    want = 2;
                    index = index.saturating_add(offset);
                    if index >= numbers.len() {
                        skip = index - numbers.len();
                    }
                }
                1 => {
                    want = 0;
                    index = index.saturating_add(span - offset - 1);
                    if index >= numbers.len() {
                        skip = index - numbers.len();
                    }
                }
                2 => {
                    index += 1;
                    want = 1;
                    skip = 0;
                }
                _ => unreachable!("xfer Touchstone scanner has only three states"),
            }
        }
    }

    Ok(rows)
}

fn xfer_table_from_touchstone(
    ctx: &CmContext,
    file: &str,
) -> (Option<data_file::DataFileStamp>, CmResult<Vec<XferPoint>>) {
    let (span, offset) = match xfer_effective_span_offset(ctx) {
        Ok(values) => values,
        Err(err) => return (None, Err(err)),
    };
    if offset > span - 2 {
        return (None, Ok(Vec::new()));
    }

    let (contents, stamp) = match data_file::read_to_string_with_stamp_limited(
        file,
        ctx.resource_limits().max_external_data_bytes,
    ) {
        Ok(file) => file,
        Err(err) => {
            return (
                None,
                Err(xfer_error(format!(
                    "failed to read Touchstone file '{file}': {err}"
                ))),
            );
        }
    };
    let file_virtual_stamp = data_file::loaded_virtual_data_file_stamp(stamp);
    let option_line = match contents.lines().find(|line| line.starts_with('#')) {
        Some(line) => line,
        None => return (file_virtual_stamp, Ok(Vec::new())),
    };
    let (mut ri, mut db) = parse_touchstone_options(option_line.trim_start());
    let mut rad = false;
    if ctx.param_was_provided("r_i") {
        ri = match xfer_bool_param(ctx, "r_i") {
            Ok(value) => value,
            Err(err) => return (file_virtual_stamp, Err(err)),
        };
    }
    if ctx.param_was_provided("db") {
        db = match xfer_bool_param(ctx, "db") {
            Ok(value) => value,
            Err(err) => return (file_virtual_stamp, Err(err)),
        };
    }
    if ctx.param_was_provided("rad") {
        rad = match xfer_bool_param(ctx, "rad") {
            Ok(value) => value,
            Err(err) => return (file_virtual_stamp, Err(err)),
        };
    }
    let rows = match parse_touchstone_rows(
        &contents,
        span,
        offset,
        ctx.resource_limits().max_external_data_values,
    ) {
        Ok(rows) => rows,
        Err(error) => return (file_virtual_stamp, Err(error)),
    };
    let mut points = match reserve_xfer_points(file, rows.len()) {
        Ok(points) => points,
        Err(err) => return (file_virtual_stamp, Err(err)),
    };
    for [frequency, a, b] in rows {
        // ngspice parses the Touchstone frequency unit token for xfer files
        // but stores the raw frequency value without applying the multiplier.
        if !frequency.is_finite() {
            return (
                file_virtual_stamp,
                Err(xfer_error(format!(
                    "Touchstone file '{file}' contains an invalid frequency"
                ))),
            );
        }
        let gain = match xfer_complex_value(a, b, ri, db, rad) {
            Ok(gain) => gain,
            Err(err) => return (file_virtual_stamp, Err(err)),
        };
        points.push(XferPoint { frequency, gain });
    }

    if points.is_empty() {
        return (
            file_virtual_stamp,
            Err(xfer_error(format!(
                "Touchstone file '{file}' contains no transfer rows"
            ))),
        );
    }
    (file_virtual_stamp, Ok(points))
}

fn xfer_table_uncached(
    ctx: &CmContext,
) -> (Option<data_file::DataFileStamp>, CmResult<Vec<XferPoint>>) {
    let file = ctx.string_param("file").unwrap_or("").trim();
    if !file.is_empty() {
        if ctx.param_was_provided("table")
            && ctx
                .real_vector_param("table")
                .is_some_and(|table| !table.is_empty())
        {
            return (
                data_file::virtual_data_file_stamp(file),
                Err(xfer_error(
                    "file and table parameters are mutually exclusive",
                )),
            );
        }
        return xfer_table_from_touchstone(ctx, file);
    }

    (None, xfer_table_from_model(ctx))
}

fn xfer_table_data(points: Vec<XferPoint>) -> XferTableData {
    let strictly_increasing_frequency = points
        .windows(2)
        .all(|pair| pair[0].frequency < pair[1].frequency);
    XferTableData {
        points,
        strictly_increasing_frequency,
        last_upper_index: AtomicUsize::new(XFER_UNSET_UPPER_INDEX),
    }
}

fn xfer_table_signature_with_virtual_stamp(
    ctx: &CmContext,
    file_virtual_stamp: Option<data_file::DataFileStamp>,
) -> XferTableSignature {
    XferTableSignature {
        file: data_file::FileInputSignature::new(ctx, file_virtual_stamp),
        table_revision: ctx.real_vector_param_revision("table"),
        table_provided: ctx.param_was_provided("table"),
        r_i: ctx.param("r_i"),
        r_i_provided: ctx.param_was_provided("r_i"),
        db: ctx.param("db"),
        db_provided: ctx.param_was_provided("db"),
        rad: ctx.param("rad"),
        rad_provided: ctx.param_was_provided("rad"),
        span: ctx.param("span"),
        offset: ctx.param("offset"),
    }
}

fn xfer_table_signature_matches(ctx: &CmContext, signature: &XferTableSignature) -> bool {
    let stamp = ctx
        .string_param("file")
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .and_then(data_file::virtual_data_file_stamp);
    *signature == xfer_table_signature_with_virtual_stamp(ctx, stamp)
}

fn cache_xfer_table(ctx: &mut CmContext) -> CmResult<Arc<XferTableData>> {
    if let Some(resource) = ctx.resource::<XferTableResource>(XFER_TABLE_RESOURCE)
        && xfer_table_signature_matches(ctx, &resource.signature)
    {
        return resource.result.clone();
    }

    let (file_virtual_stamp, result) = xfer_table_uncached(ctx);
    let signature = xfer_table_signature_with_virtual_stamp(ctx, file_virtual_stamp);
    let result = result.map(xfer_table_data).map(Arc::new);
    let cached = result.clone();
    ctx.set_resource(
        XFER_TABLE_RESOURCE,
        Arc::new(XferTableResource { signature, result }),
    );
    cached
}

fn xfer_table(ctx: &CmContext) -> CmResult<Arc<XferTableData>> {
    if let Some(resource) = ctx.resource::<XferTableResource>(XFER_TABLE_RESOURCE)
        && xfer_table_signature_matches(ctx, &resource.signature)
    {
        return resource.result.clone();
    }
    let (_, result) = xfer_table_uncached(ctx);
    result.map(xfer_table_data).map(Arc::new)
}

fn xfer_gain_linear_scan(points: &[XferPoint], frequency: Value) -> Complex64 {
    let Some(first) = points.first() else {
        return Complex64::new(0.0, 0.0);
    };
    let Some(last) = points.last() else {
        return first.gain;
    };

    if frequency <= first.frequency {
        return first.gain;
    }
    if frequency >= last.frequency {
        return last.gain;
    }

    for pair in points.windows(2) {
        let lower = &pair[0];
        let upper = &pair[1];
        if frequency <= upper.frequency {
            return xfer_interpolated_gain(lower, upper, frequency);
        }
    }
    last.gain
}

fn xfer_interpolated_gain(lower: &XferPoint, upper: &XferPoint, frequency: Value) -> Complex64 {
    if lower.frequency == upper.frequency {
        return upper.gain;
    }
    let component =
        crate::numerics::segment_interpolator(lower.frequency, upper.frequency, frequency);
    Complex64::new(
        component(lower.gain.re, upper.gain.re),
        component(lower.gain.im, upper.gain.im),
    )
}

fn xfer_interval_contains(points: &[XferPoint], upper_index: usize, frequency: Value) -> bool {
    debug_assert!(upper_index > 0);
    debug_assert!(upper_index < points.len());
    points[upper_index - 1].frequency <= frequency && frequency <= points[upper_index].frequency
}

fn xfer_upper_index_binary(points: &[XferPoint], frequency: Value) -> usize {
    points.partition_point(|point| point.frequency < frequency)
}

fn xfer_upper_index_with_cursor(table: &XferTableData, frequency: Value) -> usize {
    let points = table.points.as_slice();
    let point_count = points.len();
    let mut upper_index = table.last_upper_index.load(Ordering::Relaxed);

    if upper_index == XFER_UNSET_UPPER_INDEX || upper_index == 0 || upper_index >= point_count {
        upper_index = xfer_upper_index_binary(points, frequency);
        table.last_upper_index.store(upper_index, Ordering::Relaxed);
        return upper_index;
    }

    if xfer_interval_contains(points, upper_index, frequency) {
        return upper_index;
    }

    let mut steps = 0;
    if frequency > points[upper_index].frequency {
        while upper_index + 1 < point_count
            && frequency > points[upper_index].frequency
            && steps < XFER_CURSOR_LINEAR_STEPS
        {
            upper_index += 1;
            steps += 1;
        }
    } else {
        while upper_index > 1
            && frequency < points[upper_index - 1].frequency
            && steps < XFER_CURSOR_LINEAR_STEPS
        {
            upper_index -= 1;
            steps += 1;
        }
    }

    if !xfer_interval_contains(points, upper_index, frequency) {
        upper_index = xfer_upper_index_binary(points, frequency);
    }
    table.last_upper_index.store(upper_index, Ordering::Relaxed);
    upper_index
}

fn xfer_gain_at(table: &XferTableData, frequency: Value) -> Complex64 {
    let points = table.points.as_slice();
    if !table.strictly_increasing_frequency {
        return xfer_gain_linear_scan(points, frequency);
    }

    let Some(first) = points.first() else {
        return Complex64::new(0.0, 0.0);
    };
    let Some(last) = points.last() else {
        return first.gain;
    };

    if frequency <= first.frequency {
        return first.gain;
    }
    if frequency >= last.frequency {
        return last.gain;
    }

    let upper_index = xfer_upper_index_with_cursor(table, frequency);
    xfer_interpolated_gain(&points[upper_index - 1], &points[upper_index], frequency)
}

fn xfer_first_real_gain(ctx: &CmContext) -> Value {
    xfer_table(ctx)
        .ok()
        .and_then(|table| table.points.first().map(|point| point.gain.re))
        .unwrap_or(0.0)
}

fn xfer_first_real_gain_cached(ctx: &mut CmContext) -> CmResult<Value> {
    Ok(cache_xfer_table(ctx)?
        .points
        .first()
        .map(|point| point.gain.re)
        .unwrap_or(0.0))
}

fn finite_coefficients(name: &str, values: &[Value]) -> CmResult<()> {
    if values.is_empty() {
        return Err(s_xfer_error(format!(
            "{name} coefficient array is required"
        )));
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err(s_xfer_error(format!(
            "{name} coefficient array contains a non-finite value"
        )));
    }
    Ok(())
}

fn finite_s_xfer_param(ctx: &CmContext, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(s_xfer_param_error(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value)
}

fn finite_s_xfer_vector_param(ctx: &CmContext, name: &str) -> CmResult<Vec<Value>> {
    let values = ctx.real_vector_param(name).unwrap_or(&[]);
    for (index, value) in values.iter().copied().enumerate() {
        if !value.is_finite() {
            return Err(s_xfer_param_error(
                name,
                format!("element {index} must be finite, got {value}"),
            ));
        }
    }
    Ok(values.to_vec())
}

fn s_xfer_realization_value(
    value: ScaledProduct,
    source: Value,
    parameter: &str,
    index: Option<usize>,
) -> CmResult<Value> {
    let value = value.value();
    if !value.is_finite() || (value == 0.0 && source != 0.0) {
        let element = index.map_or_else(String::new, |index| format!("element {index} "));
        let reason = if value == 0.0 {
            "underflows to zero"
        } else {
            "overflows"
        };
        return Err(s_xfer_param_error(
            parameter,
            format!("{element}{reason} when normalized for the controller-canonical realization"),
        ));
    }
    Ok(value)
}

/// Refuses coefficients that are not finite, a denominator without a highest
/// power, and a transfer whose canonical realization leaves the double range.
fn s_xfer_check(ctx: &CmContext) -> CmResult<()> {
    if s_xfer_has_improper_order(ctx) {
        // ngspice diagnoses an improper transfer function and leaves the
        // instance unstamped rather than aborting the analysis.
        return Ok(());
    }
    check_s_xfer_coefficients(ctx)?;
    finite_s_xfer_vector_param(ctx, "int_ic").map(drop)
}

fn check_s_xfer_coefficients(ctx: &CmContext) -> CmResult<()> {
    let numerator_desc = ctx.real_vector_param("num_coeff").unwrap_or(&[]);
    let denominator_desc = ctx.real_vector_param("den_coeff").unwrap_or(&[]);
    finite_coefficients("Numerator", numerator_desc)?;
    finite_coefficients("Denominator", denominator_desc)?;

    if numerator_desc.len() > denominator_desc.len() {
        return Err(s_xfer_error(
            "Numerator coefficient array size greater than denominator coefficient array size",
        ));
    }

    let denormalized_freq = ctx.param_or("denormalized_freq", 1.0);
    if !denormalized_freq.is_finite() || denormalized_freq == 0.0 {
        return Err(s_xfer_error(
            "denormalized_freq must be finite and non-zero",
        ));
    }

    let gain = finite_s_xfer_param(ctx, "gain")?;
    let leading = denominator_desc[0];
    if leading == 0.0 {
        return Err(s_xfer_error(
            "highest-order denominator coefficient must be non-zero",
        ));
    }
    if denominator_desc.len() == 1 {
        // A constant transfer has no integrator states to normalize.
        return Ok(());
    }

    // For degree n, the monic denominator coefficient at s^i is
    // d[i] * frequency^(n-i) / d[n]. Materialize only that complete ratio,
    // never a frequency power or the denormalized leading term on its own.
    let mut frequency_power = ScaledProduct::ONE;
    for (index, &coefficient) in denominator_desc.iter().enumerate() {
        if index > 0 {
            frequency_power = frequency_power.multiply(denormalized_freq);
        }
        s_xfer_realization_value(
            frequency_power
                .multiply(coefficient)
                .without_factor(leading),
            coefficient,
            "den_coeff",
            Some(index),
        )?;
    }
    s_xfer_realization_value(
        frequency_power.multiply(gain).without_factor(leading),
        gain,
        "gain",
        None,
    )?;

    // Preserve ngspice's canonical state units: numerator denormalization
    // stays separate from the input gain, so authored int_ic needs no scaling.
    let mut inverse_frequency_power = ScaledProduct::ONE;
    for (power, &coefficient) in numerator_desc.iter().rev().enumerate() {
        if power > 0 {
            inverse_frequency_power = inverse_frequency_power.without_factor(denormalized_freq);
        }
        s_xfer_realization_value(
            inverse_frequency_power.multiply(coefficient),
            coefficient,
            "num_coeff",
            Some(numerator_desc.len() - 1 - power),
        )?;
    }
    Ok(())
}

fn s_xfer_has_improper_order(ctx: &CmContext) -> bool {
    let numerator_len = ctx.real_vector_param("num_coeff").map_or(0, <[Value]>::len);
    let denominator_len = ctx.real_vector_param("den_coeff").map_or(0, <[Value]>::len);
    numerator_len > denominator_len
}

/// Official XSPICE `xfer` AC transfer-function table.
#[derive(Debug, Default)]
pub struct Xfer;

impl CodeModel for Xfer {
    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::Unsupported(
            "interpolated frequency table has no declared finite-state rational realization",
        ))
    }

    fn input_data_file_parameters(&self) -> &[crate::xspice::InputDataFileParameter] {
        &[crate::xspice::InputDataFileParameter {
            name: "file",
            trim: true,
            empty_uses_default: false,
        }]
    }

    fn name(&self) -> &str {
        "xfer"
    }

    fn description(&self) -> &str {
        "AC transfer function table"
    }

    fn ports(&self) -> &[PortSpec] {
        transfer_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        xfer_params()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        cache_xfer_table(ctx)?;
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        if ctx.analysis == AnalysisType::Ac {
            return Ok(());
        }

        let gain = xfer_first_real_gain_cached(ctx)?;
        ctx.set_output_with_partial("out", gain * ctx.input("in"), gain);
        Ok(())
    }

    fn ac_gain(&self, ctx: &CmContext) -> Vec<Value> {
        vec![xfer_first_real_gain(ctx)]
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if output_port.eq_ignore_ascii_case("out") {
            vec![("in".to_string(), xfer_first_real_gain(ctx))]
        } else {
            Vec::new()
        }
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("out") || frequency.is_nan() {
            return Vec::new();
        }
        match xfer_table(ctx) {
            Ok(table) => vec![("in".to_string(), xfer_gain_at(table.as_ref(), frequency))],
            Err(_) => Vec::new(),
        }
    }
}

/// Official XSPICE `s_xfer` s-domain transfer-function block.
pub(super) fn s_xfer() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "s_xfer",
        description: "S-domain transfer function",
        ports: transfer_ports().to_vec(),
        parameters: s_xfer_params(),
        check: s_xfer_check,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::ParamType;

    /// One row of a port declaration as these tests compare it: name,
    /// direction, default type, the types it accepts, whether it is a vector,
    /// whether a null connection is allowed, and the vector length bounds.
    type PortShape<'a> = (
        &'a str,
        PortDirection,
        PortType,
        Vec<PortType>,
        bool,
        bool,
        Option<usize>,
        Option<usize>,
    );

    fn port_summary(ports: &[PortSpec]) -> Vec<PortShape<'_>> {
        ports
            .iter()
            .map(|port| {
                (
                    port.name.as_str(),
                    port.direction,
                    port.default_type,
                    port.allowed_types.clone(),
                    port.is_vector,
                    port.null_allowed,
                    port.vector_min_len,
                    port.vector_max_len,
                )
            })
            .collect()
    }

    /// One row of a transfer-model parameter declaration: name, type,
    /// numeric default, string default, whether it is required, its numeric
    /// bounds, its vector length bounds, and any real-vector default.
    type ParamShape<'a> = (
        &'a str,
        ParamType,
        Value,
        Option<&'a str>,
        bool,
        Option<Value>,
        Option<Value>,
        Option<usize>,
        Option<usize>,
        Option<Vec<Value>>,
    );

    fn param_summary(parameters: &[ParamSpec]) -> Vec<ParamShape<'_>> {
        parameters
            .iter()
            .map(|param| {
                (
                    param.name.as_str(),
                    param.param_type,
                    param.default,
                    param.string_default.as_deref(),
                    param.required,
                    param.min,
                    param.max,
                    param.vector_min_len,
                    param.vector_max_len,
                    param.real_vector_default.clone(),
                )
            })
            .collect()
    }

    fn transfer_port_summary() -> Vec<PortShape<'static>> {
        let analog_types = vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ];
        vec![
            (
                "in",
                PortDirection::In,
                PortType::Voltage,
                analog_types.clone(),
                false,
                false,
                None,
                None,
            ),
            (
                "out",
                PortDirection::Out,
                PortType::Voltage,
                analog_types,
                false,
                false,
                None,
                None,
            ),
        ]
    }

    #[test]
    fn transfer_metadata_matches_ngspice46_interfaces() {
        assert_eq!(port_summary(Xfer.ports()), transfer_port_summary());
        assert_eq!(
            param_summary(Xfer.parameters()),
            vec![
                (
                    "table",
                    ParamType::RealVector,
                    0.0,
                    None,
                    false,
                    None,
                    None,
                    Some(3),
                    None,
                    Some(vec![0.0, 0.0, 0.0]),
                ),
                (
                    "file",
                    ParamType::String,
                    0.0,
                    Some(""),
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "r_i",
                    ParamType::Boolean,
                    0.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "db",
                    ParamType::Boolean,
                    1.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "rad",
                    ParamType::Boolean,
                    0.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "span",
                    ParamType::Integer,
                    3.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "offset",
                    ParamType::Integer,
                    1.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
            ]
        );

        assert_eq!(port_summary(&s_xfer().ports), transfer_port_summary());
        assert_eq!(
            param_summary(&s_xfer().parameters),
            vec![
                (
                    "in_offset",
                    ParamType::Real,
                    0.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "gain",
                    ParamType::Real,
                    1.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "num_coeff",
                    ParamType::RealVector,
                    0.0,
                    None,
                    true,
                    None,
                    None,
                    Some(1),
                    None,
                    Some(Vec::new()),
                ),
                (
                    "den_coeff",
                    ParamType::RealVector,
                    0.0,
                    None,
                    true,
                    None,
                    None,
                    Some(1),
                    None,
                    Some(Vec::new()),
                ),
                (
                    "int_ic",
                    ParamType::RealVector,
                    0.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    Some(Vec::new()),
                ),
                (
                    "denormalized_freq",
                    ParamType::Real,
                    1.0,
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
            ]
        );
    }

    fn xfer_point(frequency: Value, gain: Value) -> XferPoint {
        XferPoint {
            frequency,
            gain: Complex64::new(gain, 0.0),
        }
    }

    fn xfer_table_context() -> CmContext {
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_real_vector_param("table", vec![1.0, 20.0, 0.0]);
        ctx.set_param("db", 1.0);
        ctx.set_param("rad", 0.0);
        ctx.set_param("r_i", 0.0);
        ctx.set_param("span", 3.0);
        ctx.set_param("offset", 1.0);
        ctx.set_input_analog("in", 1.0);
        ctx.init_output("out", PortType::Voltage);
        ctx
    }

    #[test]
    fn xfer_cached_table_reloads_when_format_param_changes() {
        let mut ctx = xfer_table_context();

        Xfer.init(&mut ctx).expect("xfer initializes");
        let first_table = xfer_table(&ctx).expect("cached xfer table");
        assert_eq!(xfer_first_real_gain(&ctx), 10.0);

        let after_mutable_cache =
            cache_xfer_table(&mut ctx).expect("xfer table after mutable cache refresh");
        assert!(
            Arc::ptr_eq(&first_table, &after_mutable_cache),
            "unchanged xfer parameters should reuse the context table resource"
        );

        ctx.set_real_vector_param("unrelated", vec![1.0, 2.0]);
        let after_unrelated =
            cache_xfer_table(&mut ctx).expect("xfer table after unrelated vector");
        assert!(Arc::ptr_eq(&first_table, &after_unrelated));

        ctx.set_param("db", 0.0);
        assert_eq!(xfer_first_real_gain(&ctx), 20.0);
    }

    #[test]
    fn xfer_rejects_indices_outside_usize_before_reading_either_table() {
        let end = (usize::MAX as u128 + 1) as Value;
        for name in ["span", "offset"] {
            let mut ctx = xfer_table_context();
            ctx.set_param(name, end.next_down().floor());
            Xfer.init(&mut ctx).unwrap();
            ctx.set_param(name, end);
            for file in ["", "not-read.s1p"] {
                ctx.set_string_param("file", file);
                let err = Xfer.init(&mut ctx).unwrap_err();
                assert!(
                    matches!(err, CmError::InvalidParameter {name: ref field, ..} if field == name)
                );
            }
        }
    }

    #[test]
    fn xfer_nan_frequency_has_no_partial_and_does_not_disturb_the_cursor() {
        let mut ctx = xfer_table_context();
        ctx.set_param("r_i", 1.0);
        ctx.set_real_vector_param("table", vec![1.0, 1.0, 0.0, 3.0, 3.0, 0.0]);
        Xfer.init(&mut ctx).unwrap();
        let query = |frequency| Xfer.output_input_ac_partials(&ctx, "out", frequency);
        assert!(query(Value::NAN).is_empty());
        assert_eq!(query(2.0)[0].1.re, 2.0);
        assert!(query(Value::NAN).is_empty());
        assert_eq!(query(Value::NEG_INFINITY)[0].1.re, 1.0);
        assert_eq!(query(Value::INFINITY)[0].1.re, 3.0);
    }

    #[test]
    fn xfer_rejects_nonfinite_table_format_params() {
        for (param, value) in [
            ("r_i", f64::NAN),
            ("db", f64::INFINITY),
            ("rad", f64::NEG_INFINITY),
            ("span", f64::NAN),
            ("offset", f64::INFINITY),
        ] {
            let mut ctx = xfer_table_context();
            ctx.set_param(param, value);

            let err = Xfer
                .init(&mut ctx)
                .expect_err("xfer must reject nonfinite table format parameters");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "xfer {param} produced {err:?}"
            );
            assert!(
                err.to_string().contains(param),
                "xfer error should name rejected parameter {param}: {err}"
            );
        }

        let mut ctx = xfer_table_context();
        Xfer.init(&mut ctx).expect("xfer initializes");
        ctx.set_param("db", f64::NAN);
        Xfer.evaluate(&mut ctx)
            .expect_err("mutated nonfinite xfer format params must fail during evaluation");
    }

    #[test]
    fn xfer_rejects_db_table_values_that_overflow_linear_gain() {
        let mut ctx = xfer_table_context();
        ctx.set_real_vector_param("table", vec![1.0, 7000.0, 0.0]);

        let err = Xfer
            .init(&mut ctx)
            .expect_err("xfer must reject dB values that overflow during conversion");

        assert!(
            matches!(&err, CmError::InvalidParameter { .. }),
            "xfer overflow produced {err:?}"
        );
        assert!(
            err.to_string().contains("finite"),
            "xfer overflow error should explain the finite-gain requirement: {err}"
        );
    }

    #[test]
    fn xfer_cached_touchstone_reloads_when_virtual_file_changes() {
        let _guard = data_file::test_registry_guard();
        let file = "virtual://xfer/cache-reloads-on-replace";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(file, "# Hz S RI R 50\n1 1 0\n")
            .expect("register first virtual xfer data");

        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        Xfer.init(&mut ctx).expect("xfer initializes");
        assert_eq!(xfer_first_real_gain(&ctx), 1.0);

        data_file::register_data_file(file, "# Hz S RI R 50\n1 5 0\n")
            .expect("replace virtual xfer data");
        assert_eq!(xfer_first_real_gain(&ctx), 5.0);

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn xfer_rechecks_cached_touchstone_data_and_errors_after_policy_changes() {
        let _guard = data_file::test_registry_guard();
        let file = "virtual://xfer/table-limits";
        let body = "# Hz S RI R 50\n1 1 0\n2 3 0\n";
        data_file::register_data_file(file, body).unwrap();
        let mut ctx = CmContext::new();
        ctx.set_string_param("file", file);
        let first = cache_xfer_table(&mut ctx).unwrap();
        ctx.set_string_param("file", file);
        let reloaded = cache_xfer_table(&mut ctx).unwrap();
        assert!(!Arc::ptr_eq(&first, &reloaded));
        for (bytes, values, expected) in [
            (body.len() - 1, 6, "external_data_bytes"),
            (body.len(), 5, "external_data_values"),
        ] {
            let mut limits = ctx.resource_limits();
            limits.max_external_data_bytes = bytes;
            limits.max_external_data_values = values;
            ctx.set_resource_limits(limits);
            assert!(xfer_table(&ctx).unwrap_err().to_string().contains(expected));
            assert!(
                Xfer.evaluate(&mut ctx)
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
            limits.max_external_data_bytes = body.len();
            limits.max_external_data_values = 6;
            ctx.set_resource_limits(limits);
            assert_eq!(xfer_first_real_gain_cached(&mut ctx).unwrap(), 1.0);
        }
        data_file::unregister_data_file(file).unwrap();
    }

    #[test]
    fn xfer_rejects_nonfinite_touchstone_format_overrides() {
        let _guard = data_file::test_registry_guard();
        let file = "virtual://xfer/nonfinite-touchstone-format-overrides";
        let _ = data_file::unregister_data_file(file);
        data_file::register_data_file(file, "# Hz S RI R 50\n1 1 0\n")
            .expect("register virtual xfer data");

        for (param, value) in [
            ("r_i", f64::NAN),
            ("db", f64::INFINITY),
            ("rad", f64::NEG_INFINITY),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_string_param("file", file);
            ctx.set_param(param, value);
            ctx.mark_param_provided(param);

            let err = Xfer
                .init(&mut ctx)
                .expect_err("file-backed xfer must reject nonfinite format overrides");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "xfer {param} produced {err:?}"
            );
            assert!(
                err.to_string().contains(param),
                "xfer error should name rejected parameter {param}: {err}"
            );
        }

        let _ = data_file::unregister_data_file(file);
    }

    #[test]
    fn xfer_resolves_close_frequencies_and_large_complex_gain_changes() {
        let steep = xfer_table_data(vec![xfer_point(0.0, 1e30), xfer_point(1.0, 1.0)]);
        let frequency = 1.0_f64.next_down();
        assert_eq!(
            xfer_gain_at(&steep, frequency).re,
            1.0 + (1.0 - frequency) * 1e30
        );

        let lower = XferPoint {
            frequency: 0.0,
            gain: Complex64::new(-1e308, 3.0),
        };
        let upper = XferPoint {
            frequency: 1e-18,
            gain: Complex64::new(1e308, 1.0),
        };
        let mut points = vec![lower, upper.clone(), xfer_point(1.0, 2.0)];
        for duplicate in [false, true] {
            if duplicate {
                points.insert(2, xfer_point(1e-18, 4.0));
            }
            let table = xfer_table_data(points.clone());
            assert_eq!(xfer_gain_at(&table, 5e-19), Complex64::new(0.0, 2.0));
            assert_eq!(xfer_gain_at(&table, 1e-18), upper.gain);
        }
    }

    #[test]
    fn xfer_gain_uses_monotonic_table_brackets() {
        let table = xfer_table_data(vec![
            xfer_point(1.0, 10.0),
            xfer_point(2.0, 20.0),
            xfer_point(4.0, 40.0),
        ]);

        assert!(table.strictly_increasing_frequency);
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            XFER_UNSET_UPPER_INDEX
        );
        assert_eq!(
            xfer_gain_at(&table, 2.0),
            Complex64::new(20.0, 0.0),
            "exact table frequencies should return the matching row"
        );
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 1);
        assert_eq!(
            xfer_gain_at(&table, 3.0),
            Complex64::new(30.0, 0.0),
            "monotonic tables should interpolate between the binary-search bracket"
        );
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn xfer_gain_cursor_falls_back_for_large_frequency_jumps() {
        let table = xfer_table_data(
            (1..=24)
                .map(|frequency| xfer_point(frequency as Value, frequency as Value))
                .collect(),
        );

        assert_eq!(xfer_gain_at(&table, 2.5), Complex64::new(2.5, 0.0));
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 2);
        assert_eq!(xfer_gain_at(&table, 22.5), Complex64::new(22.5, 0.0));
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            22,
            "large non-local jumps should land on the binary-search bracket"
        );
    }

    #[test]
    fn xfer_gain_preserves_linear_scan_for_duplicate_or_unordered_tables() {
        let duplicate = xfer_table_data(vec![
            xfer_point(1.0, 10.0),
            xfer_point(2.0, 20.0),
            xfer_point(2.0, 70.0),
            xfer_point(3.0, 30.0),
        ]);
        let unordered = xfer_table_data(vec![
            xfer_point(1.0, 10.0),
            xfer_point(3.0, 30.0),
            xfer_point(2.0, 200.0),
        ]);

        assert!(!duplicate.strictly_increasing_frequency);
        assert_eq!(
            xfer_gain_at(&duplicate, 2.0),
            Complex64::new(20.0, 0.0),
            "duplicate row frequencies should keep the original first-crossing behavior"
        );
        assert!(!unordered.strictly_increasing_frequency);
        assert_eq!(
            xfer_gain_at(&unordered, 2.5),
            Complex64::new(200.0, 0.0),
            "unordered file-compatible tables should keep the original endpoint clamp"
        );
    }
}
