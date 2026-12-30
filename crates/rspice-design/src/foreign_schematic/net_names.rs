//! Net names a source program takes and a netlist cannot hold.
//!
//! KiCad letters an active-low net `~{RESET}`, and any of the programs may
//! keep a bracket or a quote in a name. Such a name would end the netlist
//! line it stands on, so an import gives the net one a line can hold,
//! wherever the drawing writes it, and the report says so.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rspice_core_base::naming::is_node_name_character;

use super::{ForeignSchematic, ForeignTextKind};
use crate::schematic::{document_policy::NetNamingPolicy, net_label::NetLabel};

/// `name` as a netlist can hold it. The same name comes out the same in
/// every drawing, so a block's pin keeps the name of the net inside it.
pub(super) fn held_name(name: &str) -> String {
    let held =
        |name: &str| NetLabel::validate_name(name, NetNamingPolicy::SpiceCompatibleRelaxed).is_ok();
    if name.is_empty() || held(name) {
        return name.to_owned();
    }
    let mut written = plain_text(name)
        .chars()
        .map(|character| {
            if is_node_name_character(character) {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if !held(&written) {
        written = written.replace(['[', ']', '<', '>'], "_");
    }
    if !held(&written) {
        // It starts a comment there.
        written.insert(0, '_');
    }
    written
}

/// `name` without KiCad's lettering marks: what stands under a bar,
/// `~{RESET}`, is the active-low `RESET_N`; raised and lowered letters,
/// `V_{OUT}`, are letters.
fn plain_text(name: &str) -> String {
    let mut text = name.to_owned();
    // From the last mark on, so that one inside another goes first.
    loop {
        let mark = (text.match_indices(['~', '_', '^']).rev())
            .map(|(at, _)| at)
            .find(|at| text[at + 1..].starts_with('{') && text[at + 1..].contains('}'));
        let Some(mark) = mark else {
            return text;
        };
        let open = mark + 1;
        let close = open + text[open..].find('}').expect("a mark closes");
        let inner = &text[open + 1..close];
        let plain = if text[mark..].starts_with('~') && !inner.is_empty() {
            format!("{inner}_N")
        } else {
            inner.to_owned()
        };
        text.replace_range(mark..=close, &plain);
    }
}

/// `drawing` with every net name a netlist cannot hold changed, in its
/// flags, its parts and what they and its directives read, and what the
/// report says of it; two nets the drawing keeps apart stay apart.
pub(super) fn with_held_names(
    drawing: &ForeignSchematic,
) -> (Cow<'_, ForeignSchematic>, Option<String>) {
    let mut names = drawing
        .flags
        .iter()
        .map(|flag| flag.name.as_str())
        .chain(drawing.wire_nets.iter().map(String::as_str))
        .chain(drawing.symbols.iter().flat_map(|symbol| {
            let pins = symbol.embedded.iter().flat_map(|symbol| &symbol.pins);
            pins.flat_map(|pin| [&pin.own_net, &pin.default_net])
                .flatten()
                .map(String::as_str)
        }))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    let (kept, changed): (Vec<_>, Vec<_>) =
        names.into_iter().partition(|name| held_name(name) == *name);
    if changed.is_empty() {
        return (Cow::Borrowed(drawing), None);
    }
    let mut taken = kept
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let mut renamed = BTreeMap::<&str, String>::new();
    for name in changed {
        // One net, however its letters are cased.
        let same = (renamed.iter()).find(|(other, _)| other.eq_ignore_ascii_case(name));
        let written = if let Some((_, written)) = same {
            written.clone()
        } else {
            let base = held_name(name);
            let mut written = base.clone();
            let mut next = 2;
            while taken.contains(&written.to_ascii_lowercase()) {
                written = format!("{base}_{next}");
                next += 1;
            }
            taken.push(written.to_ascii_lowercase());
            written
        };
        renamed.insert(name, written);
    }
    let list = (renamed.iter())
        .map(|(from, to)| format!("{from} is {to}"))
        .collect::<Vec<_>>()
        .join(", ");
    let notice = format!(
        "A netlist cannot hold every character of these net names, so the nets were renamed: {list}."
    );
    let mut written = drawing.clone();
    let rename = |name: &mut String| {
        if let Some(to) = renamed.get(name.as_str()) {
            name.clone_from(to);
        }
    };
    for flag in &mut written.flags {
        rename(&mut flag.name);
    }
    written.wire_nets.iter_mut().for_each(rename);
    let reads = |text: &mut String| {
        for (from, to) in &renamed {
            replace_name(text, from, to);
        }
    };
    for text in &mut written.texts {
        if text.kind == ForeignTextKind::Directive {
            reads(&mut text.text);
        }
    }
    for flag in &mut written.data_flags {
        reads(&mut flag.expression);
    }
    for symbol in &mut written.symbols {
        for attribute in &mut symbol.attributes {
            reads(&mut attribute.value);
        }
        for pin in symbol.embedded.iter_mut().flat_map(|own| &mut own.pins) {
            [&mut pin.own_net, &mut pin.default_net]
                .into_iter()
                .flatten()
                .for_each(rename);
        }
    }
    (Cow::Owned(written), Some(notice))
}

/// Put `to` in the place of `from` in `text`, in any case, where it is not
/// part of a longer name.
fn replace_name(text: &mut String, from: &str, to: &str) {
    let word = |character: char| character.is_alphanumeric() || character == '_';
    let folded = from.to_ascii_lowercase();
    let mut start = 0;
    while let Some(found) = text[start..].to_ascii_lowercase().find(&folded) {
        let at = start + found;
        let end = at + from.len();
        let joined = |edge: Option<char>, beside: Option<char>| {
            edge.is_some_and(word) && beside.is_some_and(word)
        };
        if joined(from.chars().next(), text[..at].chars().next_back())
            || joined(from.chars().next_back(), text[end..].chars().next())
        {
            start = end;
            continue;
        }
        text.replace_range(at..end, to);
        start = at + to.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_changed_only_where_a_netlist_cannot_hold_it() {
        for (name, expected) in [
            ("OUT", "OUT"),
            ("~RESET", "~RESET"),
            ("D[3]", "D[3]"),
            ("~{RESET}", "RESET_N"),
            ("~{RD}/~{WR}", "RD_N/WR_N"),
            ("~{D}[7..0]", "D_N[7..0]"),
            ("V_{OUT}", "VOUT"),
            ("~{V_{EN}}", "VEN_N"),
            ("OUT(1)", "OUT_1_"),
            ("a;b", "a_b"),
            ("$N1", "_$N1"),
            ("D[3", "D_3"),
        ] {
            assert_eq!(held_name(name), expected, "{name}");
        }
    }
}
