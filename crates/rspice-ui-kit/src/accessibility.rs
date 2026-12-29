//! Shared text helpers for UI copy and assistive-technology contracts.

/// Format a count with correct singular/plural grammar.
pub fn counted(count: usize, singular: &str, plural: &str) -> String {
    format!(
        "{} {}",
        grouped(count),
        if count == 1 { singular } else { plural }
    )
}

/// `count` with its thousands grouped, as a count is read: 1,082,401.
pub fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// `text` without the number the system gives a failure, "(os error 2)": the
/// words before it say what went wrong. The Console's line keeps it.
pub fn without_system_codes(text: &str) -> std::borrow::Cow<'_, str> {
    const CODE: &str = " (os error ";
    let mut said = std::borrow::Cow::Borrowed(text);
    while let Some(start) = said.find(CODE) {
        let number = start + CODE.len();
        let Some(length) = said[number..].find(')') else {
            break;
        };
        let words = said.to_mut();
        words.replace_range(start..=number + length, "");
        // The system ends its words with a stop, and so may the sentence.
        if words[..start].ends_with('.') && words[start..].starts_with('.') {
            words.remove(start);
        }
    }
    said
}

/// A count of findings as every place that states one says it: errors
/// first, then warnings, both always named. An error stops the design
/// working; a warning is a finding at the warning level, and info is
/// none of these, counted apart where it is counted at all.
pub fn finding_counts(errors: usize, warnings: usize) -> String {
    format!(
        "{} \u{b7} {}",
        counted(errors, "error", "errors"),
        counted(warnings, "warning", "warnings")
    )
}

/// [`finding_counts`], then the findings at the info level when there are
/// any, in the word the Problems page gives that level: info is not a
/// warning, so it is counted apart ("0 errors · 5 warnings · 1 info").
pub fn finding_counts_and_info(errors: usize, warnings: usize, info: usize) -> String {
    let counts = finding_counts(errors, warnings);
    if info == 0 {
        counts
    } else {
        format!("{counts} \u{b7} {}", counted(info, "info", "info"))
    }
}

/// The bare pluralizing suffix for a count, for copy that inflects a regular
/// noun inside a larger sentence. An irregular noun takes [`counted`].
pub const fn plural_suffix(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_of_the_system_is_said_in_words() {
        for (said, words) in [
            (
                "limiter.va could not be read: The system cannot find the file specified. (os error 2)",
                "limiter.va could not be read: The system cannot find the file specified.",
            ),
            (
                "a.cir: No such file or directory (os error 2). b.cir: Access is denied. (os error 5).",
                "a.cir: No such file or directory. b.cir: Access is denied.",
            ),
            ("The file is empty.", "The file is empty."),
            ("cut off (os error 2", "cut off (os error 2"),
        ] {
            assert_eq!(without_system_codes(said), words);
        }
    }

    #[test]
    fn counted_uses_professional_singular_and_plural_grammar() {
        assert_eq!(counted(0, "trace", "traces"), "0 traces");
        assert_eq!(counted(1, "trace", "traces"), "1 trace");
        assert_eq!(counted(2, "trace", "traces"), "2 traces");
    }

    #[test]
    fn finding_counts_name_both_counts_in_their_number() {
        assert_eq!(finding_counts(1, 1), "1 error \u{b7} 1 warning");
        assert_eq!(finding_counts(0, 2), "0 errors \u{b7} 2 warnings");
        assert_eq!(finding_counts(3, 0), "3 errors \u{b7} 0 warnings");
        assert_eq!(
            finding_counts_and_info(0, 5, 1),
            "0 errors \u{b7} 5 warnings \u{b7} 1 info"
        );
        assert_eq!(
            finding_counts_and_info(0, 0, 2),
            "0 errors \u{b7} 0 warnings \u{b7} 2 info"
        );
        assert_eq!(
            finding_counts_and_info(1, 0, 0),
            "1 error \u{b7} 0 warnings"
        );
    }

    #[test]
    fn plural_suffix_inflects_everything_but_exactly_one() {
        assert_eq!(plural_suffix(0), "s");
        assert_eq!(plural_suffix(1), "");
        assert_eq!(plural_suffix(2), "s");
    }
}
