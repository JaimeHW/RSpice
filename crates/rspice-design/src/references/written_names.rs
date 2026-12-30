//! Part and net names in the expressions a part evaluates.
//!
//! The deck carries such an expression as it is written, so it names an
//! element by its card, and what is inside a cell through the card of the
//! instance: `I(Vsense)`, `V(X1.out)`. A rename there writes the names the
//! deck will have, where a saved output's is an instance path.

use std::collections::HashMap;
use std::ops::Range;

use rspice_vocabulary::hierarchy_path::{
    InstancePath, SUBCIRCUIT_INSTANCE_PREFIX, written_instance_name,
};

use super::PathMappings;
use super::probe_rewrite::{ProbeCall, probe_calls, spliced};

/// What stands between an instance and a name inside it.
pub(super) const SEPARATORS: [char; 2] = ['.', ':'];

/// The new names of a sheet's elements and nets, each by the name the deck
/// writes for it now.
#[derive(Debug, Clone, Default)]
pub struct WrittenNames {
    elements: HashMap<String, String>,
    nets: HashMap<String, String>,
}

impl WrittenNames {
    pub fn rename_element(&mut self, from: &str, to: &str) {
        self.elements
            .insert(from.to_ascii_lowercase(), to.to_owned());
    }

    pub fn rename_net(&mut self, from: &str, to: &str) {
        self.nets.insert(from.to_ascii_lowercase(), to.to_owned());
    }

    #[must_use]
    pub fn renames_net(&self, name: &str) -> bool {
        self.nets.contains_key(&name.to_ascii_lowercase())
    }

    #[must_use]
    pub fn renames_element(&self, name: &str) -> bool {
        self.elements.contains_key(&name.to_ascii_lowercase())
    }

    /// `expression` with every name it reads that is renamed, all at once, so
    /// that two names can trade places; `None` when it reads none.
    #[must_use]
    pub fn carried_into(&self, expression: &str) -> Option<String> {
        let renamed = self.read_in(expression);
        spliced(
            expression,
            renamed.map(|(at, to)| (at, to.clone())).collect(),
        )
    }

    /// The first name `expression` reads that is renamed.
    #[must_use]
    pub fn first_read<'a>(&self, expression: &'a str) -> Option<&'a str> {
        let (at, _) = self.read_in(expression).next()?;
        Some(&expression[at])
    }

    /// Where `expression` reads a name that is renamed, and its new name.
    fn read_in(&self, expression: &str) -> impl Iterator<Item = (Range<usize>, &String)> {
        probe_calls(expression)
            .arguments
            .into_iter()
            .filter_map(move |(call, range)| {
                let argument = &expression[range.clone()];
                let (renamed, name) = match argument.find(SEPARATORS) {
                    Some(end) => (&self.elements, 0..end),
                    None if call == ProbeCall::Current => (&self.elements, element_of(argument)),
                    None => (&self.nets, 0..argument.len()),
                };
                let to = renamed.get(&argument[name.clone()].to_ascii_lowercase())?;
                Some((range.start + name.start..range.start + name.end, to))
            })
    }

    /// The first probe call of    /// The first probe call of `expression` that holds a renamed name and
    /// cannot be read: one that never closes, or that holds another call.
    #[must_use]
    pub fn unread_in<'a>(&self, expression: &'a str) -> Option<&'a str> {
        probe_calls(expression)
            .unread
            .into_iter()
            .map(|range| &expression[range])
            .find(|call| {
                call.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .map(str::to_ascii_lowercase)
                    .any(|word| self.elements.contains_key(&word) || self.nets.contains_key(&word))
            })
    }
}

/// Where the element's own name is in `written`: the engine files a memristor
/// under its card's keyword, `YMEMRISTOR!MR1`.
pub(super) fn element_of(written: &str) -> Range<usize> {
    written.find('!').map_or(0, |at| at + 1)..written.len()
}

/// Whether `expression` reads a name inside a cell its sheet places.
#[must_use]
pub fn reads_inside_a_cell(expression: &str) -> bool {
    probe_calls(expression)
        .arguments
        .into_iter()
        .any(|(_, range)| expression[range].contains(SEPARATORS))
}

/// `expression`, which a part of some sheet evaluates, with the sheet's nets
/// and the names inside the cells that sheet places moved as `paths` moves
/// them, each path from that sheet down. The instance at the head of a path
/// is the sheet's own, whose rename the expression follows with the sheet's
/// other parts, so the expression names it as it will be. `None` when nothing
/// moves.
#[must_use]
pub fn remap_written_paths(expression: &str, paths: &PathMappings) -> Option<String> {
    moved(expression, paths, true)
}

/// The net a card of a sheet's directives names `name`, moved as `paths`
/// moves it. The instance at the head of its path has not followed yet.
pub(super) fn moved_node(name: &str, paths: &PathMappings) -> Option<String> {
    let probe = moved(&format!("V({name})"), paths, false)?;
    let name = probe.strip_prefix("V(")?.strip_suffix(')')?;
    Some(name.to_owned())
}

/// `head_moved` says that the instance at the head of a path has its new name
/// in `expression` already.
fn moved(expression: &str, paths: &PathMappings, head_moved: bool) -> Option<String> {
    let first = usize::from(head_moved);
    let written = |name: &str| written_instance_name(SUBCIRCUIT_INSTANCE_PREFIX, name);
    let mut edits = Vec::new();
    for (call, range) in probe_calls(expression).arguments {
        let argument = &expression[range.clone()];
        let mut names = Vec::new();
        let mut start = 0;
        for (end, _) in argument.match_indices(SEPARATORS) {
            names.push(start..end);
            start = end + 1;
        }
        if call == ProbeCall::Current {
            let element = element_of(&argument[start..]);
            names.push(start + element.start..argument.len());
        }
        if call == ProbeCall::Voltage {
            // By its whole name first, which may hold a separator: `3.3V`.
            let own = (paths.nets.iter())
                .find(|(from, _)| from.scope.is_root() && from.leaf.eq_ignore_ascii_case(argument));
            if let Some((_, to)) = own {
                edits.push((range, to.leaf.clone()));
                continue;
            }
            let inside = (paths.nets.iter()).find(|(from, to)| {
                let depth = from.scope.depth();
                depth > 0
                    && depth == names.len()
                    && from.leaf.eq_ignore_ascii_case(&argument[start..])
                    && names.iter().enumerate().all(|(at, name)| {
                        let headed = at == 0 && head_moved && !to.scope.is_root();
                        let known = if headed { &to.scope } else { &from.scope };
                        written(&known.segments()[at])
                            .eq_ignore_ascii_case(&written(&argument[name.clone()]))
                    })
            });
            if let Some((from, to)) = inside {
                if to.scope.is_root() {
                    // It became a global, which no scope leads to.
                    edits.push((range, to.leaf.clone()));
                    continue;
                }
                for (at, name) in names.iter().enumerate().skip(first) {
                    let (old, new) = (&from.scope.segments()[at], &to.scope.segments()[at]);
                    if old != new {
                        edits.push((
                            range.start + name.start..range.start + name.end,
                            written(new),
                        ));
                    }
                }
                edits.push((range.start + start..range.end, to.leaf.clone()));
                continue;
            }
        }
        let element = (call == ProbeCall::Current).then(|| names.len() - 1);
        let moves = |(from, to): &&(InstancePath, InstancePath)| {
            let depth = from.depth();
            (first + 1..=names.len()).contains(&depth)
                && names.iter().take(depth).enumerate().all(|(at, name)| {
                    let name = &argument[name.clone()];
                    let known = if at == 0 && head_moved { to } else { from };
                    let known = known.segments()[at].as_str();
                    if element == Some(at) {
                        known.eq_ignore_ascii_case(name)
                    } else {
                        written(known).eq_ignore_ascii_case(&written(name))
                    }
                })
        };
        let Some((from, to)) = paths
            .instances
            .iter()
            .filter(moves)
            .max_by_key(|(from, _)| from.depth())
        else {
            continue;
        };
        for (at, name) in names.iter().enumerate().take(from.depth()).skip(first) {
            let (old, new) = (&from.segments()[at], &to.segments()[at]);
            if old != new {
                let new = if element == Some(at) {
                    new.clone()
                } else {
                    written(new)
                };
                edits.push((range.start + name.start..range.start + name.end, new));
            }
        }
    }
    spliced(expression, edits)
}

#[cfg(test)]
mod tests {
    use rspice_vocabulary::hierarchy_path::ProbeTarget;

    use super::*;

    /// Two names trade places, a name inside a longer one stays, and what is
    /// no probe of the sheet's own part stays as it is written.
    #[test]
    fn renamed_parts_and_nets_are_renamed_together_and_nothing_else_is() {
        let mut names = WrittenNames::default();
        names.rename_element("V1", "V2");
        names.rename_element("v2", "V1");
        names.rename_element("Xamp", "Xbuf");
        names.rename_net("out", "load");
        for (input, expected) in [
            ("V=I(V1)*2-i( v2 )", "V=I(V2)*2-i( V1 )"),
            ("I(V11)+V1*I(V1)", "I(V11)+V1*I(V2)"),
            ("V(out,n1)*V(Xamp.out)", "V(load,n1)*V(Xbuf.out)"),
            ("I(xamp:V1)", "I(Xbuf:V1)"),
        ] {
            assert_eq!(
                names.carried_into(input).as_deref(),
                Some(expected),
                "{input}"
            );
        }
        for input in ["V(V1)", "I(out)", "\"I(V1)\"", "pow(V1,2)", "R=1k"] {
            assert_eq!(names.carried_into(input), None, "{input}");
        }
        assert_eq!(names.unread_in("V=2*I(V1"), Some("I(V1"));
        assert_eq!(names.unread_in("V=2*I(V7"), None);
    }

    /// A part renamed inside a cell is renamed where a sheet above reads it,
    /// through the new name of the instance on the way.
    #[test]
    fn a_part_inside_a_cell_is_followed_from_the_sheets_above() {
        let paths = [
            ("/amp", "/buf"),
            ("/buf", "/amp"),
            ("/amp/V1", "/buf/V5"),
            ("/X3/X4", "/X3/X9"),
            ("/X3/X4/R1", "/X3/X9/R2"),
        ]
        .map(|(from, to)| {
            (
                InstancePath::parse(from).expect("path"),
                InstancePath::parse(to).expect("path"),
            )
        });
        let mut paths = PathMappings::from(paths.to_vec());
        let net = |path: &str| ProbeTarget::parse(path).expect("path");
        paths.nets = vec![
            (net("out"), net("load")),
            (net("/amp/mid"), net("/buf/tap")),
            (net("/X3/X4/n2"), net("/X3/X9/n7")),
        ];
        for (input, expected) in [
            ("I(Xbuf.V1)", Some("I(Xbuf.V5)")),
            ("I(Xamp.V1)", None),
            ("I(X3.X4.R1)+V(x3:x4:n1)", Some("I(X3.X9.R2)+V(x3:X9:n1)")),
            ("V(X3.X4)+I(V1)", None),
            ("V(OUT,mid)*2", Some("V(load,mid)*2")),
            ("V(Xbuf.mid)-V(Xamp.mid)", Some("V(Xbuf.tap)-V(Xamp.mid)")),
            ("V(X3.X4.n2)", Some("V(X3.X9.n7)")),
        ] {
            assert_eq!(
                remap_written_paths(input, &paths).as_deref(),
                expected,
                "{input}"
            );
        }
        for (name, expected) in [
            ("out", Some("load")),
            ("Xamp.mid", Some("Xbuf.tap")),
            ("Xamp.in", Some("Xbuf.in")),
            ("Xbuf.mid", Some("Xamp.mid")),
            ("in", None),
        ] {
            assert_eq!(moved_node(name, &paths).as_deref(), expected, "{name}");
        }
        assert!(reads_inside_a_cell("2*V(X3.n)") && !reads_inside_a_cell("V(n)*1.5"));
    }
}
