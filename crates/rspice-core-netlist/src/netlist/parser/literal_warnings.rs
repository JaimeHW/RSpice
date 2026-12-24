//! Portability warnings for values the numeric reader actually accepted.
//! Never inspect node names, model names, paths or raw source text.

use super::*;

pub(super) fn warning(raw: &str, value: Option<Value>, line: usize) -> Option<ParseDiagnostic> {
    let raw = raw.trim();
    if raw.len() < 2 {
        return None;
    }
    let unsigned = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let digit = |b: &u8| b.is_ascii_digit();
    if !unsigned.as_bytes().first().is_some_and(digit) {
        return None;
    }
    // Most values are plain numbers or have a single scale letter. Keep
    // their path allocation free. Only split decimal digits around K or R.
    let alternatives = match raw.as_bytes().last()? {
        b'z' | b'Z' if raw.len() > 3 => {
            let (number, suffix) = raw.split_at_checked(raw.len() - 3)?;
            if !suffix.eq_ignore_ascii_case("mhz") || !plain_decimal(number) {
                return None;
            }
            format!("{number}e6 for megahertz or {number}e-3 for millihertz")
        }
        b'x' | b'X' => {
            let number = &raw[..raw.len() - 1];
            if !plain_decimal(number) {
                return None;
            }
            format!("{number}e6 for mega or {number} for an unscaled value")
        }
        b'0'..=b'9' if unsigned.len() >= 3 => {
            let split = unsigned.bytes().position(|byte| !byte.is_ascii_digit())?;
            let suffix = match unsigned.as_bytes()[split] {
                b'k' | b'K' => "k",
                b'r' | b'R' => "",
                _ => return None,
            };
            let fraction = &unsigned[split + 1..];
            if !fraction.bytes().all(|b| b.is_ascii_digit()) || fraction.bytes().all(|b| b == b'0')
            {
                return None;
            }
            let integer = &raw[..raw.len() - fraction.len() - 1];
            format!("{integer}.{fraction}{suffix} if the letter marks a decimal point")
        }
        _ => return None,
    };
    // For a braced literal with no immediate result require one complete
    // scalar. A deferred expression may mean something else entirely.
    let value = value.or_else(|| parse_spice_value_complete(raw).ok())?;
    if !value.is_finite() || value == 0.0 {
        return None;
    }
    Some(ParseDiagnostic::warning(
        line,
        "ambiguous-spice-number",
        format!(
            "'{raw}' is read as {value}. Write {value} explicitly to keep this value. Use {alternatives}."
        ),
    ))
}

fn plain_decimal(text: &str) -> bool {
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let mut dot = false;
    !text.is_empty()
        && text.bytes().all(|byte| {
            byte.is_ascii_digit() || (byte == b'.' && !std::mem::replace(&mut dot, true))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warnings(netlist: &Netlist) -> Vec<&ParseDiagnostic> {
        netlist
            .diagnostics
            .iter()
            .filter(|d| d.code == "ambiguous-spice-number")
            .collect()
    }

    #[test]
    fn accepted_literals_keep_their_values_and_offer_explicit_rewrites() {
        let deck = "title\nR1 a 0 4k7\nR2 b 0 3R3\nR3 c 0 1x\n.param freq=1MHz\nV1 d 0 SIN(0 1 1MHz)\n.end\n";
        let netlist = Netlist::parse(deck).unwrap();
        let values = netlist
            .elements
            .iter()
            .filter_map(|e| match e.kind {
                ElementKind::Resistor { value, .. } => Some(value),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(values, [4000.0, 3.0, 1e6]);
        assert_eq!(netlist.params.get("freq"), Some(1e6));
        let messages = warnings(&netlist);
        assert_eq!(messages.len(), 5, "{messages:#?}");
        for (line, value, rewrite) in [
            (2, "4000", "4.7k"),
            (3, "3", "3.3"),
            (4, "1000000", "1e6"),
            (5, "1000000", "1e-3"),
            (6, "1000000", "1e-3"),
        ] {
            let note = messages.iter().find(|d| d.line == line).unwrap();
            assert!(
                note.message.contains(&format!("read as {value}."))
                    && note.message.contains(rewrite),
                "{note:?}"
            );
        }
    }

    #[test]
    fn numeric_notes_use_the_active_reading_and_ignore_non_values() {
        let deck = "1MHz\n* 1x\n.options rspice_dialect=ngspice\n.param hz={1MHz}\nR1 1x 4k7 1k\nR2 b 0 R=3R3\nR3 c 0 1x\nD1 d 0 1N4148\n.model 1N4148 D\n.if (0)\nR4 b 0 4k7\n.endif\n.end\n";
        let netlist = Netlist::parse(deck).unwrap();
        let messages = warnings(&netlist);
        assert_eq!(
            messages.iter().map(|d| d.line).collect::<Vec<_>>(),
            [4, 6, 7],
            "{messages:#?}"
        );
        assert!(messages[2].message.contains("read as 1."), "{messages:?}");
    }
}
