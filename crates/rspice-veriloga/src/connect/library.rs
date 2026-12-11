//! The built-in connect module library.
//!
//! # What the standard supplies, and what it does not
//!
//! Verilog-AMS LRM 2.4 clause 7 supplies a *mechanism* and no library. Section
//! 7.5 makes a connect module "a module"; section 7.6 fixes its shape — two
//! ports, one continuous and one discrete, in one of Table 7-2's three
//! direction combinations — and section 7.7's `connectrules` block says which
//! one bridges which discipline pair. Nowhere does clause 7 name a module a
//! compliant implementation shall provide, or fix a parameter's name or
//! default. The `a2d`, `d2a` and `bidir` of clause 7's figures are
//! illustrations of the mechanism, written without behavioural bodies, and
//! section 7.8.3.1's Figure 7-9 uses them the same way.
//!
//! So these three are **RSpice's**, not the standard's. They are named for the
//! figures because that is what a deck author will write in a `connectrules`
//! block.
//!
//! # Execution
//!
//! These shipped signatures select the engine's built-in connect-rule
//! converters. The compiler proves delegation by comparing the full token
//! sequence of the declaration, including parameters. Comments and spacing may
//! differ; a familiar name alone never replaces an authored body.
//!
//! Other declarations execute through the ordinary mixed runtime with their own
//! parameters, hierarchy and transactional instance state. Discrete processes can
//! sample analog nodes and variables and subscribe to cross, above, timer and
//! event-assigned scalar variables. Other analog event forms require further
//! language support.
//!
//! An authored body can declare its own threshold and loading parameters, and
//! supply ports: further `inout` or `input` electrical ports beside clause
//! 7.6's conversion pair, which the engine wires to the net that powers the
//! boundary. The conversion pair is the discrete port and the first continuous
//! port whose direction completes one of Table 7-2's rows; a port marked with
//! `inh_conn_prop_name` is a supply wherever it stands. Each supply port binds,
//! highest first, to the net the connect statement names
//! (`connect d2a_sup #(.vsup(vdd));`), the net the bridged HDL port's
//! `supplySensitivity` (or `groundSensitivity`) attribute names, the net its
//! own `inh_conn_def_value` names, or the one constant rail that reaches the
//! boundary (the first supply port only), and is refused otherwise.
//!
//! # Three signatures per module
//!
//! [`A2D`], [`D2A`] and [`BIDIR`] declare the converters' whole parameter set,
//! including the fractional thresholds `fthi`/`ftlo`. The full declarations as
//! first shipped, with volt thresholds only, still delegate and accept their
//! own parameters. The earlier, shorter signatures ([`LEGACY_BUILTIN_CONNECT_MODULES`]: a
//! supply and the edge times only) still delegate, so a deck carrying a
//! verbatim copy of one keeps working. A legacy copy accepts only the
//! parameters it declares, and its declared edge-time defaults are not
//! applied: they never were, and the full declaration's defaults stand in
//! for them, exactly as before.
//!
//! # Shipped rule sets
//!
//! [`shipped_rule_sets`] names the rule sets a deck may select with
//! `.options connectrules=<name>` without declaring them: `rspice_builtin`,
//! fixed-supply sets such as `rspice_3v3_fast`, and the supply-tracking
//! `rspice_track_fast`/`rspice_track_slow`.
//!
//! The declarations are the one statement of the converters' defaults: the
//! engine resolves every parameter a delegating module leaves unset with
//! [`resolve_declared_parameters`], defaults that name another parameter
//! (`vthi = fthi * vsup`, `rx = min(rlo, rhi)`, ...) included, and a supply
//! bound live to a net makes the ones that follow the supply track it. The
//! record of each converter quotes the declaration's rule for such a default.
//!
//! # Real-valued boundaries
//!
//! [`R2E`], [`E2R`] and [`RBIDIR`] are the same three rows of Table 7-2 for
//! a `wreal` discrete port, and delegate the same way. They carry a number
//! rather than a logic level, so they have no supply. No rule set selects
//! them: a real port no connect rule reaches converts as before, and a
//! `connect` statement naming one of these chooses its parameters.

/// Which shipped signature a token-equivalent declaration matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuiltinSignature {
    /// The full parameter set: [`A2D`], [`D2A`], [`BIDIR`], and the real
    /// modules [`R2E`], [`E2R`], [`RBIDIR`].
    Full,
    /// The full parameter set as first shipped, before the fractional
    /// thresholds `fthi`/`ftlo`: an `a2d` or `bidir` whose thresholds are
    /// volts only.
    Absolute,
    /// The earlier signature: a supply and the edge times only.
    Legacy,
}

/// `a2d` — Table 7-2 row 1, continuous `input` and discrete `output`.
///
/// A hysteresis comparator: the output becomes `1` at `vthi` and `0` at
/// `vtlo`, holds between them, and reads `x` once the input has stayed
/// between them for `txdel`. The thresholds default to the fractions `fthi`
/// and `ftlo` of the supply, both one half, so the band is empty and the
/// module is a plain comparator. A fraction follows a supply bound live to a
/// net; a threshold given in volts does not, and giving both is refused.
pub const A2D: &str = "\
connectmodule a2d(a, d);
    input a;
    output d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real vsupmin = 0;
    parameter real fthi = 0.5;
    parameter real ftlo = 0.5;
    parameter real vthi = fthi * vsup;
    parameter real vtlo = ftlo * vsup;
    parameter real txdel = inf;
    parameter real tdrise = 0;
    parameter real tdfall = 0;
endmodule
";

/// [`A2D`] as first shipped, with volt thresholds only.
const ABSOLUTE_A2D: &str = "\
connectmodule a2d(a, d);
    input a;
    output d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real vsupmin = 0;
    parameter real vthi = vsup / 2;
    parameter real vtlo = vsup / 2;
    parameter real txdel = inf;
    parameter real tdrise = 0;
    parameter real tdfall = 0;
endmodule
";

/// `d2a` — Table 7-2 row 2, discrete `input` and continuous `output`.
///
/// Each driver is a Thevenin source whose level and resistance follow its
/// state and strength: `vlo` behind `rlo` for a strong 0, `vhi` behind `rhi`
/// for a strong 1, `vx` behind `rx` for `x`, and `vz` behind `rz` for `z`,
/// with `rsup`, `rpull` and `rweak` for the other drive strengths. A change
/// takes the full `trise` or `tfall`, `tdelay` after the event.
///
/// The `x` level is deliberately not an error: a four-state net is `x` before
/// anything drives it, so refusing `x` would refuse every design at time zero.
pub const D2A: &str = "\
connectmodule d2a(d, a);
    input d;
    output a;
    logic d;
    electrical a;

    parameter real vsup = 3.3;
    parameter real vsupmin = 0;
    parameter real vlo = 0;
    parameter real vhi = vsup;
    parameter real vx = (vlo + vhi) / 2;
    parameter real vz = vx;
    parameter real rlo = 20;
    parameter real rhi = 20;
    parameter real rx = min(rlo, rhi);
    parameter real rz = inf;
    parameter real rsup = min(rlo, rhi) / 10;
    parameter real rpull = 10e3;
    parameter real rweak = 100e3;
    parameter real trise = 0;
    parameter real tfall = 0;
    parameter real tdelay = 0;
endmodule
";

/// `bidir` — Table 7-2 row 3, both ports `inout`.
///
/// Section 7.6's third example: a module of this kind "can bridge any mixed
/// port", which is why a bidirectional rule is ranked *below* a unidirectional
/// one that also fits rather than tying with it — see [`super::ConnectRuleTable::select`].
///
/// The [`D2A`] driven by the port's own drivers and the [`A2D`] reading the
/// same node for the port's receivers, both at once: `tdrise`/`tdfall` are the
/// receiving half's delays and `tdelay` the driving half's.
pub const BIDIR: &str = "\
connectmodule bidir(a, d);
    inout a;
    inout d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real vsupmin = 0;
    parameter real fthi = 0.5;
    parameter real ftlo = 0.5;
    parameter real vthi = fthi * vsup;
    parameter real vtlo = ftlo * vsup;
    parameter real txdel = inf;
    parameter real tdrise = 0;
    parameter real tdfall = 0;
    parameter real vlo = 0;
    parameter real vhi = vsup;
    parameter real vx = (vlo + vhi) / 2;
    parameter real vz = vx;
    parameter real rlo = 20;
    parameter real rhi = 20;
    parameter real rx = min(rlo, rhi);
    parameter real rz = inf;
    parameter real rsup = min(rlo, rhi) / 10;
    parameter real rpull = 10e3;
    parameter real rweak = 100e3;
    parameter real trise = 0;
    parameter real tfall = 0;
    parameter real tdelay = 0;
endmodule
";

/// [`BIDIR`] as first shipped, with volt thresholds only.
const ABSOLUTE_BIDIR: &str = "\
connectmodule bidir(a, d);
    inout a;
    inout d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real vsupmin = 0;
    parameter real vthi = vsup / 2;
    parameter real vtlo = vsup / 2;
    parameter real txdel = inf;
    parameter real tdrise = 0;
    parameter real tdfall = 0;
    parameter real vlo = 0;
    parameter real vhi = vsup;
    parameter real vx = (vlo + vhi) / 2;
    parameter real vz = vx;
    parameter real rlo = 20;
    parameter real rhi = 20;
    parameter real rx = min(rlo, rhi);
    parameter real rz = inf;
    parameter real rsup = min(rlo, rhi) / 10;
    parameter real rpull = 10e3;
    parameter real rweak = 100e3;
    parameter real trise = 0;
    parameter real tfall = 0;
    parameter real tdelay = 0;
endmodule
";

/// `r2e` — real to electrical, Table 7-2 row 2 for a `wreal` port.
///
/// The port's resolved real value behind `rout`: an ideal source at the
/// default 0, as an HDL real output converts with no connect rule. A change
/// takes the full `trise` (upward) or `tfall` (downward).
pub const R2E: &str = "\
connectmodule r2e(d, a);
    input d;
    output a;
    logic d;
    wreal d;
    electrical a;

    parameter real rout = 0;
    parameter real trise = 1e-9;
    parameter real tfall = 1e-9;
endmodule
";

/// `e2r` — electrical to real, Table 7-2 row 1 for a `wreal` port.
///
/// The node's voltage, sampled at accepted analog steps: at every one at the
/// default `vdelta = 0`, otherwise once the node has moved `vdelta` from the
/// last value published, and never sooner than `ttol` after it. It names no
/// future time, so it never moves the step sequence.
pub const E2R: &str = "\
connectmodule e2r(a, d);
    input a;
    output d;
    electrical a;
    logic d;
    wreal d;

    parameter real vdelta = 0;
    parameter real ttol = 0;
endmodule
";

/// `rbidir` — both, Table 7-2 row 3 for a `wreal` port.
///
/// [`R2E`] driven by the port's own drivers and [`E2R`] publishing to the
/// port's receivers. Until a driver of the port has produced a value the
/// port reads the node; from then on it drives the node behind `rout`, and
/// its receivers read the net its drivers resolve. `rout` is finite by
/// default so the port can share its node with other sources.
pub const RBIDIR: &str = "\
connectmodule rbidir(a, d);
    inout a;
    inout d;
    electrical a;
    logic d;
    wreal d;

    parameter real rout = 20;
    parameter real trise = 1e-9;
    parameter real tfall = 1e-9;
    parameter real vdelta = 0;
    parameter real ttol = 0;
endmodule
";

/// The real-valued built-in connect modules, in declaration order.
pub const BUILTIN_REAL_CONNECT_MODULES: [(&str, &str); 3] =
    [("r2e", R2E), ("e2r", E2R), ("rbidir", RBIDIR)];

/// The earlier `a2d` signature, still delegating.
const LEGACY_A2D: &str = "\
connectmodule a2d(a, d);
    input a;
    output d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real tdrise = 1e-9;
    parameter real tdfall = 1e-9;
endmodule
";

/// The earlier `d2a` signature, still delegating.
const LEGACY_D2A: &str = "\
connectmodule d2a(d, a);
    input d;
    output a;
    logic d;
    electrical a;

    parameter real vsup = 3.3;
    parameter real trise = 1e-9;
    parameter real tfall = 1e-9;
endmodule
";

/// The earlier `bidir` signature, still delegating.
const LEGACY_BIDIR: &str = "\
connectmodule bidir(a, d);
    inout a;
    inout d;
    electrical a;
    logic d;

    parameter real vsup = 3.3;
    parameter real trise = 1e-9;
    parameter real tfall = 1e-9;
endmodule
";

/// The earlier signatures of the built-in connect modules, in declaration
/// order. A token-equivalent copy of one delegates with its own parameters.
pub const LEGACY_BUILTIN_CONNECT_MODULES: [(&str, &str); 3] = [
    ("a2d", LEGACY_A2D),
    ("d2a", LEGACY_D2A),
    ("bidir", LEGACY_BIDIR),
];

/// The `connectrules` block that selects the three above for the one
/// discipline pair a SPICE deck can present: `electrical` on the matrix side,
/// `logic` on the event side.
///
/// All three rules are `merged`, section 7.8.3's default, which is what makes
/// several discrete ports on one node share a single bridge instance — the
/// shape the engine's auto-bridge already has, one bridge per node.
pub const BUILTIN_CONNECT_RULES: &str = "\
connectrules rspice_builtin;
    connect a2d;
    connect d2a;
    connect bidir;
endconnectrules
";

/// Every built-in connect module, in declaration order.
pub const BUILTIN_CONNECT_MODULES: [(&str, &str); 3] =
    [("a2d", A2D), ("d2a", D2A), ("bidir", BIDIR)];

/// The whole library as one source file: the three modules followed by the
/// `connectrules` block that selects them.
///
/// One file rather than three, because section 7.7.1 requires a `connect`
/// statement to name a *declared* connect module and
/// [`super::build_connect_rule_table`] reads one [`crate::ast::SourceFile`].
pub fn builtin_connect_library_source() -> String {
    let mut source = String::new();
    for (_, module) in BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str(BUILTIN_CONNECT_RULES);
    source
}

/// The prefix every shipped rule set's name carries. A deck's own
/// `connectrules` block may not use it, so a shipped name is never shadowed.
pub const SHIPPED_RULE_SET_PREFIX: &str = "rspice_";

/// The supplies the fixed-level shipped sets are made for, as their names
/// spell them, and their volts.
const SHIPPED_SUPPLIES: [(&str, f64); 6] = [
    ("1v0", 1.0),
    ("1v2", 1.2),
    ("1v8", 1.8),
    ("2v5", 2.5),
    ("3v3", 3.3),
    ("5v0", 5.0),
];

/// Every shipped connect rule set, in the order a list offers them: its name
/// and its `connectrules` block, which selects [`A2D`], [`D2A`] and
/// [`BIDIR`] with that set's overrides.
///
/// - `rspice_builtin`: the modules' own defaults, the deck's supply.
/// - `rspice_<v>_fast` and `rspice_<v>_slow`, for each supply `v` of 1v0,
///   1v2, 1v8, 2v5, 3v3 and 5v0: a static supply of `v` volts, the input
///   switching at 0.7 of it rising and 0.3 falling, and edges of 100 ps
///   (fast) or 1 ns (slow), with an X timeout of 1 ns or 10 ns.
/// - `rspice_track_fast` and `rspice_track_slow`: the same, against the
///   deck's supply (`.param`, a rail bound live, or the default).
///
/// The numbers are RSpice's own; they copy no vendor's rule set.
pub fn shipped_rule_sets() -> Vec<(String, String)> {
    let block = |name: &str, supply: Option<f64>, edge: &str, timeout: &str| {
        let vsup = supply.map_or(String::new(), |volts| format!(".vsup({volts:?}), "));
        (
            name.to_owned(),
            format!(
                "connectrules {name};\n    connect a2d #({vsup}.ftlo(0.3), .fthi(0.7), \
                 .txdel({timeout}));\n    connect d2a #({vsup}.trise({edge}), \
                 .tfall({edge}));\n    connect bidir #({vsup}.ftlo(0.3), .fthi(0.7), \
                 .txdel({timeout}), .trise({edge}), .tfall({edge}));\nendconnectrules\n"
            ),
        )
    };
    let mut sets = vec![(
        "rspice_builtin".to_owned(),
        BUILTIN_CONNECT_RULES.to_owned(),
    )];
    for (spelled, volts) in SHIPPED_SUPPLIES {
        sets.push(block(
            &format!("rspice_{spelled}_fast"),
            Some(volts),
            "100p",
            "1n",
        ));
        sets.push(block(
            &format!("rspice_{spelled}_slow"),
            Some(volts),
            "1n",
            "10n",
        ));
    }
    sets.push(block("rspice_track_fast", None, "100p", "1n"));
    sets.push(block("rspice_track_slow", None, "1n", "10n"));
    sets
}

/// The shipped library a deck selects a shipped rule set from: the three
/// modules followed by every [`shipped_rule_sets`] block.
pub fn shipped_connect_library_source() -> String {
    let mut source = String::new();
    for (_, module) in BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    for (_, block) in shipped_rule_sets() {
        source.push_str(&block);
    }
    source
}

/// The shipped declaration of the connect module `name`, for a source whose
/// `connectrules` names it without declaring it.
pub(crate) fn shipped_module(name: &str) -> Option<crate::ast::Module> {
    let (_, text) = BUILTIN_CONNECT_MODULES
        .iter()
        .chain(&BUILTIN_REAL_CONNECT_MODULES)
        .find(|(shipped, _)| *shipped == name)?;
    let tokens = crate::lexer::Lexer::new(text, crate::source::SourceId::new(0))
        .collect_tokens()
        .ok()?;
    crate::parser::Parser::new(&tokens)
        .parse()
        .ok()?
        .items
        .into_iter()
        .find_map(|item| match item {
            crate::ast::Item::ConnectModule(module) => Some(module),
            _ => None,
        })
}

/// One parameter of a shipped connect module, resolved as its declaration
/// states it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredParameter {
    pub name: smol_str::SmolStr,
    /// The connect statement's value, else the declared default evaluated
    /// over the parameters declared before it.
    pub value: f64,
    /// Whether the connect statement gave it.
    pub given: bool,
    /// The declared default as the declaration writes it (`fthi * vsup`),
    /// where it names other parameters; `None` for a number.
    pub rule: Option<String>,
    /// Whether the value follows the supply: a default that names `vsup`, or
    /// a parameter whose value follows it.
    pub follows_supply: bool,
}

/// The declaration of the shipped module `module` under `signature`.
fn declaration(module: &str, signature: BuiltinSignature) -> Option<&'static str> {
    let modules: &[(&str, &str)] = match signature {
        BuiltinSignature::Full => &BUILTIN_CONNECT_MODULES,
        BuiltinSignature::Absolute => &ABSOLUTE_BUILTIN_CONNECT_MODULES,
        BuiltinSignature::Legacy => &LEGACY_BUILTIN_CONNECT_MODULES,
    };
    modules
        .iter()
        .chain(match signature {
            BuiltinSignature::Full => BUILTIN_REAL_CONNECT_MODULES.iter(),
            _ => [].iter(),
        })
        .find(|(name, _)| *name == module)
        .map(|(_, text)| *text)
}

/// The parameter declarations of `text`'s one connect module.
fn parameter_declarations(text: &str) -> Option<Vec<crate::ast::ParameterDecl>> {
    let tokens = crate::lexer::Lexer::new(text, crate::source::SourceId::new(0))
        .collect_tokens()
        .ok()?;
    crate::parser::Parser::new(&tokens)
        .parse()
        .ok()?
        .items
        .into_iter()
        .find_map(|item| match item {
            crate::ast::Item::ConnectModule(module) => Some(module.parameters),
            _ => None,
        })
}

/// The names of the parameters the shipped module `module` declares under
/// `signature`, in declaration order; `None` for a module the library does
/// not ship under it.
pub fn declared_parameter_names(
    module: &str,
    signature: BuiltinSignature,
) -> Option<Vec<smol_str::SmolStr>> {
    let declarations = parameter_declarations(declaration(module, signature)?)?;
    Some(
        declarations
            .into_iter()
            .map(|parameter| parameter.name)
            .collect(),
    )
}

/// Every parameter of the shipped module `module`'s declaration under
/// `signature`, in declaration order: the value `given` names, else the
/// declared default, evaluated over the parameters before it with `vsup` at
/// `supply`. `vsup` is the supply, so it is `supply` whatever `given` says.
///
/// The declaration is the one statement of the module's defaults, so a
/// converter the library delegates to converts at what it says, and the
/// record of the converter quotes it.
pub fn resolve_declared_parameters(
    module: &str,
    signature: BuiltinSignature,
    supply: f64,
    given: &[(&str, f64)],
) -> Result<Vec<DeclaredParameter>, String> {
    let text = declaration(module, signature)
        .ok_or_else(|| format!("the library ships no '{module}' with that signature"))?;
    let declarations = parameter_declarations(text)
        .ok_or_else(|| format!("the shipped declaration of '{module}' does not parse"))?;
    let mut resolved: Vec<DeclaredParameter> = Vec::with_capacity(declarations.len());
    for parameter in declarations {
        let default = parameter.default.as_ref().ok_or_else(|| {
            format!(
                "the shipped declaration of '{module}' gives '{}' no default",
                parameter.name
            )
        })?;
        let mut names = Vec::new();
        named_parameters(default, &mut names);
        names.retain(|name| name != "inf");
        let declared = |name: &str| resolved.iter().find(|earlier| earlier.name == name);
        if let Some(missing) = names.iter().find(|name| declared(name).is_none()) {
            return Err(format!(
                "the shipped declaration of '{module}' defaults '{}' to '{missing}', which it \
                 does not declare before it",
                parameter.name
            ));
        }
        let is_supply = parameter.name == "vsup";
        let stated = given
            .iter()
            .find(|(name, _)| !is_supply && parameter.name == *name)
            .map(|(_, value)| *value);
        let value = match stated {
            _ if is_supply => supply,
            Some(value) => value,
            None => evaluate(default, &|name| declared(name).map(|earlier| earlier.value))
                .ok_or_else(|| {
                    format!(
                        "the shipped declaration of '{module}' gives '{}' a default this \
                         library cannot evaluate",
                        parameter.name
                    )
                })?,
        };
        let follows_supply = is_supply
            || (stated.is_none()
                && names
                    .iter()
                    .any(|name| declared(name).is_some_and(|earlier| earlier.follows_supply)));
        let rule = (!names.is_empty()).then(|| {
            let span = default.span();
            text.get(span.start as usize..span.end as usize)
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
        resolved.push(DeclaredParameter {
            name: parameter.name,
            value,
            given: stated.is_some(),
            rule,
            follows_supply,
        });
    }
    Ok(resolved)
}

/// The identifiers `expression` reads, in order.
fn named_parameters(expression: &crate::ast::Expression, names: &mut Vec<smol_str::SmolStr>) {
    use crate::ast::Expression;
    match expression {
        Expression::Identifier(identifier) => {
            if !names.contains(&identifier.name) {
                names.push(identifier.name.clone());
            }
        }
        Expression::Binary(binary) => {
            named_parameters(&binary.left, names);
            named_parameters(&binary.right, names);
        }
        Expression::Unary(unary) => named_parameters(&unary.operand, names),
        Expression::Call(call) => {
            for argument in &call.args {
                named_parameters(argument, names);
            }
        }
        _ => {}
    }
}

/// The value of a declared default: numbers, `inf`, the parameters before
/// it, the four arithmetic operators, negation, and `min` and `max`, which is
/// every form the shipped declarations write. `None` for anything else.
fn evaluate(
    expression: &crate::ast::Expression,
    parameter: &dyn Fn(&str) -> Option<f64>,
) -> Option<f64> {
    use crate::ast::{BinaryOp, Expression, UnaryOp};
    match expression {
        Expression::Number(number) => Some(number.value),
        Expression::Identifier(identifier) if identifier.name == "inf" => Some(f64::INFINITY),
        Expression::Identifier(identifier) => parameter(&identifier.name),
        Expression::Unary(unary) => {
            let operand = evaluate(&unary.operand, parameter)?;
            match unary.op {
                UnaryOp::Neg => Some(-operand),
                UnaryOp::Pos | UnaryOp::ToReal => Some(operand),
                _ => None,
            }
        }
        Expression::Binary(binary) => {
            let left = evaluate(&binary.left, parameter)?;
            let right = evaluate(&binary.right, parameter)?;
            match binary.op {
                BinaryOp::Add => Some(left + right),
                BinaryOp::Sub => Some(left - right),
                BinaryOp::Mul => Some(left * right),
                BinaryOp::Div => Some(left / right),
                _ => None,
            }
        }
        Expression::Call(call) if call.args.len() == 2 => {
            let left = evaluate(&call.args[0], parameter)?;
            let right = evaluate(&call.args[1], parameter)?;
            match call.name.as_str() {
                "min" => Some(left.min(right)),
                "max" => Some(left.max(right)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The first-shipped full signatures, which still delegate.
const ABSOLUTE_BUILTIN_CONNECT_MODULES: [(&str, &str); 2] =
    [("a2d", ABSOLUTE_A2D), ("bidir", ABSOLUTE_BIDIR)];

/// Conservative delegation proof: comments and whitespace may differ, but
/// every declaration token, parameter default and body token must match a
/// shipped signature, current or legacy. A familiar module name alone grants
/// no delegation. A shipped module `rules` names without the source declaring
/// it is the shipped declaration itself.
pub(crate) fn equivalent_declarations(
    source: &str,
    file: &crate::ast::SourceFile,
    rules: &super::ConnectRuleTable,
) -> std::collections::BTreeMap<String, BuiltinSignature> {
    let tokens = |source: &str| {
        crate::lexer::Lexer::new(source, crate::source::SourceId::new(0))
            .collect_tokens()
            .ok()
            .map(|tokens| {
                tokens
                    .into_iter()
                    .map(|token| (token.kind, token.text))
                    .collect::<Vec<_>>()
            })
    };
    file.items
        .iter()
        .filter_map(|item| {
            let crate::ast::Item::ConnectModule(module) = item else {
                return None;
            };
            let declaration =
                tokens(source.get(module.span.start as usize..module.span.end as usize)?)?;
            let signatures: [(BuiltinSignature, &[(&str, &str)]); 4] = [
                (BuiltinSignature::Full, &BUILTIN_CONNECT_MODULES),
                (BuiltinSignature::Full, &BUILTIN_REAL_CONNECT_MODULES),
                (
                    BuiltinSignature::Absolute,
                    &ABSOLUTE_BUILTIN_CONNECT_MODULES,
                ),
                (BuiltinSignature::Legacy, &LEGACY_BUILTIN_CONNECT_MODULES),
            ];
            signatures.into_iter().find_map(|(signature, modules)| {
                let (_, reference) = modules.iter().find(|(name, _)| module.name == *name)?;
                (tokens(reference)? == declaration).then(|| (module.name.to_string(), signature))
            })
        })
        .chain(
            rules
                .implicit_modules()
                .map(|name| (name.to_string(), BuiltinSignature::Full)),
        )
        .collect()
}

#[cfg(test)]
mod tests;
