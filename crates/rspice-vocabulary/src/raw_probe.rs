//! Shared physical-reference grammar for authored probes and retained outputs.

use crate::hierarchy_path::ProbeTarget;

/// Quantity identity for a raw probe, including accepted function whitespace.
/// This is a unit projection; argument validation remains in validate_raw_probe.
pub fn raw_probe_unit(expression: &str) -> Option<&'static str> {
    if device_current_probe(expression).is_some() {
        return Some("A");
    }
    let (function, _) = expression.trim().split_once('(')?;
    match function.trim() {
        value if value.eq_ignore_ascii_case("V") => Some("V"),
        value if value.eq_ignore_ascii_case("I") => Some("A"),
        _ => None,
    }
}

pub fn validate_raw_probe(expression: &str) -> Result<(), String> {
    let expression = expression.trim();
    if expression.starts_with('@') {
        return device_trace_probe(expression).map(|_| ()).ok_or_else(|| {
            "device probe must be a terminal current, as @m1[id] is, or a variable of a module instance, as @x1[vdiff] is".to_owned()
        });
    }
    let open = expression
        .find('(')
        .ok_or_else(|| "raw output must use V(node), V(node+, node-), or I(source)".to_owned())?;
    if !expression.ends_with(')') {
        return Err("raw output has an unterminated probe".to_owned());
    }
    let function = expression[..open].trim();
    let arguments = &expression[open + 1..expression.len() - 1];
    let arguments = arguments.split(',').map(str::trim).collect::<Vec<_>>();
    if function.eq_ignore_ascii_case("V") && matches!(arguments.len(), 1 | 2)
        || function.eq_ignore_ascii_case("I") && arguments.len() == 1
    {
        for argument in arguments {
            parse_probe_target(argument).map_err(|error| {
                format!("raw output must use V(node), V(node+, node-), or I(source): {error}")
            })?;
        }
        Ok(())
    } else {
        Err("raw output must use V(node), V(node+, node-), or I(source)".to_owned())
    }
}

/// A terminal-current trace, distinct from a scalar operating-point parameter:
/// a device's terminal current, `@m1[id]`, `@q1[ic]`, and a Verilog-A
/// module's meter on one of its ports, `i` and the port's name, `@x1[iout]`.
pub fn device_current_probe(expression: &str) -> Option<(&str, &str)> {
    let body = expression.trim().strip_prefix('@')?;
    let (device, quantity) = body.strip_suffix(']')?.split_once('[')?;
    parse_probe_target(device).ok()?;
    let terminal = quantity
        .strip_prefix(['i', 'I'])
        .is_some_and(|port| port.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    terminal.then_some((device, quantity))
}

/// A device value the engine records as a trace over a run: a terminal
/// current ([`device_current_probe`]), or a variable of a module instance,
/// `@x1[vdiff]`, which every analysis with an operating state keeps as it
/// keeps the instance's nodes. An instance is an X card, so `@x1.m1[gm]`
/// stays the transistor's operating-point report.
pub fn device_trace_probe(expression: &str) -> Option<(&str, &str)> {
    if let Some(current) = device_current_probe(expression) {
        return Some(current);
    }
    let body = expression.trim().strip_prefix('@')?;
    let (device, quantity) = body.strip_suffix(']')?.split_once('[')?;
    module_variable(device, quantity)
}

/// The name a run gives a module instance's variable, `X1:vdiff`, split into
/// the instance and the variable; `None` for any other name, a node's
/// included.
pub fn module_variable_name(name: &str) -> Option<(&str, &str)> {
    let (instance, variable) = name.trim().rsplit_once(':')?;
    module_variable(instance, variable)
}

/// `instance` is an X card's path and `variable` an identifier.
fn module_variable<'a>(instance: &'a str, variable: &'a str) -> Option<(&'a str, &'a str)> {
    parse_probe_target(instance).ok()?;
    let leaf = instance.rsplit(['.', ':', '/']).next().unwrap_or(instance);
    let mut characters = variable.chars();
    let named = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|rest| rest.is_ascii_alphanumeric() || rest == '_');
    (leaf.starts_with(['x', 'X']) && named).then_some((instance, variable))
}

/// Resolve one probe token — a node, device, or noise-source name, optionally
/// scoped — against the one instance-path grammar.
///
/// Every spelling the grammar reads resolves to the same target: canonical
/// `/X1/net`, and engine `x1.net` and `x1:net`. Resolution is all this does —
/// the persisted expression stays exactly as the project stored it, because a
/// read is not an edit.
///
/// `/` on its own is the design root, which is why a doubled separator is
/// refused here: `//net` would otherwise resolve to a root probe rather than
/// to the empty instance name it actually spells.
pub fn parse_probe_target(value: &str) -> Result<ProbeTarget, String> {
    ProbeTarget::parse(value).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A module's port meter is a terminal current as a transistor's pin is;
    /// a device's other reports are not.
    #[test]
    fn a_module_port_meter_is_a_terminal_current() {
        for current in ["@m1[id]", "@q1[ic]", "@x1[iout]", "@x1.x2[ip]", "@X1[IOUT]"] {
            assert!(device_current_probe(current).is_some(), "{current}");
            assert!(validate_raw_probe(current).is_ok(), "{current}");
            assert_eq!(raw_probe_unit(current), Some("A"), "{current}");
        }
        for other in [
            "@m1[gm]",
            "@x1[vdiff]",
            "@x1[i-out]",
            "@m1[ig]garbage",
            "@x1[]",
        ] {
            assert!(device_current_probe(other).is_none(), "{other}");
        }
    }

    /// A module instance's variable is a trace the run keeps, as its pin
    /// meter is, though no current; a transistor's report stays a report.
    #[test]
    fn a_module_variable_is_a_trace_but_no_current() {
        for variable in ["@x1[vdiff]", "@X1[Vdiff]", "@x1.x2[gm_eff]", "@x1[iout]"] {
            assert!(device_trace_probe(variable).is_some(), "{variable}");
            assert!(validate_raw_probe(variable).is_ok(), "{variable}");
        }
        assert_eq!(raw_probe_unit("@x1[vdiff]"), None);
        for other in ["@m1[gm]", "@x1.m1[gm]", "@x1[]", "@x1[2v]", "@x1[v-diff]"] {
            assert!(device_trace_probe(other).is_none(), "{other}");
            assert!(validate_raw_probe(other).is_err(), "{other}");
        }
        assert_eq!(module_variable_name("X1:vdiff"), Some(("X1", "vdiff")));
        assert_eq!(
            module_variable_name("x1.x2:gm_eff"),
            Some(("x1.x2", "gm_eff"))
        );
        for node in ["out", "X1.mid", "m1:gm", "X1:"] {
            assert_eq!(module_variable_name(node), None, "{node}");
        }
    }
}
