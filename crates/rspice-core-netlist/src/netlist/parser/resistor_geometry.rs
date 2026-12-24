//! Diagnostics for model-defined sheet resistors. A symbolic or instance-
//! dependent dimension belongs to elaboration. Never infer an open branch
//! from such a dimension or evaluate a parameter a second time.

use super::*;

fn parameter(values: &[(String, Value)], names: &[&str]) -> Option<Value> {
    values.iter().find_map(|(name, value)| {
        names
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key))
            .then_some(*value)
    })
}

const SQUARES: &[&str] = &["NRS", "NRSQ", "NSQ", "SQUARES"];

pub(super) fn warn_open_widths(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    // Only a positive NARROW on a resistor model can trigger this note.
    // Decks without one never need an element pass or a model index.
    let mut candidates = HashMap::new();
    for (i, model) in state.models.iter().enumerate() {
        poll_parse_abort(abort, i)?;
        if !model.model_type.eq_ignore_ascii_case("R")
            || !model.expr_params.is_empty()
            || !model.string_params.is_empty()
            || parameter(&model.params, &["LEVEL"]).is_some_and(|level| level != 1.0)
            || parameter(&model.params, SQUARES).is_some()
            || !parameter(&model.params, &["RSH", "SHEETRES", "SHEETR"])
                .is_some_and(|rsh| rsh.is_finite() && rsh > 0.0)
        {
            continue;
        }
        if let Some(narrow) = parameter(&model.params, &["NARROW"])
            && narrow.is_finite()
            && narrow > 0.0
        {
            candidates.insert(model.name.as_str(), (model, narrow));
        }
    }
    if candidates.is_empty() {
        return Ok(());
    }
    let xyce = state.params.expression_dialect() == ExpressionDialect::Xyce;
    for (i, element) in state.elements.iter().enumerate() {
        poll_parse_abort(abort, i)?;
        let ElementKind::Resistor {
            value,
            value_expr: None,
            model: Some(name),
            instance_params,
            deferred_params,
        } = &element.kind
        else {
            continue;
        };
        let Some(&(model, narrow)) = candidates.get(name.as_str()) else {
            continue;
        };
        // This is the level-one geometry fallback only. An explicit value
        // or number of squares bypasses it in the resistor resolver.
        if !deferred_params.is_empty()
            || (!value.is_nan()
                && parameter(
                    instance_params,
                    &[crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER],
                )
                .is_none())
            || parameter(instance_params, &["R", "VALUE"]).is_some()
            || parameter(instance_params, SQUARES).is_some()
        {
            continue;
        }
        let Some(width) = parameter(instance_params, &["W", "WIDTH"])
            .or_else(|| parameter(&model.params, &["W", "WIDTH", "DEFW"]))
        else {
            continue;
        };
        let Some(length) = parameter(instance_params, &["L", "LENGTH"])
            .or_else(|| parameter(&model.params, &["L", "LENGTH"]))
        else {
            continue;
        };
        let (correction, short, formula) = if xyce {
            (narrow, narrow, "W - NARROW")
        } else {
            let short = parameter(&model.params, &["SHORT", "DLR"]).unwrap_or(0.0);
            (2.0 * narrow, 2.0 * short, "W - 2*NARROW")
        };
        if width != correction
            || !width.is_finite()
            || !length.is_finite()
            || length == 0.0
            || !short.is_finite()
            || length <= short
        {
            continue;
        }
        let key = crate::netlist::element_origin_key(None, &element.name);
        if let Some(origin) = state.element_origins.get(&key) {
            state.diagnostics.push(ParseDiagnostic::warning_at(
                origin.clone(),
                "resistor-zero-effective-width",
                format!(
                    "Resistor '{}' uses model '{}' with W={width:e} and NARROW={narrow:e}. \
                     {formula} = 0 leaves its DC path open (0 S). For a finite resistance \
                     specify W greater than {correction:e} or give an explicit resistance.",
                    element.name, name
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_effective_width_explains_the_native_open_dc_path_only() {
        let deck = "res_array geometry\n\
            R3 4 0 rmodel1 L=11u W=2u ac=2.5k\n\
            R4 5 0 rmodel1 L=11u W=4u\n\
            R5 6 0 10k rmodel1 L=11u W=2u\n\
            R6 7 0 rmodel1 L=11u W=2u NSQ=2\n\
            .model rmodel1 R RSH=1000 NARROW=1u\n.end\n";
        let netlist = Netlist::parse(deck).unwrap();
        let warnings = netlist
            .diagnostics
            .iter()
            .filter(|d| d.code == "resistor-zero-effective-width")
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1, "{:#?}", netlist.diagnostics);
        let warning = warnings[0];
        assert_eq!(warning.line, 2);
        assert!(
            warning.message.contains("R3")
                && warning.message.contains("W - 2*NARROW = 0")
                && warning.message.contains("open (0 S)")
                && warning.message.contains("W greater than 2e-6"),
            "{warning:?}"
        );
        let xyce =
            Netlist::parse(&deck.replace(".end", ".options rspice_dialect=xyce\n.end")).unwrap();
        assert!(
            xyce.diagnostics
                .iter()
                .all(|d| d.code != "resistor-zero-effective-width")
        );
    }
}
