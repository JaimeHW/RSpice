//! PSpice's digital/analog interface devices, the N and O lines its AtoD and
//! DtoA interface subcircuits are built from (PSpice Reference Guide,
//! "Digital input (N device)" and "Digital output (O device)"):
//!
//! ```text
//! N<name> <interface node> <low level node> <high level node> <DINPUT model>
//! + DGTLNET=<digital net> <I/O model> [IS=<initial state>]
//! O<name> <interface node> <reference node> <DOUTPUT model>
//! + DGTLNET=<digital net> <I/O model>
//! ```
//!
//! ngspice gives `N` to a Verilog-A instance and SPICE gives `O` to a lossless
//! transmission line; a line naming `DGTLNET` is PSpice's device. Each lowers
//! to the code model its card's type names, `dinput` or `doutput`, which
//! reads the card.

use super::*;
use crate::netlist::{ElementProvenance, XspicePort};

/// Whether `line` is a PSpice N or O interface device: one naming the
/// digital net it joins with `DGTLNET`.
pub(super) fn is_pspice_interface_device(line: &str) -> bool {
    split_spice_fields(line)
        .iter()
        .skip(1)
        .any(|field| field.to_ascii_uppercase().starts_with("DGTLNET"))
}

/// Lower one N or O interface device line.
pub(super) fn parse_pspice_interface_device(
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    let fields = coalesce_assignment_fields(split_spice_fields(line));
    let name = fields[0].to_ascii_uppercase();
    let is_input = name.starts_with('N');
    let (kind, model_type, node_count) = if is_input {
        ("N", "DINPUT", 3)
    } else {
        ("O", "DOUTPUT", 2)
    };
    let refuse = |message: String| ParseError::Syntax {
        line: line_num,
        message: format!("PSpice {kind} device '{name}' {message}"),
    };
    let net_at = fields
        .iter()
        .position(|field| field.to_ascii_uppercase().starts_with("DGTLNET="))
        .ok_or_else(|| refuse("needs DGTLNET=<digital net>".to_string()))?;
    if net_at != node_count + 2 {
        return Err(refuse(format!(
            "needs {node_count} nodes and a {model_type} model name before DGTLNET"
        )));
    }
    let net = fields[net_at]["DGTLNET=".len()..].trim();
    if net.is_empty() {
        return Err(refuse(
            "needs a digital net name after DGTLNET=".to_string(),
        ));
    }
    // The I/O model follows the digital net. It names the interface
    // subcircuits a digital device's pins at analog nodes are converted
    // through; an interface device is itself the conversion, so it reads
    // nothing from it.
    if fields
        .get(net_at + 1)
        .is_none_or(|field| field.contains('='))
    {
        return Err(refuse(format!(
            "needs a digital I/O model name after DGTLNET={net}"
        )));
    }
    let mut string_params = Vec::new();
    for field in &fields[net_at + 2..] {
        let (key, value) = field.split_once('=').unwrap_or((field, ""));
        let value = value.trim().trim_matches(['"', '\'']);
        if is_input && key.eq_ignore_ascii_case("IS") && !value.is_empty() {
            string_params.push(("is".to_string(), value.to_string()));
        } else if is_input {
            return Err(refuse(format!(
                "takes only IS=<initial state> after its I/O model, not '{field}'"
            )));
        } else {
            return Err(refuse(format!(
                "takes nothing after its I/O model, not '{field}'"
            )));
        }
    }

    let node = |field: &str| XspicePort::Analog(field.to_ascii_uppercase());
    let digital = XspicePort::Digital(net.to_ascii_uppercase());
    let ports = if is_input {
        vec![
            digital,
            node(&fields[1]),
            node(&fields[2]),
            node(&fields[3]),
        ]
    } else {
        vec![node(&fields[1]), node(&fields[2]), digital]
    };
    elements.push(Element {
        name,
        kind: ElementKind::Xspice {
            model: fields[node_count + 1].to_ascii_uppercase(),
            pspice_u_timing: None,
            ports,
            params: Vec::new(),
            expr_params: Vec::new(),
            string_params,
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: ElementProvenance::Authored,
    });
    Ok(())
}
