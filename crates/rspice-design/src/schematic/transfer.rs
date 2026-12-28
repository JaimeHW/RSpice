//! The E and G sources' transfer modes: a gain, a Laplace transfer
//! function of s, or a measured frequency table.

use super::component::Component;
use crate::properties::card_value::card_word;

/// The setting that chooses the mode.
pub const MODE: &str = "mode";
pub const GAIN: &str = "Gain";
pub const LAPLACE: &str = "Laplace";
pub const FREQUENCY_TABLE: &str = "Frequency table";
/// The transfer function a Laplace source applies, and its default.
pub const LAPLACE_FIELD: &str = "laplace";
pub const DEFAULT_LAPLACE: &str = "1/(1+s*1m)";
/// The table a frequency-table source applies, its default, how its entries
/// state the response, and the delay its phase includes.
pub const TABLE_FIELD: &str = "freq_table";
pub const DEFAULT_TABLE: &str = "(0, 0, 0) (1k, -3, -45) (10k, -20, -84)";
pub const TABLE_UNITS_FIELD: &str = "freq_units";
pub const TABLE_UNITS: [&str; 5] = [
    "dB and degrees",
    "dB and radians",
    "Magnitude and degrees",
    "Magnitude and radians",
    "Real and imaginary",
];
pub const TABLE_DELAY_FIELD: &str = "freq_delay";

/// The mode a source's parameters choose, as the sheet names it.
pub fn mode(params: &str) -> &'static str {
    let params = crate::parameters::parse_params_string(params);
    let chosen = params
        .get(MODE)
        .map(|value| value.trim().trim_matches(['"', '\'']))
        .unwrap_or(GAIN);
    [LAPLACE, FREQUENCY_TABLE]
        .into_iter()
        .find(|mode| mode.eq_ignore_ascii_case(chosen))
        .unwrap_or(GAIN)
}

/// What a source in a Laplace or frequency-table mode shows as its value:
/// its transfer function, or its table's size. None in the Gain mode, whose
/// value is its gain.
pub fn value_label(component: &Component) -> Option<String> {
    let params = crate::parameters::parse_params_string(&component.params);
    let field = |name: &str, default: &str| {
        params
            .get(name)
            .map(|value| value.trim().trim_matches(['"', '\'']).to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    match mode(&component.params) {
        LAPLACE => Some(format!("H(s) = {}", field(LAPLACE_FIELD, DEFAULT_LAPLACE))),
        FREQUENCY_TABLE => {
            let entries = table_rows(&field(TABLE_FIELD, DEFAULT_TABLE)).len();
            Some(match entries {
                1 => "Frequency table, 1 entry".to_owned(),
                count => format!("Frequency table, {count} entries"),
            })
        }
        _ => None,
    }
}

/// A frequency table's entries, one row each: its frequency and the two
/// parts of its response, as written. A part the last entry leaves off is
/// empty.
#[must_use]
pub fn table_rows(text: &str) -> Vec<[String; 3]> {
    crate::properties::pwl_table::tokens(text)
        .chunks(3)
        .map(|entry| std::array::from_fn(|column| entry.get(column).cloned().unwrap_or_default()))
        .collect()
}

/// The field's text for `rows`: each entry in parentheses, in order of
/// frequency when every frequency is a number. An empty part is written as
/// 0, and a row with no values is no entry.
#[must_use]
pub fn table_text(rows: &[[String; 3]]) -> String {
    let mut rows = rows
        .iter()
        .filter(|row| row.iter().any(|value| !value.trim().is_empty()))
        .map(|row| row.clone().map(|value| value.trim().to_owned()))
        .collect::<Vec<_>>();
    sort_by_frequency(&mut rows);
    rows.iter()
        .map(|row| {
            let [frequency, first, second] = row.each_ref().map(|value| {
                if value.is_empty() {
                    "0"
                } else {
                    value.as_str()
                }
            });
            format!("({frequency}, {first}, {second})")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Put `rows` in order of frequency, when every frequency is a number: a
/// frequency written as a variable is the run's to resolve, and the rows
/// keep the order they were written in.
pub fn sort_by_frequency(rows: &mut [[String; 3]]) {
    use crate::properties::pwl_table::{Reading, reading};
    let frequencies = rows
        .iter()
        .map(|row| match reading(&row[0]) {
            Reading::Number(value) => Some(value),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    if let Some(frequencies) = frequencies {
        let mut order = (0..rows.len()).collect::<Vec<_>>();
        order.sort_by(|&a, &b| frequencies[a].total_cmp(&frequencies[b]));
        let sorted = order
            .iter()
            .map(|&index| rows[index].clone())
            .collect::<Vec<_>>();
        rows.clone_from_slice(&sorted);
    }
}

/// Each column's name and unit, for a table stating its response in
/// `units` (one of [`TABLE_UNITS`]) on a source whose gain is in
/// `gain_unit`: none for an E source, siemens for a G source.
#[must_use]
pub fn table_columns(units: &str, gain_unit: &'static str) -> [(&'static str, &'static str); 3] {
    let frequency = ("Frequency", "Hz");
    match units {
        "dB and radians" => [frequency, ("Magnitude", "dB"), ("Phase", "rad")],
        "Magnitude and degrees" => [frequency, ("Magnitude", gain_unit), ("Phase", "deg")],
        "Magnitude and radians" => [frequency, ("Magnitude", gain_unit), ("Phase", "rad")],
        "Real and imaginary" => [
            frequency,
            ("Real part", gain_unit),
            ("Imaginary part", gain_unit),
        ],
        _ => [frequency, ("Magnitude", "dB"), ("Phase", "deg")],
    }
}

/// The entry Add appends: a decade above the last entry's frequency (1 kHz
/// after a table ending at 0 Hz or at a variable), with the last entry's
/// response, so it changes nothing until it is given its own. The first
/// entry of an empty table is a gain of one at 0 Hz in `units`.
#[must_use]
pub fn new_table_row(rows: &[[String; 3]], units: &str) -> [String; 3] {
    use crate::properties::pwl_table::{Reading, engineering, reading};
    let Some(last) = rows.last() else {
        let unity = if units.starts_with("dB") { "0" } else { "1" };
        return ["0".to_owned(), unity.to_owned(), "0".to_owned()];
    };
    let frequency = match reading(&last[0]) {
        Reading::Number(value) if value > 0.0 => engineering(value * 10.0),
        _ => "1k".to_owned(),
    };
    [frequency, last[1].clone(), last[2].clone()]
}

/// What makes a table one the engine refuses, and the entry it is about,
/// counted from 0: a negative frequency, or two entries at one frequency.
#[must_use]
pub fn table_problem(rows: &[[String; 3]]) -> Option<(usize, String)> {
    use crate::properties::pwl_table::{Reading, reading};
    let mut seen: Vec<(f64, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Reading::Number(frequency) = reading(&row[0]) else {
            continue;
        };
        if frequency < 0.0 {
            return Some((
                index,
                format!(
                    "Entry {}'s frequency, {}, is below 0 Hz. Make it 0 or more.",
                    index + 1,
                    row[0].trim()
                ),
            ));
        }
        if let Some((_, first)) = seen.iter().find(|(at, _)| *at == frequency) {
            return Some((
                index,
                format!(
                    "Entries {} and {} are both at {}. Give each entry its own frequency.",
                    first + 1,
                    index + 1,
                    row[0].trim()
                ),
            ));
        }
        seen.push((frequency, index));
    }
    None
}

/// The rows of a table pasted as text: one entry a line, its frequency and
/// its response's two parts separated by spaces, commas or tabs, under an
/// optional line of column names. A single line may hold every entry in
/// turn. Text that is not three values an entry is refused, naming the first
/// line that is not.
pub fn pasted_table_rows(text: &str) -> Result<Vec<[String; 3]>, String> {
    use crate::properties::pwl_table::{Reading, reading, tokens};
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, tokens(line)))
        .filter(|(_, line)| !line.is_empty())
        .collect::<Vec<_>>();
    let header = lines.first().is_some_and(|(_, first)| {
        first
            .iter()
            .all(|token| !matches!(reading(token), Reading::Number(_)) && !token.starts_with('{'))
    });
    if header {
        lines.remove(0);
    }
    if lines.is_empty() {
        return Err("there are no entries in it".to_owned());
    }
    for (number, line) in &lines {
        if let Some(token) = line
            .iter()
            .find(|token| reading(token) == Reading::Unreadable)
        {
            return Err(format!(
                "'{token}' on line {number} is not a number or a variable"
            ));
        }
    }
    let row = |values: &[String]| -> [String; 3] { std::array::from_fn(|c| values[c].clone()) };
    let values = |count: usize| match count {
        1 => "1 value".to_owned(),
        count => format!("{count} values"),
    };
    if lines.len() > 1 {
        if let Some((number, line)) = lines.iter().find(|(_, line)| line.len() != 3) {
            return Err(format!(
                "line {number} holds {}, but each row needs 3: a frequency and the two parts of its response",
                values(line.len())
            ));
        }
        return Ok(lines.iter().map(|(_, line)| row(line)).collect());
    }
    let (_, line) = lines.remove(0);
    if !line.len().is_multiple_of(3) {
        return Err(format!(
            "the clipboard holds {}, but each row needs 3: a frequency and the two parts of its response",
            values(line.len())
        ));
    }
    Ok(line.chunks(3).map(row).collect())
}

/// What the deck writes after a source's two output nodes in the Laplace or
/// frequency-table mode: the keyword, the control `input` it reads, and its
/// transfer function, or its table with the units its entries are stated in
/// and the delay its phase includes. None in the Gain mode, whose card is
/// its gain.
#[must_use]
pub fn card_tail(params: &str, input: &str) -> Option<String> {
    let parsed = crate::parameters::parse_params_string(params);
    let field = |name: &str| {
        parsed
            .get(name)
            .map(|value| value.trim().trim_matches(['"', '\'']).trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    match mode(params) {
        LAPLACE => {
            let function = field(LAPLACE_FIELD).unwrap_or_else(|| DEFAULT_LAPLACE.to_owned());
            let function = function
                .strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'))
                .unwrap_or(&function);
            Some(format!("LAPLACE {{{input}}} = {{{function}}}"))
        }
        FREQUENCY_TABLE => {
            let units = field(TABLE_UNITS_FIELD).unwrap_or_else(|| TABLE_UNITS[0].to_owned());
            let keywords = match TABLE_UNITS
                .iter()
                .position(|setting| setting.eq_ignore_ascii_case(&units))
            {
                Some(1) => "DB RAD",
                Some(2) => "MAG DEG",
                Some(3) => "MAG RAD",
                Some(4) => "R_I",
                _ => "DB DEG",
            };
            let table = field(TABLE_FIELD).unwrap_or_else(|| DEFAULT_TABLE.to_owned());
            let rows = table_rows(&table)
                .into_iter()
                .map(|row| row.map(|value| card_word(&value).into_owned()))
                .collect::<Vec<_>>();
            let entries = table_text(&rows);
            let delay = field(TABLE_DELAY_FIELD)
                .map(|delay| format!(" DELAY={}", card_word(&delay)))
                .unwrap_or_default();
            Some(format!("FREQ {{{input}}} {keywords} = {entries}{delay}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(entries: &[[&str; 3]]) -> Vec<[String; 3]> {
        entries
            .iter()
            .map(|entry| entry.map(str::to_owned))
            .collect()
    }

    #[test]
    fn a_laplace_or_table_source_writes_its_keyword_its_input_and_its_response() {
        let input = "V(c,0)";
        assert_eq!(card_tail("", input), None);
        assert_eq!(card_tail("mode=Gain gain=2", input), None);
        assert_eq!(
            card_tail("mode=Laplace", input).as_deref(),
            Some("LAPLACE {V(c,0)} = {1/(1+s*1m)}")
        );
        assert_eq!(
            card_tail("mode=Laplace laplace=\"{w/(s+w)}\"", input).as_deref(),
            Some("LAPLACE {V(c,0)} = {w/(s+w)}")
        );
        assert_eq!(
            card_tail("mode=\"Frequency table\"", input).as_deref(),
            Some("FREQ {V(c,0)} DB DEG = (0, 0, 0) (1k, -3, -45) (10k, -20, -84)")
        );
        assert_eq!(
            card_tail(
                "mode=\"Frequency table\" freq_units=\"Real and imaginary\" \
                 freq_table=\"(1k, 0.5, -0.5) (0, 1, 0)\" freq_delay=1u",
                input
            )
            .as_deref(),
            Some("FREQ {V(c,0)} R_I = (0, 1, 0) (1k, 0.5, -0.5) DELAY=1u")
        );
        for (setting, keywords) in TABLE_UNITS
            .iter()
            .zip(["DB DEG", "DB RAD", "MAG DEG", "MAG RAD", "R_I"])
        {
            let tail = card_tail(
                &format!("mode=\"Frequency table\" freq_units=\"{setting}\""),
                input,
            )
            .expect("a table card");
            assert!(
                tail.starts_with(&format!("FREQ {{V(c,0)}} {keywords} = ")),
                "{tail}"
            );
        }
    }

    #[test]
    fn a_table_reads_its_entries_and_writes_them_in_order_of_frequency() {
        let read = table_rows(DEFAULT_TABLE);
        assert_eq!(
            read,
            rows(&[["0", "0", "0"], ["1k", "-3", "-45"], ["10k", "-20", "-84"]])
        );
        assert_eq!(table_text(&read), DEFAULT_TABLE);
        // Entries come out in order of frequency, a blank part as 0 and an
        // empty row as no entry.
        assert_eq!(
            table_text(&rows(&[
                ["10k", "-20", "-84"],
                ["", "", ""],
                ["0", "0", ""],
                ["1k", "-3", "-45"],
            ])),
            "(0, 0, 0) (1k, -3, -45) (10k, -20, -84)"
        );
        // A frequency written as a variable leaves the order as written.
        assert_eq!(
            table_text(&rows(&[["{fc}", "-3", "-45"], ["0", "0", "0"]])),
            "({fc}, -3, -45) (0, 0, 0)"
        );
        assert_eq!(table_rows("(1k, -3)"), rows(&[["1k", "-3", ""]]));
    }

    #[test]
    fn a_table_names_the_entries_the_engine_refuses() {
        assert_eq!(table_problem(&table_rows(DEFAULT_TABLE)), None);
        let (entry, message) = table_problem(&rows(&[
            ["0", "0", "0"],
            ["1k", "0", "0"],
            ["1000", "-3", "0"],
        ]))
        .expect("two entries at 1 kHz");
        assert_eq!(entry, 2);
        assert!(
            message.starts_with("Entries 2 and 3 are both at 1000."),
            "{message}"
        );
        let (entry, _) = table_problem(&rows(&[["-1", "0", "0"]])).expect("a negative frequency");
        assert_eq!(entry, 0);
    }

    #[test]
    fn add_continues_the_table_a_decade_up() {
        let table = table_rows(DEFAULT_TABLE);
        assert_eq!(
            new_table_row(&table, TABLE_UNITS[0]),
            ["100k", "-20", "-84"]
        );
        assert_eq!(
            new_table_row(&rows(&[["0", "6", "0"]]), TABLE_UNITS[0]),
            ["1k", "6", "0"]
        );
        assert_eq!(new_table_row(&[], "dB and degrees"), ["0", "0", "0"]);
        assert_eq!(new_table_row(&[], "Real and imaginary"), ["0", "1", "0"]);
    }

    #[test]
    fn a_pasted_table_takes_three_columns_under_a_heading() {
        assert_eq!(
            pasted_table_rows("Frequency\tGain\tPhase\n0\t0\t0\n1k\t-3\t-45\n"),
            Ok(rows(&[["0", "0", "0"], ["1k", "-3", "-45"]]))
        );
        assert_eq!(
            pasted_table_rows("(0, 0, 0) (1k, -3, -45)"),
            Ok(rows(&[["0", "0", "0"], ["1k", "-3", "-45"]]))
        );
        assert_eq!(
            pasted_table_rows("0 0 0\n1k -3\n"),
            Err(
                "line 2 holds 2 values, but each row needs 3: a frequency and the two parts of \
                 its response"
                    .to_owned()
            )
        );
        assert_eq!(
            pasted_table_rows("0 0 0\n1k\n"),
            Err(
                "line 2 holds 1 value, but each row needs 3: a frequency and the two parts of its \
                 response"
                    .to_owned()
            )
        );
        assert_eq!(
            pasted_table_rows("0 1k"),
            Err(
                "the clipboard holds 2 values, but each row needs 3: a frequency and the two \
                 parts of its response"
                    .to_owned()
            )
        );
        assert_eq!(
            pasted_table_rows("1k"),
            Err(
                "the clipboard holds 1 value, but each row needs 3: a frequency and the two \
                 parts of its response"
                    .to_owned()
            )
        );
        assert!(pasted_table_rows("\n\n").is_err());
    }

    #[test]
    fn each_unit_setting_heads_its_columns() {
        for units in TABLE_UNITS {
            let columns = table_columns(units, "S");
            assert_eq!(columns[0], ("Frequency", "Hz"), "{units}");
        }
        assert_eq!(table_columns("dB and radians", "")[2], ("Phase", "rad"));
        assert_eq!(
            table_columns("Magnitude and degrees", "S")[1],
            ("Magnitude", "S")
        );
        assert_eq!(
            table_columns("Real and imaginary", "")[2],
            ("Imaginary part", "")
        );
    }
}
