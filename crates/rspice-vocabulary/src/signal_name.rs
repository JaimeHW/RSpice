//! How a request names a recorded signal: spelled exactly first, in any case
//! after that.
//!
//! SPICE names have no case, but Verilog-A tells `gm` from `GM`, and a module
//! may declare both: `X1:gm` and `X1:GM` are then two signals of one run.

/// The device and the parameter of a device value's name, `X1:gm` or
/// `@X1[gm]`.
#[must_use]
pub fn device_value(name: &str) -> Option<(&str, &str)> {
    let (device, parameter) = match name.strip_prefix('@') {
        Some(rest) => rest.strip_suffix(']')?.split_once('[')?,
        None if name.contains(['(', '[']) => return None,
        None => name.rsplit_once(':')?,
    };
    (!device.is_empty() && !parameter.is_empty()).then_some((device, parameter))
}

/// The name that tells one signal from another: lower case, save for the
/// parameter of a device value, `x1:GM`.
#[must_use]
pub fn signal_identity(name: &str) -> String {
    let mut identity = name.to_ascii_lowercase();
    if let Some((device, parameter)) = device_value(name) {
        let start = device.len() + 1 + usize::from(name.starts_with('@'));
        identity.replace_range(start..start + parameter.len(), parameter);
    }
    identity
}

/// The one of `signals` that `requested` names: the one spelled so, else one
/// that differs from it in the case of its device alone, else the first that
/// matches in any case.
pub fn find_signal<T>(
    signals: impl IntoIterator<Item = T>,
    name: impl for<'t> Fn(&'t T) -> &'t str,
    requested: &str,
) -> Option<T> {
    let wanted = device_value(requested).map(|(_, parameter)| parameter);
    let (mut same_parameter, mut any_case) = (None, None);
    for signal in signals {
        let known = name(&signal);
        if known == requested {
            return Some(signal);
        }
        if !known.eq_ignore_ascii_case(requested) {
            continue;
        }
        let closest = if wanted.is_some() && device_value(known).map(|(_, own)| own) == wanted {
            &mut same_parameter
        } else {
            &mut any_case
        };
        closest.get_or_insert(signal);
    }
    same_parameter.or(any_case)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'n>(names: &[&'n str], requested: &str) -> Option<&'n str> {
        find_signal(names.iter().copied(), |name| name, requested)
    }

    #[test]
    fn a_signal_is_found_by_its_exact_name_before_any_case() {
        let names = ["V(OUT)", "X1:gm", "X1:GM", "@X1[gm]", "@X1[GM]"];
        assert_eq!(found(&names, "X1:gm"), Some("X1:gm"));
        assert_eq!(found(&names, "X1:GM"), Some("X1:GM"));
        assert_eq!(found(&names, "x1:GM"), Some("X1:GM"));
        assert_eq!(found(&names, "@x1[GM]"), Some("@X1[GM]"));
        assert_eq!(found(&names, "x1:Gm"), Some("X1:gm"));
        assert_eq!(found(&names, "v(out)"), Some("V(OUT)"));
        assert_eq!(found(&names, "v(in)"), None);
    }

    #[test]
    fn only_the_parameter_of_a_device_value_keeps_its_case() {
        assert_eq!(signal_identity("X1:GM"), "x1:GM");
        assert_eq!(signal_identity("@X1.M2[GM]"), "@x1.m2[GM]");
        assert_eq!(signal_identity("V(X1:GM)"), "v(x1:gm)");
        assert_eq!(signal_identity("Out"), "out");
    }
}
