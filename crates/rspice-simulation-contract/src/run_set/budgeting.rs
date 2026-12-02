//! Byte counts in the binary units the surfaces state them in.

/// A storage size in the largest binary unit that keeps its number at least
/// 1, to four significant digits with no zero decimals, as every readout
/// states a size: "17 B", "1.5 KiB", "31.25 MiB", "1.639 GiB", "412 GiB".
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut unit = 0;
    let mut value = bytes as f64 / 1024.0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let mut text = four_digits(value);
    // Rounding can carry a number to 1024, which the next unit states as 1.
    if text == "1024" && unit + 1 < UNITS.len() {
        text = "1".to_owned();
        unit += 1;
    }
    format!("{text} {}", UNITS[unit])
}

/// `value`, from 1 up, to four significant digits with no zero decimals.
fn four_digits(value: f64) -> String {
    let decimals = match value {
        v if v < 10.0 => 3,
        v if v < 100.0 => 2,
        v if v < 1000.0 => 1,
        _ => 0,
    };
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// Parse a storage budget written in engineering units.
///
/// The field round-trips [`format_bytes`], so its own output must parse back to
/// the same number; decimal suffixes are accepted because vendor quotas are
/// written that way.
pub fn parse_bytes(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    let (magnitude, scale) = [
        ("TiB", 1024u64.pow(4)),
        ("GiB", 1024u64.pow(3)),
        ("MiB", 1024u64.pow(2)),
        ("KiB", 1024),
        ("TB", 1_000_000_000_000),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("kB", 1_000),
        ("B", 1),
    ]
    .into_iter()
    .find_map(|(suffix, scale)| {
        trimmed
            .strip_suffix(suffix)
            .or_else(|| {
                trimmed
                    .len()
                    .checked_sub(suffix.len())
                    .filter(|split| trimmed.is_char_boundary(*split))
                    .filter(|split| trimmed[*split..].eq_ignore_ascii_case(suffix))
                    .map(|split| &trimmed[..split])
            })
            .map(|magnitude| (magnitude, scale))
    })
    .unwrap_or((trimmed, 1));
    let magnitude: f64 = magnitude
        .trim()
        .replace([',', '_'], "")
        .parse()
        .map_err(|_| format!("{text:?} is not a storage size"))?;
    if !magnitude.is_finite() || magnitude < 0.0 {
        return Err(format!("{text:?} is not a storage size"));
    }
    Ok((magnitude * scale as f64).round() as u64)
}
