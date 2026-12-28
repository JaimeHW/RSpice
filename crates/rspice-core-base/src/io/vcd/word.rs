//! Versioned, declaration-only VCD extensions. The wire record names the
//! actual identifier codes. In memory we track signal positions so rewriting
//! with new codes, clipping or filtering cannot attach a type to another net.
use super::*;
use crate::event_net::WordCoding;
use rspice_veriloga_runtime::packed_word::PackedWordLayout;
use std::collections::HashSet;
use std::sync::Arc;

const TAG: &str = "rspice.word.v1";

/// A packed variable or its expanded scalar signals, most significant first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcdWord {
    pub name: String,
    pub range: (i64, i64),
    pub coding: WordCoding,
    pub layout: Option<Arc<PackedWordLayout>>,
    pub expanded: bool,
    pub signals: Vec<usize>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<T, Name = String> {
    ids: Vec<String>,
    name: Name,
    range: (i64, i64),
    coding: WordCoding,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<T>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expanded: bool,
}

fn invalid(reason: &str) -> VcdError {
    VcdError::Structure(format!("invalid {TAG} declaration: {reason}"))
}

impl VcdWord {
    /// An inert header comment for readers that do not interpret RSpice types.
    pub fn comment(&self) -> String {
        let record = Record {
            ids: self
                .signals
                .iter()
                .copied()
                .map(canonical_identifier)
                .collect(),
            name: self.name.as_str(),
            range: self.range,
            coding: self.coding,
            layout: self.layout.as_deref(),
            expanded: self.expanded,
        };
        let text = serde_json::to_string(&record).expect("packed declaration is JSON data");
        if !text.contains(['$', ' ']) {
            return format!("{TAG} {text}");
        }
        // Even an escaped name containing $end must stay inside the comment.
        format!(
            "{TAG} {}",
            text.replace('$', "\\u0024").replace(' ', "\\u0020")
        )
    }

    fn width(&self) -> Result<u32, VcdError> {
        u32::try_from(self.range.0.abs_diff(self.range.1))
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| invalid("range overflow"))
    }
}

pub(super) fn take_words(
    state: &mut ReaderState,
    comments: &mut Vec<String>,
    limits: ResourceLimits,
) -> Result<Vec<VcdWord>, VcdError> {
    let mut words = Vec::new();
    for comment in comments.iter() {
        if comment == TAG {
            return Err(invalid("missing record"));
        }
        let Some(json) = comment.strip_prefix(TAG).and_then(|s| s.strip_prefix(' ')) else {
            continue;
        };
        let record: Record<PackedWordLayout> =
            serde_json::from_str(json).map_err(|_| invalid("malformed record"))?;
        let mut signals = Vec::new();
        for id in record.ids {
            state.charge_structural(limits)?;
            signals.push(
                *state
                    .by_identifier
                    .get(&id)
                    .ok_or_else(|| invalid("unknown identifier"))?,
            );
        }
        if let Some(layout) = &record.layout {
            for _ in &layout.fields {
                state.charge_structural(limits)?;
            }
            for _ in layout.enumerations.iter().flatten() {
                state.charge_structural(limits)?;
            }
        }
        words.push(VcdWord {
            name: record.name,
            range: record.range,
            coding: record.coding,
            layout: record.layout.map(Arc::new),
            expanded: record.expanded,
            signals,
        });
    }
    if !words.is_empty() {
        comments.retain(|s| {
            !s.strip_prefix(TAG)
                .is_some_and(|tail| tail.starts_with(' '))
        });
    }
    Ok(words)
}

impl VcdDocument {
    /// Reject stale or conflicting associations before relying on a word.
    pub fn validate_words(&self) -> Result<(), VcdError> {
        let mut claimed = HashSet::new();
        for word in &self.words {
            let width = word.width()?;
            if !is_writable_variable_name(&word.name)
                || word.signals.len() != if word.expanded { width as usize } else { 1 }
                || (word.layout.is_none() && word.coding.is_unstated())
            {
                return Err(invalid("invalid word shape"));
            }
            if let Some(layout) = &word.layout {
                layout.validate(width).map_err(invalid)?;
            }
            for &index in &word.signals {
                let signal = self
                    .signals
                    .get(index)
                    .ok_or_else(|| invalid("missing signal"))?;
                if !claimed.insert(index)
                    || signal.kind != VcdSignalKind::Logic
                    || signal.width != if word.expanded { 1 } else { width }
                {
                    return Err(invalid("conflicting identifier or width"));
                }
                let variable = signal
                    .variables
                    .first()
                    .ok_or_else(|| invalid("missing variable"))?;
                if !word.expanded {
                    let (left, right) = word.range;
                    let suffix = format!("[{left}:{right}]");
                    let matches = variable
                        .name
                        .strip_suffix(&suffix)
                        .is_some_and(|name| name.trim_end() == word.name);
                    let scalar = word.range == (0, 0) && variable.name == word.name;
                    if !(matches || scalar) {
                        return Err(invalid("declared name or range does not match"));
                    }
                }
            }
        }
        Ok(())
    }

    /// Apply a variable selection. A partial word has no full-width descriptor.
    pub fn retain_signals(&mut self, keep: &[bool]) {
        if !self.words.is_empty() {
            let mut next = 0;
            let mapping: Vec<_> = keep
                .iter()
                .map(|&yes| {
                    let index = next;
                    next += usize::from(yes);
                    yes.then_some(index)
                })
                .collect();
            self.words.retain_mut(|word| {
                word.signals
                    .iter_mut()
                    .all(|index| match mapping.get(*index) {
                        Some(Some(mapped)) => {
                            *index = *mapped;
                            true
                        }
                        _ => false,
                    })
            });
        }
        let mut keep = keep.iter();
        self.signals
            .retain(|_| keep.next().copied().unwrap_or(false));
    }

    /// Give standard readers a scalar alias for each named field bit. These
    /// names share the wire's identifier and do not add a timeline or changes.
    pub fn add_member_aliases(&mut self) -> Result<(), VcdError> {
        self.validate_words()?;
        // Expansion can otherwise multiply a wide union by every overlapping
        // field and every level of a deep, user-supplied scope path.
        let mut aliases = 262_144usize;
        let mut bytes = 32 * 1024 * 1024usize;
        let limit = || invalid("member aliases exceed the VCD expansion budget");
        for word in self.words.iter().filter(|w| w.expanded) {
            let Some(layout) = &word.layout else { continue };
            let mut paths: Vec<String> = Vec::new();
            for field in &layout.fields {
                let parent = field
                    .parent
                    .map_or(word.name.as_str(), |i| &paths[i as usize]);
                if field.name.chars().any(char::is_whitespace) {
                    return Err(invalid("whitespace in field identifier"));
                }
                let path = format!("{}.{}", parent.trim_start_matches('\\'), field.name);
                let width = field.width().ok_or_else(limit)? as usize;
                aliases = aliases.checked_sub(width).ok_or_else(limit)?;
                for bit in 0..width {
                    let index = word.signals[word.signals.len() - 1 - field.offset as usize - bit];
                    let variables = &mut self.signals[index].variables;
                    let scope = &variables[0].scope;
                    let scope_size = scope.iter().fold(0usize, |size, s| {
                        size.saturating_add(s.len() + std::mem::size_of::<String>())
                    });
                    bytes = bytes
                        .checked_sub(scope_size.saturating_add(path.len() + 32))
                        .ok_or_else(limit)?;
                    let mut name = format!("\\{path}");
                    if let Some((left, right)) = field.range {
                        let idx = if left >= right {
                            right + bit as i64
                        } else {
                            right - bit as i64
                        };
                        name.push_str(&format!(" [{idx}]"));
                    }
                    variables.push(VcdVariable {
                        scope: scope.clone(),
                        name,
                    });
                }
                paths.push(path);
            }
        }
        Ok(())
    }
}
