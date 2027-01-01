//! Expressions the reader keeps under a name, which another expression may
//! read by that name.

use super::ast::CalculatorExpr;
use super::parser::{ParseError, Parser};
use super::typed_parser::try_parse;
use crate::result_presentation::KeptExpression;
use crate::spice_value::parse_typed_literal;

/// A name as the reader typed it for a kept expression, trimmed and checked:
/// one an expression can read, which none of `others` has.
pub fn kept_name<'a>(
    raw: &str,
    mut others: impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Type a name for the expression.".to_owned());
    }
    let reads = matches!(
        try_parse(name),
        Ok(CalculatorExpr::WaveformRef { signal, dataset: None }) if signal == name
    );
    if !reads || name.contains('(') {
        let spelled = name.starts_with(char::is_alphabetic)
            && name.chars().all(|c| c.is_alphanumeric() || c == '_');
        return Err(if spelled {
            format!("{name} already has a meaning in expressions.")
        } else {
            "Use only letters, digits and underscores, and start with a letter.".to_owned()
        });
    }
    if others.any(|other| other.eq_ignore_ascii_case(name)) {
        return Err(format!("Another kept expression is named {name}."));
    }
    Ok(name.to_owned())
}

/// `text` with each kept name it reads written out as the expression kept
/// under it. A name `is_signal` knows is the signal's.
pub fn expand(
    text: &str,
    kept: &[KeptExpression],
    is_signal: impl Fn(&str) -> bool,
) -> Result<String, ParseError> {
    rewritten(text, is_signal, |name| {
        let held = kept
            .iter()
            .find(|held| held.name.eq_ignore_ascii_case(name))?;
        Some(format!("({})", held.text))
    })
}

/// `text` with the kept name `from` spelled `to` wherever it reads it. A name
/// `is_signal` knows is the signal's, and a text that does not parse stays as
/// typed.
#[must_use]
pub fn renamed(text: &str, from: &str, to: &str, is_signal: impl Fn(&str) -> bool) -> String {
    rewritten(text, is_signal, |name| {
        name.eq_ignore_ascii_case(from).then(|| to.to_owned())
    })
    .unwrap_or_else(|_| text.to_owned())
}

/// `text` with each name that stands alone, and is no signal's, as `write`
/// writes it, where it does.
fn rewritten(
    text: &str,
    is_signal: impl Fn(&str) -> bool,
    write: impl Fn(&str) -> Option<String>,
) -> Result<String, ParseError> {
    let names = Parser::new(text, parse_typed_literal).try_parse_bare_names()?;
    let mut written = String::with_capacity(text.len());
    let mut from = 0;
    for bare in names {
        // A name in quotation marks is a signal's, spelled as it is stored.
        if text.get(bare.span.clone()) != Some(bare.name.as_str()) || is_signal(&bare.name) {
            continue;
        }
        let Some(name) = write(&bare.name) else {
            continue;
        };
        written.push_str(&text[from..bare.span.start]);
        written.push_str(&name);
        from = bare.span.end;
    }
    written.push_str(&text[from..]);
    Ok(written)
}

/// The kept expressions a project file carried, without those no expression
/// could read: a blank text, or a name that is not one or is taken.
#[must_use]
pub fn sanitize(carried: Vec<KeptExpression>) -> Vec<KeptExpression> {
    let mut held: Vec<KeptExpression> = Vec::with_capacity(carried.len());
    for expression in carried {
        let taken = held.iter().map(|held| held.name.as_str());
        if let Ok(name) = kept_name(&expression.name, taken)
            && !expression.text.trim().is_empty()
        {
            held.push(KeptExpression {
                name,
                text: expression.text,
            });
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(name: &str, text: &str) -> KeptExpression {
        KeptExpression {
            name: name.to_owned(),
            text: text.to_owned(),
        }
    }

    /// A kept name stands for its expression wherever it stands alone: not
    /// inside a probe, not in quotation marks, not as a function, and not
    /// where the analysis holds a signal of that name.
    #[test]
    fn a_kept_name_is_read_as_the_expression_it_was_given_to() {
        let held = [kept("gain", "V(out)/V(in)"), kept("E1", "max(V(out))")];
        let read = |text: &str| expand(text, &held, |name| name == "E1x").unwrap();
        assert_eq!(read("db(gain) - E1"), "db((V(out)/V(in))) - (max(V(out)))");
        assert_eq!(read("GAIN*2"), "(V(out)/V(in))*2");
        assert_eq!(read("V(gain)+\"gain\""), "V(gain)+\"gain\"");
        assert_eq!(read("gain@baseline"), "gain@baseline");
        assert_eq!(read("E1x+E10"), "E1x+E10");
        assert_eq!(expand("gain", &held, |_| true).unwrap(), "gain");
        assert!(expand("gain +", &held, |_| false).is_err());
    }

    /// A new name is written where the old one was read, and nowhere else.
    #[test]
    fn a_new_name_is_written_where_the_old_one_was_read() {
        let read = |text: &str| renamed(text, "gain", "loop_gain", |name| name == "GAIN");
        assert_eq!(read("db(gain) - Gain*2"), "db(loop_gain) - loop_gain*2");
        for kept in [
            "V(gain)+\"gain\"",
            "gain@baseline",
            "GAIN",
            "gains",
            "gain +",
        ] {
            assert_eq!(read(kept), kept);
        }
    }

    #[test]
    fn a_kept_name_is_one_an_expression_can_read_and_no_other_has() {
        let others = ["gain", "E1"];
        let name = |raw: &str| kept_name(raw, others.into_iter());
        assert_eq!(name(" loop_gain ").as_deref(), Ok("loop_gain"));
        for refused in [
            "",
            "  ",
            "2nd",
            "loop gain",
            "a-b",
            "V(out)",
            "time",
            "Gain",
        ] {
            assert!(name(refused).is_err(), "{refused:?} was taken");
        }
        for misspelled in ["2nd", "loop gain", "V(out)"] {
            assert_eq!(
                name(misspelled).unwrap_err(),
                "Use only letters, digits and underscores, and start with a letter."
            );
        }
        assert_eq!(
            name("time").unwrap_err(),
            "time already has a meaning in expressions."
        );
        let carried = vec![
            kept("a", "V(a)"),
            kept("A", "V(b)"),
            kept("b c", "V(c)"),
            kept("d", " "),
        ];
        assert_eq!(sanitize(carried), [kept("a", "V(a)")]);
    }
}
