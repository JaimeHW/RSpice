//! Script commands that run before the circuit is loaded.
//!
//! ngspice runs a control line that starts with `pre_`, without that prefix,
//! once it has read the deck and before it builds the circuit
//! (frontend/inp.c:786). `pre_set` therefore reaches the shell variables the
//! circuit is built with. A plain `set` runs with the rest of the script, so
//! the circuit reads it only when `reset` loads the deck again.
//!
//! [`PreloadReader`] reads those lines for every route a deck takes, whether
//! the script then runs or not. The script's interpreter runs the others.

use super::ControlError;
use super::shell::{
    Assignment, Reference, ShellValue, assignments, control_body, number_prefix, split_head,
    substitute, words,
};
use crate::netlist::{
    NetlistSourceLocation, ParseDiagnostic, ParseError, SimulationOptions,
    XspiceAutoBridgeParamName, XspiceAutoBridgeTemplate,
};
use std::collections::BTreeMap;

/// The command a `pre_` line runs and its arguments, or `None` for any other
/// line. `body` is the line without its comment.
pub fn preload_command(body: &str) -> Option<(&str, &str)> {
    let (head, rest) = split_head(body);
    head.get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("pre_"))?;
    let name = head.get(4..)?;
    // ngspice strips the prefix from the line, so `pre_ set x` runs `set x`.
    Some(if name.is_empty() {
        split_head(rest)
    } else {
        (name, rest)
    })
}

/// Whether the deck's reader answers the `pre_` command `name`, so that the
/// script does not run it.
pub fn read_with_the_deck(name: &str) -> bool {
    name == "codemodel" || needs_circuit(name)
}

/// The commands ngspice refuses while no circuit is loaded.
fn needs_circuit(name: &str) -> bool {
    matches!(
        name,
        "option"
            | "options"
            | "save"
            | "reset"
            | "remcirc"
            | "alter"
            | "altermod"
            | "alterparam"
            | "op"
            | "dc"
            | "ac"
            | "noise"
            | "tran"
            | "tf"
            | "pz"
            | "sens"
            | "disto"
            | "stb"
            | "dcmatch"
            | "sp"
            | "run"
            | "listing"
            | "stop"
            | "resume"
            | "edisplay"
            | "eprint"
            | "eprvcd"
    )
}

/// The assignments the command `name` makes. `pre_set` makes none of the
/// circuit's own options, which ngspice refuses without recording them.
pub fn set_assignments(
    name: &str,
    arguments: &str,
    line: usize,
) -> Result<Vec<Assignment>, ControlError> {
    let mut made = assignments(arguments, line)?;
    if name == "pre_set" {
        made.retain(|assignment| !simulator_option(&assignment.name.to_ascii_lowercase()));
    }
    Ok(made)
}

/// The options ngspice's `set` hands the circuit (frontend/options.c:454
/// `if_option`; spicelib/analysis/cktsopt.c:260, the settable entries),
/// which `option` takes here, or refuses.
pub fn simulator_option(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "maxopalter",
        "maxevtiter",
        "noopalter",
        "ramptime",
        "convlimit",
        "convstep",
        "convabsstep",
        "autopartial",
        "rshunt",
        "cshunt",
        "noopiter",
        "gmin",
        "gshunt",
        "reltol",
        "abstol",
        "vntol",
        "trtol",
        "chgtol",
        "pivtol",
        "pivrel",
        "tnom",
        "temp",
        "itl1",
        "itl2",
        "itl4",
        "itl6",
        "srcsteps",
        "gminsteps",
        "gminfactor",
        "oldlimit",
        "method",
        "maxord",
        "indverbosity",
        "xmu",
        "defm",
        "defl",
        "defw",
        "minbreak",
        "defad",
        "defas",
        "bypass",
        "trytocompact",
        "badmos3",
        "keepopinfo",
        "copynodesets",
        "nodedamping",
        "absdv",
        "reldv",
        "noopac",
        "epsmin",
        "sparse",
        "klu",
        "klu_memgrow_factor",
        "ltereltol",
        "lteabstol",
        "ltetrtol",
        "newtrunc",
    ];
    NAMES.contains(&name)
}

/// A shell variable the circuit is built with, as ngspice reads its value.
enum CircuitVariable<'a> {
    /// `auto_bridge`: 0 turns automatic bridges off, and 2 lists them.
    AutoBridge(i64),
    /// `no_auto_bridge_family`: a device's family chooses no bridge.
    NoBridgeFamily,
    /// `auto_bridge_parm_<type>`: the parameter that gives the bridges of a
    /// node type their supply.
    BridgeParameter { node_type: &'a str, name: &'a str },
    /// `auto_bridge_<type>_<direction>`, or `auto_bridge_<family>_...`: the
    /// cards a bridge is made of.
    BridgeTemplate {
        setup_card: &'a str,
        device_card: &'a str,
        max_nodes: Option<usize>,
    },
    /// A variable an analysis reads when it starts, and an option here.
    Option { name: &'static str, value: &'a str },
}

/// What `name` tells the circuit, or what value it needs instead; `None` for
/// a variable the circuit does not read.
fn circuit_variable<'a>(
    name: &'a str,
    value: &'a ShellValue,
) -> Option<Result<CircuitVariable<'a>, &'static str>> {
    Some(if name == "auto_bridge" {
        match value {
            ShellValue::Flag => Ok(CircuitVariable::AutoBridge(1)),
            ShellValue::Word(word) => number_prefix(word)
                .map(|number| CircuitVariable::AutoBridge(number as i64))
                .ok_or("a number, and 0 turns automatic bridges off"),
            ShellValue::List(_) => Err("a number, and 0 turns automatic bridges off"),
        }
    } else if name == "no_auto_bridge_family" {
        // cp_getvar reads it as a Boolean, which only `set name` makes.
        match value {
            ShellValue::Flag => Ok(CircuitVariable::NoBridgeFamily),
            _ => Err("no value: naming it turns the bridges of a family off"),
        }
    } else if let Some(node_type) = name.strip_prefix("auto_bridge_parm_") {
        match value {
            ShellValue::Word(name) if !name.is_empty() && !node_type.is_empty() => {
                Ok(CircuitVariable::BridgeParameter { node_type, name })
            }
            _ => Err("the name of a parameter"),
        }
    } else if name.starts_with("auto_bridge_") {
        match value {
            ShellValue::List(cards) => match cards.as_slice() {
                [setup_card, device_card, rest @ ..]
                    if !setup_card.is_empty() && !device_card.is_empty() =>
                {
                    Ok(CircuitVariable::BridgeTemplate {
                        setup_card,
                        device_card,
                        max_nodes: rest
                            .first()
                            .and_then(|limit| limit.parse().ok())
                            .filter(|limit| *limit > 0),
                    })
                }
                _ => Err(TEMPLATE_VALUE),
            },
            _ => Err(TEMPLATE_VALUE),
        }
    } else {
        let option = match name {
            "digital_delay_type" => "digital_delay_type",
            "xtrtol" => "xtrtol",
            _ => return None,
        };
        match value {
            ShellValue::Word(value) => Ok(CircuitVariable::Option {
                name: option,
                value,
            }),
            _ => Err("a number"),
        }
    })
}

const TEMPLATE_VALUE: &str = "a list of a setup card, a device card and an optional number of \
                              nodes for each device, written ( \"card\" \"card\" 1 )";

/// Whether `name` chooses the bridges between analog and digital nodes.
fn bridge_variable(name: &str) -> bool {
    name.starts_with("auto_bridge") || name == "no_auto_bridge_family"
}

/// Give `options` the bridges a circuit loaded now would have, from the shell
/// variables a script has set; whether it set any.
pub fn load_bridge_variables(
    options: &mut SimulationOptions,
    shell: &BTreeMap<String, ShellValue>,
) -> bool {
    let mut any = false;
    options.auto_bridge_templates.clear();
    options.auto_bridge_param_names.clear();
    options.auto_bridge_family = None;
    for (key, value) in shell.iter().filter(|(name, _)| bridge_variable(name)) {
        any = true;
        match circuit_variable(key, value) {
            Some(Ok(CircuitVariable::AutoBridge(value))) => {
                options.auto_bridge = Some(value != 0);
                options.auto_bridge_show_generated = Some(value >= 2);
            }
            Some(Ok(CircuitVariable::NoBridgeFamily)) => options.auto_bridge_family = Some(false),
            Some(Ok(CircuitVariable::BridgeParameter { node_type, name })) => {
                options.set_auto_bridge_param_name(XspiceAutoBridgeParamName {
                    node_type: node_type.to_owned(),
                    param_name: name.to_owned(),
                });
            }
            Some(Ok(CircuitVariable::BridgeTemplate {
                setup_card,
                device_card,
                max_nodes,
            })) => options.set_auto_bridge_template(XspiceAutoBridgeTemplate {
                key: key.clone(),
                setup_card: setup_card.to_owned(),
                device_card: device_card.to_owned(),
                max_nodes,
            }),
            Some(Ok(CircuitVariable::Option { .. }) | Err(_)) | None => {}
        }
    }
    any
}

/// Where a control line stands: its number, and its file where one is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlPlace {
    pub line: usize,
    pub origin: Option<NetlistSourceLocation>,
}

/// A card a `pre_` command adds to the deck, before its `.end`.
#[derive(Debug, Clone)]
pub struct PreloadCard {
    pub text: String,
    pub place: ControlPlace,
}

/// What the deck's `pre_` commands ask of the circuit.
#[derive(Debug, Clone, Default)]
pub struct Preload {
    pub cards: Vec<PreloadCard>,
    /// The commands that set or cleared something the circuit reads, a later
    /// command having replaced it or not.
    pub answered: Vec<ControlPlace>,
    /// Whether the script holds a command that is not answered here, and so
    /// has something to run.
    pub script: bool,
    /// The commands that change nothing in the circuit, and why.
    pub diagnostics: Vec<ParseDiagnostic>,
}

/// Reads a deck's control lines, in order, for the ones that run before the
/// circuit is loaded.
#[derive(Debug, Default)]
pub struct PreloadReader {
    /// Whether an interpreter runs the script afterwards.
    script_runs: bool,
    /// The command being read, which a line starting with `+` continues.
    pending: Option<(ControlPlace, String)>,
    shell: BTreeMap<String, (ShellValue, ControlPlace)>,
    /// Bridge variables a plain `set` gave after the circuit was loaded.
    late: Vec<(String, ControlPlace)>,
    preload: Preload,
    error: Option<ParseError>,
}

impl PreloadReader {
    pub fn new(script_runs: bool) -> Self {
        Self {
            script_runs,
            ..Self::default()
        }
    }

    /// Read one line of a control section; whether it belongs to a `pre_`
    /// command.
    pub fn observe(
        &mut self,
        text: &str,
        line: usize,
        origin: Option<&NetlistSourceLocation>,
    ) -> bool {
        // Comment lines may stand between a command and its continuation
        // (frontend/inpcom.c:674 inp_stitch_continuation_lines).
        if let Some(rest) = text.trim_start().strip_prefix('+') {
            let Some((_, command)) = &mut self.pending else {
                return false;
            };
            command.push(' ');
            command.push_str(control_body(rest));
            return preload_command(command).is_some();
        }
        let body = control_body(text);
        if body.is_empty() {
            return false;
        }
        self.run_pending();
        self.pending = Some((
            ControlPlace {
                line,
                origin: origin.cloned(),
            },
            body.to_owned(),
        ));
        preload_command(body).is_some()
    }

    fn run_pending(&mut self) {
        let Some((place, command)) = self.pending.take() else {
            return;
        };
        let Some((name, arguments)) = preload_command(&command) else {
            self.read_script_command(&command, &place);
            return;
        };
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "set" | "setcs" => self.set(arguments, &place),
            "unset" => self.unset(arguments, &place),
            "codemodel" => {
                self.preload.cards.push(PreloadCard {
                    text: format!(".CODEMODEL {arguments}"),
                    place: place.clone(),
                });
                self.preload.answered.push(place);
            }
            // The script refuses it where one runs.
            "osdi" if !self.script_runs => {
                self.error.get_or_insert(ParseError::Syntax {
                    line: place.line,
                    message: "pre_osdi loads a compiled OSDI model, which OpenVAF builds for \
                              ngspice; RSpice compiles Verilog-A from its source, so load the \
                              .va file it was built from with .hdl"
                        .to_owned(),
                });
            }
            "" => {}
            name if needs_circuit(name) => self.report(
                &place,
                format!(
                    "control command 'pre_{name}' ignored; a command that starts with pre_ runs \
                     before the circuit is loaded, and '{name}' needs a loaded circuit"
                ),
            ),
            _ => self.preload.script = true,
        }
    }

    /// A command that runs with the script, after the circuit is loaded.
    fn read_script_command(&mut self, command: &str, place: &ControlPlace) {
        let (name, arguments) = split_head(command);
        if name.eq_ignore_ascii_case(".control") || name.eq_ignore_ascii_case(".endc") {
            return;
        }
        self.preload.script = true;
        if self.script_runs && name.eq_ignore_ascii_case("reset") {
            self.late.clear();
        } else if name.eq_ignore_ascii_case("set") || name.eq_ignore_ascii_case("setcs") {
            // A command the script cannot read is the script's to refuse.
            for assignment in assignments(arguments, place.line).unwrap_or_default() {
                let name = assignment.name.to_ascii_lowercase();
                if bridge_variable(&name) {
                    self.late.push((name, place.clone()));
                }
            }
        }
    }

    fn set(&mut self, arguments: &str, place: &ControlPlace) {
        let assigned = self
            .substituted("pre_set", arguments, place.line)
            .and_then(|arguments| assignments(&arguments, place.line));
        let assigned = match assigned {
            Ok(assigned) => assigned,
            Err(error) => {
                self.unread("pre_set", &error, place);
                return;
            }
        };
        for assignment in assigned {
            let name = assignment.name.to_ascii_lowercase();
            if simulator_option(&name) {
                self.report(
                    place,
                    format!(
                        "control command 'pre_set' does not set '{name}'; it runs before the \
                         circuit is loaded, and '{name}' is an option of a loaded circuit. Write \
                         it on an .options card"
                    ),
                );
                continue;
            }
            let value = ShellValue::assigned(&assignment.value);
            if circuit_variable(&name, &value).is_some() {
                self.preload.answered.push(place.clone());
            }
            self.shell.insert(name, (value, place.clone()));
        }
    }

    fn unset(&mut self, arguments: &str, place: &ControlPlace) {
        let arguments = match self.substituted("pre_unset", arguments, place.line) {
            Ok(arguments) => arguments,
            Err(error) => {
                self.unread("pre_unset", &error, place);
                return;
            }
        };
        for word in words(&arguments) {
            let name = word.text.to_ascii_lowercase();
            if let Some((value, _)) = self.shell.remove(&name)
                && circuit_variable(&name, &value).is_some()
            {
                self.preload.answered.push(place.clone());
            }
        }
    }

    /// Say why a command was not read, and leave it for a script to refuse.
    fn unread(&mut self, command: &str, error: &ControlError, place: &ControlPlace) {
        self.report(
            place,
            format!("control command '{command}' ignored; {}", error.message),
        );
        self.preload.script = true;
    }

    /// A command's words with the variables earlier `pre_` commands set.
    fn substituted(
        &self,
        command: &str,
        arguments: &str,
        line: usize,
    ) -> Result<String, ControlError> {
        let refused = |message: String| {
            Err(ControlError::new(
                line,
                super::ControlErrorKind::Expression,
                message,
            ))
        };
        let limit = crate::ResourceLimits::default().max_netlist_bytes;
        substitute(command, arguments, limit, line, &mut |reference| {
            let value = |name: &str| {
                self.shell
                    .get(&name.to_ascii_lowercase())
                    .map(|(value, _)| value)
            };
            match reference {
                Reference::Vector(name) => refused(format!(
                    "'$&{name}' reads a vector, and no vector exists before the circuit is loaded"
                )),
                Reference::Exists(name) => Ok(ShellValue::Word(
                    if value(name).is_some() { "1" } else { "0" }.to_owned(),
                )),
                Reference::Count(name) => value(name).map_or_else(
                    || refused(format!("'$#{name}': no such variable")),
                    |value| Ok(ShellValue::Word(value.count().to_string())),
                ),
                Reference::Words(name) => value(name)
                    .cloned()
                    .map_or_else(|| refused(format!("'${name}': no such variable")), Ok),
            }
        })
    }

    fn report(&mut self, place: &ControlPlace, message: String) {
        const CODE: &str = "control-command-preload";
        self.preload.diagnostics.push(match &place.origin {
            Some(origin) => ParseDiagnostic::warning_at(origin.clone(), CODE, message),
            None => ParseDiagnostic::warning(place.line, CODE, message),
        });
    }

    /// What the deck's `pre_` commands leave set when the circuit is loaded.
    pub fn finish(mut self) -> Result<Preload, ParseError> {
        self.run_pending();
        if let Some(error) = self.error {
            return Err(error);
        }
        for (name, (value, place)) in std::mem::take(&mut self.shell) {
            match circuit_variable(&name, &value) {
                None => {}
                // The script keeps this one, and each analysis it runs reads
                // it then.
                Some(Ok(CircuitVariable::Option { .. }))
                    if self.script_runs && self.preload.script => {}
                Some(Ok(variable)) => self.preload.cards.push(PreloadCard {
                    text: variable.card(&name),
                    place,
                }),
                Some(Err(value)) => self.report(
                    &place,
                    format!("control command 'pre_set' does not set '{name}'; it takes {value}"),
                ),
            }
        }
        let or_reset = if self.script_runs {
            ", or 'reset' to load the circuit again"
        } else {
            ""
        };
        for (name, place) in std::mem::take(&mut self.late) {
            self.report(
                &place,
                format!(
                    "control command 'set' does not change '{name}' in the loaded circuit; use \
                     'pre_set' to set it before the circuit is loaded{or_reset}"
                ),
            );
        }
        Ok(self.preload)
    }
}

impl CircuitVariable<'_> {
    /// The card that says the same.
    fn card(&self, key: &str) -> String {
        match self {
            Self::AutoBridge(value) => format!(".options auto_bridge={value}"),
            Self::NoBridgeFamily => ".RSPICE_AUTO_BRIDGE_FAMILY 0".to_owned(),
            Self::BridgeParameter { node_type, name } => format!(
                ".RSPICE_AUTO_BRIDGE_PARAM {} {}",
                hex_field(node_type),
                hex_field(name)
            ),
            Self::BridgeTemplate {
                setup_card,
                device_card,
                max_nodes,
            } => format!(
                ".RSPICE_AUTO_BRIDGE_TEMPLATE {} {} {} {}",
                hex_field(key),
                hex_field(setup_card),
                hex_field(device_card),
                max_nodes.unwrap_or(0)
            ),
            Self::Option { name, value } => format!(".options {name}={value}"),
        }
    }
}

/// `text` as one word of a card.
fn hex_field(text: &str) -> String {
    use std::fmt::Write;
    text.bytes()
        .fold(String::from("HEX_"), |mut encoded, byte| {
            let _ = write!(encoded, "{byte:02x}");
            encoded
        })
}
