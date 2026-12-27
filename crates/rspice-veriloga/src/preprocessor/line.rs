//! IEEE 1800-2017 section 22.12. A presumed source location is a display
//! name, never a filesystem lookup or a substitute for editor byte offsets.
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Directive {
    physical: usize,
    number: u32,
    pub(super) file: PathBuf,
}

impl Directive {
    pub(super) fn parse(text: &str, physical: usize) -> Option<Arc<Self>> {
        let integer = |text: &str| {
            if !text.as_bytes().first()?.is_ascii_digit() {
                return None;
            }
            text.bytes().filter(|&c| c != b'_').try_fold(0u32, |n, c| {
                n.checked_mul(10)?.checked_add((c as char).to_digit(10)?)
            })
        };
        let (number, tail) = text.trim().split_once(char::is_whitespace)?;
        let number = integer(number)?;
        let mut chars = tail.trim_start().strip_prefix('"')?.chars();
        let mut file = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => match chars.next()? {
                    c @ ('\\' | '"') => file.push(c),
                    _ => return None,
                },
                c => file.push(c),
            }
        }
        // The level marks entry to or return from a source. It does not
        // open another document or alter the actual include stack.
        if integer(chars.as_str().trim())? > 2 {
            return None;
        }
        Some(Arc::new(Self {
            physical,
            number,
            file: file.into(),
        }))
    }

    pub(super) fn line(&self, physical: usize) -> usize {
        (self.number as usize)
            .saturating_add(physical.saturating_sub(self.physical))
            .min(u32::MAX as usize)
    }
}

/// Sparse byte ranges, split only at a directive or an include. A large
/// remapped filename is stored once, not copied into every output line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Locations(Vec<(Range<usize>, Arc<Directive>)>);

impl Locations {
    pub(super) fn record(&mut self, range: Range<usize>, directive: &Arc<Directive>) {
        if range.is_empty() {
            return;
        }
        if let Some((previous, source)) = self.0.last_mut()
            && previous.end == range.start
            && Arc::ptr_eq(source, directive)
        {
            previous.end = range.end;
        } else {
            self.0.push((range, directive.clone()));
        }
    }

    pub(super) fn shift(&mut self, offset: usize) {
        for (range, _) in &mut self.0 {
            range.start += offset;
            range.end += offset;
        }
    }

    pub(super) fn append(&mut self, mut nested: Self, offset: usize) {
        nested.shift(offset);
        self.0.extend(nested.0);
    }

    pub(crate) fn locate<'a>(
        &'a self,
        offset: usize,
        path: &'a Path,
        line: usize,
    ) -> (&'a Path, usize) {
        let i = self.0.partition_point(|(range, _)| range.end <= offset);
        if let Some((range, source)) = self.0.get(i)
            && range.start <= offset
        {
            return (&source.file, source.line(line));
        }
        (path, line)
    }
}
