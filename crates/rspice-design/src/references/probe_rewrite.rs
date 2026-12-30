//! Lossless instance-path edits in V/I calls and terminal-current probes. Arithmetic, function
//! arguments, quoted text outside probes, and unrelated node names stay authored.

use std::ops::Range;

use super::{PathMappings, ProbeTarget};

/// What the arguments of a probe call name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProbeCall {
    /// `V(...)`: nodes.
    Voltage,
    /// `I(...)`: a device.
    Current,
}

/// The probe calls of an expression.
#[derive(Debug, Default)]
pub(super) struct ProbeCalls {
    /// Each argument, without the spaces and the quotes around it.
    pub(super) arguments: Vec<(ProbeCall, Range<usize>)>,
    /// From its name on, each call whose arguments cannot be told: one that
    /// never closes, or that holds another call.
    pub(super) unread: Vec<Range<usize>>,
}

/// Every `V(...)` and `I(...)` call of `expression`. A quoted name outside a
/// call is no probe.
pub(super) fn probe_calls(expression: &str) -> ProbeCalls {
    let mut found = ProbeCalls::default();
    let mut chars = expression.char_indices().peekable();
    while let Some((start, character)) = chars.next() {
        if character == '"' {
            // A quoted signal/alias is not an executable probe call.
            while let Some((_, character)) = chars.next() {
                if character == '\\' {
                    chars.next();
                } else if character == '"' {
                    break;
                }
            }
            continue;
        }
        if !character.is_alphabetic() && character != '_' {
            continue;
        }
        let mut end = start + character.len_utf8();
        while let Some(&(offset, character)) = chars.peek() {
            if !character.is_alphanumeric() && !matches!(character, '_' | '.' | ':') {
                break;
            }
            end = offset + character.len_utf8();
            chars.next();
        }
        let call = match &expression[start..end] {
            name if name.eq_ignore_ascii_case("v") => ProbeCall::Voltage,
            name if name.eq_ignore_ascii_case("i") => ProbeCall::Current,
            _ => continue,
        };
        while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none_or(|(_, c)| *c != '(') {
            continue;
        }
        let (open, _) = chars.next().expect("observed opening parenthesis");
        let mut argument_start = open + 1;
        let mut quoted = false;
        let mut escaped = false;
        let mut closed = false;
        for (offset, character) in chars.by_ref() {
            if escaped {
                escaped = false;
                continue;
            }
            if quoted && character == '\\' {
                escaped = true;
                continue;
            }
            if character == '"' {
                quoted = !quoted;
            } else if !quoted && matches!(character, ',' | ')') {
                found
                    .arguments
                    .push((call, bare(expression, argument_start..offset)));
                argument_start = offset + 1;
                if character == ')' {
                    closed = true;
                    break;
                }
            } else if !quoted && character == '(' {
                // Nested arithmetic is not a valid raw probe argument.
                break;
            }
        }
        if !closed {
            found.unread.push(start..expression.len());
        }
    }
    found
}

/// `range` of `text` without the spaces and then the quotes around it.
fn bare(text: &str, range: Range<usize>) -> Range<usize> {
    let argument = &text[range.clone()];
    let start = range.start + argument.len() - argument.trim_start().len();
    let trimmed = argument.trim();
    let quoted = trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2;
    let edge = usize::from(quoted);
    start + edge..start + trimmed.len() - edge
}

/// `text` with each of `edits`, in order, in the place of its range; `None`
/// where there are none.
pub(super) fn spliced(text: &str, edits: Vec<(Range<usize>, String)>) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    for (range, replacement) in edits {
        result.push_str(&text[copied..range.start]);
        result.push_str(&replacement);
        copied = range.end;
    }
    result.push_str(&text[copied..]);
    Some(result)
}

/// Apply a simultaneous identity map once to each original probe argument: a
/// net by its own new name, and anything else by its instance's.
/// Destinations already include ancestor edits; longest-prefix matching keeps
/// a child rename from being lost when its parent is renamed in the same edit.
pub fn remap_instance_probes_many(
    expression: &str,
    mappings: &PathMappings,
) -> Result<Option<String>, String> {
    if let Some((device, _)) = rspice_vocabulary::raw_probe::device_trace_probe(expression) {
        let start = expression.len() - expression.trim_start().len() + 1;
        let edit = remap_argument(device, mappings, ProbeCall::Current)?
            .map(|replacement| (start..start + device.len(), replacement));
        return Ok(spliced(expression, edit.into_iter().collect()));
    }
    let mut edits = Vec::new();
    for (call, range) in probe_calls(expression).arguments {
        if let Some(replacement) = remap_argument(&expression[range.clone()], mappings, call)? {
            edits.push((range, replacement));
        }
    }
    Ok(spliced(expression, edits))
}

fn remap_argument(
    raw: &str,
    mappings: &PathMappings,
    call: ProbeCall,
) -> Result<Option<String>, String> {
    let current = call == ProbeCall::Current;
    if !current && let Some(net) = mappings.renamed_net(raw) {
        let moved = net.to_string();
        return Ok((moved != raw).then_some(moved));
    }
    let Ok(target) = ProbeTarget::parse(raw) else {
        return Ok(None);
    };
    // A probe in the engine's spelling names its scope by written instance
    // names, `xamp` for a cell drawn `amp`, so the renamed paths are matched
    // by the names the deck writes them under. An element the engine files
    // under its card's keyword, `YMEMRISTOR!MR1`, is the instance after the
    // keyword, and keeps the keyword when it moves.
    let (keyword, element) = match target.leaf.split_once('!') {
        Some((keyword, element)) => (Some(keyword.to_owned()), element),
        None => (None, target.leaf.as_str()),
    };
    let device = current.then(|| target.scope.child(element).ok()).flatten();
    let Some((from, to)) = mappings
        .instances
        .iter()
        .filter(|(from, _)| {
            target.scope.engine_scope_starts_with(from)
                || device
                    .as_ref()
                    .is_some_and(|device| device.same_engine_scope(from))
        })
        .max_by_key(|(from, _)| from.depth())
    else {
        return Ok(None);
    };
    let moved = if let Some(tail) = target.scope.strip_engine_scope_prefix(from) {
        ProbeTarget {
            scope: to.join(&tail).map_err(|error| error.to_string())?,
            leaf: target.leaf,
        }
    } else if current
        && device
            .as_ref()
            .is_some_and(|device| device.same_engine_scope(from))
    {
        let Some((leaf, _)) = to.segments().split_last() else {
            return Err("A device probe cannot be moved onto the design root.".to_owned());
        };
        ProbeTarget {
            scope: to.parent().expect("non-root target"),
            leaf: match keyword {
                Some(keyword) => format!("{keyword}!{leaf}"),
                None => leaf.clone(),
            },
        }
    } else {
        return Ok(None);
    };
    let moved = moved.to_string();
    Ok((moved != raw).then_some(moved))
}

#[cfg(test)]
mod tests {
    use super::super::InstancePath;
    use super::*;

    fn instances(pairs: &[(&str, &str)]) -> PathMappings {
        let path = |text: &str| InstancePath::parse(text).unwrap();
        let pairs = pairs.iter().map(|(from, to)| (path(from), path(to)));
        pairs.collect::<Vec<_>>().into()
    }

    /// A net follows by its own name in its own scope, in either spelling,
    /// even one a scope could be read from; the same name in another cell,
    /// and a part of that name, stay.
    #[test]
    fn a_renamed_net_follows_where_it_is_read_and_nowhere_else() {
        let net = |scope: &str, leaf: &str| ProbeTarget {
            scope: if scope.is_empty() {
                InstancePath::root()
            } else {
                InstancePath::parse(scope).unwrap()
            },
            leaf: leaf.to_owned(),
        };
        let mut mappings = instances(&[("/amp", "/buf")]);
        mappings.nets = vec![
            (net("", "out"), net("", "vout")),
            (net("", "3.3V"), net("", "vdd")),
            (net("/amp", "mid"), net("/buf", "tap")),
        ];
        for (input, expected) in [
            ("V(out)/V(OUT,in)", "V(vout)/V(vout,in)"),
            ("V(3.3V)", "V(vdd)"),
            ("V(/amp/mid)+V(xamp.mid)", "V(/buf/tap)+V(/buf/tap)"),
            ("V(/amp/out)-I(out)", "V(/buf/out)-I(out)"),
        ] {
            assert_eq!(
                remap_instance_probes_many(input, &mappings)
                    .unwrap()
                    .as_deref(),
                Some(expected),
                "{input}"
            );
        }
        for input in ["V(outer)", "V(/X2/out)", "V(mid)", "out*2"] {
            let moved = remap_instance_probes_many(input, &mappings).unwrap();
            assert_eq!(moved, None, "{input}");
        }
        assert_eq!(
            remap_instance_probes_many("V(tap)+V(vout)", &mappings.reversed())
                .unwrap()
                .as_deref(),
            Some("V(tap)+V(out)")
        );
    }

    #[test]
    fn hb_device_current_terminal_probe_follows_device_and_ancestor_renames() {
        let mappings = instances(&[("/X1", "/X9"), ("/X1/M1", "/X9/M2")]);
        assert_eq!(
            remap_instance_probes_many("  @/X1/M1[ig]  ", &mappings)
                .unwrap()
                .as_deref(),
            Some("  @/X9/M2[ig]  ")
        );
        assert_eq!(
            remap_instance_probes_many("@X1.M3[id]", &mappings)
                .unwrap()
                .as_deref(),
            Some("@/X9/M3[id]")
        );
    }

    /// A probe placed on a descended sheet is stored as the engine asks for
    /// it, scoped by written instance names: `xamp` for a cell drawn `amp`.
    /// Renaming the instance moves the probe with it.
    #[test]
    fn a_probe_in_the_engines_spelling_follows_the_instance_it_names() {
        let renamed = [("/amp", "/amp2"), ("/amp/B1", "/amp/B2")];
        assert_eq!(
            remap_instance_probes_many("V(xamp.n1)", &instances(&renamed[..1]))
                .unwrap()
                .as_deref(),
            Some("V(/amp2/n1)")
        );
        assert_eq!(
            remap_instance_probes_many("I(xamp.b1)", &instances(&renamed[1..]))
                .unwrap()
                .as_deref(),
            Some("I(/amp/B2)")
        );
    }

    /// The engine files a memristor under its card's keyword, so its current
    /// probe is `I(YMEMRISTOR!MR1)`. Renaming the memristor renames the
    /// instance after the keyword.
    #[test]
    fn a_keyword_element_probe_follows_the_instance_after_its_keyword() {
        let renamed = [("/MR1", "/MR2"), ("/amp/MR1", "/amp/MR2")];
        assert_eq!(
            remap_instance_probes_many("I(YMEMRISTOR!MR1)", &instances(&renamed[..1]))
                .unwrap()
                .as_deref(),
            Some("I(YMEMRISTOR!MR2)")
        );
        assert_eq!(
            remap_instance_probes_many("I(xamp.ymemristor!mr1)", &instances(&renamed[1..]))
                .unwrap()
                .as_deref(),
            Some("I(/amp/ymemristor!MR2)")
        );
        assert_eq!(
            remap_instance_probes_many("V(YMEMRISTOR!MR1_X)", &instances(&renamed[..1]))
                .unwrap()
                .as_deref(),
            None,
            "a node is not the device"
        );
    }

    #[test]
    fn simultaneous_probe_swaps_and_nested_renames_use_original_arguments_once() {
        let mappings = [
            ("/V1", "/V2"),
            ("/V2", "/V1"),
            ("/X1", "/X9"),
            ("/X1/V1", "/X9/V3"),
        ];
        assert_eq!(
            remap_instance_probes_many(
                "I(V1)-I(V2)+I(/X1/V1)+V(/X1/n)+V(V1)",
                &instances(&mappings)
            )
            .unwrap()
            .as_deref(),
            Some("I(V2)-I(V1)+I(/X9/V3)+V(/X9/n)+V(V1)")
        );
        let reversed = mappings.into_iter().rev().collect::<Vec<_>>();
        let reversed = instances(&reversed);
        assert_eq!(
            remap_instance_probes_many("I(/X1/V1)", &reversed)
                .unwrap()
                .as_deref(),
            Some("I(/X9/V3)")
        );
    }

    #[test]
    fn only_probe_instance_paths_change_and_authored_formatting_survives() {
        let renamed = instances(&[("/X1", "/X9")]);
        for (input, expected) in [
            ("V(/X1/n) - V(/X2/n)", "V(/X9/n) - V(/X2/n)"),
            ("V( /X1/n , /X1/p )", "V( /X9/n , /X9/p )"),
            ("abs(V(/X1/n))", "abs(V(/X9/n))"),
            ("(I(X1) + V(X1)) * 2", "(I(X9) + V(X1)) * 2"),
            ("I ( \"X1\" ) + v(\"x1.n\")", "I ( \"X9\" ) + v(\"/X9/n\")"),
            ("param(X1) + avg(I(X1))", "param(X1) + avg(I(X9))"),
        ] {
            assert_eq!(
                remap_instance_probes_many(input, &renamed)
                    .unwrap()
                    .as_deref(),
                Some(expected),
                "{input}"
            );
        }
        for input in [
            "(1+2)*V(out)",
            "param(X1)",
            "S(X1, X1)",
            "V(X1)",
            "\"I(X1)\"",
            "someI(X1)",
        ] {
            assert_eq!(
                remap_instance_probes_many(input, &renamed).unwrap(),
                None,
                "{input}"
            );
        }
    }
}
