//! Instance cards.
//!
//! Writes one card per placed component, with its terminals in the order
//! its device type requires and its parameter overrides appended.

use super::*;
use rspice_design::parameters::source_value_is_zero_or_blank;
use rspice_design::properties::card_value::with_card_words;
use rspice_design::schematic::component_references::{
    InstanceReference, resolve_instance_reference,
};
use rspice_design::stimulus_library::ownership;

/// The card one independent source emits, without a schematic around it.
///
/// Every surface that wants to know what a placed source *says* — a waveform
/// preview, a stimulus definition's realization line, an adoption dialog's
/// "after" card — comes through here rather than assembling a card of its own,
/// so a preview can never show a waveform the deck would not write. The
/// positional argument lists live in one place and this is that place's front
/// door.
///
/// What comes back is the source's own line. A source carrying parasitics
/// emits companion `R`/`C` elements beside it in a real deck, and those are
/// separate devices with their own cards; a caller showing "the card this
/// instance emits" is showing the source, not the network around it. A source
/// that follows a stimulus is written with its stimulus's drive, read from
/// the library in `source_data`.
///
/// `Err` carries the generator's own refusals, in the words the netlist error
/// list would have used.
pub fn independent_source_card(
    component: &Component,
    node_names: [&str; 2],
    instance_name: &str,
    source_data: NetlistSourceData<'_>,
) -> Result<String, Vec<String>> {
    rspice_design::parameters::validate_parameter_text(&component.params).map_err(|error| {
        vec![format!(
            "{}: invalid parameter text: {error}",
            component.name
        )]
    })?;
    let schematic = SchematicDocument::default();
    let mut generator = NetlistGenerator::new(&schematic, source_data);
    let nodes = [node_names[0].to_owned(), node_names[1].to_owned()];
    let driven = source_data.stimulus_library.driven(component);
    let driven = with_card_words(&driven);
    match generator.generate_independent_source(&driven, &nodes, instance_name) {
        Some(card) if generator.errors.is_empty() => Ok(card),
        _ if generator.errors.is_empty() => Err(vec![format!(
            "{} '{}' emits no source card",
            component.kind.display_name(),
            component.name
        )]),
        _ => Err(generator.errors.iter().map(ToString::to_string).collect()),
    }
}

/// The DC level the card the source `driven` writes states: a DC, AC or
/// noise source's own level, or `DC <level>` ahead of a waveform. A run
/// set's Source or Supply row sets a source by rewriting that level, so it
/// can set only a source that states one.
#[must_use]
pub fn source_card_dc_level(driven: &Component) -> Option<String> {
    let source = rspice_design::stimulus_library::resolved::ResolvedSource::new(driven);
    match driven.kind {
        ComponentType::VoltageSource | ComponentType::CurrentSource => {
            Some(source.primary().to_owned())
        }
        ComponentType::VoltageSourceAc
        | ComponentType::CurrentSourceAc
        | ComponentType::VoltageSourceNoise
        | ComponentType::CurrentSourceNoise => Some(source.field("dc").to_owned()),
        _ => NetlistGenerator::waveform_dc_level(driven.kind, &source.params),
    }
}

/// Whether the card of `driven` states a DC level, [`source_card_dc_level`].
#[must_use]
pub fn source_card_states_dc(driven: &Component) -> bool {
    source_card_dc_level(driven).is_some()
}

/// Whether a run set's Supply row can scale the source `driven`: its card is
/// a DC level, with or without an AC drive, and no waveform.
#[must_use]
pub const fn supply_card_scales(driven: &Component) -> bool {
    matches!(
        driven.kind,
        ComponentType::VoltageSource | ComponentType::VoltageSourceAc
    )
}

impl<'a> NetlistGenerator<'a> {
    pub(super) fn validate_instance_parameters(&mut self) -> bool {
        for component in &self.schematic.components {
            if let Err(error) =
                rspice_design::parameters::validate_parameter_text(&component.params)
            {
                self.refuse(
                    component,
                    format!("{}: invalid parameter text: {error}", component.name),
                );
            }
        }
        self.errors.is_empty()
    }

    pub(super) fn generate_instances(&mut self) {
        // A line a card writes beside itself, such as a sense source or a
        // value parameter, belongs to the cell view and to no component.
        self.lines.set_origin(self.cell_origin());
        self.lines.push("* Circuit netlist".to_string());
        self.core_windings = self.core_winding_turns();

        for component in &self.schematic.components {
            if component.kind == ComponentType::Ground
                || component.kind == ComponentType::CoupledInductor
                || component.kind == ComponentType::Transformer
            {
                // Ground symbol is implicit (node 0)
                continue;
            }

            // A source following a stimulus, or one the test chooses a
            // stimulus for, is written as that stimulus drives it, so a sweep
            // of one of its driven fields writes into that line. A swept part
            // is written with its deck parameter in place of the value it is
            // swept from, and an instance on the way down to one passes that
            // parameter on.
            let stimuli = self.source_data.stimuli();
            let drive = stimuli.drive_of(self.cell_view.as_ref(), component);
            if let Some(defect) = drive.defect(component) {
                self.refuse(component, defect);
                continue;
            }
            let driven = stimuli.driven(self.cell_view.as_ref(), component);
            let swept = self
                .part_sweeps
                .zip(self.cell_view.as_ref())
                .and_then(|(routes, view)| routes.written(view, &driven));
            let line = self
                .generate_instance_line(swept.as_ref().unwrap_or(&driven))
                .map(|mut line| {
                    if component.kind == ComponentType::CellInstance
                        && let Some((routes, view)) = self.part_sweeps.zip(self.cell_view.as_ref())
                    {
                        line.push_str(&routes.passed(view, &component.name));
                    }
                    line
                });
            if let Some(line) = line {
                let nets = std::mem::take(&mut self.card_nets);
                let origin = self.component_origin(component, nets);
                self.lines.push_for(line, origin);
                if let Some(stimulus) = drive.stimulus() {
                    self.lines.push(if drive.is_chosen() {
                        format!(
                            "* {} is driven by stimulus {}, this test's choice",
                            self.instance_name(component),
                            stimulus.name()
                        )
                    } else {
                        format!(
                            "* {} follows stimulus {}",
                            self.instance_name(component),
                            stimulus.name()
                        )
                    });
                }
            }
        }
        self.state_unmodelled_placements();
        self.state_older_models();

        for (component, lines, nets) in self.collect_transformer_lines() {
            let origin = self.component_origin(&component, nets);
            for line in lines {
                self.lines.push_for(line, origin.clone());
            }
        }

        for (component, element, lines) in self.collect_coupling_lines() {
            let origin = match self
                .schematic
                .components
                .iter()
                .find(|candidate| candidate.id == component)
            {
                Some(component) => WrittenLine {
                    element: Some(element),
                    ..self.component_origin(component, Vec::new())
                },
                None => self.cell_origin(),
            };
            for line in lines {
                self.lines.push_for(line, origin.clone());
            }
        }
    }

    /// Generate a single SPICE instance line
    fn generate_instance_line(&mut self, component: &Component) -> Option<String> {
        let component = &*with_card_words(component);
        let terminals = self.component_terminal_positions(component);
        let node_names: Vec<String> = terminals
            .iter()
            .map(|(_, pos)| self.get_node_name(*pos))
            .collect();
        let terminal_points = terminals.iter().map(|(_, pos)| *pos).collect::<Vec<_>>();
        let instance_name = self.instance_name(component);
        self.card_nets.clone_from(&node_names);

        match component.kind {
            // Two-terminal passive components: X name node+ node- value [params]
            // Spectre format: R1 net1 net2 1k m=2 tc1=0.01
            ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor => {
                self.passive_line(component, &node_names, &instance_name)
            }

            // Diode: D name A K model [params], naming the generic junction
            // card when the user has not bound one.
            ComponentType::Diode => {
                let nodes = self.format_nodes(&node_names, 2);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Saturable inductor: L name node+ node- value model, where the
            // model card carries the Jiles-Atherton magnetic-core parameters.
            // The inductance value is mandatory on the core-model path.
            ComponentType::SaturableInductor => {
                let nodes = self.format_nodes(&node_names, 2);
                let value = self.stated_value(component)?;
                let model = self.get_saturable_core_model(component);
                Some(format!("{} {} {} {}", instance_name, nodes, value, model))
            }

            // Independent source properties are editor semantics, not arbitrary
            // instance assignments.  Lower AC excitation, distortion tones, and
            // parasitics to native cards and reject unsupported PAC/XF data
            // before a deck can reach the simulator.
            ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone
            | ComponentType::CurrentSource
            | ComponentType::CurrentSourceAc
            | ComponentType::CurrentSourcePulse
            | ComponentType::CurrentSourceSin
            | ComponentType::CurrentSourcePwl
            | ComponentType::CurrentSourcePwlFile
            | ComponentType::CurrentSourceExp
            | ComponentType::CurrentSourceSffm
            | ComponentType::CurrentSourceAm
            | ComponentType::CurrentSourcePat
            | ComponentType::CurrentSourceNoise
            | ComponentType::CurrentSourceRandom
            | ComponentType::CurrentSourcePrbs
            | ComponentType::CurrentSourceMultiTone => {
                self.generate_independent_source(component, &node_names, &instance_name)
            }
            ComponentType::ElectronicLoad => {
                self.generate_electronic_load(component, &node_names, &instance_name)
            }

            // Behavioral source: B name node+ node- V=<expr> | I=<expr>
            // The value carries the user's expression verbatim
            // (e.g. V=V(a)*sqrt(V(b)) or I=1m+V(in)/100).
            ComponentType::BehavioralSource => {
                let nodes = self.format_nodes(&node_names, 2);
                let expression = component.value.trim();
                let expression = if expression.is_empty() {
                    "V=0"
                } else {
                    expression
                };
                // M, TC1, and TC2 are the only instance parameters a B line
                // accepts; the parser rejects the deck on anything else, so the
                // usual pass-everything-through helper cannot be used here.
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let mut line = format!("{instance_name} {nodes} {expression}");
                for (key, card) in [("m", "M"), ("tc1", "TC1"), ("tc2", "TC2")] {
                    if let Some(value) = params
                        .get(key)
                        .map(|value| value.trim())
                        .filter(|value| !value.is_empty())
                    {
                        line.push_str(&format!(" {card}={value}"));
                    }
                }
                Some(line)
            }

            // Three-terminal BJT: Q name C B E model [params]
            // Spectre format: Q1 coll base emit NPN area=1 m=1
            ComponentType::NpnBjt | ComponentType::PnpBjt => {
                let nodes = self.format_nodes(&node_names, 3);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Four-terminal MOSFET: M name D G S B model [params]
            // Spectre format: M1 drain gate source bulk NMOS w=1u l=180n as=1p ad=1p
            // A model a kit's subcircuit is instead writes the X line the
            // kit's documentation writes, X name D G S B subcircuit [params].
            ComponentType::Nmos | ComponentType::Pmos => {
                let nodes = self.format_nodes(&node_names, 4);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                if let Some(card) = explicit_model.as_deref().and_then(|model| {
                    self.transistor_subcircuit_card(component, model, &nodes, &params_without_model)
                }) {
                    return card;
                }
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Vertical power DMOS: M name D G S B model [params], with a
            // VDMOS model card (the body diode and drift resistance live on
            // the card, not the instance line).
            ComponentType::NVdmos | ComponentType::PVdmos => {
                let nodes = self.format_nodes(&node_names, 4);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Three-terminal JFET: J name D G S model [params]
            // Spectre format: J1 drain gate source NJF area=1 m=1
            ComponentType::Njfet | ComponentType::Pjfet => {
                let nodes = self.format_nodes(&node_names, 3);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Three-terminal MESFET/HFET: Z name D G S model [params].
            // HFET routing comes from the bound model card (NHFET/PHFET
            // type or LEVEL=5/6), not the schematic symbol.
            ComponentType::Nmesfet | ComponentType::Pmesfet => {
                let nodes = self.format_nodes(&node_names, 3);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Four/five-terminal BJT: Q name C B E S [dT] model [params].
            // The thermal variant has no generic card: only a VBIC card with
            // a thermal resistance solves its dT node, so it must be bound.
            ComponentType::NpnBjt4 | ComponentType::PnpBjt4 => {
                let nodes = self.format_nodes(&node_names, 4);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }
            ComponentType::NpnBjt5 | ComponentType::PnpBjt5 => {
                let nodes = self.format_nodes(&node_names, 5);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let params = self.format_params(&params_without_model);
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Five-terminal SOI MOSFET: M name D G S E P model [params],
            // naming the generic partially depleted BSIMSOI card by default.
            // W/L always reach the deck — the BSIMSOI internal geometry
            // defaults do not converge on a bare card.
            ComponentType::NmosSoi | ComponentType::PmosSoi => {
                let nodes = self.format_nodes(&node_names, 5);
                let (explicit_model, params_without_model) =
                    Self::extract_model_override(component);
                let model = self.get_default_device_model(component, explicit_model.as_deref())?;
                let mut params_map =
                    rspice_design::parameters::parse_params_string(&params_without_model);
                params_map
                    .entry("w".to_owned())
                    .or_insert_with(|| "1u".to_owned());
                params_map
                    .entry("l".to_owned())
                    .or_insert_with(|| "180n".to_owned());
                let params = self.format_params(&rspice_design::parameters::format_params_string(
                    &params_map,
                ));
                Some(format!("{} {} {}{}", instance_name, nodes, model, params))
            }

            // Ideal op-amp (3 terminals: in+ in- out) — emitted as a
            // ground-referenced VCVS: E<name> <out> 0 <in+> <in-> <gain>.
            // Output rails cannot ride on an E card, so a limited op-amp
            // becomes the behavioral form instead, exactly as the VCVS does.
            ComponentType::OpAmp => self.generate_op_amp(component, &node_names, &instance_name),

            // Controlled sources (4 terminals: + - control+ control-)
            // Linear E/G cards do not accept arbitrary instance assignments.
            // Lower the editor's multiplier, polynomial, and output limits to
            // an exact linear expression or a behavioral source instead of
            // appending invalid `m=`, `poly=`, `vmax=`, ... tokens.
            ComponentType::Vcvs | ComponentType::Vccs => {
                self.generate_voltage_controlled_source(component, &node_names, &instance_name)
            }

            // Current-controlled sources: SPICE H/F take a controlling
            // V-source NAME, not a node pair. The schematic's control pins
            // stay wired as a current path through a synthesized 0 V sense
            // source, exactly like the current-sensing terminals on
            // commercial CCVS/CCCS symbols.
            ComponentType::Ccvs | ComponentType::Cccs => {
                if node_names.len() < 4 {
                    self.refuse(
                        component,
                        format!(
                            "{} '{}' is missing control terminals",
                            component.kind.display_name(),
                            component.name
                        ),
                    );
                    return None;
                }
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let sense_name = match component.sense_source_name() {
                    Some(sense_name) => {
                        self.lines.push(format!(
                            "{} {} {} 0",
                            sense_name, node_names[2], node_names[3]
                        ));
                        sense_name
                    }
                    // The controlling element is named the way the deck
                    // writes it: a source drawn `sense` is the card `Vsense`,
                    // and another source's sense source is the card the deck
                    // writes for it. A reference nothing here answers to is
                    // written as authored, and the design check refuses it
                    // before a run.
                    None => {
                        let reference = params.get("vref").map_or("", |reference| reference.trim());
                        match resolve_instance_reference(&self.schematic.components, reference) {
                            InstanceReference::Names { card, .. } => card,
                            InstanceReference::Ambiguous(_) | InstanceReference::Unresolved => {
                                reference.to_owned()
                            }
                        }
                    }
                };
                let gain = self.stated_value(component)?;
                let multiplier = params
                    .get("m")
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty() && *value != "1");

                if let Some(lowering) = component.behavioral_lowering() {
                    let current = format!("i({sense_name})");
                    let expression = behavioral_expression(&lowering, &gain, multiplier, &current);
                    let quantity = if component.kind == ComponentType::Ccvs {
                        "V"
                    } else {
                        "I"
                    };
                    Some(format!(
                        "{} {} {} {}={{{}}}",
                        component.written_element_name(),
                        node_names[0],
                        node_names[1],
                        quantity,
                        expression
                    ))
                } else {
                    let gain = multiplier
                        .map(|multiplier| format!("{{({gain})*({multiplier})}}"))
                        .unwrap_or(gain);
                    Some(format!(
                        "{} {} {} {} {}",
                        instance_name, node_names[0], node_names[1], sense_name, gain
                    ))
                }
            }

            // Voltage-controlled switch (4 terminals: 1 2 c+ c-):
            // S name n1 n2 nc+ nc- model, plus a .MODEL <model> SW(...) card
            ComponentType::VSwitch => {
                let nodes = self.format_nodes(&node_names, 4);
                let (explicit_model, _) = Self::extract_model_override(component);
                let model = self.get_switch_model(component, explicit_model.as_deref());
                let params = rspice_design::parameters::parse_params_string(&component.params);
                Some(format!(
                    "{} {} {}{}",
                    instance_name,
                    nodes,
                    model,
                    initial_state(&params)
                ))
            }

            // Xyce expression-controlled generic switch:
            // S name n+ n- model [ON|OFF] CONTROL={expr}.
            ComponentType::GenericSwitch => {
                let nodes = self.format_nodes(&node_names, 2);
                let expression = component.value.trim();
                if expression.is_empty() || expression.chars().any(char::is_control) {
                    self.refuse(
                        component,
                        format!(
                            "Expression switch '{}' requires a single-line control expression",
                            component.name
                        ),
                    );
                    return None;
                }
                let expression = expression
                    .strip_prefix('{')
                    .and_then(|inner| inner.strip_suffix('}'))
                    .unwrap_or(expression)
                    .trim();
                if expression.is_empty() {
                    self.refuse(
                        component,
                        format!(
                            "Expression switch '{}' has an empty control expression",
                            component.name
                        ),
                    );
                    return None;
                }
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let explicit_model = params
                    .get("model")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|model| !model.is_empty());
                let model = self.get_generic_switch_model(component, explicit_model);
                Some(format!(
                    "{} {} {}{} CONTROL={{{}}}",
                    instance_name,
                    nodes,
                    model,
                    initial_state(&params),
                    expression
                ))
            }

            // Current-controlled switch: W name n+ n- <vsrc> model [ON|OFF].
            // The schematic's sense-coil pins become a synthesized 0 V
            // sense source wired in series with the monitored branch —
            // the same pattern as the CCVS/CCCS control terminals.
            ComponentType::ISwitch => {
                if node_names.len() < 4 {
                    self.refuse(
                        component,
                        format!(
                            "I-Switch '{}' is missing its sense-coil terminals",
                            component.name
                        ),
                    );
                    return None;
                }
                let sense_name = component.sense_source_name()?;
                self.lines.push(format!(
                    "{} {} {} 0",
                    sense_name, node_names[2], node_names[3]
                ));
                let (explicit_model, _) = Self::extract_model_override(component);
                let model = self.get_iswitch_model(component, explicit_model.as_deref());
                let params = rspice_design::parameters::parse_params_string(&component.params);
                Some(format!(
                    "{} {} {} {} {}{}",
                    instance_name,
                    node_names[0],
                    node_names[1],
                    sense_name,
                    model,
                    initial_state(&params)
                ))
            }

            // Lossless transmission line (4 terminals: a+ a- b+ b-):
            // T name a+ a- b+ b- Z0=<z0> TD=<td>
            ComponentType::TransmissionLine => {
                let nodes = self.format_nodes(&node_names, 4);
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let z0 = Self::get_param_owned(&params, "z0", "", "50");
                let mut line = format!("{instance_name} {nodes} Z0={z0}");
                // TD and F/NL are alternative specifications of the same line
                // and the engine takes TD as authoritative when both are
                // present. Emitting both would therefore make the reference
                // frequency an input the user can set and the solver ignores,
                // so setting one is what selects it.
                let frequency = params
                    .get("f")
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty());
                if let Some(frequency) = frequency {
                    line.push_str(&format!(" F={frequency}"));
                    if let Some(length) = params
                        .get("nl")
                        .map(|value| value.trim())
                        .filter(|value| !value.is_empty())
                    {
                        line.push_str(&format!(" NL={length}"));
                    }
                } else {
                    line.push_str(&format!(
                        " TD={}",
                        Self::get_param_owned(&params, "td", "", "1n")
                    ));
                }
                Some(line)
            }

            // Lossy transmission line: O name a+ a- b+ b- <model>, with a
            // generated LTRA or TXL card carrying the per-length RLGC data,
            // whichever solves the values.
            ComponentType::LossyTransmissionLine => {
                let nodes = self.format_nodes(&node_names, 4);
                let (explicit_model, _) = Self::extract_model_override(component);
                let model = self.get_lossy_tline_model(component, explicit_model.as_deref())?;
                Some(format!("{} {} {}", instance_name, nodes, model))
            }

            // Coupled transmission line: P name a1 a2 ar b1 b2 br <model>.
            // The CPL card carries upper-triangle RLGC matrices plus the
            // physical length.
            ComponentType::CoupledTransmissionLine => {
                let nodes = self.format_nodes(&node_names, 6);
                let (explicit_model, _) = Self::extract_model_override(component);
                let model = self.get_cpl_model(component, explicit_model.as_deref());
                Some(format!("{} {} {}", instance_name, nodes, model))
            }

            // Memristor: YMEMRISTOR <name> n+ n- <model> (Xyce element;
            // the TEAM LEVEL=2 card is the executable default). The keyword
            // is the type's own, which is also how the engine names the
            // element (`YMEMRISTOR!<name>`) to every probe.
            ComponentType::Memristor => {
                let keyword = component.kind.element_keyword()?;
                let nodes = self.format_nodes(&node_names, 2);
                let (explicit_model, _) = Self::extract_model_override(component);
                let model = self.get_memristor_model(component, explicit_model.as_deref());
                // IVRELATION is the memristor's only instance parameter; every
                // other field it exposes belongs on the model card.
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let iv_relation = params
                    .get("ivrelation")
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty() && *value != "0")
                    .map(|value| format!(" IVRELATION={value}"))
                    .unwrap_or_default();
                Some(format!(
                    "{keyword} {instance_name} {nodes} {model}{iv_relation}"
                ))
            }

            // Loop probe: V name n+ n- 0.
            //
            // The zero is written here rather than read from the instance
            // because it is not a setting. `.STB` refuses a probe with any
            // other DC value, so a probe that could carry one would only be
            // able to describe a run the engine will not perform; the element
            // is a short that the loop gain is measured across.
            ComponentType::LoopProbe => {
                // Both terminals on one conductor is a probe that is not in
                // the loop. The card becomes `V<name> n n 0` — a zero-volt
                // source across a short — which parses, elaborates, and
                // reports a loop gain measured across nothing. Nothing
                // downstream catches it: `engine/stb.rs:131` refuses only a
                // grounded probe, and `.STB` has no same-net check at all. So
                // it is refused here, while the drawing is still available to
                // say which probe and what to do about it.
                if let (Some(positive), Some(negative)) = (node_names.first(), node_names.get(1))
                    && positive.eq_ignore_ascii_case(negative)
                {
                    self.refuse(
                        component,
                        format!(
                            "Loop probe '{}' has both terminals on net {positive}, so it is not in \
                         series with the loop and would measure a gain across nothing. Break the \
                         conductor at the point to be opened and place the probe across the cut.",
                            component.name
                        ),
                    );
                    return None;
                }
                Some(format!(
                    "{} {} 0",
                    instance_name,
                    self.format_nodes(&node_names, 2)
                ))
            }

            // Differential loop probe: one 0 V source per half, `<name>_P`
            // across P+/P- and `<name>_N` across N+/N-. A half with both
            // terminals on one net measures across nothing, as above.
            ComponentType::DiffLoopProbe => {
                let halves = rspice_simulation_contract::stb_draft::differential_probe_halves(
                    &instance_name,
                );
                let mut lines = Vec::with_capacity(2);
                for (half, pins) in halves.iter().zip([0usize, 2]) {
                    let (Some(positive), Some(negative)) =
                        (node_names.get(pins), node_names.get(pins + 1))
                    else {
                        return None;
                    };
                    if positive.eq_ignore_ascii_case(negative) {
                        self.refuse(component, format!(
                            "Differential loop probe '{}' has both terminals of its {half} half \
                             on net {positive}, so that half is not in series with the loop. \
                             Break each conductor at the point to be opened and place the probe \
                             across the cuts.",
                            component.name
                        ));
                        return None;
                    }
                    lines.push(format!(
                        "{half} {} 0",
                        self.format_nodes(&node_names[pins..pins + 2], 2)
                    ));
                }
                Some(lines.join("\n"))
            }

            // RF port: P name n+ n- PORT=k Z0=r [DC v] [AC mag]. With no
            // source spec the core lowers it to a Z0 terminator; with one
            // it becomes a Thevenin source behind Z0.
            ComponentType::RfPort => {
                let nodes = self.format_nodes(&node_names, 2);
                let params = rspice_design::parameters::parse_params_string(&component.params);
                let port = Self::get_param_owned(&params, "port", "", "1");
                let z0 = Self::get_param_owned(&params, "z0", "", "50");
                let mut line = format!("{} {} PORT={} Z0={}", instance_name, nodes, port, z0);
                // Large-signal drive. PHASE and FREQ mean nothing without a
                // power to carry, so they ride behind one rather than turning
                // the port into a generator on their own.
                let power = Self::get_param_owned(&params, "pwr", "", "");
                if !power.is_empty() {
                    line.push_str(&format!(" PWR={}", power));
                    for (key, keyword) in [("freq", "FREQ"), ("phase", "PHASE")] {
                        let value = Self::get_param_owned(&params, key, "", "");
                        if !value.is_empty() {
                            line.push_str(&format!(" {keyword}={value}"));
                        }
                    }
                }
                let dc = Self::get_param_owned(&params, "dc", component.value.trim(), "");
                if !dc.is_empty() {
                    line.push_str(&format!(" DC {}", dc));
                }
                let ac = Self::get_param_owned(&params, "ac_mag", "", "");
                if !ac.is_empty() {
                    line.push_str(&format!(" AC {}", ac));
                    // A bare phase has nothing to shift, so it rides only
                    // behind a magnitude.
                    let phase = Self::get_param_owned(&params, "ac_phase", "", "");
                    if !phase.is_empty() {
                        line.push_str(&format!(" {}", phase));
                    }
                }
                Some(line)
            }

            // Ground - handled separately
            ComponentType::Ground => None,
            // Interface ports shape the .SUBCKT header, never instance lines
            ComponentType::Port => None,
            // Transformers are synthesized into winding inductors plus a coupling line.
            ComponentType::Transformer => None,
            // Coupling statements are synthesized in a dedicated validation pass.
            ComponentType::CoupledInductor => None,

            // Generic library/cell/view instance.
            // Emits a standard X-instance referring to the bound master name
            // (Verilog-A module or subcircuit/cell fallback).
            ComponentType::CellInstance => {
                let binding = match self.effective_library_binding(component) {
                    Ok(Some(binding)) => binding.clone(),
                    Ok(None) => {
                        self.refuse(
                            component,
                            format!(
                                "Cell instance '{}' is missing library binding metadata",
                                component.name
                            ),
                        );
                        return None;
                    }
                    Err(error) => {
                        self.refuse(component, error);
                        return None;
                    }
                };

                if binding.is_builtin_converter() {
                    return self.generate_converter_instance(
                        component,
                        &binding,
                        &node_names,
                        &terminal_points,
                        &instance_name,
                    );
                }
                if binding.is_builtin_nport() {
                    return self.generate_nport_instance(
                        component,
                        &binding,
                        &node_names,
                        &instance_name,
                    );
                }
                if binding.is_builtin_functional() {
                    return self.generate_functional_instance(
                        component,
                        &binding,
                        &node_names,
                        &instance_name,
                    );
                }
                if binding.is_generated_veriloga() {
                    let descriptor =
                        match rspice_design::schematic::generated_veriloga_catalog::validate_generated_veriloga_binding(&binding) {
                            Ok(descriptor) => descriptor,
                            Err(error) => {
                                let model = binding.generated_veriloga.as_ref()?;
                                let part = DrawnPart::new(self.cell_view.clone(), component);
                                (self.older_models.entry(model.model_name.clone()))
                                    .or_insert((part, error));
                                return None;
                            }
                        };
                    // A generated Verilog-A module declares scalar terminals, so
                    // its node count is compared against the summed width of
                    // the bound interface rather than its terminal count: a
                    // vector terminal on such a binding is a defect that must
                    // be named as one instead of passing because two lists
                    // happen to be the same length.
                    let bound_nodes = if binding.terminal_order.is_empty() {
                        node_names.len()
                    } else {
                        binding.terminal_node_count()
                    };
                    if bound_nodes != descriptor.terminals.len() {
                        self.refuse(component, format!(
                            "Generated Verilog-A instance '{}' expects {} nodes for model '{}', found {} ({})",
                            component.name,
                            descriptor.terminals.len(),
                            binding.master_name(),
                            bound_nodes,
                            super::vector_nets::width_contributions(&binding.terminal_order)
                        ));
                        return None;
                    }
                    let params = match model_bound_instance_params(&binding, &component.params) {
                        Ok(params) => params,
                        Err(error) => {
                            self.refuse(component, format!(
                                "Generated Verilog-A instance '{}' has invalid parameters: {error}",
                                component.name
                            ));
                            return None;
                        }
                    };
                    return Some(format!(
                        "{} {} {}{}",
                        instance_name,
                        node_names.join(" "),
                        descriptor.model_name,
                        params
                    ));
                }

                // Project cells (no source file) resolve their interface
                // through the workspace hierarchy: the master's port order
                // IS the node order, and its .SUBCKT is emitted alongside.
                let occurrence = match self.child_hierarchy_path(component) {
                    Ok(occurrence) => occurrence,
                    Err(error) => {
                        self.refuse(component, error);
                        return None;
                    }
                };
                let reference = CellViewRef::new(&binding.library, &binding.cell, &binding.view);
                let indexed_master = self
                    .masters
                    .as_ref()
                    .and_then(|masters| masters.occurrence_name(&occurrence))
                    .map(str::to_owned);
                let master_ports: Option<Vec<String>> = if binding.source_path.is_none() {
                    self.hierarchy
                        .and_then(|h| h.schematic_master_for_binding(&binding))
                        .map(|master| {
                            master
                                .interface_ports()
                                .into_iter()
                                .map(|port| port.name)
                                .collect()
                        })
                } else {
                    None
                };

                // A project cell must resolve to a master — otherwise the
                // X line would reference a definition nobody emits. The
                // definition pass is the one authority on the masters it
                // generates, so this reports only what it never saw; a
                // template-bound or built-in binding names an engine module
                // the pass never claimed, and is judged here as before.
                if binding.source_path.is_none() && indexed_master.is_none() {
                    if self.masters.is_some()
                        && binding.netlist_template.is_none()
                        && !binding.is_executable_builtin()
                    {
                        return None;
                    }
                    // A template-bound binding that states its own terminal
                    // order writes its whole card itself and needs no master.
                    let self_described =
                        binding.netlist_template.is_some() && !binding.terminal_order.is_empty();
                    if master_ports.is_none() && !self_described {
                        let defect = NetlistDefect::MissingMaster {
                            occurrence,
                            master: reference,
                        };
                        let part = DrawnPart::new(self.cell_view.clone(), component);
                        self.record_defect(Some(part), defect);
                        return None;
                    }
                }

                let terminal_order: &[String] = if !binding.terminal_order.is_empty() {
                    &binding.terminal_order
                } else if let Some(ports) = master_ports.as_deref() {
                    ports
                } else {
                    self.refuse(component, format!(
                        "Cell instance '{}' ({}/{}/{}) is missing terminal order metadata (netlist.ports/netlist.terminals)",
                        component.name, binding.library, binding.cell, binding.view
                    ));
                    return None;
                };

                // Stale binding: the master's interface changed after this
                // instance was placed. Pin positions no longer correspond, so
                // this is a hard stop rather than a guess — and it is checked
                // exactly once, here or in the definition pass, never twice.
                if let Some(ports) = master_ports.as_deref()
                    && self.masters.is_none()
                    && let Err(defect) = validate_occurrence_interface(
                        ports,
                        &occurrence,
                        &reference,
                        &binding.terminal_order,
                    )
                {
                    let part = DrawnPart::new(self.cell_view.clone(), component);
                    self.record_defect(Some(part), *defect);
                    return None;
                }

                // A configuration may run another cell in this placement's
                // place. Its terminals meet the drawn pins by name, never by
                // position, so the drawing's points are laid out in its order.
                let retargeted = component.library_cell.as_ref().is_some_and(|placed| {
                    !placed.library.eq_ignore_ascii_case(&binding.library)
                        || !placed.cell.eq_ignore_ascii_case(&binding.cell)
                });
                if retargeted {
                    let node_names = match self.retargeted_terminal_nodes(
                        &terminals,
                        terminal_order,
                        &instance_name,
                    ) {
                        Ok(nodes) => nodes,
                        Err(pin) => {
                            self.refuse(component, format!(
                                "Cell instance '{}' is bound to {}/{}/{}, which has no pin {pin}",
                                component.name, binding.library, binding.cell, binding.view
                            ));
                            return None;
                        }
                    };
                    self.card_nets.clone_from(&node_names);
                    return self.cell_instance_card(
                        component,
                        &binding,
                        &instance_name,
                        &node_names,
                        indexed_master,
                    );
                }

                // The interface names the conductors and the drawing supplies
                // one point per interface terminal, so the two agree exactly
                // when they carry the same number of terminals — the widths
                // then follow, because both sides read them off the same names.
                // The message still states the node sum and what each vector
                // contributed: a four-node difference between a five-terminal
                // and a four-terminal interface is otherwise unreadable.
                if terminal_points.len() != terminal_order.len() {
                    let declared_nodes: usize = terminal_order
                        .iter()
                        .map(|terminal| rspice_design::schematic::bus::declared_width(terminal))
                        .sum();
                    self.refuse(component, format!(
                        "Cell instance '{}' ({}/{}/{}) terminal mismatch: the schematic draws {} terminals but the interface declares {} terminals carrying {} nodes ({})",
                        component.name,
                        binding.library,
                        binding.cell,
                        binding.view,
                        terminal_points.len(),
                        terminal_order.len(),
                        declared_nodes,
                        super::vector_nets::width_contributions(terminal_order)
                    ));
                    return None;
                }

                // One drawn terminal may carry many conductors, so the emitted
                // node list is per conductor from here on.
                let node_names = self.vector_terminal_nodes(terminal_order, &terminal_points);
                self.card_nets.clone_from(&node_names);

                self.cell_instance_card(
                    component,
                    &binding,
                    &instance_name,
                    &node_names,
                    indexed_master,
                )
            }
        }
    }

    /// A functional part's card: an X line naming its functional-library
    /// subcircuit, which the engine resolves with no include, or the older
    /// text of it the placement keeps.
    fn generate_functional_instance(
        &mut self,
        component: &Component,
        binding: &rspice_design::schematic::component::LibraryCellInstance,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        use rspice_design::schematic::functional_catalog::{
            deck_device, deck_subcircuit, functional_card_nodes, functional_card_parameters,
            grounded_inputs, validate_builtin_functional_binding,
        };
        let descriptor = match validate_builtin_functional_binding(binding) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.refuse(
                    component,
                    format!(
                        "Functional part '{}' is not executable: {error}",
                        component.name
                    ),
                );
                return None;
            }
        };
        // An input wired to ground reads 0 V through a node of its own held
        // there, because the part's devices ignore an input on node 0.
        let mut node_names = node_names.to_vec();
        let grounded = grounded_inputs(descriptor, binding, &node_names);
        let ground = format!("__rspice_part_{}_ground", component.id);
        for index in &grounded {
            node_names[*index] = ground.clone();
        }
        let nodes = match functional_card_nodes(descriptor, binding, &node_names) {
            Ok(nodes) => nodes,
            Err(error) => {
                self.refuse(
                    component,
                    format!(
                        "Functional part '{}' is not executable: {error}",
                        component.name
                    ),
                );
                return None;
            }
        };
        let params = match functional_card_parameters(descriptor, binding, &component.params) {
            Ok(params) => params,
            Err(error) => {
                self.refuse(
                    component,
                    format!(
                        "Functional part '{}' has invalid parameters: {error}",
                        component.name
                    ),
                );
                return None;
            }
        };
        // A placement that keeps older text than this build's library writes
        // runs that text, defined in the deck under a name of its own.
        let (mut subcircuit, block) = deck_subcircuit(descriptor, binding, &component.params);
        if let Some(block) = block {
            self.kept_parts.entry(subcircuit.clone()).or_insert(block);
        }
        if let Some(name) = binding.functional_device() {
            let named = rspice_design::parameters::parse_params_string(&component.params)
                .remove("model_library")
                .filter(|library| !library.trim().is_empty());
            let files = self.source_data.model_definitions;
            let of_a_file =
                files.is_some_and(|files| files.has_card(name, named.as_deref().map(str::trim)));
            // The deck gives the name to one thing. Where that is another
            // than the device's card, the card goes in under its own name.
            let taken = files.is_some_and(|files| {
                files.has_card(name, None)
                    || files
                        .subcircuit_names()
                        .contains(&name.to_ascii_lowercase())
            }) || (self.masters.as_ref())
                .is_some_and(|masters| masters.names_one(name));
            let ships = rspice_core::builtin_lib::parts::named_part(name).is_some();
            if of_a_file {
                name.clone_into(&mut subcircuit);
            } else if ships && binding.device_card().is_none() {
                self.refuse(
                    component,
                    format!(
                        "{} is {} {}, and the RSpice library's {name} is not one.",
                        component.name,
                        rspice_design::schematic::component_palette::indefinite_article(
                            descriptor.display_name
                        ),
                        descriptor.display_name
                    ),
                );
                return None;
            } else if let Some((device, card)) = deck_device(binding, &subcircuit, taken) {
                if let Some(card) = card {
                    self.kept_parts.entry(device.clone()).or_insert(card);
                }
                subcircuit = device;
            }
        }
        if let Some(source) = component.ground_source_name()
            && !grounded.is_empty()
        {
            self.lines.push(format!("{source} {ground} 0 0"));
        }
        Some(format!(
            "{instance_name} {} {subcircuit}{params}",
            nodes.join(" ")
        ))
    }

    /// Parameter text for a subcircuit cell instance.
    ///
    /// A master that declares a parameter contract emits exactly the declared
    /// keys in declared order, so an override the `.SUBCKT` never formalized
    /// blocks the deck instead of arriving as a formal parameter nothing
    /// reads. A master that declares nothing keeps the historical
    /// pass-through and says once, per instance, that nothing checked it.
    /// `m` is never parameter text here: on an X line it is the physical
    /// multiplier, which the instance owns as a typed value.
    fn cell_instance_parameters(
        &mut self,
        component: &Component,
        binding: &rspice_design::schematic::component::LibraryCellInstance,
    ) -> Result<String, String> {
        if rspice_design::parameters::parse_params_string(&component.params)
            .contains_key(rspice_design::schematic::component::InstanceMultiplicity::PARAMETER_NAME)
        {
            return Err(format!(
                "Cell instance '{}' ({}/{}) has an invalid parameter override: {}",
                component.name,
                binding.library,
                binding.cell,
                rspice_design::schematic::component::InstanceMultiplicity::RESERVED_GUIDANCE
            ));
        }
        if !binding.parameters_declared() {
            if !component.params.trim().is_empty() {
                self.warnings.push(format!(
                    "Cell instance '{}' passes its parameters through unchecked: {}/{} declares no parameter contract",
                    component.name, binding.library, binding.cell
                ));
            }
            return Ok(self.format_params(&component.params));
        }
        model_bound_instance_params(binding, &component.params).map_err(|error| {
            format!(
                "Cell instance '{}' ({}/{}/{}) has invalid typed parameters: {error}",
                component.name, binding.library, binding.cell, binding.view
            )
        })
    }

    /// Emit the ideal op-amp.
    ///
    /// Terminals arrive as in+, in-, out; the card is ground-referenced, so the
    /// output swings against node 0 rather than against a second terminal.
    /// `vmax`/`vmin` are held out of the appended parameter text because an `E`
    /// card has no syntax for them — when either is set the whole device drops
    /// to a behavioral source carrying the clip in its expression.
    fn generate_op_amp(
        &mut self,
        component: &Component,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        if node_names.len() < 3 {
            return None;
        }

        let gain = self.stated_value(component)?;
        let Some(lowering) = component.behavioral_lowering() else {
            let mut params = rspice_design::parameters::parse_params_string(&component.params);
            params.remove("vmax");
            params.remove("vmin");
            let remaining =
                self.format_params(&rspice_design::parameters::format_params_string(&params));
            return Some(format!(
                "{} {} 0 {} {} {}{}",
                instance_name, node_names[2], node_names[0], node_names[1], gain, remaining
            ));
        };

        let control = format!("v({},{})", node_names[0], node_names[1]);
        Some(format!(
            "{} {} 0 V={{{}}}",
            component.written_element_name(),
            node_names[2],
            behavioral_expression(&lowering, &gain, None, &control),
        ))
    }

    fn generate_voltage_controlled_source(
        &mut self,
        component: &Component,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        if node_names.len() < 4 {
            self.refuse(
                component,
                format!(
                    "{} '{}' is missing control terminals",
                    component.kind.display_name(),
                    component.name
                ),
            );
            return None;
        }

        let params = rspice_design::parameters::parse_params_string(&component.params);
        let multiplier = params
            .get("m")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "1");

        // A Laplace or frequency-table source reads its control voltage, the
        // multiplier scaling it, through its transfer function or table.
        let control = format!("V({},{})", node_names[2], node_names[3]);
        let input = multiplier
            .map(|multiplier| format!("({control})*({multiplier})"))
            .unwrap_or_else(|| control.clone());
        if let Some(tail) = rspice_design::schematic::transfer::card_tail(&component.params, &input)
        {
            return Some(format!(
                "{} {} {} {}",
                instance_name, node_names[0], node_names[1], tail
            ));
        }

        let ac_magnitude_key = if component.kind == ComponentType::Vcvs {
            "ac_gain"
        } else {
            "ac_gm"
        };
        let authored_ac_magnitude = params
            .get(ac_magnitude_key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && !matches!(*value, "0" | "0.0"));
        let authored_ac_phase = params
            .get("ac_phase")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && !matches!(*value, "0" | "0.0"));
        if authored_ac_magnitude.is_some() || authored_ac_phase.is_some() {
            self.refuse(component, format!(
                "{} '{}' requests a separate AC gain/phase, but the RSpice controlled-source engine does not yet support AC overrides; clear those fields before simulation",
                component.kind.display_name(),
                component.name
            ));
            return None;
        }

        let gain = self.stated_value(component)?;

        if let Some(lowering) = component.behavioral_lowering() {
            let control = format!("v({},{})", node_names[2], node_names[3]);
            let expression = behavioral_expression(&lowering, &gain, multiplier, &control);
            let quantity = if component.kind == ComponentType::Vcvs {
                "V"
            } else {
                "I"
            };
            return Some(format!(
                "{} {} {} {}={{{}}}",
                component.written_element_name(),
                node_names[0],
                node_names[1],
                quantity,
                expression
            ));
        }

        let effective_gain = multiplier
            .map(|multiplier| format!("{{({gain})*({multiplier})}}"))
            .unwrap_or(gain);
        Some(format!(
            "{} {} {} {} {} {}",
            instance_name,
            node_names[0],
            node_names[1],
            node_names[2],
            node_names[3],
            effective_gain
        ))
    }

    fn generate_independent_source(
        &mut self,
        component: &Component,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        if node_names.len() < 2 {
            self.refuse(
                component,
                format!(
                    "{} '{}' is missing a terminal",
                    component.kind.display_name(),
                    component.name
                ),
            );
            return None;
        }
        // The caller hands over a follower as its stimulus drives it, a part
        // sweep already written into its driven fields; one whose stimulus is
        // gone cannot be written at all.
        if let Some(defect) = self
            .source_data
            .stimulus_library
            .drive_of(component)
            .defect(component)
        {
            self.refuse(component, defect);
            return None;
        }

        let params = rspice_design::parameters::parse_params_string(&component.params);
        let waveform = ownership::family_fields(component.kind);
        let mut unknown = params
            .keys()
            .filter(|name| {
                !waveform.contains(&name.as_str())
                    && !ownership::shared_drive_fields().contains(&name.as_str())
                    && !ownership::source_fields(component.kind).contains(&name.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        unknown.sort();
        if !unknown.is_empty() {
            self.refuse(
                component,
                format!(
                    "{} '{}' has unsupported source parameter(s): {}",
                    component.kind.display_name(),
                    component.name,
                    unknown.join(", ")
                ),
            );
            return None;
        }

        if component.kind.is_pwl_source()
            && let Some(problem) = authored_pwl_table(component, &params)
                .and_then(rspice_design::properties::pwl_table::refusal)
        {
            // The source in plain words, then the table's own sentences: "V1:
            // point 4's time, ...".
            let mut message = problem.message;
            if let Some(first) = message.get(..1).map(str::to_lowercase) {
                message.replace_range(..1, &first);
            }
            self.refuse(component, format!("{}: {message}", component.name));
            return None;
        }
        if component.kind.is_pwl_file_source() {
            if let Some(message) = self.pwl_data_file_defect(component, &params) {
                self.refuse(component, message);
                return None;
            }
            if let Some(notice) = self.pwl_table_notice(component, &params) {
                self.warnings.push(notice);
            }
        }

        let noise_suffix = if params
            .get("isnoisy")
            .is_some_and(|value| source_boolean_is_false(value))
        {
            " NOISY=0"
        } else {
            ""
        };

        // The parasitics are written under the names the design authority
        // gives them, which is what the duplicate check judges.
        let parasitics = component.source_parasitics().unwrap_or_default();
        let mut positive_node = node_names[0].as_str();
        let internal_node;
        if let Some(series) = &parasitics.series_resistance {
            internal_node = format!("__rspice_source_{}_internal", component.id);
            self.lines.push(format!(
                "{} {} {} {}{}",
                series.name, node_names[0], internal_node, series.value, noise_suffix
            ));
            positive_node = &internal_node;
        }

        if params
            .get("rp")
            .is_some_and(|value| !value.trim().is_empty() && source_value_is_zero_or_blank(value))
        {
            self.refuse(
                component,
                format!(
                    "{} '{}' parallel resistance must be positive or blank",
                    component.kind.display_name(),
                    component.name
                ),
            );
            return None;
        }
        if let Some(parallel) = &parasitics.parallel_resistance {
            self.lines.push(format!(
                "{} {} {} {}{}",
                parallel.name, node_names[0], node_names[1], parallel.value, noise_suffix
            ));
        }
        if let Some(parallel) = &parasitics.parallel_capacitance {
            self.lines.push(format!(
                "{} {} {} {}",
                parallel.name, node_names[0], node_names[1], parallel.value
            ));
        }

        let mut specification = self.format_source_value(component);
        if let Some(level) = Self::waveform_dc_level(component.kind, &params) {
            specification = format!("DC {level} {specification}");
        }
        if !matches!(
            component.kind,
            ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc
        ) && (params.contains_key("ac") || params.contains_key("acphase"))
        {
            let magnitude = params
                .get("ac")
                .map(String::as_str)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("0");
            let phase = params
                .get("acphase")
                .map(String::as_str)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("0");
            specification.push_str(&format!(" AC {} {}", magnitude.trim(), phase.trim()));
        }

        // Distortion tones. A zero magnitude is the absence of the tone —
        // `build_distortion_rhs` would fold it into a zero excitation vector
        // and the engine refuses the run — and a phase with no magnitude has
        // nothing to shift, so each annotation rides only behind a non-zero
        // magnitude.
        for (magnitude_key, phase_key, keyword) in [
            ("distof1_mag", "distof1_phase", "DISTOF1"),
            ("distof2_mag", "distof2_phase", "DISTOF2"),
        ] {
            let Some(magnitude) = params
                .get(magnitude_key)
                .map(String::as_str)
                .filter(|value| !source_value_is_zero_or_blank(value))
            else {
                continue;
            };
            let phase = params
                .get(phase_key)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .unwrap_or("0");
            specification.push_str(&format!(" {keyword} {} {}", magnitude.trim(), phase));
        }

        Some(format!(
            "{} {} {} {}",
            instance_name, positive_node, node_names[1], specification
        ))
    }

    /// The card for a cell instance whose nodes are known: named by the
    /// master it resolved to, carrying its parameters.
    fn cell_instance_card(
        &mut self,
        component: &Component,
        binding: &rspice_design::schematic::component::LibraryCellInstance,
        instance_name: &str,
        node_names: &[String],
        indexed_master: Option<String>,
    ) -> Option<String> {
        // A schematic master is named by the deck's one master index —
        // never by the binding, which does not know which of several
        // closures of its cell view this occurrence resolved to. A
        // model-bound master keeps its own engine module name. An
        // instance bound to a model card names the card, which names
        // its module.
        let bound_card = binding
            .model_card
            .as_deref()
            .map(str::trim)
            .filter(|card| !card.is_empty())
            .map(str::to_owned);
        let tolerance_arguments = if bound_card.is_none()
            && let Some(master) = indexed_master.as_deref()
        {
            self.tolerance_arguments(master, component)
        } else {
            String::new()
        };
        let placed_master = indexed_master.clone();
        let subckt_name = bound_card.or(indexed_master).unwrap_or_else(|| {
            binding
                .module_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(binding.cell.as_str())
                .to_owned()
        });
        if subckt_name.is_empty() {
            self.refuse(
                component,
                format!(
                    "Cell instance '{}' ({}/{}/{}) has no netlist master/module name",
                    component.name, binding.library, binding.cell, binding.view
                ),
            );
            return None;
        }

        if let Some(master) = placed_master {
            self.placed_masters
                .push(rspice_design::connectivity::shared_nodes::PlacedMaster {
                    instance: instance_name.to_owned(),
                    master,
                    nodes: node_names.to_vec(),
                });
        }
        let nodes = node_names.join(" ");
        // The instance's multiplicity ends its line, templated or not: on an
        // `X` line `m` means what the subcircuit makes of it, as in ngspice,
        // a multiplier unless the subcircuit declares `m` itself.
        let multiplicity = component
            .multiplicity
            .map(|multiplicity| format!(" m={multiplicity}"))
            .unwrap_or_default();
        if let Some(template) = binding.netlist_template.as_deref() {
            let params =
                match model_bound_instance_params(binding, &component.params) {
                    Ok(params) => params,
                    Err(error) => {
                        self.refuse(component, format!(
                        "Cell instance '{}' ({}/{}/{}) has invalid typed parameters: {error}",
                        component.name, binding.library, binding.cell, binding.view
                    ));
                        return None;
                    }
                };
            match render_model_bound_instance_template(
                template,
                instance_name,
                &nodes,
                &subckt_name,
                &params,
            ) {
                Ok(line) => Some(format!("{line}{tolerance_arguments}{multiplicity}")),
                Err(error) => {
                    self.refuse(component, format!(
                        "Cell instance '{}' ({}/{}/{}) has an invalid netlist template: {error}",
                        component.name, binding.library, binding.cell, binding.view
                    ));
                    None
                }
            }
        } else {
            let params = match self.cell_instance_parameters(component, binding) {
                Ok(params) => params,
                Err(error) => {
                    self.refuse(component, error);
                    return None;
                }
            };
            Some(format!(
                "{instance_name} {nodes} {subckt_name}{params}{tolerance_arguments}{multiplicity}"
            ))
        }
    }

    /// The `X` line of a built-in transistor whose model `model` is a
    /// subcircuit of the test's model files, as a foundry kit's transistors
    /// are, or `None` when it is not one and the transistor is an `M` card.
    ///
    /// The drain, gate, source and bulk go to the subcircuit's pins of those
    /// names, in whatever order it lists them, and in that order to four pins
    /// whose names say nothing. The width, length, fingers and every other
    /// parameter the part sets go on the line as the subcircuit's own
    /// parameters; fingers go as `ng` to a subcircuit that names them so
    /// (IHP's) and has no `nf`. The multiplicity ends the line, meaning what
    /// the subcircuit makes of it, as on every other `X` line. A subcircuit
    /// with other than four pins, one that two sections the test reads
    /// connect differently, or a parameter the subcircuit does not take,
    /// refuses the part by name (`Some(None)`) rather than write a line the
    /// engine would read another way.
    fn transistor_subcircuit_card(
        &mut self,
        component: &Component,
        model: &str,
        nodes: &str,
        params_without_model: &str,
    ) -> Option<Option<String>> {
        let named = rspice_design::parameters::parse_params_string(&component.params)
            .remove("model_library")
            .filter(|library| !library.trim().is_empty());
        let definitions = self
            .source_data
            .model_definitions?
            .subcircuits(model.trim(), named.as_deref().map(str::trim));
        let subcircuit = *definitions.first()?;
        let name = component.name.as_str();
        let Some(connected) = transistor_connections(&subcircuit.ports, nodes) else {
            self.refuse(component, format!(
                "{name} names {}, a subcircuit with {} pins ({}), so its drain, gate, source and \
                 bulk cannot be connected to it. Choose a transistor whose subcircuit has those \
                 four pins.",
                subcircuit.name,
                subcircuit.ports.len(),
                subcircuit.ports.join(", ")
            ));
            return Some(None);
        };
        // Every point of the run set reads this one line, whichever section
        // its model file is read at.
        if let Some(section) = subcircuit.section.as_deref()
            && let Some((other, other_section)) = definitions.iter().find_map(|other| {
                let connects = transistor_connections(&other.ports, nodes);
                (connects.as_deref() != Some(&connected))
                    .then_some((other, other.section.as_deref()?))
            })
        {
            self.refuse(
                component,
                format!(
                    "{name} names {}, whose pins are {} in section {section} and {} in section \
                 {other_section}. The test writes one netlist for every section it reads, so it \
                 cannot connect the transistor for both. Read the two sections in separate tests.",
                    subcircuit.name,
                    subcircuit.ports.join(", "),
                    other.ports.join(", "),
                ),
            );
            return Some(None);
        }
        let takes = |parameter: &str| {
            subcircuit
                .parameter_defaults
                .keys()
                .any(|declared| declared.eq_ignore_ascii_case(parameter))
        };
        let mut params = rspice_design::parameters::parse_params_string(params_without_model);
        let multiplicity = params.remove("m");
        if !takes("nf")
            && takes("ng")
            && let Some(fingers) = params.remove("nf")
        {
            params.insert("ng".to_owned(), fingers);
        }
        if !subcircuit.parameter_defaults.is_empty() {
            let mut refused = params
                .keys()
                .filter(|parameter| !takes(parameter))
                .cloned()
                .collect::<Vec<_>>();
            if !refused.is_empty() {
                refused.sort();
                let mut taken = subcircuit
                    .parameter_defaults
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                taken.sort();
                self.refuse(
                    component,
                    format!(
                        "{name} sets {}, which subcircuit {} does not take. It takes {}.",
                        refused.join(", "),
                        subcircuit.name,
                        taken.join(", ")
                    ),
                );
                return Some(None);
            }
        }
        let instance_name = rspice_vocabulary::hierarchy_path::written_instance_name(
            "X",
            &component.spice_instance_name(),
        );
        let params = self.format_params(&rspice_design::parameters::format_params_string(&params));
        let multiplicity = multiplicity
            .map(|multiplicity| format!(" m={multiplicity}"))
            .unwrap_or_default();
        Some(Some(format!(
            "{instance_name} {connected} {}{params}{multiplicity}",
            subcircuit.name
        )))
    }
}

/// The nets `nodes` of a transistor's drain, gate, source and bulk, in the
/// order a subcircuit with the pins `ports` takes them: at the pins of those
/// names, and as they stand where the names do not say. `None` when the
/// subcircuit has other than four pins.
fn transistor_connections(ports: &[String], nodes: &str) -> Option<String> {
    use rspice_design_model::port::PinRole;

    if ports.len() != 4 {
        return None;
    }
    let roles = rspice_design::pin_roles::infer_pin_roles(ports, None);
    if !rspice_design::symbol_generation::is_transistor_pin_set(&roles) {
        return Some(nodes.to_owned());
    }
    let drawn = nodes.split_whitespace().collect::<Vec<_>>();
    let connected = roles
        .iter()
        .filter_map(|role| {
            let place = [
                PinRole::Drain,
                PinRole::Gate,
                PinRole::Source,
                PinRole::Bulk,
            ]
            .iter()
            .position(|known| known == role)?;
            drawn.get(place).copied()
        })
        .collect::<Vec<_>>();
    Some(connected.join(" "))
}

/// A switch's initial state as its element line carries it after the model:
/// ` ON` or ` OFF` when one is chosen, nothing for auto.
fn initial_state(params: &std::collections::HashMap<String, String>) -> &'static str {
    match params.get("state").map(String::as_str) {
        Some("on") => " ON",
        Some("off") => " OFF",
        _ => "",
    }
}

impl NetlistGenerator<'_> {
    /// The DC level a waveform source writes ahead of its waveform, when one
    /// is set: `DC <level> PULSE(…)`. The operating point reads it; the
    /// transient run starts from the waveform. The DC / AC and noise lines
    /// write their level themselves.
    fn waveform_dc_level(
        kind: ComponentType,
        params: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        if matches!(
            kind,
            ComponentType::VoltageSource
                | ComponentType::CurrentSource
                | ComponentType::VoltageSourceAc
                | ComponentType::CurrentSourceAc
                | ComponentType::VoltageSourceNoise
                | ComponentType::CurrentSourceNoise
        ) {
            return None;
        }
        params
            .get("dc")
            .map(|level| level.trim())
            .filter(|level| !level.is_empty())
            .map(str::to_owned)
    }
}

fn source_boolean_is_false(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// The point list an inline PWL source carries, as its line will write it:
/// the table field, else the primary value. A whole `PWL(...)` literal from an
/// older drawing is written as it stands, and is not read here.
fn authored_pwl_table<'c>(
    component: &'c Component,
    params: &'c std::collections::HashMap<String, String>,
) -> Option<&'c str> {
    let table = params
        .get("pwl_data")
        .filter(|table| !table.is_empty())
        .map_or(component.value.as_str(), String::as_str);
    let literal = rspice_design::properties::pwl_table::tokens(table)
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case("pwl"));
    (!literal && !table.trim().is_empty()).then_some(table)
}

/// The expression a lowered controlled source carries: its polynomial in the
/// controlling quantity, or its gain times it, scaled by the multiplier and
/// clipped to its output limits.
fn behavioral_expression(
    lowering: &rspice_design::schematic::component::BehavioralLowering,
    gain: &str,
    multiplier: Option<&str>,
    control: &str,
) -> String {
    let mut expression = if let Some(coefficients) = lowering.polynomial.as_deref() {
        polynomial_expression(coefficients, control)
    } else {
        format!("({gain})*({control})")
    };
    if let Some(multiplier) = multiplier {
        expression = format!("({multiplier})*({expression})");
    }
    if lowering.upper.is_some() || lowering.lower.is_some() {
        expression = format!(
            "limit({expression},{},{})",
            lowering.lower.as_deref().unwrap_or("-1e308"),
            lowering.upper.as_deref().unwrap_or("1e308")
        );
    }
    expression
}

fn polynomial_expression(coefficients: &str, variable: &str) -> String {
    let coefficients = coefficients
        .split(|character: char| character.is_ascii_whitespace() || character == ',')
        .filter(|coefficient| !coefficient.is_empty())
        .collect::<Vec<_>>();
    if coefficients.is_empty() {
        return "0".to_owned();
    }
    coefficients
        .iter()
        .enumerate()
        .map(|(power, coefficient)| match power {
            0 => format!("({coefficient})"),
            1 => format!("({coefficient})*({variable})"),
            _ => format!("({coefficient})*pow(({variable}),{power})"),
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn render_model_bound_instance_template(
    template: &str,
    reference: &str,
    nodes: &str,
    model: &str,
    params: &str,
) -> Result<String, String> {
    let template = template.trim();
    rspice_model_library::symbol::validate_library_netlist_template(template)?;

    let reference_token = template
        .split_ascii_whitespace()
        .next()
        .ok_or_else(|| "template is empty".to_owned())?;
    let name = if reference_token == "{ref}" {
        reference
    } else {
        let prefix = reference_token
            .strip_suffix("{name}")
            .ok_or_else(|| "template reference token is invalid".to_owned())?;
        let Some(head) = reference.get(..prefix.len()) else {
            return Err(format!(
                "reference `{reference}` does not use prefix `{prefix}`"
            ));
        };
        if !head.eq_ignore_ascii_case(prefix) {
            return Err(format!(
                "reference `{reference}` does not use prefix `{prefix}`"
            ));
        }
        let suffix = &reference[prefix.len()..];
        if suffix.is_empty() {
            return Err(format!(
                "reference `{reference}` has no identifier after prefix `{prefix}`"
            ));
        }
        suffix
    };
    let mut rendered = template
        .replace("{name}", name)
        .replace("{ref}", reference)
        .replace("{nodes}", nodes)
        .replace("{model}", model)
        .replace("{params}", params.trim());
    rendered = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    if rendered.is_empty() {
        return Err("template produced an empty instance line".to_owned());
    }
    if !rendered
        .split_ascii_whitespace()
        .next()
        .is_some_and(|emitted| emitted.eq_ignore_ascii_case(reference))
    {
        return Err("template changed the validated instance reference".to_owned());
    }
    Ok(rendered)
}

/// A list of values is stored quoted, being one value with spaces in it; a
/// deck writes it bare.
fn bare_value_list(value: &str) -> &str {
    let inner = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value);
    if inner.starts_with('[') && inner.ends_with(']') {
        inner
    } else {
        value
    }
}

pub(super) fn model_bound_instance_params(
    binding: &rspice_design::schematic::component::LibraryCellInstance,
    raw: &str,
) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    if raw.chars().any(char::is_control) {
        return Err("parameter text contains a line break or control character".to_owned());
    }
    let parsed = rspice_design::schematic::replacement::parse_replacement_parameters_strict(raw)
        .map_err(|error| error.to_string())?;
    for (key, value) in &parsed {
        if !binding
            .parameter_order
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(key))
        {
            return Err(format!(
                "parameter `{key}` is not declared by {}/{}",
                binding.library, binding.cell
            ));
        }
        if value.is_empty()
            || value.chars().any(char::is_control)
            || value
                .chars()
                .any(|character| matches!(character, ';' | '$' | '#' | '\\'))
        {
            return Err(format!("parameter `{key}` has an unsafe or invalid value"));
        }
    }
    let formatted = binding
        .parameter_order
        .iter()
        .filter_map(|key| {
            parsed
                .iter()
                .find(|(parsed_key, _)| parsed_key.eq_ignore_ascii_case(key))
                .map(|(_, value)| format!("{key}={}", bare_value_list(value)))
        })
        .collect::<Vec<_>>()
        .join(" ");
    if formatted.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(" {formatted}"))
    }
}

#[cfg(all(test, feature = "generated-veriloga-catalog"))]
mod generated_veriloga_netlist_tests {
    use crate::netlist_gen::generate_netlist;
    use rspice_core::engine::{Engine, SimulationConfig};
    use rspice_core::netlist::Netlist;
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::generated_veriloga_catalog::{
        generated_veriloga_devices, generated_veriloga_library_binding,
    };
    use rspice_design::schematic::owned::Schematic;
    use rspice_design_model::Point;

    #[test]
    fn exact_generated_binding_netlists_and_routes_to_the_compiled_engine() {
        let descriptor = generated_veriloga_devices()
            .iter()
            .find(|descriptor| descriptor.model_name.eq_ignore_ascii_case("r2_cmc"))
            .expect("the shipped R2 CMC model is compiled");
        let binding = generated_veriloga_library_binding(descriptor).expect("valid binding");
        let component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding)
            .with_name_value("X1", descriptor.model_name);
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(component);

        let generated = generate_netlist(&schematic);
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        let instance_line = generated
            .netlist
            .lines()
            .find(|line| line.starts_with("X1 "))
            .expect("generated instance line");
        assert_eq!(
            instance_line.split_whitespace().count(),
            descriptor.terminals.len() + 2,
            "{instance_line}"
        );
        assert!(instance_line.ends_with(descriptor.model_name));

        let parsed = Netlist::parse(&generated.netlist).expect("generated deck parses");
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&parsed)
            .expect("generated deck builds");
        assert!(circuit.has_generated_veriloga_devices());
    }
}

#[cfg(test)]
mod model_bound_template_tests {
    use super::{model_bound_instance_params, render_model_bound_instance_template};
    use crate::netlist_gen::NetlistGenerator;
    use rspice_design::schematic::component::{Component, LibraryCellInstance};
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design_model::Point;

    #[test]
    fn renders_primitive_model_instance_without_an_x_prefix() {
        let line = render_model_bound_instance_template(
            "M{name} {nodes} {model} {params}",
            "M7",
            "drain gate source bulk",
            "nmos_18",
            " w=1u l=180n",
        )
        .expect("valid template");

        assert_eq!(line, "M7 drain gate source bulk nmos_18 w=1u l=180n");
        assert_eq!(
            render_model_bound_instance_template(
                "M{name} {nodes} {model}",
                "MFOO",
                "drain gate source bulk",
                "nmos_18",
                "",
            )
            .unwrap(),
            "MFOO drain gate source bulk nmos_18"
        );
    }

    #[test]
    fn rejects_multiline_and_unknown_template_content() {
        assert!(
            render_model_bound_instance_template(
                "M{name} {nodes} {model}\n.include injected.lib",
                "M1",
                "d g s b",
                "nmos",
                "",
            )
            .is_err()
        );
        assert!(
            render_model_bound_instance_template(
                "Q{name} {nodes} {model}",
                "M1",
                "d g s b",
                "nmos",
                "",
            )
            .is_err()
        );
        assert!(
            render_model_bound_instance_template(
                "M{name} {nodes} {model} {unknown}",
                "M1",
                "d g s b",
                "nmos",
                "",
            )
            .is_err()
        );
    }

    #[test]
    fn typed_instance_parameters_are_allowlisted_and_canonicalized() {
        let mut binding = LibraryCellInstance::new("models", "nmos_18", "spice");
        binding.parameter_order = vec!["w".to_owned(), "l".to_owned()];

        assert_eq!(
            model_bound_instance_params(&binding, "w=1u l=180n").unwrap(),
            " w=1u l=180n"
        );
        assert!(model_bound_instance_params(&binding, "w=1u owner=hidden").is_err());
        assert!(model_bound_instance_params(&binding, "w=1u\n.include attack.lib").is_err());
        assert!(model_bound_instance_params(&binding, "w=1u stray").is_err());
        assert!(model_bound_instance_params(&binding, "w=1u W=2u").is_err());
        assert_eq!(
            model_bound_instance_params(&binding, "w={base * 2} l=180n").unwrap(),
            " w={base * 2} l=180n"
        );
    }

    #[test]
    fn model_bound_reference_is_not_reprefixed_as_a_subcircuit() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut binding = LibraryCellInstance::new("models", "nmos_18", "spice");
        binding.netlist_template = Some("M{name} {nodes} {model}".to_owned());
        binding.reference_prefix = Some("M".to_owned());
        let component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding)
            .with_name_value("M17", "nmos_18");

        assert_eq!(generator.instance_name(&component), "M17");
    }
}

#[cfg(test)]
mod cell_instance_parameter_tests {
    use crate::netlist_gen::{NetlistResult, generate_netlist};
    use rspice_design::schematic::component::{
        Component, InstanceMultiplicity, LibraryCellInstance,
    };
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design::schematic::port::{PortDirection, PortSpec};
    use rspice_design_model::Point;

    /// A source-backed cell, so the instance resolves without a workspace
    /// master and the emitted line is decided only by the contract.
    fn amp_binding(contract: &[&str]) -> LibraryCellInstance {
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.source_path = Some(std::path::PathBuf::from("cells/amp.sp"));
        binding.module_name = Some("amp".to_owned());
        binding.bind_interface(&[
            PortSpec {
                name: "in".to_owned(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "out".to_owned(),
                direction: PortDirection::Out,
            },
        ]);
        binding.parameter_order = contract.iter().map(|name| (*name).to_owned()).collect();
        binding
    }

    fn generate(
        contract: &[&str],
        params: &str,
        multiplicity: Option<InstanceMultiplicity>,
    ) -> NetlistResult {
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(amp_binding(contract))
            .with_name_value("X1", "amp");
        component.params = params.to_owned();
        component.multiplicity = multiplicity;
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(component);
        generate_netlist(&schematic)
    }

    /// Every error of `generated`, one to a line.
    fn every_error(generated: &NetlistResult) -> String {
        generated
            .errors
            .iter()
            .map(|error| format!("{error}\n"))
            .collect()
    }

    fn instance_line(generated: &NetlistResult) -> String {
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        generated
            .netlist
            .lines()
            .find(|line| line.starts_with("X1 "))
            .expect("cell instance line")
            .to_owned()
    }

    #[test]
    fn declared_parameters_reach_the_x_line_in_contract_order() {
        let overridden = instance_line(&generate(&["r", "c"], "r=3k", None));
        assert!(overridden.ends_with(" amp r=3k"), "{overridden}");

        let both = instance_line(&generate(&["r", "c"], "c=1p r=3k", None));
        assert!(both.ends_with(" amp r=3k c=1p"), "{both}");

        let none = instance_line(&generate(&["r", "c"], "", None));
        assert!(none.ends_with(" amp"), "{none}");
    }

    #[test]
    fn undeclared_instance_parameter_against_a_contracted_cell_is_an_error() {
        let generated = generate(&["r", "c"], "gain=2", None);

        assert!(
            generated
                .netlist
                .lines()
                .all(|line| !line.starts_with("X1 ")),
            "{}",
            generated.netlist
        );
        let error = every_error(&generated);
        assert!(error.contains("gain"), "{error}");
        assert!(error.contains("work/amp"), "{error}");
    }

    #[test]
    fn typed_multiplicity_emits_m_and_rejects_a_declared_m_parameter() {
        let multiplicity = InstanceMultiplicity::new(4.0).expect("valid multiplicity");
        let bare = instance_line(&generate(&["r", "c"], "", Some(multiplicity)));
        assert!(bare.ends_with(" amp m=4"), "{bare}");

        let with_parameters = instance_line(&generate(&["r", "c"], "r=3k", Some(multiplicity)));
        assert!(
            with_parameters.ends_with(" amp r=3k m=4"),
            "{with_parameters}"
        );

        for contract in [&["r", "c"][..], &[][..]] {
            let refused = generate(contract, "m=2", None);
            let error = every_error(&refused);
            assert!(
                error.contains(InstanceMultiplicity::RESERVED_GUIDANCE),
                "{error}"
            );
        }
    }

    /// A part made by Symbol for subcircuit writes its line from its
    /// template; the instance's multiplicity still ends it, as on every
    /// other cell instance's line.
    #[test]
    fn a_templated_line_ends_with_the_instances_multiplicity() {
        let mut binding = amp_binding(&["r"]);
        binding.netlist_template = Some("X{name} {nodes} {model} {params}".to_owned());
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding)
            .with_name_value("X1", "amp");
        component.params = "r=3k".to_owned();
        component.multiplicity = Some(InstanceMultiplicity::new(2.0).expect("valid multiplicity"));
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(component);
        let line = instance_line(&generate_netlist(&schematic));
        assert!(line.ends_with(" amp r=3k m=2"), "{line}");
    }

    #[test]
    fn a_cell_declaring_no_contract_passes_parameters_through_once_and_says_so() {
        let generated = generate(&[], "gain=2 offset=1m", None);
        let line = instance_line(&generated);

        assert!(line.contains("gain=2"), "{line}");
        assert!(line.contains("offset=1m"), "{line}");
        assert_eq!(
            generated
                .warnings
                .iter()
                .filter(|warning| warning.contains("declares no parameter contract"))
                .count(),
            1,
            "{:?}",
            generated.warnings
        );

        let silent = generate(&[], "", None);
        assert!(
            silent
                .warnings
                .iter()
                .all(|warning| !warning.contains("declares no parameter contract")),
            "{:?}",
            silent.warnings
        );
    }

    /// A module that declares no parameter accepts none: an override left
    /// from before its last parameter was removed is refused, not emitted.
    #[test]
    fn a_cell_declaring_an_empty_contract_refuses_every_parameter() {
        let generate_declared = |params: &str| {
            let mut binding = amp_binding(&[]);
            binding.declare_parameters(Some(Vec::new()));
            let mut component = Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_library_cell(binding)
                .with_name_value("X1", "amp");
            component.params = params.to_owned();
            let mut schematic = Schematic::default();
            schematic.document_mut_for_test().components.push(component);
            generate_netlist(&schematic)
        };

        let refused = generate_declared("gain=2");
        assert!(
            refused.netlist.lines().all(|line| !line.starts_with("X1 ")),
            "{}",
            refused.netlist
        );
        let error = every_error(&refused);
        assert!(
            error.contains("parameter `gain` is not declared by work/amp"),
            "{error}"
        );

        let bare = instance_line(&generate_declared(""));
        assert!(bare.ends_with(" amp"), "{bare}");
    }
}

#[cfg(test)]
mod controlled_source_lowering_tests {
    use crate::netlist_gen::NetlistGenerator;
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design_model::Point;

    fn nodes() -> Vec<String> {
        ["outp", "outn", "inp", "inn"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The op-amp's terminal order is in+, in-, out — the output is last, not
    /// first, because the card is ground-referenced.
    fn op_amp_nodes() -> Vec<String> {
        ["inp", "inn", "out"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// An unlimited op-amp stays a plain `E` card, so the ordinary case costs
    /// no extra unknown and reads the way it always has.
    #[test]
    fn unlimited_op_amp_stays_a_linear_vcvs() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let component =
            Component::new(1, ComponentType::OpAmp, Point::origin()).with_name_value("E1", "100k");

        let line = generator
            .generate_op_amp(&component, &op_amp_nodes(), "E1")
            .expect("op-amp line");

        assert_eq!(line, "E1 out 0 inp inn 100k");
        rspice_core::netlist::parse_netlist(&format!("opamp\n{line}\n.end\n"))
            .expect("ideal op-amp must parse");
    }

    /// Output rails have no `E`-card syntax, so a limited op-amp must drop to
    /// the behavioral form rather than appending `vmax=` to a linear card.
    #[test]
    fn op_amp_output_rails_lower_to_a_behavioral_voltage_source() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::OpAmp, Point::origin()).with_name_value("E4", "100k");
        component.params = "vmax=12 vmin=-12".to_owned();

        let line = generator
            .generate_op_amp(&component, &op_amp_nodes(), "E4")
            .expect("op-amp line");

        assert_eq!(line, "B4 out 0 V={limit((100k)*(v(inp,inn)),-12,12)}");
        rspice_core::netlist::parse_netlist(&format!("opamp\n{line}\n.end\n"))
            .expect("railed op-amp must parse");
    }

    /// A single rail is a legitimate configuration; the other side opens.
    #[test]
    fn a_single_op_amp_rail_leaves_the_other_side_unbounded() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::OpAmp, Point::origin()).with_name_value("E9", "1e5");
        component.params = "vmax=5".to_owned();

        let line = generator
            .generate_op_amp(&component, &op_amp_nodes(), "E9")
            .expect("op-amp line");

        assert_eq!(line, "B9 out 0 V={limit((1e5)*(v(inp,inn)),-1e308,5)}");
        rspice_core::netlist::parse_netlist(&format!("opamp\n{line}\n.end\n"))
            .expect("single-railed op-amp must parse");
    }

    #[test]
    fn vcvs_multiplier_is_lowered_into_the_linear_gain_expression() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::Vcvs, Point::origin()).with_name_value("E1", "10");
        component.params = "m=2".to_owned();

        let line = generator
            .generate_voltage_controlled_source(&component, &nodes(), "E1")
            .expect("VCVS line");

        assert_eq!(line, "E1 outp outn inp inn {(10)*(2)}");
        assert!(generator.errors().is_empty());
        rspice_core::netlist::parse_netlist(&format!("controlled\n{line}\n.end\n"))
            .expect("lowered VCVS must parse");
    }

    #[test]
    fn vcvs_polynomial_and_limits_lower_to_a_behavioral_voltage_source() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::Vcvs, Point::origin()).with_name_value("E7", "1");
        component.params = "poly=\"1,2,3\" m=4 vmin=-5 vmax=5".to_owned();

        let line = generator
            .generate_voltage_controlled_source(&component, &nodes(), "E7")
            .expect("behavioral VCVS line");

        assert!(line.starts_with("B7 outp outn V={limit("), "{line}");
        assert!(line.contains("v(inp,inn)"), "{line}");
        assert!(line.contains("pow((v(inp,inn)),2)"), "{line}");
        rspice_core::netlist::parse_netlist(&format!("controlled\n{line}\n.end\n"))
            .expect("behavioral VCVS must parse");
    }

    #[test]
    fn vccs_polynomial_lowers_to_a_behavioral_current_source() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::Vccs, Point::origin()).with_name_value("G3", "1m");
        component.params = "poly=\"0,1m\"".to_owned();

        let line = generator
            .generate_voltage_controlled_source(&component, &nodes(), "G3")
            .expect("behavioral VCCS line");

        assert!(line.starts_with("B3 outp outn I={"), "{line}");
        assert!(line.contains("v(inp,inn)"), "{line}");
        rspice_core::netlist::parse_netlist(&format!("controlled\n{line}\n.end\n"))
            .expect("behavioral VCCS must parse");
    }

    /// The AC voltage across a 1 Ohm load on `out` with 1 V at `in`, from
    /// the controlled source `component` writes.
    fn load_response(component: &Component, frequency: f64) -> num_complex::Complex64 {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let nodes = ["out", "0", "in", "0"].map(str::to_owned);
        let line = generator
            .generate_voltage_controlled_source(component, &nodes, &component.name)
            .expect("controlled source line");
        assert!(generator.errors().is_empty(), "{:?}", generator.errors());
        let deck = format!("controlled\nVI in 0 DC 0 AC 1\n{line}\nRL out 0 1\n.end\n");
        let netlist = rspice_core::netlist::parse_netlist(&deck)
            .unwrap_or_else(|error| panic!("{error}\n{deck}"));
        let points = rspice_core::Engine::default()
            .run_ac(&netlist, &[frequency])
            .unwrap_or_else(|error| panic!("{error:?}\n{deck}"));
        let out = points[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("out node");
        points[0].voltages[out]
    }

    fn source(kind: ComponentType, name: &str, value: &str, params: &str) -> Component {
        let mut component = Component::new(1, kind, Point::origin()).with_name_value(name, value);
        component.params = params.to_owned();
        component
    }

    /// A Laplace or frequency-table source answers AC with its transfer
    /// function or its table at the frequency, scaled by its multiplier, as
    /// against the same source at unit gain. The state-space realization and
    /// the table read at an entry are exact, so the two agree to rounding:
    /// a relative 1e-9 is a few thousand ulps of the solve.
    #[test]
    fn laplace_and_frequency_table_sources_answer_ac_with_their_response() {
        use num_complex::Complex64;
        use std::f64::consts::TAU;
        let close = |label: &str, actual: Complex64, expected: Complex64| {
            assert!(
                (actual - expected).norm() <= 1e-9 * expected.norm(),
                "{label}: {actual} vs {expected}"
            );
        };
        let corner = 1.0 / (TAU * 1e-3);
        let low_pass =
            |frequency: f64| Complex64::new(1.0, 0.0) / Complex64::new(1.0, TAU * frequency * 1e-3);
        for (kind, name, unit) in [
            (ComponentType::Vcvs, "E1", "1"),
            (ComponentType::Vccs, "G1", "1"),
        ] {
            let reference = load_response(&source(kind, name, unit, ""), 1e3);
            for frequency in [corner, 1e3, 37e3] {
                let unit_gain = load_response(&source(kind, name, unit, ""), frequency);
                close(
                    &format!("{name} Laplace at {frequency} Hz"),
                    load_response(&source(kind, name, unit, "mode=Laplace"), frequency),
                    unit_gain * low_pass(frequency),
                );
                close(
                    &format!("{name} Laplace with m=2 at {frequency} Hz"),
                    load_response(&source(kind, name, unit, "mode=Laplace m=2"), frequency),
                    unit_gain * low_pass(frequency) * 2.0,
                );
            }
            // The default table at its 1 kHz entry: -3 dB at -45 degrees.
            close(
                &format!("{name} table in dB and degrees"),
                load_response(&source(kind, name, unit, "mode=\"Frequency table\""), 1e3),
                reference * Complex64::from_polar(10f64.powf(-3.0 / 20.0), -45f64.to_radians()),
            );
            // A first-order low pass at 2 kHz, its entries stated in each
            // of the units, rounded; the source answers 1 kHz with the 1 kHz
            // entry as written.
            for (units, table, expected) in [
                (
                    "dB and radians",
                    "(0, 0, 0) (1k, -0.969100, -0.463648) (10k, -14.149733, -1.373401)",
                    Complex64::from_polar(10f64.powf(-0.969100 / 20.0), -0.463648),
                ),
                (
                    "Magnitude and degrees",
                    "(0, 1, 0) (1k, 0.894427, -26.5651) (10k, 0.196116, -78.6901)",
                    Complex64::from_polar(0.894427, -26.5651f64.to_radians()),
                ),
                (
                    "Magnitude and radians",
                    "(0, 1, 0) (1k, 0.894427, -0.463648) (10k, 0.196116, -1.373401)",
                    Complex64::from_polar(0.894427, -0.463648),
                ),
                (
                    "Real and imaginary",
                    "(0, 1, 0) (1k, 0.8, -0.4) (10k, 0.0384615, -0.192308)",
                    Complex64::new(0.8, -0.4),
                ),
            ] {
                let params = format!(
                    "mode=\"Frequency table\" freq_units=\"{units}\" freq_table=\"{table}\""
                );
                close(
                    &format!("{name} table in {units}"),
                    load_response(&source(kind, name, unit, &params), 1e3),
                    reference * expected,
                );
            }
        }
    }

    /// Outside the Gain mode the gain mode's polynomial and limits, kept from
    /// before the mode changed, do not turn the source into a behavioural one.
    #[test]
    fn a_laplace_source_keeps_its_own_card_whatever_gain_settings_it_kept() {
        let component = source(
            ComponentType::Vcvs,
            "E1",
            "10",
            "mode=Laplace vmax=5 poly=\"1,2\"",
        );
        assert!(component.behavioral_lowering().is_none());
        assert_eq!(component.written_element_name(), "E1");
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let line = generator
            .generate_voltage_controlled_source(&component, &nodes(), "E1")
            .expect("Laplace line");
        assert_eq!(line, "E1 outp outn LAPLACE {V(inp,inn)} = {1/(1+s*1m)}");
        // A blank limit is no limit.
        let blank = source(ComponentType::Vcvs, "E2", "10", "vmax=\"\" vmin=\"\"");
        assert!(blank.behavioral_lowering().is_none());
    }

    #[test]
    fn unsupported_controlled_source_ac_override_fails_before_netlisting() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component =
            Component::new(1, ComponentType::Vcvs, Point::origin()).with_name_value("E1", "10");
        component.params = "ac_gain=2 ac_phase=45".to_owned();

        assert!(
            generator
                .generate_voltage_controlled_source(&component, &nodes(), "E1")
                .is_none()
        );
        assert!(generator.errors().iter().any(|error| error.contains("AC")));
    }
}

/// The loop probe, from the drawing to the margins.
///
/// The probe is the one schematic object whose whole purpose is to be named by
/// an analysis, so the contract worth pinning is the join: the card the
/// generator emits for a placed probe has to be the element the engine finds
/// when the directive this studio writes names it. Either half alone can pass
/// while the pair is broken -- a card that parses but is not a voltage source,
/// a directive that parses but names nothing -- and the failure only appears
/// in the solver.
#[cfg(test)]
mod loop_probe_contract_tests {
    use crate::netlist_gen::generate_netlist;
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design::schematic::wire::Wire;
    use rspice_design_model::Point;
    use rspice_simulation_contract::stb_draft::StbConfig;
    use rspice_simulation_contract::stb_draft::StbProbeReference;

    /// A placed differential probe with a wire on each of its four terminals.
    fn schematic_with_a_placed_differential_probe() -> Schematic {
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(
            Component::new(1, ComponentType::DiffLoopProbe, Point::new(0, 0))
                .with_name_value("VDLOOP1", ""),
        );
        for (id, (x, y), reach) in [
            (2, (-20, -10), -40),
            (3, (20, -10), 40),
            (4, (-20, 10), -40),
            (5, (20, 10), 40),
        ] {
            schematic.document_mut_for_test().wires.push(Wire::segment(
                id,
                Point::new(x, y),
                Point::new(reach, y),
            ));
        }
        schematic
    }

    /// The drawn differential probe writes one 0 V source per half, the form
    /// names both halves and the loop in its directive, and the run measures
    /// the chosen loop: the common-mode loop of a fully differential
    /// amplifier written around the probe's nets, against QSPICE's value for
    /// the same circuit (`tests/small_signal/stb_differential.rs` in the core
    /// crate holds the circuit and the decks).
    #[test]
    fn a_placed_differential_probe_writes_both_halves_and_measures_the_chosen_loop() {
        let schematic = schematic_with_a_placed_differential_probe();
        let generated = generate_netlist(&schematic);
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        let card = |half: &str| -> Vec<String> {
            generated
                .netlist
                .lines()
                .find(|line| line.starts_with(&format!("{half} ")))
                .unwrap_or_else(|| panic!("no {half} card:\n{}", generated.netlist))
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        };
        let first = card("VDLOOP1_P");
        let second = card("VDLOOP1_N");
        for half in [&first, &second] {
            assert_eq!(half.len(), 4, "{half:?}");
            assert_eq!(
                half[3], "0",
                "a probe half must not bias the loop: {half:?}"
            );
        }
        let mut nets = vec![&first[1], &first[2], &second[1], &second[2]];
        assert!(nets.iter().all(|net| net.as_str() != "0"), "{nets:?}");
        nets.sort();
        nets.dedup();
        assert_eq!(nets.len(), 4, "each terminal is its own net");
        assert_eq!(
            rspice_design::schematic::component_edit::placed_differential_probe_names(
                schematic.document()
            ),
            ["VDLOOP1"]
        );
        assert_eq!(
            rspice_design::schematic::component_edit::placed_loop_probe_names(schematic.document()),
            ["VDLOOP1"],
            "the stability form offers it with the loop probes"
        );

        let directive = StbConfig {
            probe_source: "VDLOOP1".into(),
            probe_reference: StbProbeReference::Placed,
            start_freq: 1e3,
            stop_freq: 1e3,
            num_points: 1,
            compute_nyquist: false,
            pair: Some(rspice_simulation_contract::stb_draft::StbLoop::CommonMode),
            ..StbConfig::default()
        }
        .to_spice();
        assert!(
            directive.contains("probe=VDLOOP1_P probe2=VDLOOP1_N loop=cm"),
            "{directive}"
        );
        let (outp, fp, outn, fneg) = (&first[1], &first[2], &second[1], &second[2]);
        let deck = format!(
            "* drawn differential probe\n{}\n{}\n\
             G1 {outp} 0 inp inn 1m\nG2 {outn} 0 inn inp 1m\n\
             RLP {outp} 0 100k\nCLP {outp} 0 1p\nRLN {outn} 0 100k\nCLN {outn} 0 1p\n\
             RFP {fp} inp 10k\nRFN {fneg} inn 10k\nRINP inp 0 10k\nRINN inn 0 10k\n\
             RSP {fp} cm 100k\nRSN {fneg} cm 100k\nCSP {fp} cm 0.2p\nCSN {fneg} cm 0.2p\n\
             GCP {outp} 0 cm 0 2m\nGCN {outn} 0 cm 0 2m\n{directive}\n.end\n",
            first.join(" "),
            second.join(" "),
        );
        let netlist = rspice_core::netlist::parse_netlist(&deck)
            .expect("the drawn probe and directive parse");
        let card = netlist
            .analyses
            .iter()
            .find(|analysis| matches!(analysis, rspice_core::netlist::AnalysisCommand::Stb { .. }))
            .expect("the deck carries the directive");
        let config = rspice_core::analysis::stb::StbConfig::try_from(card).expect("a run");
        let analysis = rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default())
            .run_stb(&netlist, config)
            .expect("the drawn pair measures the common-mode loop");
        let qspice = num_complex::Complex64::new(3.333333296779243e1, -3.490_658_465_709_33e-3);
        assert!(
            (analysis.loop_gains[0] - qspice).norm() <= 1e-9 * qspice.norm(),
            "{} != {qspice}",
            analysis.loop_gains[0]
        );
    }

    /// A placed probe with a wire on each terminal, so both sides become
    /// circuit nodes rather than the reference node.
    fn schematic_with_a_placed_probe() -> Schematic {
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(
            Component::new(1, ComponentType::LoopProbe, Point::new(0, 0))
                .with_name_value("VLOOP1", ""),
        );
        schematic.document_mut_for_test().wires.push(Wire::segment(
            2,
            Point::new(-20, 0),
            Point::new(-40, 0),
        ));
        schematic.document_mut_for_test().wires.push(Wire::segment(
            3,
            Point::new(20, 0),
            Point::new(40, 0),
        ));
        schematic
    }

    fn probe_card(schematic: &Schematic) -> String {
        let generated = generate_netlist(schematic);
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        generated
            .netlist
            .lines()
            .find(|line| line.starts_with("VLOOP1 "))
            .expect("the placed loop probe emits a card")
            .to_owned()
    }

    /// A probe whose terminals sit on one conductor is refused by name.
    ///
    /// It is a probe that is not in the loop: the card would be `V n n 0`, a
    /// zero-volt source across a short, and `.STB` would report a loop gain
    /// measured across nothing. The engine does not catch it — `stb.rs:131`
    /// refuses only a grounded probe — so the drawing has to.
    #[test]
    fn a_probe_with_both_terminals_on_one_net_is_refused_by_name() {
        let mut schematic = schematic_with_a_placed_probe();
        // A wire joining the two terminals: one conductor, both pins on it.
        schematic.document_mut_for_test().wires.push(Wire::segment(
            4,
            Point::new(-40, 0),
            Point::new(-40, -40),
        ));
        schematic.document_mut_for_test().wires.push(Wire::segment(
            5,
            Point::new(-40, -40),
            Point::new(40, -40),
        ));
        schematic.document_mut_for_test().wires.push(Wire::segment(
            6,
            Point::new(40, -40),
            Point::new(40, 0),
        ));

        let generated = generate_netlist(&schematic);

        let refusal = generated
            .errors
            .iter()
            .find(|error| error.contains("VLOOP1"))
            .unwrap_or_else(|| {
                panic!(
                    "a shorted probe must be refused, got errors {:?} and netlist\n{}",
                    generated.errors, generated.netlist
                )
            });
        assert!(
            refusal.contains("series") && refusal.contains("Break the conductor"),
            "the refusal must say why and what to do: {refusal}"
        );
        assert!(
            !generated
                .netlist
                .lines()
                .any(|line| line.starts_with("VLOOP1 ")),
            "and no card may be emitted for it:\n{}",
            generated.netlist
        );
    }

    /// The probe emits a 0 V voltage source. The engine refuses a probe whose
    /// DC value is anything else, so the zero is the whole point of the card.
    #[test]
    fn a_placed_probe_emits_a_zero_volt_voltage_source() {
        let card = probe_card(&schematic_with_a_placed_probe());

        let fields: Vec<&str> = card.split_whitespace().collect();
        assert_eq!(fields.len(), 4, "expected `V<name> n+ n- 0`, got {card:?}");
        assert_eq!(fields[0], "VLOOP1");
        assert_eq!(fields[3], "0", "the probe must not bias the loop: {card:?}");
        assert_ne!(fields[1], "0", "a grounded terminal blinds the method");
        assert_ne!(fields[2], "0", "a grounded terminal blinds the method");
    }

    /// A plan is offered each placed probe under the name the deck writes it
    /// under. A probe drawn `LOOP2` is the card `VLOOP2`, and a `.STB` naming
    /// `LOOP2` would name no voltage source.
    #[test]
    fn a_probe_drawn_without_its_prefix_is_offered_under_its_card_name() {
        let mut schematic = schematic_with_a_placed_probe();
        schematic.document_mut_for_test().components[0].name = "LOOP2".to_owned();

        let generated = generate_netlist(&schematic);

        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        let offered =
            rspice_design::schematic::component_edit::placed_loop_probe_names(schematic.document());
        assert_eq!(offered, ["VLOOP2"]);
        assert!(
            generated
                .netlist
                .lines()
                .any(|line| line.starts_with(&format!("{} ", offered[0]))),
            "{}",
            generated.netlist
        );
    }

    /// End to end: the placed probe's card, the directive this studio writes
    /// for a plan that references it, and margins out of the engine.
    #[test]
    fn a_referenced_probe_carries_a_loop_from_the_drawing_to_its_margins() {
        let card = probe_card(&schematic_with_a_placed_probe());
        let fields: Vec<&str> = card.split_whitespace().collect();
        let (positive, negative) = (fields[1], fields[2]);

        // The rest of a single-pole inverting loop, built around the two nodes
        // the drawing gave the probe. C puts the pole at exactly 1 kHz, so the
        // margins below are the closed form, not a recorded output.
        let deck = format!(
            "* placed loop probe\n\
             e1 {positive} 0 ctrl 0 -1000\n\
             {card}\n\
             r1 {negative} ctrl 1k\n\
             c1 ctrl 0 159.154943091895n\n"
        );

        let directive = StbConfig {
            probe_source: "VLOOP1".into(),
            probe_reference: StbProbeReference::Placed,
            start_freq: 10.0,
            stop_freq: 1.0e7,
            num_points: 20,
            ..StbConfig::default()
        }
        .to_spice();

        // The plan does not refuse it: the probe it names is on the drawing.
        assert_eq!(
            StbConfig {
                probe_source: "VLOOP1".into(),
                probe_reference: StbProbeReference::Placed,
                ..StbConfig::default()
            }
            .deleted_probe_error(
                &rspice_design::schematic::component_edit::placed_loop_probe_names(
                    schematic_with_a_placed_probe().document(),
                )
            ),
            None
        );

        let netlist = rspice_core::netlist::parse_netlist(&format!("{deck}{directive}\n.end\n"))
            .expect("the emitted deck and directive parse together");

        // The directive named the probe, and the parser kept that name.
        let probe = netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                rspice_core::netlist::AnalysisCommand::Stb { probe, .. } => Some(probe.clone()),
                _ => None,
            })
            .expect("the deck carries an STB card");
        assert!(probe.eq_ignore_ascii_case("VLOOP1"), "{probe}");

        let engine = rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default());
        let analysis = engine
            .run_stb(
                &netlist,
                rspice_core::analysis::stb::StbConfig::new()
                    .with_sweep(10.0, 1.0e7, 20)
                    .with_probe(&probe),
            )
            .expect("the engine finds the probe the drawing placed");

        let margins = &analysis.result.margins;
        assert!(
            (margins.dc_gain_db().unwrap() - 60.0).abs() < 0.05,
            "DC loop gain must be 60 dB, got {}",
            margins.dc_gain_db().unwrap()
        );
        assert!(
            margins.phase_margin.unwrap().value > 0.0
                && margins.phase_margin.unwrap().value < 180.0,
            "a phase margin must be extracted, got {}",
            margins.phase_margin.unwrap().value
        );
        assert_eq!(analysis.result.margins.gain_margin, None);
    }
}

#[cfg(test)]
mod independent_source_lowering_tests {
    use crate::netlist_gen::NetlistGenerator;
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design_model::Point;

    fn nodes() -> Vec<String> {
        vec!["source_p".to_owned(), "source_n".to_owned()]
    }

    fn assert_generated_cards_parse(generator: &NetlistGenerator<'_>, main: &str) {
        let mut cards = generator.lines.clone();
        cards.push(main.to_owned());
        rspice_core::netlist::parse_netlist(&format!(
            "independent source lowering\n{}\n.end\n",
            cards.join("\n")
        ))
        .expect("lowered independent-source cards must parse");
    }

    #[test]
    fn transient_voltage_source_preserves_ac_excitation_and_lowers_parasitics() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(17, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0");
        component.params =
            "v2=5 pw=1u per=2u ac=2 acphase=90 rs=5 rp=1k cpar=1p isnoisy=false".to_owned();

        let main = generator
            .generate_independent_source(&component, &nodes(), "V1")
            .expect("source line");

        assert!(
            main.starts_with("V1 __rspice_source_17_internal source_n PULSE("),
            "{main}"
        );
        assert!(main.ends_with(" AC 2 90"), "{main}");
        assert_eq!(generator.lines.len(), 3);
        assert!(generator.lines[0].contains(" 5 NOISY=0"));
        assert!(generator.lines[1].contains(" 1k NOISY=0"));
        assert!(generator.lines[2].contains(" 1p"));
        assert_generated_cards_parse(&generator, &main);
    }

    /// The eighth PULSE argument is ngspice's NP, the number of periods the
    /// train runs for. The editor used to spell that field "phase" and offer it
    /// in degrees, which the engine has never read: a project saved with
    /// `phase=8` has always run as an eight-period train. Renaming the field
    /// changes the label, not the card, so the old spelling keeps emitting the
    /// same argument rather than being dropped and silently changing a design.
    #[test]
    fn a_bounded_pulse_train_emits_np_under_either_spelling() {
        for spelling in ["np=8", "phase=8"] {
            let schematic = Schematic::default();
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let mut component =
                Component::new(4, ComponentType::VoltageSourcePulse, Point::origin())
                    .with_name_value("V1", "0");
            component.params = format!("v2=5 pw=1u per=2u {spelling}");

            let main = generator
                .generate_independent_source(&component, &nodes(), "V1")
                .expect("source line");

            assert!(main.contains("PULSE(0 5 0 1n 1n 1u 2u 8)"), "{main}");
            assert_generated_cards_parse(&generator, &main);
        }
    }

    /// A train that runs for the whole analysis omits the argument entirely,
    /// so the ordinary seven-argument card is unchanged by the rename.
    #[test]
    fn an_unbounded_pulse_train_emits_seven_arguments() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(5, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0");
        component.params = "v2=5 pw=1u per=2u np=0".to_owned();

        let main = generator
            .generate_independent_source(&component, &nodes(), "V1")
            .expect("source line");

        assert!(main.contains("PULSE(0 5 0 1n 1n 1u 2u)"), "{main}");
        assert_generated_cards_parse(&generator, &main);
    }

    /// The distortion tones ride the card behind the waveform and AC
    /// annotations, in the `DISTOF1 mag phase` spelling the parser reads; an
    /// unset phase is the parser's own zero default, spelled out so the card
    /// reads the same however it was authored.
    #[test]
    fn distortion_tones_are_lowered_to_card_annotations() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(3, ComponentType::VoltageSourceSin, Point::origin())
            .with_name_value("V1", "0");
        component.params =
            "freq=1k ac=1 distof1_mag=1m distof1_phase=-90 distof2_mag=2m".to_owned();

        let main = generator
            .generate_independent_source(&component, &nodes(), "V1")
            .expect("source line");

        assert!(
            main.ends_with(" AC 1 0 DISTOF1 1m -90 DISTOF2 2m 0"),
            "{main}"
        );
        assert_generated_cards_parse(&generator, &main);
    }

    /// A zero magnitude is the absence of the tone — emitting `DISTOF1 0`
    /// would make the engine refuse the run it exists to drive — and a phase
    /// with no magnitude has nothing to shift.
    #[test]
    fn a_zero_distortion_magnitude_emits_no_tone() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(6, ComponentType::CurrentSource, Point::origin())
            .with_name_value("I1", "1m");
        component.params = "distof1_mag=0 distof1_phase=45 distof2_phase=30".to_owned();

        let main = generator
            .generate_independent_source(&component, &nodes(), "I1")
            .expect("source line");

        assert!(!main.contains("DISTOF"), "{main}");
        assert_generated_cards_parse(&generator, &main);
    }

    #[test]
    fn explicit_ac_source_keeps_its_dc_operating_point() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(2, ComponentType::CurrentSourceAc, Point::origin())
            .with_name_value("I2", "3m");
        component.params = "dc=1m acphase=-45".to_owned();

        let main = generator
            .generate_independent_source(&component, &nodes(), "I2")
            .expect("source line");

        assert_eq!(main, "I2 source_p source_n DC 1m AC 3m -45");
        assert_generated_cards_parse(&generator, &main);
    }

    /// PAC and XF are analysis settings, not source fields: a source that
    /// still carries one is refused, by the field's name, before netlisting.
    #[test]
    fn source_level_pac_and_xf_fields_fail_before_netlisting() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("V1", "1");
        component.params = "pacmag=1 pacphase=30".to_owned();

        assert!(
            generator
                .generate_independent_source(&component, &nodes(), "V1")
                .is_none()
        );
        assert!(
            generator
                .errors()
                .iter()
                .any(|error| error.contains("pacmag") && error.contains("pacphase")),
            "{:?}",
            generator.errors()
        );
    }

    #[test]
    fn unknown_source_assignments_fail_closed() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut component = Component::new(1, ComponentType::CurrentSource, Point::origin())
            .with_name_value("I1", "1m");
        component.params = "invented_parameter=7".to_owned();

        assert!(
            generator
                .generate_independent_source(&component, &nodes(), "I1")
                .is_none()
        );
        assert!(
            generator
                .errors()
                .iter()
                .any(|error| error.contains("invented_parameter"))
        );
    }

    /// A source that follows no stimulus writes the line it always wrote, on
    /// every type and both quantities: following a stimulus is new, and
    /// nothing about a local source moved with it. (A data-file source's
    /// line names its file's path, which its own tests pin.)
    #[test]
    fn a_local_source_writes_the_line_it_always_wrote_on_every_type() {
        let cases = [
            (
                ComponentType::VoltageSource,
                "1.8",
                "",
                "V1 source_p source_n DC 1.8",
            ),
            (
                ComponentType::CurrentSource,
                "2m",
                "",
                "V1 source_p source_n DC 2m",
            ),
            (
                ComponentType::VoltageSourceAc,
                "2",
                "acphase=90 dc=0.5",
                "V1 source_p source_n DC 0.5 AC 2 90",
            ),
            (
                ComponentType::CurrentSourceAc,
                "1m",
                "",
                "V1 source_p source_n DC 0 AC 1m 0",
            ),
            (
                ComponentType::VoltageSourcePulse,
                "0",
                "v2=5 td=1n tr=2n tf=3n pw=4n per=10n",
                "V1 source_p source_n PULSE(0 5 1n 2n 3n 4n 10n)",
            ),
            (
                ComponentType::CurrentSourcePulse,
                "0",
                "i2=1m td=0 tr=1n tf=1n pw=5n per=10n np=3",
                "V1 source_p source_n PULSE(0 1m 0 1n 1n 5n 10n 3)",
            ),
            (
                ComponentType::VoltageSourceSin,
                "0.5",
                "va=1 freq=1k phase=90",
                "V1 source_p source_n SIN(0.5 1 1k 0 0 90)",
            ),
            (
                ComponentType::CurrentSourceSin,
                "0",
                "ia=1m freq=10k",
                "V1 source_p source_n SIN(0 1m 10k 0 0 0)",
            ),
            (
                ComponentType::VoltageSourceExp,
                "0",
                "v2=1 td1=1u tau1=2u td2=5u tau2=3u",
                "V1 source_p source_n EXP(0 1 1u 2u 5u 3u)",
            ),
            (
                ComponentType::CurrentSourceExp,
                "0",
                "i2=2m tau1=1u",
                "V1 source_p source_n EXP(0 2m 0 1u)",
            ),
            (
                ComponentType::VoltageSourcePwl,
                "0 0 1u 1 2u 0",
                "",
                "V1 source_p source_n PWL(0 0 1u 1 2u 0)",
            ),
            (
                ComponentType::CurrentSourcePwl,
                "0 0 1u 1m",
                "td=1u r=0",
                "V1 source_p source_n PWL(0 0 1u 1m) TD=1u R=0",
            ),
            (
                ComponentType::VoltageSourceSffm,
                "0",
                "va=1 fc=1Meg mdi=2 fm=1k",
                "V1 source_p source_n SFFM(0 1 1Meg 2 1k)",
            ),
            (
                ComponentType::CurrentSourceSffm,
                "0",
                "va=1m fc=1Meg mdi=3 fm=2k phasec=45",
                "V1 source_p source_n SFFM(0 1m 1Meg 3 2k 0 0 45)",
            ),
            (
                ComponentType::VoltageSourceAm,
                "0",
                "vmo=1 vma=0.5 fm=1k fc=1Meg",
                "V1 source_p source_n AM(0 1 0.5 1k 1Meg)",
            ),
            (
                ComponentType::CurrentSourceAm,
                "0",
                "vmo=1m vma=0.5m fm=1k fc=1Meg td=1u",
                "V1 source_p source_n AM(0 1m 0.5m 1k 1Meg 1u)",
            ),
            (
                ComponentType::VoltageSourcePat,
                "3.3",
                "vlo=0 td=0 tr=1n tf=1n tsample=10n data=b1010",
                "V1 source_p source_n PAT(3.3 0 0 1n 1n 10n b1010)",
            ),
            (
                ComponentType::CurrentSourcePat,
                "1m",
                "data=0110 repeat_count=2",
                "V1 source_p source_n PAT(1m 0 0 1n 1n 1u b0110 R=2)",
            ),
            (
                ComponentType::VoltageSourceNoise,
                "1n",
                "nt=1u dc=1",
                "V1 source_p source_n DC 1 TRNOISE(1n 1u 0 0)",
            ),
            (
                ComponentType::CurrentSourceNoise,
                "1n",
                "nt=1u nalpha=1 namp=1p rtsam=1n rtscapt=1u rtsemt=2u",
                "V1 source_p source_n DC 0 TRNOISE(1n 1u 1 1p 1n 1u 2u)",
            ),
            (
                ComponentType::VoltageSourceRandom,
                "1u",
                "type=2 param1=1 param2=0.5",
                "V1 source_p source_n TRRANDOM(2 1u 0 1 0.5)",
            ),
            (
                ComponentType::CurrentSourceRandom,
                "1u",
                "type=1 td=1n param1=1m",
                "V1 source_p source_n TRRANDOM(1 1u 1n 1m 0)",
            ),
        ];
        for (kind, value, params, line) in cases {
            let schematic = Schematic::default();
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let mut component =
                Component::new(9, kind, Point::origin()).with_name_value("V1", value);
            component.params = params.to_owned();
            let main = generator
                .generate_independent_source(&component, &nodes(), "V1")
                .unwrap_or_else(|| panic!("{kind:?}: {:?}", generator.errors()));
            assert_eq!(main, line, "{kind:?}");
            assert_generated_cards_parse(&generator, &main);
        }
    }

    /// Every waveform type takes a DC level, written ahead of the waveform as
    /// the level an operating point reads.
    #[test]
    fn every_waveform_type_writes_its_dc_level_ahead_of_the_waveform() {
        for (kind, value, params, waveform) in [
            (ComponentType::VoltageSourcePulse, "0", "v2=1", "PULSE("),
            (ComponentType::CurrentSourceSin, "0", "ia=1m", "SIN("),
            (ComponentType::VoltageSourceExp, "0", "v2=1", "EXP("),
            (ComponentType::CurrentSourcePwl, "0 0 1u 1m", "", "PWL("),
            (ComponentType::VoltageSourceSffm, "0", "va=1", "SFFM("),
            (ComponentType::CurrentSourceAm, "0", "vma=1m", "AM("),
            (ComponentType::VoltageSourcePat, "1", "data=b10", "PAT("),
            (
                ComponentType::CurrentSourceRandom,
                "1u",
                "type=1",
                "TRRANDOM(",
            ),
        ] {
            let schematic = Schematic::default();
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let mut component =
                Component::new(9, kind, Point::origin()).with_name_value("V1", value);
            component.params = format!("{params} dc=0.7");
            let main = generator
                .generate_independent_source(&component, &nodes(), "V1")
                .unwrap_or_else(|| panic!("{kind:?}: {:?}", generator.errors()));
            assert!(
                main.starts_with(&format!("V1 source_p source_n DC 0.7 {waveform}")),
                "{kind:?}: {main}"
            );
            assert_generated_cards_parse(&generator, &main);
        }
    }

    /// A PWL table whose third time comes before its second is refused
    /// before a run starts, naming the point and what to change it to. The
    /// engine refuses the same table only once the run has been built, and
    /// names no point.
    #[test]
    fn a_pwl_time_before_the_one_above_it_is_refused_naming_the_point() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let component = Component::new(1, ComponentType::VoltageSourcePwl, Point::origin())
            .with_name_value("V1", "0 0 2m 1 1m 0");

        assert_eq!(
            generator.generate_independent_source(&component, &nodes(), "V1"),
            None
        );
        assert_eq!(
            generator
                .errors()
                .iter()
                .map(|error| &**error)
                .collect::<Vec<_>>(),
            ["V1: point 3's time, 1m, is before point 2's, 2m. Make it 2m or later."]
        );
    }

    /// Two points at one time are written as they are and play as a vertical
    /// step: 0 V up to 1 ms, 1 V after it.
    #[test]
    fn two_pwl_points_at_one_time_are_written_and_play_as_a_step() {
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let component = Component::new(1, ComponentType::VoltageSourcePwl, Point::origin())
            .with_name_value("V1", "0 0 1m 0 1m 1 2m 1");
        let line = generator
            .generate_independent_source(&component, &["in".to_owned(), "0".to_owned()], "V1")
            .expect("a step is a table the netlister writes");
        assert_eq!(line, "V1 in 0 PWL(0 0 1m 0 1m 1 2m 1)");

        let deck = rspice_core::netlist::parse_netlist(&format!(
            "a vertical step\n{line}\nR1 in 0 1k\n.end\n"
        ))
        .expect("the deck parses");
        let run = rspice_core::engine::Engine::default()
            .run_tran(&deck, 2e-3, 10e-6)
            .expect("the step plays");
        let input = run.try_voltage_waveform_named("in").expect("V(in)");
        for (time, value) in run.time.iter().zip(input.iter()) {
            let expected = if *time < 1e-3 * (1.0 - 1e-9) {
                0.0
            } else if *time > 1e-3 * (1.0 + 1e-9) {
                1.0
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-12,
                "V(in) at {time} s is {value}, the step says {expected}"
            );
        }
    }

    /// A value typed with a decimal comma, a space before its scale, its unit
    /// or in resistor code is solved as the value it means: the divider
    /// 10 kohm over 4.7 kohm on 3.3 V.
    #[test]
    fn a_typed_value_is_solved_as_the_value_it_means() {
        use rspice_design::properties::PropertyCatalog;
        use rspice_design::properties::field_edit::{FieldEdit, NumberInput, edited_part};

        let input = NumberInput {
            locale: rspice_vocabulary::quantity::UiNumberLocale {
                decimal_separator: Some(','),
            },
            ..Default::default()
        };
        let typed = |kind: ComponentType, name: &str, field: &str, text: &str| {
            let part = Component::new(9, kind, Point::origin()).with_name_value(name, "1");
            edited_part(
                &part,
                PropertyCatalog::shared().get(kind),
                &[FieldEdit::new(field, text)],
                input,
            )
            .unwrap_or_else(|error| panic!("{text}: {error}"))
        };
        for (level, upper, lower) in [
            ("3,3", "10 k", "4,7k"),
            ("3,3 V", "10 k\u{3a9}", "4k7"),
            ("3300 mV", "0,01 Meg", "4,7 k\u{3a9}"),
        ] {
            let schematic = Schematic::default();
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let source = typed(ComponentType::VoltageSource, "V1", "dc", level);
            let nodes = |positive: &str, negative: &str| [positive, negative].map(str::to_owned);
            let source = generator
                .generate_independent_source(&source, &nodes("in", "0"), "V1")
                .expect("a source line");
            let upper = typed(ComponentType::Resistor, "R1", "r", upper);
            let upper = generator
                .passive_line(&upper, &nodes("in", "out"), "R1")
                .expect("a resistor line");
            let lower = typed(ComponentType::Resistor, "R2", "r", lower);
            let lower = generator
                .passive_line(&lower, &nodes("out", "0"), "R2")
                .expect("a resistor line");
            let deck = format!("divider\n{source}\n{upper}\n{lower}\n.end\n");
            let netlist = rspice_core::netlist::parse_netlist(&deck)
                .unwrap_or_else(|error| panic!("{error}\n{deck}"));
            let solved = rspice_core::Engine::default()
                .run_dc_op(&netlist)
                .unwrap_or_else(|error| panic!("{error:?}\n{deck}"));
            let out = solved
                .try_voltage_named("out")
                .expect("the divider's output");
            assert!(
                (out - 3.3 * 4.7 / 14.7).abs() < 1e-6,
                "{out} V from\n{deck}"
            );
        }
    }

    /// A DC level typed into a waveform source's Properties is written, 0
    /// included; left empty, the line carries no DC term, so an operating
    /// point takes the waveform's value at t = 0.
    #[test]
    fn a_dc_level_typed_as_zero_is_written_and_an_empty_one_is_not() {
        use rspice_design::properties::PropertyCatalog;
        use rspice_design::properties::field_edit::{FieldEdit, edited_part};

        let catalog = PropertyCatalog::new();
        let line = |typed: Option<&str>| {
            let mut component =
                Component::new(9, ComponentType::VoltageSourcePulse, Point::origin())
                    .with_name_value("V1", "0");
            component.params = "v2=1".to_owned();
            let sheet = catalog.get(component.kind);
            if let Some(level) = typed {
                let edits = [FieldEdit::new("dc", level)];
                component =
                    edited_part(&component, sheet, &edits, Default::default()).expect("a DC level");
            }
            let schematic = Schematic::default();
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let main = generator
                .generate_independent_source(&component, &nodes(), "V1")
                .unwrap_or_else(|| panic!("{:?}", generator.errors()));
            assert_generated_cards_parse(&generator, &main);
            main
        };
        let zero = line(Some("0"));
        assert!(
            zero.starts_with("V1 source_p source_n DC 0 PULSE("),
            "{zero}"
        );
        let empty = line(None);
        assert!(empty.starts_with("V1 source_p source_n PULSE("), "{empty}");
    }

    /// A sine stimulus retyped to a pulse drives its followers with no pulse
    /// count: the sine's phase is not carried, so the pulse writer finds none
    /// in it, and the period it leaves blank is left off the card.
    #[test]
    fn a_sine_retyped_to_a_pulse_drives_its_followers_with_no_pulse_count() {
        use rspice_design::stimulus_library::definition::{StimulusDefinition, StimulusFamily};
        use rspice_design::stimulus_library::library::StimulusLibrary;

        let mut sine =
            StimulusDefinition::new("drive", ComponentType::VoltageSourceSin).expect("a stimulus");
        sine.params = "va=1 freq=1k phase=90".to_owned();
        let pulse = sine.with_family(StimulusFamily::Pulse);
        let mut library = StimulusLibrary::default();
        library.insert(pulse.clone()).expect("the library takes it");
        let mut follower = Component::new(9, ComponentType::VoltageSourceSin, Point::origin())
            .with_name_value("V1", "");
        pulse.use_on(&mut follower).expect("it follows");

        let schematic = Schematic::default();
        let mut generator = NetlistGenerator::new(
            &schematic,
            crate::netlist_gen::NetlistSourceData::project(
                &crate::netlist_gen::FixtureSourceFiles,
                None,
                &library,
            ),
        );
        let main = generator
            .generate_independent_source(&follower, &nodes(), "V1")
            .unwrap_or_else(|| panic!("{:?}", generator.errors()));
        let line = main
            .lines()
            .find(|line| line.starts_with("V1 "))
            .unwrap_or_else(|| panic!("no drive line: {main}"));
        assert_eq!(line, "V1 source_p source_n PULSE(0 1 0 1n 1n 1u)", "{main}");
        assert_generated_cards_parse(&generator, &main);
    }
}
