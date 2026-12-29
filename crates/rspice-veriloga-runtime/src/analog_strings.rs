//! The strings analog code holds in its string variables.
//!
//! A string variable's slot holds an index. The first indices are the
//! module's string table: every text the compiler found that a variable can
//! hold. A text only the run knows, such as a line `$fgets` read, takes the
//! next index when the run first meets it and keeps it, so equal texts share
//! one index and comparing indices compares strings.
//!
//! The texts are never taken back: a rejected point leaves one nobody
//! holds, which costs its memory and nothing else. Every copy of an
//! instance's state shares them, so an index means the same text in a
//! rollback image, an observation and the live state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The texts of the indices past the module's table.
#[derive(Debug, Default)]
struct Read {
    texts: Vec<Arc<str>>,
    /// Every text's index, the module's table included once one is read.
    indices: HashMap<Arc<str>, usize>,
}

#[derive(Debug, Clone)]
pub(crate) struct AnalogStrings {
    module: Arc<[String]>,
    read: Arc<Mutex<Read>>,
}

impl AnalogStrings {
    pub(crate) fn new(module: Arc<[String]>) -> Self {
        Self {
            module,
            read: Arc::default(),
        }
    }

    fn read(&self) -> MutexGuard<'_, Read> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text a string variable holding `index` names.
    pub(crate) fn text(&self, index: f64) -> Option<Arc<str>> {
        if !index.is_finite() || index < 0.0 {
            return None;
        }
        let index = index as usize;
        match self.module.get(index) {
            Some(text) => Some(Arc::from(text.as_str())),
            None => self.read().texts.get(index - self.module.len()).cloned(),
        }
    }

    /// The index a string variable assigned `text` holds.
    pub(crate) fn index(&self, text: &str) -> f64 {
        let mut read = self.read();
        if read.indices.is_empty() {
            for (index, text) in self.module.iter().enumerate() {
                read.indices
                    .entry(Arc::from(text.as_str()))
                    .or_insert(index);
            }
        }
        if let Some(index) = read.indices.get(text) {
            return *index as f64;
        }
        let index = self.module.len() + read.texts.len();
        let text: Arc<str> = Arc::from(text);
        read.texts.push(Arc::clone(&text));
        read.indices.insert(text, index);
        index as f64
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
        let restored = Self::new(Arc::clone(&self.module));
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
            // A text the checkpoint lists twice, or one the module's table
            // holds, would shift every index after it.
            if restored.index(&text) != (self.module.len() as u64 + position) as f64 {
                return Err(malformed());
            }
            rest = after;
        }
        if !rest.is_empty() {
            return Err(malformed());
        }
        Ok(restored)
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
        let module: Arc<[String]> = vec![String::new(), "on".into()].into();
        let strings = AnalogStrings::new(module);
        let copy = strings.clone();
        assert_eq!(strings.index("on"), 1.0);
        assert_eq!(strings.index("a longer line\n"), 2.0);
        assert_eq!(copy.index("off"), 3.0);
        assert_eq!(strings.index("a longer line\n"), 2.0);
        assert_eq!(copy.text(2.0).as_deref(), Some("a longer line\n"));
        assert_eq!(strings.text(-1.0), None);
        let mut words = Vec::new();
        strings.append_words(&mut words);
        let restored = strings.restored(&words).unwrap();
        assert_eq!(restored.text(3.0).as_deref(), Some("off"));
        assert_eq!(restored.index("a longer line\n"), 2.0);
        assert!(strings.restored(&words[..words.len() - 1]).is_err());
        words.push(0);
        assert!(strings.restored(&words).is_err());
    }

    #[test]
    fn a_substring_outside_the_text_is_empty() {
        assert_eq!(substring("abcdef", 1.0, 3.0), "bcd");
        for (first, last) in [(-1.0, 2.0), (3.0, 2.0), (0.0, 6.0), (f64::NAN, 1.0)] {
            assert_eq!(substring("abcdef", first, last), "");
        }
    }
}
