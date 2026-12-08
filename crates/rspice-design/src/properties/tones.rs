//! The added tones of a multi-tone sine, as their one field holds them.
//!
//! `500m 2Meg 0; 250m 3Meg 90`: the tones are separated by `;`, and each
//! tone's amplitude, frequency and phase in degrees by spaces or commas. The
//! phase may be left off. A value in braces is one value whatever it holds,
//! so `{a * 2}` and `{max(a, b)}` stay whole. An absent or empty field is a
//! sine with no added tones.
//!
//! Every reader of the field reads it through [`tone_rows`]: the netlister,
//! the source contract, the stimulus editor's table and Component
//! Properties'. Grouping the tones in the text, rather than counting words in
//! threes, is what keeps a tone with no phase from taking the next tone's
//! amplitude as its phase.

/// What separates one added tone from the next.
pub const TONE_SEPARATOR: char = ';';

/// `text` cut at every `at` that stands outside braces.
fn split_outside_braces(text: &str, at: impl Fn(char) -> bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 && at(character) => {
                parts.push(&text[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// The values of one tone: words separated by spaces or commas outside
/// braces.
#[must_use]
pub fn tone_words(text: &str) -> Vec<&str> {
    split_outside_braces(text, |c| c.is_whitespace() || c == ',')
        .into_iter()
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect()
}

/// The added tones, one row of values per tone, in the order the field
/// lists them. A tone with no values is not a tone.
#[must_use]
pub fn tone_rows(text: &str) -> Vec<Vec<&str>> {
    split_outside_braces(text, |c| c == TONE_SEPARATOR)
        .into_iter()
        .map(tone_words)
        .filter(|row| !row.is_empty())
        .collect()
}

/// The field's text for `rows`, each row's values joined by spaces and the
/// rows by `; `.
#[must_use]
pub fn format_tones<S: AsRef<str>>(rows: &[Vec<S>]) -> String {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|word| word.as_ref().trim())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(&format!("{TONE_SEPARATOR} "))
}

/// The definition one cell of a table of tones is checked by, the cell at
/// `slot` counting three to a tone: the amplitude in `amplitude_unit`, the
/// frequency in hertz, the phase in degrees.
#[must_use]
pub fn tone_cell_definition(slot: usize, amplitude_unit: &str) -> super::PropertyDefinition {
    let (name, unit) = match slot % 3 {
        0 => ("Amplitude", amplitude_unit),
        1 => ("Frequency", "Hz"),
        _ => ("Phase", "deg"),
    };
    super::PropertyDefinition::new(format!("tones.{slot}"))
        .with_display_name(format!("{name} of added tone {}", slot / 3 + 1))
        .with_type(super::PropertyType::Number)
        .with_unit(unit)
}

/// The added tones as a table: each tone's amplitude, frequency and phase,
/// a value the tone leaves off empty.
#[must_use]
pub fn tones_table(text: &str) -> Vec<[String; 3]> {
    tone_rows(text)
        .into_iter()
        .map(|row| {
            std::array::from_fn(|column| {
                row.get(column)
                    .map_or_else(String::new, |word| (*word).to_owned())
            })
        })
        .collect()
}

/// The field's text for a table of tones: each row's values, a trailing
/// empty phase left off and an empty value before a given one written as 0,
/// the rows separated as the field separates them. A row with no values is
/// no tone.
#[must_use]
pub fn tones_text(rows: &[[String; 3]]) -> String {
    let rows = rows
        .iter()
        .map(|row| {
            let mut words = row.iter().map(|word| word.trim()).collect::<Vec<_>>();
            while words.last().is_some_and(|word| word.is_empty()) {
                words.pop();
            }
            words
                .into_iter()
                .map(|word| if word.is_empty() { "0" } else { word })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    format_tones(&rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table reads each tone whole and writes it back as it was, a
    /// value cleared in the middle of a tone written as 0.
    #[test]
    fn a_table_of_tones_reads_and_writes_the_field() {
        let mut table = tones_table("500m 2Meg; {a, b} 3Meg 90");
        assert_eq!(
            table[0],
            ["500m".to_owned(), "2Meg".to_owned(), String::new()]
        );
        assert_eq!(table[1][0], "{a, b}");
        assert_eq!(tones_text(&table), "500m 2Meg; {a, b} 3Meg 90");
        table[1][0].clear();
        assert_eq!(tones_text(&table), "500m 2Meg; 0 3Meg 90");
        table.remove(0);
        assert_eq!(tones_text(&table), "0 3Meg 90");
        assert_eq!(tones_text(&[]), "");
    }

    #[test]
    fn a_tone_with_no_phase_keeps_the_next_tone_whole() {
        assert_eq!(
            tone_rows("500m 2Meg; 250m 3Meg 90"),
            vec![vec!["500m", "2Meg"], vec!["250m", "3Meg", "90"]]
        );
    }

    #[test]
    fn a_braced_value_is_one_value_whatever_it_holds() {
        assert_eq!(
            tone_rows("{a * 2} {max(a, b)} 0; 1,2Meg,{p; q}"),
            vec![
                vec!["{a * 2}", "{max(a, b)}", "0"],
                vec!["1", "2Meg", "{p; q}"]
            ]
        );
    }

    #[test]
    fn an_empty_field_is_no_tones_and_rows_round_trip() {
        assert!(tone_rows("").is_empty());
        assert!(tone_rows(" ; ").is_empty());
        let rows = vec![vec!["500m", "2Meg", "0"], vec!["{a * 2}", "3Meg"]];
        assert_eq!(tone_rows(&format_tones(&rows)), rows);
        assert_eq!(format_tones(&rows), "500m 2Meg 0; {a * 2} 3Meg");
    }
}
