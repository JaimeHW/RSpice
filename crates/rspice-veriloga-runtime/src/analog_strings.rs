//! The strings analog code holds in its string variables.
//!
//! A string variable's slot holds an index. An index from zero up is an entry
//! of the module's string table: every text the compiler found that a variable
//! can hold. A text only the run knows, such as a line `$fgets` read, takes the
//! next index from -2 down when the run first meets it and keeps it, so equal
//! texts share one index and comparing indices compares strings. (-1 is the
//! instance's name in a model no call of which holds strings.)
//!
//! A module placed inside another keeps the table it was compiled with, so an
//! index means a text only together with the module occurrence that holds it.
//! The texts of the run are the same for all of them.
//!
//! The texts are never taken back: a rejected point leaves one nobody
//! holds, which costs its memory and nothing else. Every copy of an
//! instance's state shares them, so an index means the same text in a
//! rollback image, an observation and the live state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// The index of the first text only the run knows.
const FIRST_READ: f64 = -2.0;

/// The string table of one module occurrence.
#[derive(Debug, Default)]
struct Table {
    texts: Vec<String>,
    /// Each text's index, once the run looks one up.
    indices: OnceLock<HashMap<String, usize>>,
}

/// The texts only the run knows.
#[derive(Debug, Default)]
struct Read {
    texts: Vec<Arc<str>>,
    /// Each text's position in `texts`.
    positions: HashMap<Arc<str>, usize>,
}

impl Read {
    fn index(&mut self, text: &str) -> f64 {
        let position = match self.positions.get(text) {
            Some(position) => *position,
            None => {
                let text: Arc<str> = Arc::from(text);
                self.texts.push(Arc::clone(&text));
                self.positions.insert(text, self.texts.len() - 1);
                self.texts.len() - 1
            }
        };
        FIRST_READ - position as f64
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AnalogStrings {
    /// One table per module occurrence.
    tables: Arc<[Table]>,
    read: Arc<Mutex<Read>>,
}

impl AnalogStrings {
    pub(crate) fn new(tables: impl IntoIterator<Item = Vec<String>>) -> Self {
        Self {
            tables: tables
                .into_iter()
                .map(|texts| Table {
                    texts,
                    indices: OnceLock::new(),
                })
                .collect(),
            read: Arc::default(),
        }
    }

    fn read(&self) -> MutexGuard<'_, Read> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text a string variable of the module occurrence `module` names
    /// when it holds `index`.
    pub(crate) fn text(&self, module: usize, index: f64) -> Option<Arc<str>> {
        if index >= 0.0 {
            let text = self.tables.get(module)?.texts.get(index as usize)?;
            return Some(Arc::from(text.as_str()));
        }
        self.read_text(index)
    }

    /// The text only the run knows that has `index`.
    pub(crate) fn read_text(&self, index: f64) -> Option<Arc<str>> {
        (index <= FIRST_READ)
            .then(|| {
                self.read()
                    .texts
                    .get((FIRST_READ - index) as usize)
                    .cloned()
            })
            .flatten()
    }

    /// The index a string variable of the module occurrence `module` holds
    /// once it is assigned `text`.
    pub(crate) fn index(&self, module: usize, text: &str) -> f64 {
        let held = self.tables.get(module).and_then(|table| {
            table
                .indices
                .get_or_init(|| {
                    let mut indices = HashMap::with_capacity(table.texts.len());
                    for (index, text) in table.texts.iter().enumerate() {
                        indices.entry(text.clone()).or_insert(index);
                    }
                    indices
                })
                .get(text)
        });
        match held {
            Some(index) => *index as f64,
            None => self.read_index(text),
        }
    }

    /// The index of a `text` the string table does not hold.
    pub(crate) fn read_index(&self, text: &str) -> f64 {
        self.read().index(text)
    }

    /// The texts the run read, for a checkpoint: how many, then each one's
    /// length in bytes and its bytes, eight to a word.
    pub(crate) fn append_words(&self, words: &mut Vec<u64>) {
        let read = self.read();
        words.push(read.texts.len() as u64);
        for text in &read.texts {
            words.push(text.len() as u64);
            words.extend(text.as_bytes().chunks(8).map(|chunk| {
                let mut word = [0; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                u64::from_le_bytes(word)
            }));
        }
    }

    /// The strings of a checkpoint that [`Self::append_words`] ended.
    pub(crate) fn restored(&self, words: &[u64]) -> Result<Self, String> {
        let malformed = || "string checkpoint is malformed".to_owned();
        let mut read = Read::default();
        let (count, mut rest) = words.split_first().ok_or_else(malformed)?;
        for position in 0..*count {
            let (length, words) = rest.split_first().ok_or_else(malformed)?;
            let length = usize::try_from(*length).map_err(|_| malformed())?;
            let (text, after) = words
                .split_at_checked(length.div_ceil(8))
                .ok_or_else(malformed)?;
            let mut bytes: Vec<u8> = text.iter().flat_map(|word| word.to_le_bytes()).collect();
            bytes.truncate(length);
            let text = String::from_utf8(bytes).map_err(|_| malformed())?;
            // A text the checkpoint lists twice would shift every index after
            // it.
            if read.index(&text) != FIRST_READ - position as f64 {
                return Err(malformed());
            }
            rest = after;
        }
        if !rest.is_empty() {
            return Err(malformed());
        }
        Ok(Self {
            tables: Arc::clone(&self.tables),
            read: Arc::new(Mutex::new(read)),
        })
    }
}

/// SystemVerilog's `str.substr(first, last)`: characters `first` through
/// `last`, or the empty string when the positions do not fit the text (IEEE
/// 1800-2017 section 6.16.8).
pub fn substring(text: &str, first: f64, last: f64) -> String {
    let length = text.chars().count() as f64;
    if !(first >= 0.0 && last >= first && last < length) {
        return String::new();
    }
    text.chars()
        .skip(first as usize)
        .take((last - first) as usize + 1)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_keeps_one_index_across_copies_and_a_checkpoint() {
        let strings = AnalogStrings::new([vec![String::new(), "on".into()]]);
        let copy = strings.clone();
        assert_eq!(strings.index(0, "on"), 1.0);
        assert_eq!(strings.index(0, "a longer line\n"), -2.0);
        assert_eq!(copy.index(0, "off"), -3.0);
        assert_eq!(strings.index(0, "a longer line\n"), -2.0);
        assert_eq!(copy.text(0, -2.0).as_deref(), Some("a longer line\n"));
        assert_eq!(strings.text(0, -1.0), None);
        assert_eq!(strings.text(0, f64::NAN), None);
        let mut words = Vec::new();
        strings.append_words(&mut words);
        let restored = strings.restored(&words).unwrap();
        assert_eq!(restored.text(0, -3.0).as_deref(), Some("off"));
        assert_eq!(restored.index(0, "a longer line\n"), -2.0);
        assert!(strings.restored(&words[..words.len() - 1]).is_err());
        words.push(0);
        assert!(strings.restored(&words).is_err());
    }

    /// Two occurrences hold different tables and share what the run reads.
    #[test]
    fn an_index_means_a_text_in_its_own_occurrence() {
        let strings = AnalogStrings::new([
            vec![String::new(), "on".into(), "off".into()],
            vec![String::new(), "off".into()],
        ]);
        assert_eq!(strings.index(0, "off"), 2.0);
        assert_eq!(strings.index(1, "off"), 1.0);
        assert_eq!(strings.text(0, 1.0).as_deref(), Some("on"));
        assert_eq!(strings.text(1, 1.0).as_deref(), Some("off"));
        assert_eq!(strings.index(1, "on"), -2.0);
        assert_eq!(strings.text(1, -2.0).as_deref(), Some("on"));
        let mut words = Vec::new();
        strings.append_words(&mut words);
        let restored = strings.restored(&words).unwrap();
        assert_eq!(restored.index(0, "on"), 1.0);
        assert_eq!(restored.index(1, "on"), -2.0);
    }

    #[test]
    fn a_substring_outside_the_text_is_empty() {
        assert_eq!(substring("abcdef", 1.0, 3.0), "bcd");
        for (first, last) in [(-1.0, 2.0), (3.0, 2.0), (0.0, 6.0), (f64::NAN, 1.0)] {
            assert_eq!(substring("abcdef", first, last), "");
        }
    }
}
