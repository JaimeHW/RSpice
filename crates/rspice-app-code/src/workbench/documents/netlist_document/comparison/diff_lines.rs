//! What the text of a comparison says, line by line: a unified diff of each
//! file the two texts differ in. The page, the outline and the details all
//! read it here.

/// One line of a comparison's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLine<'a> {
    /// The file the lines after it are of, by name. Only a comparison of
    /// several files names each.
    File(&'a str),
    /// The start of a changed region.
    Region,
    /// A line both texts have, by its number in each.
    Both {
        left: usize,
        right: usize,
        text: &'a str,
    },
    /// A line only the first text has, by its number there, and the line of
    /// the second text that stands in its place.
    Removed {
        left: usize,
        right: usize,
        text: &'a str,
    },
    /// A line only the second text has.
    Added { right: usize, text: &'a str },
    /// What is said of a file that shows no change.
    Said(&'a str),
}

/// What a line starts with that names the file the lines after it are of,
/// as patch tools read it.
const FILE: &str = "Index: ";

/// The line naming the file `name`, which the lines after it are of.
pub(super) fn file_line(name: &str) -> String {
    format!("{FILE}{name}\n")
}

/// The lines of `diff` that say something, each with its one-based line in
/// it. The two lines that name a file's two texts say nothing its name does
/// not. A region's header says how many lines of each text the region holds,
/// so a line in it is the text's, whatever it starts with.
pub fn diff_lines(diff: &str) -> impl Iterator<Item = (usize, DiffLine<'_>)> {
    let (mut left, mut right) = (Side::default(), Side::default());
    diff.lines().enumerate().filter_map(move |(index, line)| {
        // "\ No newline at end of file" says nothing a reader needs.
        if line.starts_with('\\') {
            return None;
        }
        let said = if left.lines == 0 && right.lines == 0 {
            if let Some(header) = line.strip_prefix("@@") {
                (left, right) = region(header)?;
                DiffLine::Region
            } else if let Some(name) = line.strip_prefix(FILE) {
                DiffLine::File(name)
            } else if line.starts_with("---") || line.starts_with("+++") {
                return None;
            } else {
                DiffLine::Said(line.trim_start())
            }
        } else if let Some(text) = line.strip_prefix('+') {
            DiffLine::Added {
                right: right.take(),
                text,
            }
        } else if let Some(text) = line.strip_prefix('-') {
            DiffLine::Removed {
                left: left.take(),
                right: right.at,
                text,
            }
        } else {
            DiffLine::Both {
                left: left.take(),
                right: right.take(),
                text: line.strip_prefix(' ').unwrap_or(line),
            }
        };
        Some((index + 1, said))
    })
}

/// How many lines the second text of the comparison `diff` adds to the
/// first, and how many it takes away.
#[must_use]
pub fn diff_line_counts(diff: &str) -> (usize, usize) {
    diff_lines(diff).fold((0, 0), |(added, removed), (_, line)| match line {
        DiffLine::Added { .. } => (added + 1, removed),
        DiffLine::Removed { .. } => (added, removed + 1),
        _ => (added, removed),
    })
}

/// One text in a changed region: the number of its next line there, and how
/// many of its lines the region still holds.
#[derive(Debug, Clone, Copy, Default)]
struct Side {
    at: usize,
    lines: usize,
}

impl Side {
    /// What a header says of one text: `12,4`, or `12` for one line. A text
    /// the region holds no line of is said to start at the line before.
    fn read(field: &str) -> Option<Self> {
        let (at, lines) = match field.split_once(',') {
            Some((at, lines)) => (at.parse::<usize>().ok()?, lines.parse().ok()?),
            None => (field.parse().ok()?, 1),
        };
        Some(Self {
            at: if lines == 0 { at + 1 } else { at },
            lines,
        })
    }

    /// The number of its next line, which is read.
    fn take(&mut self) -> usize {
        self.lines = self.lines.saturating_sub(1);
        self.at += 1;
        self.at - 1
    }
}

/// Where a region starts in each text: ` -12,4 +13,5 @@`.
fn region(header: &str) -> Option<(Side, Side)> {
    let mut fields = header.split_whitespace();
    let left = Side::read(fields.next()?.strip_prefix('-')?)?;
    let right = Side::read(fields.next()?.strip_prefix('+')?)?;
    Some((left, right))
}

#[cfg(test)]
mod tests {
    use super::{DiffLine, diff_line_counts, diff_lines};

    /// A comparison of several files names each; what names a file or its
    /// texts is no change of it, and a line of a text that starts as one of
    /// those is.
    #[test]
    fn what_names_a_file_is_no_change_and_a_line_of_its_text_is() {
        let diff = "Index: amp.cir\n--- Run 1 input\n+++ amp.cir\n@@ -1,2 +1,2 @@\n * amp\n--- old\n+++ new\n\
                    Index: models.inc\n--- models.inc as Run 1 read it\n+++ models.inc\n@@ -4 +4 @@\n-R1 a b 1k\n+R1 a b 2k\n\
                    \x20load.inc: no changes\n";
        let lines = diff_lines(diff).map(|(_, line)| line).collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                DiffLine::File("amp.cir"),
                DiffLine::Region,
                DiffLine::Both {
                    left: 1,
                    right: 1,
                    text: "* amp"
                },
                DiffLine::Removed {
                    left: 2,
                    right: 2,
                    text: "-- old"
                },
                DiffLine::Added {
                    right: 2,
                    text: "++ new"
                },
                DiffLine::File("models.inc"),
                DiffLine::Region,
                DiffLine::Removed {
                    left: 4,
                    right: 4,
                    text: "R1 a b 1k"
                },
                DiffLine::Added {
                    right: 4,
                    text: "R1 a b 2k"
                },
                DiffLine::Said("load.inc: no changes"),
            ]
        );
        assert_eq!(diff_line_counts(diff), (2, 2));
    }
}
