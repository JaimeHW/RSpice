//! Showing what a saved output reads on the drawing: the net or the part of
//! its expression, selected and centred in the cell that draws it.

use rspice_design::connectivity::summary::projection_nets;
use rspice_vocabulary::hierarchy_path::ProbeTarget;

use super::DesignFeature;
use super::navigator::hierarchy_tree::{materialized, open_occurrence_in};
use super::navigator::{select_net, select_placed};
use crate::state::CellViewRef;
use crate::state::workspace::DesignProjection;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::Workspace;

/// Show the net or part the saved output `name` reads, `V(x1.n1)` or
/// `I(R1)`, on the sheet that draws it. An output read inside a block names
/// it by the engine's path through that block, so the canvas first descends
/// to the occurrence the design draws for it. Where the drawing has no one
/// place to show, nothing moves and a notice says why.
pub fn show_saved_output(cx: &mut Cx<'_, DesignFeature>, name: &str, expression: &str) {
    if let Err(why) = show(cx, expression) {
        cx.wb
            .prompt_warning(format!("{name} cannot be shown on the drawing: {why}."));
    }
}

/// What a saved output reads, as the drawing holds it.
enum Drawn {
    Part(u64),
    Nets {
        names: Vec<String>,
        wires: Vec<u64>,
        parts: Vec<u64>,
    },
}

fn show(cx: &mut Cx<'_, DesignFeature>, expression: &str) -> Result<(), String> {
    let target = probe_target(expression).ok_or("it is not one net or part")?;
    let projection = cx
        .model
        .plan_execution_projection()
        .map_err(|error| error.to_string().trim_end_matches('.').to_owned())?;
    let testbench = cx.model.plan_root_reference();
    let content = &cx.model.workspace.content;
    // The occurrence the output is read in, where that is not the one in
    // front.
    let elsewhere = cx
        .model
        .signal_read_outside(Some(&testbench), expression)
        .map(|scope| {
            projection
                .plan()
                .engine_occurrence(&scope)
                .map(|drawn| {
                    (
                        drawn.instance_path().clone(),
                        drawn.resolved_reference().clone(),
                    )
                })
                .ok_or_else(|| {
                    format!("it is read inside {scope}, which this design does not draw")
                })
        })
        .transpose()?;
    let (occurrence, cell_view) = elsewhere.clone().unwrap_or_else(|| {
        (
            content.occurrence_path(),
            content.active_schematic_reference(),
        )
    });
    // Each name is local to the cell once the occurrence's path is off it.
    let local = |address: &str| match ProbeTarget::parse(address) {
        Ok(target) if target.scope.same_engine_scope(&occurrence) => target.leaf,
        _ => address.to_owned(),
    };
    let drawn = match target {
        ProbedObject::Current(device) => {
            Drawn::Part(part_named(&projection, &cell_view, &local(device))?)
        }
        ProbedObject::Voltage { positive, negative } => {
            let nets = projection_nets(
                cx.model.library_manager.catalog(),
                &projection,
                &cell_view.key(),
            );
            let mut names = Vec::new();
            let mut wires = Vec::new();
            let mut parts = Vec::new();
            for wanted in std::iter::once(positive).chain(negative).map(local) {
                let net = nets
                    .iter()
                    .find(|net| net.name.eq_ignore_ascii_case(&wanted))
                    .ok_or_else(|| format!("{} has no net {wanted}", cell_view.cell))?;
                names.push(net.name.clone());
                wires.extend(net.wire_ids.iter().copied());
                parts.extend(net.terminals.iter().map(|terminal| terminal.component_id));
            }
            for ids in [&mut wires, &mut parts] {
                ids.sort_unstable();
                ids.dedup();
            }
            Drawn::Nets {
                names,
                wires,
                parts,
            }
        }
    };
    cx.wb.activate(Workspace::Design);
    if let Some((occurrence, _)) = &elsewhere {
        open_occurrence_in(cx.state, cx.model, cx.wb, cx.runs, &projection, occurrence);
        if cx.model.workspace.content.occurrence_path() != *occurrence {
            return Err(format!("{occurrence} could not be opened"));
        }
    }
    match drawn {
        Drawn::Part(id) => select_placed(cx.state, cx.model, cx.wb, cx.runs, id),
        Drawn::Nets {
            names,
            wires,
            parts,
        } => {
            let names = names.iter().map(String::as_str).collect::<Vec<_>>();
            select_net(cx.state, cx.model, cx.wb, cx.runs, &names, &wires, &parts);
        }
    }
    Ok(())
}

/// The part of `cell_view` called `device`: by the engine's name for it,
/// `RC4` for a resistor drawn C4, or by the drawing's own.
fn part_named(
    projection: &DesignProjection,
    cell_view: &CellViewRef,
    device: &str,
) -> Result<u64, String> {
    materialized(projection, cell_view)
        .and_then(|drawing| {
            drawing.document().components.iter().find(|component| {
                component.name.eq_ignore_ascii_case(device)
                    || component.engine_element_name().eq_ignore_ascii_case(device)
            })
        })
        .map(|component| component.id)
        .ok_or_else(|| format!("{} has no part {device}", cell_view.cell))
}

/// The one net, pair of nets or part a saved output's expression reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbedObject<'a> {
    Voltage {
        positive: &'a str,
        negative: Option<&'a str>,
    },
    Current(&'a str),
}

fn probe_target(expression: &str) -> Option<ProbedObject<'_>> {
    let (function, body) = expression.trim().split_once('(')?;
    let arguments = body
        .strip_suffix(')')?
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>();
    if arguments.iter().any(|argument| argument.is_empty()) {
        return None;
    }
    match (function.trim(), arguments.as_slice()) {
        (function, [positive, negative @ ..])
            if function.eq_ignore_ascii_case("V") && negative.len() <= 1 =>
        {
            Some(ProbedObject::Voltage {
                positive,
                negative: negative.first().copied(),
            })
        }
        (function, [device]) if function.eq_ignore_ascii_case("I") => {
            Some(ProbedObject::Current(device))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expression_of_one_net_two_nets_or_one_part_names_what_to_show() {
        let voltage = |positive, negative| Some(ProbedObject::Voltage { positive, negative });
        assert_eq!(probe_target("V(afe_out)"), voltage("afe_out", None));
        assert_eq!(probe_target(" v(VREF) "), voltage("VREF", None));
        assert_eq!(probe_target("V(out, in)"), voltage("out", Some("in")));
        assert_eq!(probe_target("I(VDD)"), Some(ProbedObject::Current("VDD")));
        assert_eq!(probe_target("gain"), None);
        assert_eq!(probe_target("V(out,)"), None);
    }
}
