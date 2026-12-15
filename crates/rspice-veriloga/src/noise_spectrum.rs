//! Constant noise spectra shared by file, literal and parameter-array inputs.
//! Frequencies are in Hz and the second column is a power density.
use std::collections::HashMap;
use std::sync::Arc;

/// Expanded call offset, then the file name the argument closes to.
/// Identically named files included from different directories stay distinct.
pub(crate) type Resources = HashMap<u32, HashMap<smol_str::SmolStr, Arc<str>>>;
pub(crate) const MARKER: &str = "__rspice_noise_data";

pub(crate) fn validate(flat: &[f64], log: bool) -> Result<Vec<(f64, f64)>, String> {
    if flat.is_empty() || flat.len() % 2 != 0 {
        return Err("noise_table needs a non-empty, even-length {f, p, ...} list".into());
    }
    let mut points = Vec::with_capacity(flat.len() / 2);
    for pair in flat.chunks_exact(2) {
        check(pair[0], log)?;
        check(pair[1], log)?;
        points.push((pair[0], pair[1]));
    }
    sort(&mut points, log).map_err(|(_, message)| message)?;
    Ok(points)
}

fn check(value: f64, log: bool) -> Result<(), &'static str> {
    if !value.is_finite() {
        Err("noise_table frequencies and powers must be finite")
    } else if log && value <= 0.0 {
        Err("noise_table_log requires strictly positive frequencies and powers")
    } else if value < 0.0 {
        Err("noise_table requires non-negative frequencies and powers")
    } else {
        Ok(())
    }
}

fn sort(points: &mut [(f64, f64)], log: bool) -> Result<(), (f64, String)> {
    points.sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
    if let Some(pair) = points.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        let name = if log {
            "noise_table_log"
        } else {
            "noise_table"
        };
        let frequency = pair[0].0;
        return Err((
            frequency,
            format!("{name} frequency points must be unique; duplicate frequency {frequency}"),
        ));
    }
    Ok(())
}

pub(crate) fn read(name: &str, text: &str, log: bool) -> Result<Vec<(f64, f64)>, String> {
    let mut points = Vec::new();
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let row = index + 1;
        let line = line
            .split("//")
            .next()
            .unwrap()
            .split('#')
            .next()
            .unwrap()
            .trim();
        if line.is_empty() || line.starts_with('*') {
            continue;
        }
        let error = |column, reason: &str| {
            format!("noise_table file '{name}', row {row}, column {column}: {reason}")
        };
        let mut fields = [0.0; 2];
        let mut count = 0;
        for group in line.split(',') {
            if group.trim().is_empty() {
                return Err(error(count + 1, "missing value"));
            }
            for token in group.split_whitespace() {
                let column = count + 1;
                let Some(slot) = fields.get_mut(count) else {
                    return Err(error(column, "expected only frequency and power density"));
                };
                let value = token
                    .parse::<f64>()
                    .map_err(|_| error(column, &format!("invalid number '{token}'")))?;
                check(value, log).map_err(|reason| error(column, reason))?;
                *slot = value;
                count += 1;
            }
        }
        if count < 2 {
            return Err(error(2, "missing power density"));
        }
        if points.len() == crate::semantic::MAX_PARAMETER_ARRAY_ELEMENTS as usize / 2 {
            return Err(error(1, "spectrum exceeds the parameter array size limit"));
        }
        points.push((fields[0], fields[1]));
        rows.push((fields[0], row));
    }
    if points.is_empty() {
        return Err(format!("noise_table file '{name}' contains no data"));
    }
    sort(&mut points, log).map_err(|(frequency, reason)| {
        let mut duplicates = rows
            .iter()
            .filter(|(f, _)| *f == frequency)
            .map(|(_, row)| row);
        let first = duplicates.next().unwrap();
        let second = duplicates.next().unwrap();
        format!(
            "noise_table file '{name}', row {second}, column 1: {reason} (first at row {first})"
        )
    })?;
    Ok(points)
}
