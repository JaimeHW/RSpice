//! Type-ahead: the letters typed into a focused list move to the entry that
//! starts with them. Tables and drop-downs share it.

/// How long a pause between typed letters starts a new search, in seconds.
const PAUSE: f64 = 1.0;

/// The letters typed into one list since the last pause.
#[derive(Debug, Clone, Default)]
pub(super) struct TypeAhead {
    /// In lower case.
    typed: String,
    /// When the last of them was typed, in the input's seconds.
    at: f64,
}

impl TypeAhead {
    /// Whether the reader is part-way through typing a name at `now`.
    pub(super) fn is_typing(&self, now: f64) -> bool {
        !self.typed.trim().is_empty() && now - self.at <= PAUSE
    }

    /// Adds what was `typed` at `now` and finds the entry it moves to, among
    /// those `shown` in their shown order. `words` gives an entry's text in
    /// lower case.
    pub(super) fn find(
        &mut self,
        typed: &str,
        now: f64,
        shown: &[usize],
        current: Option<usize>,
        words: impl FnMut(usize) -> String,
    ) -> Option<usize> {
        if now - self.at > PAUSE {
            self.typed.clear();
        }
        self.at = now;
        self.typed.push_str(&typed.to_lowercase());
        matching(shown, current, self.typed.trim_start(), words)
    }
}

/// The entry type-ahead moves to, among those `shown` in their shown order:
/// the next whose words start with what was `typed`, both in lower case. One
/// letter, or one letter typed again and again, moves on past the current
/// entry and cycles among the entries it starts; more letters refine from the
/// current entry, so it stays while it still matches. With no current entry
/// the search starts at the first.
fn matching(
    shown: &[usize],
    current: Option<usize>,
    typed: &str,
    mut words: impl FnMut(usize) -> String,
) -> Option<usize> {
    let first = typed.chars().next()?;
    let at = current.and_then(|entry| shown.iter().position(|shown| *shown == entry));
    let (needle, start) = if typed.chars().all(|letter| letter == first) {
        (first.to_string(), at.map_or(0, |at| at + 1))
    } else {
        (typed.to_owned(), at.unwrap_or(0))
    };
    (0..shown.len())
        .map(|step| shown[(start + step) % shown.len()])
        .find(|entry| words(*entry).starts_with(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 5] = ["alpha", "beta", "bias", "gamma", "écart"];

    fn words(entry: usize) -> String {
        NAMES[entry].to_owned()
    }

    #[test]
    fn type_ahead_reads_the_entries_in_the_order_they_show() {
        assert_eq!(matching(&[3, 1, 2], None, "b", words), Some(1));
        assert_eq!(matching(&[3, 1, 2], Some(1), "b", words), Some(2));
        assert_eq!(matching(&[3, 1, 2], Some(2), "b", words), Some(1));
        assert_eq!(matching(&[3, 1, 2], Some(3), "z", words), None);
        assert_eq!(matching(&[], None, "b", words), None);
        assert_eq!(matching(&[3], None, "", words), None);
    }

    #[test]
    fn a_letter_of_two_bytes_is_one_letter() {
        let shown = [0, 1, 2, 3, 4];
        let mut typed = TypeAhead::default();
        assert_eq!(typed.find("É", 5.0, &shown, None, words), Some(4));
        assert_eq!(typed.find("é", 5.1, &shown, Some(4), words), Some(4));
        assert_eq!(typed.find("ж", 9.0, &shown, Some(4), words), None);
    }

    #[test]
    fn more_letters_refine_the_match_until_a_pause_starts_over() {
        let shown = [0, 1, 2, 3, 4];
        let mut typed = TypeAhead::default();
        assert_eq!(typed.find("b", 5.0, &shown, None, words), Some(1));
        assert_eq!(typed.find("e", 5.2, &shown, Some(1), words), Some(1));
        assert!(typed.is_typing(5.4));
        assert!(!typed.is_typing(7.0));
        assert_eq!(typed.find("b", 7.0, &shown, Some(1), words), Some(2));
    }
}
