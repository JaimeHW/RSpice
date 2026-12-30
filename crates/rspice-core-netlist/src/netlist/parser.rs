//! SPICE netlist parser using token-based parsing
//!
//! Parses standard SPICE netlist format with extensions including:
//! - Sloppy syntax (commas, trailing parameters)
//! - PULSE/SIN/PWL/EXP source specifications with parentheses
//! - .PARAM statements with expression evaluation
//! - Subcircuit definitions and instances
use crate::config::ExpressionDialect;

use super::data_table::data_table_parameter_name_is_valid;
use super::expr::{behavioral_expression_references_runtime_quantity, eval_expression};
use super::include::{ExpandedSource, ExpandedSourceItem};
use super::lexer::{LexError, TokenKind, parse_spice_value, parse_spice_value_complete, tokenize};
use super::local_names::{LocalReference, PossibleNames, name_without_branches};
use super::mutual_inductor::{
    MutualInductorSemanticRecord, validate_mutual_inductor_semantic_records_with_abort,
};
use super::part_cards::{
    is_card_annotation, is_functional_part_type, part_cards, part_circuit, unknown_part,
    unusable_setting,
};
use super::remove_unused::{
    designator_type as removeunused_designator_type,
    filter_elements_with_abort as filter_removeunused_elements_with_abort,
};
use super::xspice_parser;
use super::{
    AcMatchCard, AnalysisCard, AnalysisCardError, AnalysisCardIssue, AnalysisCommand, BjtType,
    DataTable, DcMatchCard, DeviceInitialConditionDirective, DeviceInitialConditionEntry,
    DeviceInitialConditionError, DeviceInitialConditionSource, DuplicateModelParameterError,
    Element, ElementKind, EnvelopeCard, FftAnalysis, FftFormat, FftOutput, FftWindow,
    FreqVariation, HbCard, InitialCondition, JfetType, LinAnalysis, MesfetType,
    MissingSubcircuitEndsBoundary, MissingSubcircuitEndsError, ModelDef, MonteCarloCommand,
    MonteCarloDistribution, MosType, Netlist, NetlistSourceLocation, NodeSet, OutputAnalysisKind,
    OutputDirectiveKind, OutputOperand, OutputOperandKind, OutputRequest, PacCard, ParamContext,
    ParameterDefinitionKind, ParameterRedefinitionDiagnosticPolicy, ParameterRedefinitionError,
    ParameterRedefinitionPolicy, ParametricValue, ParseDiagnostic, ParseError, ParseWithAbortError,
    PartTolerance, PartToleranceDistribution, PeriodicSourceSelector, PeriodicSweep, PnoiseCard,
    PnoiseReference, PoleZeroAnalysisType, PoleZeroTransferType, PrintDelimiter,
    PspiceChebyshevKind, PspiceDelaySelect, PspiceUTiming, PspiceUTimingMode, PssCard, PstbCard,
    PxfCard, RemoveUnusedDeviceType, RemoveUnusedPolicy, SaveSet, SaveSignal, SensitivityAcSweep,
    SimulationOptions, SourceMultiplicity, SourceRfPort, SourceSpec, SpCardPort,
    SpectreStatisticsPlan, StartupDiagnosticCode, StartupDirectiveDisposition,
    StartupDirectiveEntry, StartupDirectiveKind, StartupDirectiveRecord, StartupDirectiveScope,
    StatisticalParamMode, StepCommand, StepSweep, StepTarget, SubcircuitDef, SwitchState,
    TransferSpec, TransientNoiseConfig, VerilogAInclude, XyceAddResistorMode, XyceAddResistorSpec,
    XyceAddResistorsPolicy, display_source_path, ensure_parse_not_aborted,
    finish_non_aborting_parse, poll_parse_abort, poll_parse_text,
    validate_startup_directives_with_abort,
};
use super::{ElementParameterDirection, ParameterDirectionCapture};
use super::{UnreadSourceReason, UnreadSourceRegion};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::expr::Derivative;
use crate::numerics::integration::{XYCE_DEFAULT_NLMAX, XYCE_DEFAULT_NLMIN};
use rspice_core_base::statistical_draws;
use std::collections::{HashMap, HashSet};

mod analysis_card_scan;
mod body;
mod card_binding;
mod chebyshev_synthesis;
mod command_parsers;
mod commands;
pub(crate) mod dialect;
#[doc(hidden)]
pub use dialect::{RootSpiceDeclarations, mask_overridden_spice_dialect, root_spice_declarations};
mod forward_params;
mod literal_warnings;
mod option_names;
mod refused_cards;
pub use refused_cards::RefusedCard;
mod resistor_geometry;
mod root_redefinitions;
mod root_scans;
mod scopes;
mod startup_cards;
mod stream;
mod temperature;
use root_redefinitions::{
    RootDefinitionKind, RootRedefinitions, parse_with_settled_root_redefinitions,
};
pub(super) use stream::NumericParseAbort;
use stream::TokenStream;

use super::InstanceBodies;
use super::subcircuit_body::UnreadCard;
pub(super) use instance_choice::{LateRefusal, leave_late_refusals};
use option_names::OptionId;
use temperature::{
    ParserTemperatures, TemperatureDirective, TemperaturePassError, apply_replayed_temperature,
    is_temp_head, parse_with_consistent_temperatures, prescan_temperature_options,
    replayed_temperature,
};

pub use commands::analysis::{
    ANALYSIS_KEYWORDS, AnalysisKeyword, analysis_keyword, is_analysis_directive,
};
pub use commands::{option_package_key_is_known, parse_save_probe};
pub use option_names::{
    OPTION_NAMES, OPTION_PACKAGES, OPTIONS_CARD_SPELLINGS, OptionName, OptionPackage, OptionScope,
    is_options_card, option_name, option_package, package_reads_open_names,
};

/// Apply an ordered control `option` command using the ordinary option grammar.
/// A private candidate prevents a late invalid assignment from publishing the
/// earlier assignments on the same command line.
#[doc(hidden)]
pub fn control_options(
    arguments: &str,
    line: usize,
    params: &ParamContext,
    current: &SimulationOptions,
    abort: &dyn AbortSignal,
) -> Result<SimulationOptions, ParseWithAbortError> {
    options_overlay(arguments, line, params, current, true, abort)
}

/// Apply one `.OPTIONS` argument list to a materialized circuit's options.
/// Expressions use the supplied parameter context; devices and statistical
/// realizations are not reparsed. Unsupported or malformed assignments fail
/// atomically. The argument list excludes the `.OPTIONS` keyword and newline.
pub fn simulation_options_with_overrides(
    arguments: &str,
    params: &ParamContext,
    current: &SimulationOptions,
    abort: &dyn AbortSignal,
) -> Result<SimulationOptions, ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    if arguments.contains(['\n', '\r']) {
        return Err(ParseError::Syntax {
            line: 1,
            message: "An options override must contain one argument list".into(),
        }
        .into());
    }
    options_overlay(arguments, 1, params, current, false, abort)
}

fn options_overlay(
    arguments: &str,
    line: usize,
    params: &ParamContext,
    current: &SimulationOptions,
    control_command: bool,
    abort: &dyn AbortSignal,
) -> Result<SimulationOptions, ParseWithAbortError> {
    let cancellation = NumericParseAbort::new(abort);
    let abort: &dyn AbortSignal = &cancellation;
    ensure_parse_not_aborted(abort)?;
    let mut stream = TokenStream::new(tokenize(arguments).map_err(|error| ParseError::Syntax {
        line,
        message: error.message(),
    })?)
    .with_abort(abort);
    let mut candidate = current.clone();
    let mut diagnostics = Vec::new();
    let parsed = commands::parse_options_command(
        &mut stream,
        line,
        params,
        current.spice_dialect.unwrap_or(params.source_rules.dialect),
        &mut candidate,
        &mut HashSet::new(),
        &mut diagnostics,
        None,
        control_command,
        None,
    );
    cancellation.finish(parsed)?;
    ensure_parse_not_aborted(abort)?;
    // An options overlay has no parser-diagnostic publication channel. Refuse
    // unsupported settings instead of silently discarding their diagnostics.
    if let Some(diagnostic) = diagnostics.first() {
        return Err(ParseError::Syntax {
            line,
            message: diagnostic.message.clone(),
        }
        .into());
    }
    Ok(candidate)
}

mod acmatch_card;
mod conditionals;
mod dcmatch_card;
mod deferred_transfer;
mod dialect_instances;
mod dynamic_operators;
#[doc(hidden)]
pub use dynamic_operators::{
    IntegralNode, ddt_operand_source, integral_nodes, integrals_to_expressions,
};
mod elements;
mod freq_synthesis;
mod hb_card;
mod instance_choice;
mod instance_names;
mod laplace_synthesis;
mod line;
mod model_tolerances;
pub(super) use model_tolerances::resolve_tolerance_values;
mod machine;
mod model_references;
mod named_parts;
pub use named_parts::LibraryModel;
#[doc(hidden)]
pub mod monte_carlo_identity;
mod nport;
mod periodic_cards;
mod psp_card;
mod pspice_hdl;
mod pspice_interface;
mod pspice_stim;
mod qpac_card;
mod qpnoise_card;
mod qpsp_card;
mod qpss_card;
mod qpxf_card;
mod scoping;
mod source_specs;
mod special_function;
mod state;
mod tlines;
mod urc;
mod values;

use chebyshev_synthesis::{ChebyshevSpec, synthesize_chebyshev};
use command_parsers::*;
use commands::*;
use conditionals::*;
pub(in crate::netlist) use deferred_transfer::realize_deferred_transfer;
use deferred_transfer::set_owner_multiplicity;
pub(super) use dynamic_operators::called_names;
use dynamic_operators::*;
pub(in crate::netlist) use elements::lower_deferred_rf_port;
pub(crate) use elements::read_subckt_optional_ports;
use elements::*;
use freq_synthesis::*;
pub(in crate::netlist) use laplace_synthesis::TransferExpression;
use laplace_synthesis::*;
pub(in crate::netlist) use line::spice_comment_start;
use line::*;
pub use line::{SourceKind, comment_ranges, comment_start};
pub(crate) use nport::is_nport_model_type;
pub use nport::{NPortParameterKind, check_nport_model_card, nport_parameter, nport_word_value};
use pspice_interface::*;
use pspice_stim::*;
pub(in crate::netlist) use root_scans::RootScansCell;
use scoping::*;
pub use source_specs::{
    independent_source_file_dependency, parse_source_spec_text,
    parse_source_spec_text_with_provenance,
};
pub(super) use source_specs::{
    map_source_spec_values, normalize_deferred_source_file_path,
    parse_source_spec_text_with_direction_and_abort,
};
use state::*;
use tlines::*;
pub(in crate::netlist) use urc::{diode_model_name, realize_urc_line};
pub(in crate::netlist) use values::param_is_part_annotation;
use values::*;

/// Parse one Verilog-A source directive without mutating parser state.
///
/// `.va`, `.veriloga`, `.hdl`, `.vams`, `.verilog` and `.ahdl_include` all name
/// this directive.
/// Library acquisition uses the same tokenizer as executable-netlist parsing
/// so authenticated AHDL dependency edges cannot disagree with execution.
pub fn parse_veriloga_source_directive(line: &str) -> Option<VerilogAInclude> {
    line::parse_veriloga_directive(
        line::strip_inline_semicolon_comment_with_non_semicolon_comments(line, true),
    )
}

/// Whether one SPICE body record is a terminal `.end` card.
///
/// Uses the parser's dialect-specific comment rules, including semicolons
/// immediately after the directive. Callers scanning root source must exclude
/// its title record; included model-card fragments have no title to exclude.
/// This classifies a physical record and does not validate surrounding scopes.
pub fn is_spice_end_card(line: &str, dialect: ExpressionDialect) -> bool {
    if dialect == ExpressionDialect::Xyce && xyce_physical_line_is_comment(line) {
        return false;
    }
    strip_spice_inline_comment(line, dialect)
        .trim()
        .eq_ignore_ascii_case(".end")
}

/// Remove an inline SPICE comment using the parser's quote and dialect rules.
/// This does not classify full-line comments or the root deck's title record.
pub fn strip_spice_inline_comment(line: &str, dialect: ExpressionDialect) -> &str {
    strip_inline_semicolon_comment_with_non_semicolon_comments(
        line,
        dialect != ExpressionDialect::Xyce,
    )
}

/// Remove an unquoted `;` comment: the one inline-comment rule every dialect
/// shares. ngspice ends a card at any `;` outside quotes
/// (`inp_stripcomments_line` in inpcom.c), and so does Xyce's field scanner
/// (`SpiceSeparatedFieldTool::NextChar_`).
pub(crate) fn strip_semicolon_comment(line: &str) -> &str {
    strip_inline_semicolon_comment_with_non_semicolon_comments(line, false)
}

#[cfg(test)]
mod end_card_tests {
    use super::*;

    /// A quote ends at the next one, so a comment after a string that ends
    /// in a backslash is stripped: LTspice reads `file="d\";junk"` as `d\`
    /// and the comment `;junk"`.
    #[test]
    fn a_comment_after_a_trailing_backslash_is_stripped() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            assert_eq!(
                strip_spice_inline_comment(r#"V1 a 0 PWL file="d\";junk""#, dialect),
                r#"V1 a 0 PWL file="d\""#,
                "{dialect:?}"
            );
            assert_eq!(
                strip_spice_inline_comment(r#".options hdl_rundir="C:\runs\" ; c"#, dialect),
                r#".options hdl_rundir="C:\runs\" "#,
                "{dialect:?}"
            );
        }
    }

    /// A Verilog source line keeps a Windows path's separators, in either
    /// quote, a trailing one included.
    #[test]
    fn a_verilog_source_path_keeps_its_backslashes() {
        for (line, path, module) in [
            (r#".va "C:\hdl\top.va" top"#, r"C:\hdl\top.va", Some("top")),
            (r".hdl 'lib\leaf.v'", r"lib\leaf.v", None),
            (
                r#".va "\\server\share\cells\" module=cell"#,
                r"\\server\share\cells\",
                None,
            ),
        ] {
            let include = parse_veriloga_source_directive(line).expect(line);
            assert_eq!(include.file_path, std::path::Path::new(path), "{line}");
            assert_eq!(include.model_name.as_deref(), module, "{line}");
        }
    }

    #[test]
    fn end_card_recognition_matches_dialect_termination() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for terminal in [".end", ".END;done", ".end ; done"] {
                assert!(is_spice_end_card(terminal, dialect));
                let parsed = Netlist::parse_with_options(
                    &format!("title\nR1 1 0 1k\n{terminal}\nR2 2 0 2k\n"),
                    NetlistParseOptions {
                        expression_dialect: dialect,
                        ..Default::default()
                    },
                )
                .expect("terminal card stops the circuit");
                assert_eq!(parsed.elements.len(), 1, "{dialect:?}: {terminal}");
            }
            for non_terminal in [
                ".ends cell",
                ".endc",
                ".endl TT",
                ".enddata",
                "*.end",
                "+ .end",
                ".end trailing",
                ".end$node",
                ".end//node",
                ".end ';quoted'",
            ] {
                assert!(
                    !is_spice_end_card(non_terminal, dialect),
                    "{dialect:?}: {non_terminal}"
                );
            }
        }
        for terminal in [".end $ done", ".end //done", "  .end", "\t.end"] {
            assert!(is_spice_end_card(terminal, ExpressionDialect::Ngspice));
            assert!(!is_spice_end_card(terminal, ExpressionDialect::Xyce));
        }
    }
}

type MeasureStatement = crate::netlist::measure::MeasureStatement;

//=============================================================================
// Main Parser
//=============================================================================

/// An ambient supplied before parsing. A default yields to an authored
/// option. A fixed run overrides options. A physical sweep overrides both.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DefaultTemperature {
    celsius: Value,
    pub(super) fixed: bool,
}

// Construction rules out NaN, so comparisons are reflexive.
impl Eq for DefaultTemperature {}

impl DefaultTemperature {
    pub fn from_celsius(value: Value) -> Result<Self, ParseError> {
        Ok(Self {
            celsius: parse_celsius_option("TEMP", value, 0)?,
            fixed: false,
        })
    }

    /// Select the physical ambient while preserving a user parameter named TEMP.
    #[doc(hidden)]
    pub fn fixed_for_run(value: Value) -> Result<Self, ParseError> {
        Ok(Self {
            fixed: true,
            ..Self::from_celsius(value)?
        })
    }
}

/// Options that affect netlist parsing and immediate parameter evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetlistParseOptions {
    /// For relative includes, search only the declaring file's directory
    /// followed by the paths explicitly passed to this parser.
    pub explicit_search_paths_only: bool,
    /// Ambient temperature supplied by the caller for eager evaluation.
    pub default_temperature: Option<DefaultTemperature>,
    /// Retain ordered control scripts for an execution host instead of
    /// promoting selected commands into declarative analysis cards.
    pub retain_control_script: bool,
    pub statistical_mode: StatisticalParamMode,
    /// Runtime seed override, applied before parameter evaluation and retained
    /// in the effective netlist options without rewriting authored source.
    pub statistical_seed: Option<u64>,
    pub expression_dialect: ExpressionDialect,
    /// Compatibility dialect for the deck's own syntax and semantics, the
    /// parse-time half of `--spice-dialect`. `None` takes the deck's
    /// `.options rspice_dialect=` wherever it appears, as the simulation does,
    /// and otherwise RSpice's own (best-available) reading. The ngspice
    /// dialect reproduces ngspice where RSpice otherwise reads a card as
    /// Spectre or HSPICE would, and the ngspice and Xyce dialects read a
    /// `.func` formal inside `v()` or `i()` as the node named after it where
    /// RSpice otherwise reads it as LTspice does.
    pub spice_dialect: Option<crate::config::SpiceDialect>,
    /// Explicit root input profile. Takes precedence over the older
    /// spice_dialect field. Neither option overrides library declarations.
    pub spice_profile: Option<super::SpiceInputProfile>,
    pub parameter_redefinition_policy: ParameterRedefinitionPolicy,
    pub parameter_redefinition_diagnostic_policy: ParameterRedefinitionDiagnosticPolicy,
    /// Limits applied before parser-owned collections are materialized.
    pub resource_limits: crate::resource::ResourceLimits,
    /// Read only the `.model` cards some other card of the deck names, the
    /// families of binned models and the cards those cards name. A run reads
    /// a large library section in the time its few used models take. Off by
    /// default: a parse that lists a deck's models, as an editor or a model
    /// browser does, wants every card. A deck that draws statistical values,
    /// holds HDL that may instantiate a model card or keeps a `.control`
    /// script reads every card.
    pub skip_unreferenced_models: bool,
    /// Read the text as a file a deck includes, checked on its own: its first
    /// line is a card, where a deck's first line is its title. Off by
    /// default: a deck, and a deck's text with its includes read in, starts
    /// with its title.
    pub read_as_include: bool,
    /// Read on past a card that does not read, for a checker that names each
    /// of them: [`Netlist::refused_cards`] then holds their refusals, and a
    /// netlist that cannot be finished without them is refused as
    /// [`ParseError::RefusedCards`]. A run stops at the first. Off by
    /// default.
    pub read_past_refused_cards: bool,
    /// Follow every random value from the function that draws it to the
    /// elements and models it reaches. The netlist's parameter scope then
    /// holds what was found. An override marked `reach` names a parameter
    /// whose value a study draws itself. Off by default.
    #[doc(hidden)]
    pub follow_random_values: bool,
}

impl Default for NetlistParseOptions {
    fn default() -> Self {
        Self {
            explicit_search_paths_only: false,
            default_temperature: None,
            retain_control_script: false,
            statistical_mode: StatisticalParamMode::Sample,
            statistical_seed: None,
            expression_dialect: ExpressionDialect::Ngspice,
            spice_dialect: None,
            spice_profile: None,
            parameter_redefinition_policy: ParameterRedefinitionPolicy::UseLast,
            parameter_redefinition_diagnostic_policy: ParameterRedefinitionDiagnosticPolicy::Silent,
            resource_limits: crate::resource::ResourceLimits::default(),
            skip_unreferenced_models: false,
            read_as_include: false,
            read_past_refused_cards: false,
            follow_random_values: false,
        }
    }
}

impl NetlistParseOptions {
    pub(crate) fn caller_profile(&self) -> Option<super::SpiceInputProfile> {
        self.spice_profile
            .or_else(|| self.spice_dialect.map(Into::into))
    }

    /// These options for a deck whose `.control` script is retained: the
    /// script may name models (`altermod`, `showmod`) that no declarative
    /// card names, so such a deck reads every model card.
    pub(crate) fn with_control_script(self, retained: bool) -> Self {
        Self {
            skip_unreferenced_models: self.skip_unreferenced_models && !retained,
            ..self
        }
    }
}

/// A study override of a root-scope binding, applied before its dependents
/// are evaluated. It is separate from authored redefinition policy.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct ParameterOverride {
    pub name: String,
    pub value: Value,
    pub global: bool,
    pub direction: bool,
    /// Observe what this binding reaches through the scopes it is read in.
    pub reach: bool,
}

#[derive(Debug)]
struct DataTableBuilder {
    opened_at_line: usize,
    name: String,
    params: Vec<String>,
    flat_values: Vec<Value>,
    resource_limits: crate::resource::ResourceLimits,
}

#[derive(Debug)]
struct SourceEventSchedule {
    // Physical comments are read before the previous logical card closes.
    // Track the physical source separately from deferred logical boundaries.
    physical_syntax: Vec<ExpressionDialect>,
    origins: Vec<NetlistSourceLocation>,
    /// Ordered, not hashed: every physical line asks for its events, and
    /// only the few source boundaries have any.
    events: std::collections::BTreeMap<usize, Vec<ExpandedSourceItem>>,
}

impl SourceEventSchedule {
    fn from_expanded(expanded: &ExpandedSource) -> Self {
        let mut origins = Vec::new();
        let mut events = std::collections::BTreeMap::<usize, Vec<ExpandedSourceItem>>::new();
        for item in &expanded.items {
            match item {
                ExpandedSourceItem::Line { origin, .. } => origins.push(origin.clone()),
                event => events.entry(origins.len()).or_default().push(event.clone()),
            }
        }
        Self {
            origins,
            events,
            physical_syntax: Vec::new(),
        }
    }

    fn origin(&self, zero_based_line: usize) -> Option<&NetlistSourceLocation> {
        self.origins.get(zero_based_line)
    }

    fn take_events(&mut self, before_zero_based_line: usize) -> Vec<ExpandedSourceItem> {
        self.events
            .remove(&before_zero_based_line)
            .unwrap_or_default()
    }
}

struct ActiveSourceFrame {
    scope: Option<dialect::Scope>,
    path: std::path::PathBuf,
    entry_subckt_depth: usize,
}

impl DataTableBuilder {
    fn new(
        opened_at_line: usize,
        line: &str,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, ParseWithAbortError> {
        poll_parse_text(abort, line)?;
        let mut fields = line.split_whitespace();
        let _data = fields.next();
        let Some(name) = fields.next() else {
            return Err(ParseError::Syntax {
                line: opened_at_line,
                message: ".DATA requires a table name".to_string(),
            }
            .into());
        };
        let mut params = Vec::new();
        for (index, field) in fields.enumerate() {
            poll_parse_abort(abort, index)?;
            params.push(field.to_string());
        }
        validate_data_table_params_with_abort(opened_at_line, name, &params, abort)?;
        Ok(Self {
            opened_at_line,
            name: name.to_string(),
            params,
            flat_values: Vec::new(),
            resource_limits,
        })
    }

    fn push_line(
        &mut self,
        line_num: usize,
        line: &str,
        params: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        poll_parse_text(abort, line)?;
        let body = line.strip_prefix('+').unwrap_or(line).trim();
        if body.is_empty() {
            return Ok(());
        }
        let mut fields = body.split_whitespace().peekable();
        if fields.peek().is_none() {
            return Ok(());
        }

        if self.params.is_empty() {
            for (index, field) in fields.enumerate() {
                poll_parse_abort(abort, index)?;
                self.params.push(field.to_string());
            }
            validate_data_table_params_with_abort(line_num, &self.name, &self.params, abort)?;
            return Ok(());
        }

        for (index, field) in fields.enumerate() {
            poll_parse_abort(abort, index)?;
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ResultValues,
                self.flat_values.len().saturating_add(1),
                self.resource_limits.max_result_values,
            )
            .map_err(ParseError::from)?;
            self.flat_values.push(parse_data_table_value_with_abort(
                line_num, &self.name, field, params, abort,
            )?);
        }
        ensure_parse_not_aborted(abort)?;
        Ok(())
    }

    fn finish(
        self,
        line_num: usize,
        abort: &dyn AbortSignal,
    ) -> Result<DataTable, ParseWithAbortError> {
        if self.params.is_empty() {
            return Err(ParseError::Syntax {
                line: self.opened_at_line,
                message: format!(".DATA {} has no parameter columns", self.name),
            }
            .into());
        }
        let columns = self.params.len();
        if !self.flat_values.len().is_multiple_of(columns) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    ".DATA {} has {} value(s), which does not fill {} column(s)",
                    self.name,
                    self.flat_values.len(),
                    columns
                ),
            }
            .into());
        }
        let row_count = self.flat_values.len() / columns;
        let mut rows = Vec::new();
        rows.try_reserve_exact(row_count).map_err(|error| {
            ParseError::Io(std::io::Error::other(format!(
                "unable to reserve {row_count} .DATA rows: {error}"
            )))
        })?;
        for (index, chunk) in self.flat_values.chunks_exact(columns).enumerate() {
            poll_parse_abort(abort, index)?;
            rows.push(chunk.to_vec());
        }
        ensure_parse_not_aborted(abort)?;
        Ok(DataTable {
            name: self.name,
            params: self.params,
            rows,
        })
    }
}

fn validate_data_table_params_with_abort(
    line_num: usize,
    table_name: &str,
    params: &[String],
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, param) in params.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        poll_parse_text(abort, param)?;
        if !data_table_parameter_name_is_valid(param) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    ".DATA {table_name} parameter column '{param}' is not a valid parameter name"
                ),
            }
            .into());
        }
    }
    ensure_parse_not_aborted(abort)?;
    Ok(())
}

fn parse_data_table_value_with_abort(
    line_num: usize,
    table_name: &str,
    token: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<Value, ParseWithAbortError> {
    poll_parse_text(abort, token)?;
    if let Ok(value) = parse_spice_value(token) {
        return Ok(value);
    }
    let expr = token
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(token);
    let value = eval_expression(expr, params).map_err(|err| ParseError::Syntax {
        line: line_num,
        message: format!(".DATA {table_name} value '{token}' is not numeric: {err}"),
    })?;
    ensure_parse_not_aborted(abort)?;
    Ok(value)
}

/// Parse a complete netlist from string
pub fn parse_netlist(input: &str) -> Result<Netlist, ParseError> {
    parse_netlist_with_options(input, NetlistParseOptions::default())
}

/// Parse a complete netlist from string with explicit parse options.
pub fn parse_netlist_with_options(
    input: &str,
    options: NetlistParseOptions,
) -> Result<Netlist, ParseError> {
    finish_non_aborting_parse(parse_netlist_with_options_and_abort(
        input, options, &NoAbort,
    ))
}

/// Parse a complete netlist with explicit options and cooperative
/// cancellation.
pub fn parse_netlist_with_options_and_abort(
    input: &str,
    options: NetlistParseOptions,
    abort: &dyn AbortSignal,
) -> Result<Netlist, ParseWithAbortError> {
    parse_netlist_with_parameter_overrides_and_abort(input, options, &[], abort)
}

pub(crate) fn parse_netlist_with_parameter_overrides_and_abort(
    input: &str,
    options: NetlistParseOptions,
    overrides: &[ParameterOverride],
    abort: &dyn AbortSignal,
) -> Result<Netlist, ParseWithAbortError> {
    parse_with_bindings(input, options, overrides, None, abort)
}

pub(super) fn parse_with_bindings(
    input: &str,
    options: NetlistParseOptions,
    overrides: &[ParameterOverride],
    statistics: Option<&SpectreStatisticsPlan>,
    abort: &dyn AbortSignal,
) -> Result<Netlist, ParseWithAbortError> {
    parse_reading_reachable_models(options, |options| {
        parse_with_consistent_random_seed(|seed| {
            parse_with_consistent_temperatures(|temperatures| {
                parse_with_settled_root_redefinitions(|redefinitions| {
                    parse_netlist_impl(
                        input,
                        options,
                        None,
                        None,
                        ParserReplay {
                            seed,
                            temperatures,
                            redefinitions: Some(redefinitions),
                            scans: None,
                            statistics,
                        },
                        overrides,
                        abort,
                    )
                })
            })
        })
    })
}

/// Parse under `options`, then once more reading every `.model` card when a
/// parse that skipped some finds HDL in the deck: a design may instantiate a
/// deck model card that no card of the deck names. A library module
/// instantiates none.
fn parse_reading_reachable_models(
    options: NetlistParseOptions,
    mut parse: impl FnMut(NetlistParseOptions) -> Result<Netlist, ParseWithAbortError>,
) -> Result<Netlist, ParseWithAbortError> {
    let mut netlist = parse(options)?;
    let deck_hdl = (netlist.veriloga_includes)
        .iter()
        .any(|include| !include.is_library_module());
    if netlist.skipped_model_cards != 0 && deck_hdl {
        drop(netlist);
        netlist = parse(NetlistParseOptions {
            skip_unreferenced_models: false,
            ..options
        })?;
    }
    if netlist.options.xtrtol.is_some() && !netlist.places_a_devices() {
        netlist.options.xtrtol = None;
    }
    Ok(netlist)
}

pub(crate) fn parse_expanded_netlist_with_parameter_overrides_and_abort(
    expanded: &ExpandedSource,
    scans: &RootScansCell,
    options: NetlistParseOptions,
    overrides: &[ParameterOverride],
    statistics: Option<&SpectreStatisticsPlan>,
    abort: &dyn AbortSignal,
) -> Result<Netlist, ParseWithAbortError> {
    let rendered = expanded.render();
    let mut netlist = parse_reading_reachable_models(options, |options| {
        parse_with_consistent_random_seed(|seed| {
            parse_with_consistent_temperatures(|temperatures| {
                parse_with_settled_root_redefinitions(|redefinitions| {
                    parse_netlist_impl(
                        &rendered,
                        options,
                        Some(SourceEventSchedule::from_expanded(expanded)),
                        expanded.implicit_title(),
                        ParserReplay {
                            seed,
                            temperatures,
                            redefinitions: Some(redefinitions),
                            scans: Some(scans),
                            statistics,
                        },
                        overrides,
                        abort,
                    )
                })
            })
        })
    })?;
    // The include processor left these out before the parser saw any line.
    netlist
        .unread_source
        .extend(expanded.unread.iter().cloned());
    Ok(netlist)
}

/// The lexical seed scan is a fast hint. Only the command parser knows whether
/// a bare SEED is an option or a positional parameter, and which conditional
/// branches and source boundaries actually contribute options. If necessary,
/// replay once from the same immutable source with that authoritative seed.
/// Never return sampled parameters from a different stream than the recorded
/// option, or loop indefinitely on a seed-dependent conditional declaration.
fn parse_with_consistent_random_seed(
    mut parse: impl FnMut(Option<u64>) -> Result<Netlist, ParseWithAbortError>,
) -> Result<Netlist, ParseWithAbortError> {
    let first = parse(None)?;
    let seed = first
        .options
        .seed
        .unwrap_or(super::expr::DEFAULT_RANDOM_SEED);
    if first.params.random().seed() == seed {
        return Ok(first);
    }
    drop(first);
    let replay = parse(Some(seed))?;
    if replay
        .options
        .seed
        .unwrap_or(super::expr::DEFAULT_RANDOM_SEED)
        != seed
    {
        return Err(ParseError::InvalidValue(
            "SEED selection changes when statistical expressions are reseeded; move the seed option outside random-dependent conditionals".to_string(),
        ).into());
    }
    Ok(replay)
}

pub(crate) fn parse_device_initial_condition_record(
    record: &str,
    line_num: usize,
    params: &ParamContext,
    origin: &NetlistSourceLocation,
) -> Result<Vec<DeviceInitialConditionEntry>, ParseError> {
    let tokens = tokenize(record).map_err(|error| lex_to_parse_error(error, line_num))?;
    let mut stream = TokenStream::new(tokens);
    stream.skip_newlines();
    parse_device_initial_condition_entries(&mut stream, line_num, params, origin)
}

/// One `.NODESET` or `.IC` card of a `.LOADBIAS` file, `body` being what
/// follows its head, read as the same card in a deck is read.
pub(crate) fn parse_bias_file_card(
    body: &str,
    line_num: usize,
    params: &ParamContext,
    kind: StartupDirectiveKind,
    origin: &NetlistSourceLocation,
) -> Result<StartupDirectiveRecord, ParseError> {
    let tokens = tokenize(body).map_err(|error| lex_to_parse_error(error, line_num))?;
    let mut stream = TokenStream::new(tokens);
    stream.skip_newlines();
    let entries = parse_voltage_hint_command(&mut stream, line_num, params, kind, false)?;
    stream.skip_newlines();
    if !stream.is_eof() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "'{}' is not a V(node)=value assignment",
                stream.peek().lexeme
            ),
        });
    }
    let disposition = if entries.is_empty() {
        StartupDirectiveDisposition::Ignored(StartupDiagnosticCode::EmptyDirective)
    } else {
        StartupDirectiveDisposition::Applied
    };
    Ok(StartupDirectiveRecord {
        kind,
        origin: origin.clone(),
        scope: StartupDirectiveScope::TopLevel,
        entries,
        disposition,
    })
}

pub(crate) fn strip_device_initial_condition_record_comment(
    record: &str,
    allow_non_semicolon_comments: bool,
) -> &str {
    line::strip_inline_semicolon_comment_with_non_semicolon_comments(
        record,
        allow_non_semicolon_comments,
    )
}

#[derive(Default)]
struct ParserReplay<'a> {
    seed: Option<u64>,
    temperatures: Option<ParserTemperatures>,
    /// Pins in from the previous pass, and this pass's record out.
    redefinitions: Option<&'a mut RootRedefinitions>,
    /// The scans of the reading this pass parses, when it keeps them.
    scans: Option<&'a RootScansCell>,
    /// An explicit plan can replace or clear the one read from source.
    statistics: Option<&'a SpectreStatisticsPlan>,
}

fn parse_netlist_impl(
    input: &str,
    options: NetlistParseOptions,
    source_schedule: Option<SourceEventSchedule>,
    implicit_title: Option<&str>,
    replay: ParserReplay<'_>,
    overrides: &[ParameterOverride],
    abort: &dyn AbortSignal,
) -> Result<(Netlist, ParserTemperatures), TemperaturePassError> {
    let mut refused = None;
    let read = parse_noting_refused_cards(
        input,
        options,
        source_schedule,
        implicit_title,
        replay,
        overrides,
        &mut refused,
        abort,
    );
    let Some(refused) = refused.filter(|refused| !refused.is_empty()) else {
        return read;
    };
    match read {
        Ok((mut netlist, temperatures)) => {
            netlist.refused_cards = refused.into_refusals(None).into();
            Ok((netlist, temperatures))
        }
        Err(error) => {
            let error = error.told_with_the_refused_cards()?;
            Err(ParseError::RefusedCards(refused.into_refusals(Some(error))).into())
        }
    }
}

/// One reading of `input`. The cards it reads past, when `options` ask for
/// that, go in `refused`.
#[allow(clippy::too_many_arguments)]
fn parse_noting_refused_cards(
    input: &str,
    options: NetlistParseOptions,
    source_schedule: Option<SourceEventSchedule>,
    implicit_title: Option<&str>,
    replay: ParserReplay<'_>,
    overrides: &[ParameterOverride],
    refused: &mut Option<refused_cards::RefusedCards>,
    abort: &dyn AbortSignal,
) -> Result<(Netlist, ParserTemperatures), TemperaturePassError> {
    ensure_parse_not_aborted(abort)?;
    // An include has no title line: it is read from its first line, as a
    // Spectre root is, under an empty title.
    let implicit_title = implicit_title.or(options.read_as_include.then_some(""));
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::NetlistBytes,
        input.len(),
        options.resource_limits.max_netlist_bytes,
    )
    .map_err(ParseError::from)?;
    let mut original_lines: Vec<&str> = Vec::new();
    for (index, line) in input.lines().enumerate() {
        poll_parse_abort(abort, index)?;
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::NetlistLines,
            index.saturating_add(1),
            options.resource_limits.max_netlist_lines,
        )
        .map_err(ParseError::from)?;
        original_lines.push(line);
    }

    if original_lines.is_empty() {
        let mut netlist = Netlist::default();
        if let Some(seed) = options.statistical_seed {
            netlist.params.set_random_seed(seed);
            netlist.options.seed = Some(seed);
        }
        if let Some(title) = implicit_title {
            netlist.title = title.to_owned();
        }
        return Ok((netlist, ParserTemperatures::default()));
    }
    let body_start = usize::from(implicit_title.is_none());
    let caller_profile = options.spice_profile;
    let caller_dialect = options.spice_dialect;
    let caller_expressions = options.expression_dialect;
    let mut options = options;
    let (declaration, dialect_warnings, profile_declarations) = dialect::resolve(
        input,
        &original_lines,
        body_start,
        source_schedule.as_ref(),
        &mut options,
        abort,
    )?;
    let xyce_syntax = options.expression_dialect == ExpressionDialect::Xyce;
    let allow_non_semicolon_comments = !xyce_syntax;
    // A source that never spells `.PREPROCESS` selects no root policy and
    // holds no card to rewrite or drop, and without a carriage return its
    // lines rejoin as its own text: it is read as written.
    let read_as_written =
        !input.as_bytes().contains(&b'\r') && !spells_dot_command(input, &[".preprocess"]);
    let (preprocess, transformed_input) = if read_as_written {
        (RootPreprocessPolicy::default(), None)
    } else {
        let preprocess = prescan_root_preprocess_with_dialect(
            &original_lines,
            source_schedule.as_ref(),
            body_start,
            allow_non_semicolon_comments,
            xyce_syntax,
            abort,
        )?;
        let transformed = apply_root_preprocessing(
            input,
            &original_lines,
            source_schedule.as_ref(),
            body_start,
            RootPreprocessingPolicy {
                replace_ground: preprocess.replace_ground == Some(true),
                allow_non_semicolon_comments,
                xyce_syntax,
            },
            abort,
        )?;
        (preprocess, Some(transformed))
    };
    let lines = match &transformed_input {
        Some(transformed) => transformed.lines().collect::<Vec<_>>(),
        None => original_lines,
    };

    // SPICE consumes the first physical record as a mandatory title. Native
    // Spectre roots have no title card, so their file-backed expansion carries
    // an out-of-band title and parsing begins at physical line one.
    let title = implicit_title.map_or_else(|| lines[0].to_string(), str::to_owned);
    let mut state = ParseState::new();
    state.diagnostics.extend(dialect_warnings);
    if let Some(redefinitions) = replay.redefinitions.as_deref() {
        state.root_redefinitions = redefinitions.begin_pass();
    }
    for (index, parameter) in overrides.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        if !parameter.value.is_finite() {
            return Err(ParseError::InvalidValue(format!(
                "Parameter override '{}' must be finite",
                parameter.name
            ))
            .into());
        }
        if parameter.global {
            state.params.set_global(&parameter.name, parameter.value);
        } else {
            state.params.set(&parameter.name, parameter.value);
        }
        if parameter.direction {
            state
                .parameter_direction
                .get_or_insert_with(Default::default);
            state
                .params
                .seed_parameter_direction(&parameter.name, parameter.global);
        }
        if parameter.reach && !options.follow_random_values {
            state
                .params
                .observe_parameter_reach(&parameter.name, parameter.global);
        }
    }
    if options.follow_random_values {
        state.params.observe_random_values(
            overrides
                .iter()
                .filter(|parameter| parameter.reach)
                .map(|parameter| parameter.name.clone()),
        );
    }
    state.parameter_overrides = overrides.to_vec();
    state.allow_unmatched_subckt_ends = options.expression_dialect == ExpressionDialect::Xyce;
    // Both ngspice and Xyce close the currently open subcircuit and treat the
    // optional `.ENDS` label as documentary. Real-world decks contain stale
    // labels after subcircuit renames, so dialect-compatible parsing must not
    // reject an otherwise unambiguous lexical close.
    state.enforce_subckt_end_names = false;
    for line in preprocess.replace_ground_extra_lines {
        let origin = root_physical_origin(source_schedule.as_ref(), lines.len(), line);
        state.diagnostics.push(ParseDiagnostic::warning_at(
            origin,
            "replaceground-extra-parameters",
            "Additional parameters in .PREPROCESS REPLACEGROUND statement; ignoring them",
        ));
    }
    for line in preprocess.add_resistors_extra_lines {
        let origin = root_physical_origin(source_schedule.as_ref(), lines.len(), line);
        state.diagnostics.push(ParseDiagnostic::warning_at(
            origin,
            "addresistors-extra-parameters",
            "Additional parameters in .PREPROCESS ADDRESISTORS statement; ignoring them",
        ));
    }
    state.params.set_statistical_mode(options.statistical_mode);
    state
        .params
        .set_expression_dialect(options.expression_dialect);
    state
        .params
        .set_parameter_redefinition_policy(options.parameter_redefinition_policy);
    state.params.set_parameter_redefinition_diagnostic_policy(
        options.parameter_redefinition_diagnostic_policy,
    );
    let scans = root_scans::root_scans(replay.scans, &lines, body_start, xyce_syntax, abort)?;
    // Keep the plan that decided which values to defer. A host can replace
    // the public plan, or remove it, before requesting a statistical draw.
    let bound_statistics = if let Some(plan) = replay.statistics
        && scans.spectre_statistics.as_deref() != Some(plan)
    {
        plan.validate_structure()
            .map_err(|error| ParseError::Syntax {
                line: 0,
                message: error.to_string(),
            })?;
        Some(std::sync::Arc::new(plan.clone()))
    } else {
        scans.spectre_statistics.clone()
    };
    state.spectre_statistics = bound_statistics.as_deref().cloned().unwrap_or_default();
    state.params.set_spectre_statistical_parameters(
        state
            .spectre_statistics
            .variations
            .iter()
            .map(|variation| variation.parameter.clone()),
    );
    // A Run Set trial, unlike the batch MC driver, draws while building
    // this very parse. Keep tolerance references live through flattening,
    // including a card that precedes its .TOLERANCE declaration.
    if state
        .spectre_statistics
        .trial
        .is_some_and(|trial| trial.mismatch)
    {
        for (index, raw) in lines.iter().enumerate().skip(body_start) {
            poll_parse_abort(abort, index)?;
            let mut words = raw.split_whitespace();
            if words
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case(".tolerance"))
                && let Some(parameter) = words.next()
            {
                state.params.mark_spectre_statistical_parameter(parameter);
            }
        }
    }
    // A Spectre `statistics` block draws as the deck is read, as a random
    // function does, so its decks read every model card.
    if options.follow_random_values {
        // Nobody keeps the values of this reading: an unused card is not read.
        state.unreferenced_models =
            model_references::UnreferencedModels::scan_every_deck(&lines, body_start, abort)?
                .map(std::sync::Arc::new);
    } else if options.skip_unreferenced_models && state.spectre_statistics.variations.is_empty() {
        state.unreferenced_models = scans.unreferenced_models(&lines, abort)?;
    }
    state.instance_names = scans.instance_names();
    state.options.replace_ground = preprocess.replace_ground;
    state.options.remove_unused = preprocess.remove_unused;
    state.options.add_resistors = preprocess.add_resistors;

    // Seed the statistical expression functions before any parameter
    // evaluation so the deck behaves identically regardless of where the
    // `.options seed=` line appears.
    let scanned_options = &scans.option_and_temperature_cards;
    let seed = match options.statistical_seed.or(replay.seed) {
        Some(seed) => Some(seed),
        None => prescan_random_seed(scanned_options)?,
    };
    if let Some(seed) = seed {
        state.params.set_random_seed(seed);
        log::info!("statistical expression functions seeded with {seed} (.options seed)");
    }
    let statistics = declaration.statistics;
    state.dialect_defaults = dialect::Defaults {
        profile: options.spice_profile.unwrap_or_default(),
        source: declaration.source,
        repeat: declaration.repeat.unwrap_or_default(),
        statistical_mode: statistics.unwrap_or(options.statistical_mode),
        // Xyce draws statistical functions only in a sampling analysis.
        nominal_xyce: statistics.is_none() && options.statistical_seed.is_none(),
    };
    dialect::Reading {
        dialect: options.spice_dialect.unwrap_or_default(),
        expressions: options.expression_dialect,
    }
    .install(&mut state);
    let _numbers = crate::spice_number::read_numbers_as(crate::netlist::number_reading(
        state.spice_dialect,
        declaration.source,
    ));
    state.root_reading = crate::netlist::subcircuit_body::ExpressionReading::capture(&state.params);
    let mut temperatures = match replay.temperatures {
        Some(temperatures) => temperatures,
        None => prescan_temperature_options(scanned_options),
    };
    temperatures.apply_default(options.default_temperature);
    temperatures.apply_override(overrides)?;
    temperatures.install(&mut state.params);
    apply_replayed_temperature(&mut state, options.default_temperature)?;

    state.refused_cards = options
        .read_past_refused_cards
        .then(refused_cards::RefusedCards::default);
    let read = body::parse(
        &lines,
        body_start,
        &scans,
        &options,
        source_schedule,
        &mut state,
        abort,
    );
    *refused = state.refused_cards.take();
    let root_eof = read.map_err(|error| {
        let error = state.temperature_options.prefer_error(error);
        state.startup_cards.prefer_error(&state, error, abort)
    })?;

    // Child declarations and losing root declarations have no authority
    // over consumers of the effective deck options.
    state.options.spice_dialect = options.spice_dialect;
    state.options.source_simulator = declaration.source;
    state.options.vdmos_subthres_is_ltspice =
        declaration.source == Some(crate::netlist::SourceSimulator::Ltspice);
    state.options.undeclared_subcircuit_m_is_ignored = declaration.source.is_some();
    if let Some(seed) = options.statistical_seed {
        state.options.seed = Some(seed);
    }
    let drawn_by_lines = state.params.statistical_draw_count();
    let completion = (|| -> Result<(), ParseWithAbortError> {
        named_parts::read(&mut state, abort)?;
        let mut refusals = resolve_pending_ako_models(
            &state.params,
            &mut state.models,
            std::mem::take(&mut state.pending_ako_models),
            &mut state.pending_xyce_diode_model_warnings,
        );
        refusals.extend(refuse_unusable_part_cards(&mut state));
        leave_late_refusals(&mut state.subcircuits, refusals)?;
        instance_choice::refuse_models_read_before_the_choice(&state)?;
        urc::expand_held_lines(&mut state, abort)?;
        state.temperature_options.resolve_scope(
            &mut state.scopes,
            &mut state.params,
            &mut state.subckt_stack,
            &mut state.options,
            abort,
        )?;
        // Authored option cards must not undo a physical replay coordinate.
        apply_replayed_temperature(&mut state, options.default_temperature)?;
        if let Some(policy) = state.options.remove_unused.clone() {
            apply_remove_unused_policy_with_abort(
                &mut state.elements,
                &mut state.subcircuits,
                &policy,
                abort,
            )?;
        }
        normalize_pspice_u_timing_aliases_with_abort(&mut state, abort)?;
        load_pspice_generated_hdl(&mut state)?;
        load_library_modules(&mut state);
        validate_timeint_option_aggregate(&mut state.options, lines.len())?;
        if let Some(error) = state.temperature_options.take_error() {
            return Err(error.into());
        }
        // Resolve ordinary declarations in their owning scope before sources and
        // models read them. Materializing a shared-random clone and the original scope
        // later would sample a forward statistical parameter twice, giving the
        // model and the returned netlist different values.
        let definitions = state.params.random_value_statement_begin();
        crate::netlist::expr::finalize_parameter_expressions_with_abort(&mut state.params, abort)
            .map_err(|error| match error {
            crate::netlist::expr::ParameterResolutionError::Aborted => ParseWithAbortError::Aborted,
            error => ParseError::InvalidValue(error.to_string()).into(),
        })?;
        if let Some(definitions) = definitions {
            definitions.end_apart();
        }
        let elements = state.params.random_value_statement_begin();
        resolve_top_level_deferred_source_specs_with_abort(
            &mut state.elements,
            &state.deferred_readings,
            &state.params,
            &state.deferred_source_origins,
            abort,
        )?;
        resolve_top_level_deferred_values_with_abort(
            &mut state.elements,
            &state.params,
            &state.deferred_source_origins,
            abort,
        )?;
        resolve_top_level_deferred_transfers_with_abort(
            &mut state.elements,
            &state.params,
            &mut state.element_names,
            &state.deferred_source_origins,
            abort,
        )?;
        // What a value or a start-up card reads, the circuit uses.
        if let Some(read) = elements.and_then(|elements| elements.end_apart()) {
            read.record(crate::netlist::expr::ParameterReachSite::Element {
                path: String::new(),
                names: read.names.clone(),
            });
        }
        resolve_static_model_expression_params_with_abort(&mut state, abort)?;
        let startup = state.params.random_value_statement_begin();
        std::mem::take(&mut state.startup_cards).complete(&mut state, abort)?;
        if let Some(read) = startup.and_then(|startup| startup.end_apart()) {
            read.record(crate::netlist::expr::ParameterReachSite::Element {
                path: String::new(),
                names: read.names.clone(),
            });
        }
        Ok(())
    })();
    if state.params.statistical_draw_count() != drawn_by_lines {
        state.params.mark_parse_statistical_draws();
    }
    let completion_error = completion
        .err()
        .map(|error| state.temperature_options.prefer_error(error));
    let completion_error =
        completion_error.map(|error| state.startup_cards.prefer_error(&state, error, abort));
    // Ready analysis cards retain their authored values. Pending root cards
    // bind after the existing declaration/source/model completion phases, then
    // merge their staged effects back into authored order.
    let mut last_temperature_directive = state.analyses.iter().rev().find_map(|analysis| {
        if let AnalysisCommand::Temp { temperatures } = analysis {
            Some(TemperatureDirective::from_values(temperatures))
        } else {
            None
        }
    });
    // An analysis or a report that reads a random value varies no part.
    let analyses = state.params.random_value_statement_begin();
    state
        .analysis_cards
        .complete(
            &mut state.scopes,
            &state.params,
            completion_error,
            &mut last_temperature_directive,
            commands::analysis::AnalysisCardSink {
                analyses: &mut state.analyses,
                monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
                lin_analysis: &mut state.lin_analysis,
                fft_analyses: &mut state.fft_analyses,
                output_requests: &mut state.output_requests,
                diagnostics: &mut state.diagnostics,
                options: &mut state.options,
            },
            abort,
        )
        .map_err(|error| {
            TemperaturePassError::after_completion(
                error,
                temperatures,
                state.temperature_options.selected(&state.options),
                last_temperature_directive,
                options.default_temperature,
                overrides,
            )
        })?;
    if let Some(analyses) = analyses {
        analyses.end_apart();
    }
    // LTspice steps a parameter no `.param` declares. The deck still reads at
    // one point outside the sweep, so the parameter starts at its first value.
    if state.spice_dialect == crate::config::SpiceDialect::BestAvailable {
        let undeclared = state
            .analyses
            .iter()
            .filter_map(|analysis| match analysis {
                AnalysisCommand::Step(step)
                    if step.target == crate::netlist::StepTarget::Param
                        && !state.params.has_any_parameter_binding(&step.name) =>
                {
                    Some((step.name.clone(), step.sweep.values().first().copied()?))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for (name, value) in undeclared {
            state.params.set(&name, value);
        }
    }
    let pending_xyce_diode_model_warnings =
        std::mem::take(&mut state.pending_xyce_diode_model_warnings);
    validate_resistor_model_references_with_abort(&mut state, abort)?;
    resistor_geometry::warn_open_widths(&mut state, abort)?;
    validate_coupling_model_references_with_abort(&mut state, abort)?;

    ensure_parse_not_aborted(abort)?;
    let root_redefinitions = std::mem::take(&mut state.root_redefinitions);
    if root_redefinitions.redefined_names() > 0 {
        // A redefinition pass binds earlier readers to a value the last
        // definition computed, which no statement of this pass read.
        state
            .params
            .reach_refuse("a root parameter or function is defined more than once");
    }
    let spice_dialect = state.spice_dialect;
    let selected_temperatures = state.temperature_options.selected(&state.options);
    let mut netlist = state.into_netlist(
        title,
        input,
        root_eof.unwrap_or_else(|| NetlistSourceLocation::in_memory(lines.len() + 1)),
        abort,
    )?;
    netlist.bound_statistics = bound_statistics;
    netlist.ast_overlay.input_profile = options.spice_profile.unwrap_or_default();
    netlist.ast_overlay.profile_declarations = profile_declarations;
    netlist.ast_overlay.caller_profile = caller_profile;
    netlist.ast_overlay.caller_dialect = caller_dialect;
    netlist.ast_overlay.caller_expressions = caller_expressions;
    netlist.skip_unreferenced_models = options.skip_unreferenced_models;
    // Every card is read now, so a Xyce `YADC` can take its width from its card.
    elements::lower_xyce_adcs(&mut netlist)?;
    // Which branches are taken can follow the temperature, as an error of
    // the completion can.
    instance_choice::settle_branches(&mut netlist).map_err(|error| {
        TemperaturePassError::after_completion(
            error.into(),
            temperatures,
            selected_temperatures,
            last_temperature_directive,
            options.default_temperature,
            overrides,
        )
    })?;
    elements::warn_deprecated_xyce_y_devices(&mut netlist);
    if let Some(redefinitions) = replay.redefinitions {
        *redefinitions = root_redefinitions;
    }
    if let Some(temperature) = replayed_temperature(overrides)?.or_else(|| {
        options
            .default_temperature
            .filter(|t| t.fixed)
            .map(|t| t.celsius)
    }) {
        netlist.options.temp = Some(temperature);
    }
    netlist.ast_overlay.explicit_search_paths_only = options.explicit_search_paths_only;
    if let Some(default) = options.default_temperature.filter(|t| !t.fixed) {
        netlist.ast_overlay.used_default_temperature = netlist.options.temp.is_none();
        netlist.options.temp.get_or_insert(default.celsius);
        netlist.ast_overlay.default_temperature = Some(default);
    }
    emit_pending_xyce_diode_model_parameter_warnings_with_abort(
        &mut netlist,
        pending_xyce_diode_model_warnings,
        options.resource_limits,
        abort,
    )?;
    // The last point in a parse where all three instance-master namespaces
    // are known: every `.subckt` an include contributed has been read, and
    // every `.VERILOGA` directive collected, so a name defined twice can be
    // reported once against the source that defined it.
    let shadowed = shadowed_instance_master_diagnostics(&netlist, input);
    netlist.diagnostics.extend(shadowed);
    let notes = super::source_defaults::omitted_source_field_notes(&netlist, spice_dialect);
    netlist.diagnostics.extend(notes);
    let notes = super::qspice_differences::notes(&netlist);
    netlist.diagnostics.extend(notes);
    Ok((netlist, temperatures))
}

fn prescan_spectre_statistics_with_abort(
    lines: &[&str],
    body_start: usize,
    allow_non_semicolon_comments: bool,
    xyce_syntax: bool,
    abort: &dyn AbortSignal,
) -> Result<SpectreStatisticsPlan, ParseWithAbortError> {
    let mut combined = SpectreStatisticsPlan::default();
    for (index, raw) in lines.iter().enumerate().skip(body_start) {
        poll_parse_abort(abort, index)?;
        if xyce_syntax && xyce_physical_line_is_comment(raw) {
            continue;
        }
        let line = strip_inline_semicolon_comment_with_non_semicolon_comments(
            raw,
            allow_non_semicolon_comments,
        )
        .trim();
        let Some(decoded) = SpectreStatisticsPlan::decode_directive(line) else {
            continue;
        };
        let decoded = decoded.map_err(|error| ParseError::Syntax {
            line: index + 1,
            message: error.to_string(),
        })?;
        combined.variations.extend(decoded.variations);
        combined.correlations.extend(decoded.correlations);
        combined.trial = decoded.trial.or(combined.trial);
        combined.model_variations.extend(decoded.model_variations);
    }
    combined
        .validate_structure()
        .map_err(|error| ParseError::Syntax {
            line: 0,
            message: error.to_string(),
        })?;
    Ok(combined)
}

fn validate_timeint_option_aggregate(
    options: &mut SimulationOptions,
    final_line: usize,
) -> Result<(), ParseError> {
    let nlmin = options.timeint_nlmin.unwrap_or(XYCE_DEFAULT_NLMIN);
    let nlmax = options.timeint_nlmax.unwrap_or(XYCE_DEFAULT_NLMAX);
    if nlmin > nlmax {
        return Err(ParseError::Syntax {
            line: final_line,
            message: format!(
                "TIMEINT.NLMIN ({nlmin}) must be less than or equal to TIMEINT.NLMAX ({nlmax})"
            ),
        });
    }
    // A MINORD above MAXORD falls to it, as Xyce's integrators lower it
    // (N_TIA_Gear12.C:111).
    let max_order = options.timeint_max_order.unwrap_or(2);
    if options
        .timeint_min_order
        .is_some_and(|order| order > max_order)
    {
        options.timeint_min_order = Some(max_order);
    }
    Ok(())
}

/// Xyce treats a new physical card that starts with horizontal whitespace as
/// a comment. Its reader has one deliberate exception: one or more leading
/// spaces may precede the `+` that continues the previous logical card. A tab
/// in column one always starts a comment, including a tab followed by `+`.
pub(crate) fn xyce_physical_line_is_comment(line: &str) -> bool {
    if line.starts_with('\t') {
        return true;
    }
    let Some(after_first_space) = line.strip_prefix(' ') else {
        return false;
    };
    !after_first_space.trim_start_matches(' ').starts_with('+')
}

#[cfg(test)]
mod missing_device_model_tests {
    use crate::netlist::{Netlist, ParseError};

    #[test]
    fn diode_without_model_is_a_typed_device_error() {
        let error = Netlist::parse("missing diode model\nD1 anode cathode\n.end\n")
            .expect_err("a diode model is required");
        let ParseError::MissingDeviceModel(error) = error else {
            panic!("expected typed missing-device-model error");
        };
        assert_eq!(error.line, 2);
        assert_eq!(error.device_name, "D1");
        assert_eq!(error.canonical_device_name, "D1");
        assert_eq!(error.device_type, "DIODE");
        assert_eq!(
            error.to_string(),
            "Model is required for device D1 and no valid model card found"
        );
    }
}

#[cfg(test)]
mod xyce_physical_comment_tests {
    use super::NetlistParseOptions;
    use crate::config::ExpressionDialect;
    use crate::netlist::Netlist;

    fn options(dialect: ExpressionDialect) -> NetlistParseOptions {
        NetlistParseOptions {
            expression_dialect: dialect,
            ..NetlistParseOptions::default()
        }
    }

    #[test]
    fn tab_prefixed_prose_and_controls_are_inert_in_xyce() {
        let source = concat!(
            "tab comments\n",
            ".PARAM P=1\n",
            "  + Q=2\n",
            "\t+ TAB_CONTINUATION=3\n",
            "\tNote: this prose is a physical comment.\n",
            "\t.OPTIONS TEMP=99 SEED=17\n",
            " R_SKIPPED 9 0 9\n",
            "R1 1 0 {P+Q}\n",
            "C1 1 0 1p\n",
            "L1 1 2 1u\n",
            "V1 2 0 PULSE(0 1 0 0 0 1 2)\n",
            ".TRAN 0.01 1 0\n",
            "\tNote: output prose remains a comment too.\n",
            ".PRINT TRAN V(1) {I(V1)-1}\n",
            "\t* An indented star record is also inert.\n",
            ".END\n",
        );
        let netlist = Netlist::parse_with_options(source, options(ExpressionDialect::Xyce))
            .expect("Xyce physical comments must not enter logical-card parsing");

        assert_eq!(
            netlist
                .elements
                .iter()
                .map(|element| element.name.as_str())
                .collect::<Vec<_>>(),
            ["R1", "C1", "L1", "V1"]
        );
        assert_eq!(netlist.params.get("P"), Some(1.0));
        assert_eq!(netlist.params.get("Q"), Some(2.0));
        assert_eq!(netlist.params.get("TAB_CONTINUATION"), None);
        assert_eq!(netlist.options.temp, None);
        assert_eq!(netlist.analyses.len(), 1);
        assert_eq!(netlist.output_requests.len(), 1);
    }

    #[test]
    fn leading_space_cards_remain_active_outside_xyce() {
        let source = "dialect indentation\n R1 1 0 1\nR2 2 0 2\n.END\n";
        let xyce = Netlist::parse_with_options(source, options(ExpressionDialect::Xyce))
            .expect("Xyce treats the indented physical card as a comment");
        assert_eq!(xyce.elements.len(), 1);
        assert_eq!(xyce.elements[0].name, "R2");

        let ngspice = Netlist::parse_with_options(source, options(ExpressionDialect::Ngspice))
            .expect("non-Xyce dialects retain their whitespace-insensitive card parsing");
        assert_eq!(
            ngspice
                .elements
                .iter()
                .map(|element| element.name.as_str())
                .collect::<Vec<_>>(),
            ["R1", "R2"]
        );
    }
}

/// Whether two expanded lines come from the same source file. The spelling
/// settles the usual case, a line of the file before it, without walking
/// either path's components; differing spellings still compare as paths.
fn same_source(left: Option<&std::path::Path>, right: Option<&std::path::Path>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.as_os_str() == right.as_os_str() || left == right,
        (left, right) => left.is_none() && right.is_none(),
    }
}

fn root_physical_origin(
    source_schedule: Option<&SourceEventSchedule>,
    expanded_line_count: usize,
    physical_line: usize,
) -> NetlistSourceLocation {
    let Some(schedule) = source_schedule else {
        return NetlistSourceLocation::in_memory(physical_line);
    };
    let root_path = schedule.origin(0).and_then(|origin| origin.path.as_deref());
    (0..expanded_line_count)
        .filter_map(|index| schedule.origin(index))
        .find(|origin| origin.path.as_deref() == root_path && origin.line == physical_line)
        .cloned()
        .unwrap_or_else(|| NetlistSourceLocation {
            path: root_path.map(std::path::Path::to_path_buf),
            line: physical_line,
        })
}

/// The dialect switches root preprocessing honours: whether `0` aliases are
/// rewritten to ground, whether a bare `#`/`*` mid-line starts a comment, and
/// whether Xyce syntax extensions are recognised.
#[derive(Clone, Copy)]
struct RootPreprocessingPolicy {
    replace_ground: bool,
    allow_non_semicolon_comments: bool,
    xyce_syntax: bool,
}

fn apply_root_preprocessing(
    input: &str,
    lines: &[&str],
    source_schedule: Option<&SourceEventSchedule>,
    body_start: usize,
    policy: RootPreprocessingPolicy,
    abort: &dyn AbortSignal,
) -> Result<String, ParseWithAbortError> {
    let RootPreprocessingPolicy {
        replace_ground,
        allow_non_semicolon_comments,
        xyce_syntax,
    } = policy;
    let root_path = source_schedule
        .and_then(|schedule| schedule.origin(0))
        .and_then(|origin| origin.path.as_deref());
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LogicalLinePolicy {
        Rewrite,
        ProtectedDirective,
        AuthoredOutput,
        InertIncludedPreprocess,
    }

    fn logical_line_policy(
        line: &str,
        is_root: bool,
        allow_non_semicolon_comments: bool,
    ) -> LogicalLinePolicy {
        let head = strip_inline_semicolon_comment_with_non_semicolon_comments(
            line,
            allow_non_semicolon_comments,
        )
        .split_whitespace()
        .next()
        .unwrap_or_default();
        if !head.starts_with('.') {
            return LogicalLinePolicy::Rewrite;
        }
        if !is_root && head.eq_ignore_ascii_case(".PREPROCESS") {
            return LogicalLinePolicy::InertIncludedPreprocess;
        }
        if matches!(
            head.to_ascii_uppercase().as_str(),
            ".SUBCKT" | ".INCLUDE" | ".INC" | ".INCL" | ".LIB" | ".ENDL" | ".CONNECTRULES"
        ) {
            return LogicalLinePolicy::ProtectedDirective;
        }
        // These cards are intentionally parsed from authored spelling. Their
        // execution-facing SaveSet/MEASURE/FOUR fields are normalized after
        // parsing, while OutputRequest retains exact user provenance.
        if matches!(
            head.to_ascii_uppercase().as_str(),
            ".SAVE"
                | ".PROBE"
                | ".PRINT"
                | ".PRINT/DGTLCHG"
                | ".PLOT"
                | ".MEAS"
                | ".MEASURE"
                | ".FOUR"
                | ".FOURIER"
        ) {
            return LogicalLinePolicy::AuthoredOutput;
        }
        LogicalLinePolicy::Rewrite
    }

    let mut transformed = String::with_capacity(input.len());
    let mut active_source_path: Option<Option<&std::path::Path>> = None;
    let mut logical_policy = LogicalLinePolicy::Rewrite;
    for (index, line) in lines.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        poll_parse_text(abort, line)?;
        let source_path = source_schedule
            .and_then(|schedule| schedule.origin(index))
            .and_then(|origin| origin.path.as_deref());
        let is_root = source_schedule.is_none_or(|_| same_source(source_path, root_path));
        if !active_source_path.is_some_and(|active| same_source(active, source_path)) {
            active_source_path = Some(source_path);
            logical_policy = LogicalLinePolicy::Rewrite;
        }

        let stripped = strip_inline_semicolon_comment_with_non_semicolon_comments(
            line,
            allow_non_semicolon_comments,
        )
        .trim();
        let is_comment_or_blank = stripped.is_empty()
            || stripped.starts_with('*')
            || (xyce_syntax && xyce_physical_line_is_comment(line));
        let is_continuation = !is_comment_or_blank && stripped.starts_with('+');
        let is_indented_preprocess_comment = line.starts_with([' ', '\t'])
            && !is_continuation
            && stripped
                .split_whitespace()
                .next()
                .is_some_and(|head| head.eq_ignore_ascii_case(".PREPROCESS"));
        if !is_comment_or_blank && !is_continuation && !is_indented_preprocess_comment {
            logical_policy = logical_line_policy(line, is_root, allow_non_semicolon_comments);
        }
        if index < body_start {
            logical_policy = LogicalLinePolicy::Rewrite;
        }

        if is_indented_preprocess_comment
            || logical_policy == LogicalLinePolicy::InertIncludedPreprocess
        {
            // Root preprocessing controls are selected before include
            // expansion in Xyce. Drop the entire included logical card so it
            // cannot be parsed later as an active root command.
        } else if replace_ground
            && index >= body_start
            && logical_policy == LogicalLinePolicy::Rewrite
            && !is_comment_or_blank
        {
            transformed.push_str(&replace_ground_fields_with_abort(line, abort)?);
        } else {
            transformed.push_str(line);
        }
        if index + 1 < lines.len() || input.ends_with('\n') || input.ends_with('\r') {
            transformed.push('\n');
        }
    }
    ensure_parse_not_aborted(abort)?;
    Ok(transformed)
}

#[cfg(test)]
fn replace_ground_fields(line: &str) -> String {
    replace_ground_fields_with_abort(line, &NoAbort)
        .expect("NoAbort cannot cancel ground-field rewriting")
}

fn replace_ground_fields_with_abort(
    line: &str,
    abort: &dyn AbortSignal,
) -> Result<String, ParseWithAbortError> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('*') {
        return Ok(line.to_string());
    }

    let mut output = String::with_capacity(line.len());
    let mut cursor = 0usize;

    // Xyce turns a leading continuation marker into whitespace before field
    // tokenization. Preserve it for RSpice's logical-line parser, but do not
    // let it become part of the first field.
    let leading = line.len() - trimmed.len();
    if trimmed.starts_with('+') {
        let marker_end = leading + 1;
        output.push_str(&line[..marker_end]);
        cursor = marker_end;
    }

    while cursor < line.len() {
        poll_parse_abort(abort, cursor)?;
        let character = line[cursor..]
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        if character == ';' {
            output.push_str(&line[cursor..]);
            break;
        }
        if character == '{' {
            let start = cursor;
            let mut depth = 0usize;
            while cursor < line.len() {
                poll_parse_abort(abort, cursor)?;
                let current = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                cursor += current.len_utf8();
                if current == '{' {
                    depth += 1;
                } else if current == '}' {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
            }
            output.push_str(&line[start..cursor]);
            continue;
        }
        if matches!(character, '\'' | '"') {
            let quote = character;
            let start = cursor;
            cursor += character.len_utf8();
            while cursor < line.len() {
                poll_parse_abort(abort, cursor)?;
                let current = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                cursor += current.len_utf8();
                if current == quote {
                    break;
                }
            }
            output.push_str(&line[start..cursor]);
            continue;
        }
        if character.is_whitespace() || matches!(character, '(' | ')' | '}' | ',' | '=') {
            output.push(character);
            cursor += character.len_utf8();
            continue;
        }

        let field_start = cursor;
        while cursor < line.len() {
            poll_parse_abort(abort, cursor)?;
            let current = line[cursor..]
                .chars()
                .next()
                .expect("cursor remains on a character boundary");
            if current == ';'
                || current.is_whitespace()
                || matches!(current, '(' | ')' | '{' | '}' | ',' | '=' | '\'')
            {
                break;
            }
            cursor += current.len_utf8();
        }
        let field = &line[field_start..cursor];
        if matches!(
            field.to_ascii_uppercase().as_str(),
            "GND" | "GND!" | "GROUND"
        ) {
            output.push('0');
        } else {
            output.push_str(field);
        }
    }
    ensure_parse_not_aborted(abort)?;
    Ok(output)
}

#[cfg(test)]
mod replaceground_lexical_tests {
    use super::{
        NetlistParseOptions, RootPreprocessingPolicy, apply_root_preprocessing,
        replace_ground_fields,
    };
    use crate::abort_signal::NoAbort;
    use crate::config::ExpressionDialect;
    use crate::netlist::{Netlist, ParseError, ParseWithAbortError, SaveSignal};

    fn temporary_include_deck(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice-replaceground-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create test directory");
        (directory.join("root.cir"), directory.join("child.inc"))
    }

    #[test]
    fn exact_fields_replace_while_protected_source_text_is_preserved() {
        assert_eq!(
            replace_ground_fields("R1 GND GND! 1 ; GROUND remains a comment"),
            "R1 0 0 1 ; GROUND remains a comment"
        );
        assert_eq!(
            replace_ground_fields("B1 out 0 V={V(GND)+V(GROUND)} label='GND'"),
            "B1 out 0 V={V(GND)+V(GROUND)} label='GND'"
        );
        assert_eq!(
            replace_ground_fields("E1 out 0 VALUE={V(X1:GND)}"),
            "E1 out 0 VALUE={V(X1:GND)}"
        );
        for near_miss in [
            "GND+X", "GND-X", "GND/X", "X:GND", "X.GND", "GND?", "GROUND_1",
        ] {
            let source = format!("R1 out {near_miss} 1");
            assert_eq!(replace_ground_fields(&source), source);
        }
        assert_eq!(
            replace_ground_fields("E1 out 0 GND,GROUND 1"),
            "E1 out 0 0,0 1"
        );
    }

    #[test]
    fn upstream_protected_directive_tails_are_protected_across_continuations() {
        for directive in [".SUBCKT CELL", ".INCLUDE", ".INC", ".INCL", ".LIB", ".ENDL"] {
            let source = format!(
                "protected directive\n.PREPROCESS REPLACEGROUND TRUE\n{directive}\n+ GND GROUND\n"
            );
            let lines = source.lines().collect::<Vec<_>>();
            let transformed = apply_root_preprocessing(
                &source,
                &lines,
                None,
                1,
                RootPreprocessingPolicy {
                    replace_ground: true,
                    allow_non_semicolon_comments: true,
                    xyce_syntax: true,
                },
                &NoAbort,
            )
            .expect("NoAbort cannot cancel preprocessing");
            assert!(
                transformed.contains("+ GND GROUND"),
                "directive continuation changed for {directive}: {transformed}"
            );
        }
    }

    #[test]
    fn logical_preprocess_card_selects_policy_and_exact_fields_only() {
        let netlist = Netlist::parse_with_options(
            "logical preprocess\n\
             .PREPROCESS\n\
             + REPLACEGROUND\n\
             + TRUE\n\
             R1 out GROUND_1 1\n\
             R2 out GND 1\n\
             .END\n",
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("continued root preprocessing card is valid");

        assert_eq!(netlist.options.replace_ground, Some(true));
        assert_eq!(netlist.elements[0].nodes, ["OUT", "GROUND_1"]);
        assert_eq!(netlist.elements[1].nodes, ["OUT", "0"]);
    }

    #[test]
    fn title_text_is_inert_during_root_prescan() {
        let netlist = Netlist::parse_with_options(
            ".PREPROCESS REPLACEGROUND TRUE\nR1 out GND! 1\n.END\n",
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("title is not a preprocessing card");
        assert_eq!(netlist.options.replace_ground, None);
        assert_eq!(netlist.elements[0].nodes, ["OUT", "GND!"]);

        let netlist = Netlist::parse_with_options(
            "indented preprocessing comment\n  .PREPROCESS REPLACEGROUND MAYBE\nR1 out GND! 1\n.END\n",
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("an indented new preprocessing card is an inert scan comment");
        assert_eq!(netlist.options.replace_ground, None);
        assert_eq!(netlist.elements[0].nodes, ["OUT", "GND!"]);
    }

    #[test]
    fn whitespace_prefixed_plus_continues_column_one_preprocess_card() {
        let netlist = Netlist::parse_with_options(
            "continued preprocessing\n.PREPROCESS\n   + REPLACEGROUND TRUE\nR1 out GND! 1\n.END\n",
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("whitespace before a continuation marker is accepted");
        assert_eq!(netlist.options.replace_ground, Some(true));
        assert_eq!(netlist.elements[0].nodes, ["OUT", "0"]);
    }

    #[test]
    fn output_continuations_keep_authored_provenance_but_normalize_execution() {
        let source = "authored output\n\
                      V1 out 0 1\n\
                      .PRINT OP V(out)\n\
                      + V(GND!)\n\
                      .OP\n\
                      .PREPROCESS REPLACEGROUND TRUE\n\
                      .END\n";
        let netlist = Netlist::parse_with_options(
            source,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("continued output card parses");

        assert!(netlist.output_requests.iter().any(|request| {
            request
                .dependencies
                .iter()
                .any(|dependency| dependency.symbol == "GND!")
        }));
        assert!(
            netlist
                .saves
                .signals
                .iter()
                .any(|signal| matches!(signal, SaveSignal::Voltage(node) if node == "0"))
        );
    }

    #[test]
    fn root_replaceground_transforms_included_content_and_ignores_child_control() {
        let (root, child) = temporary_include_deck("root-controls-child");
        std::fs::write(
            &child,
            ".PREPROCESS\n+ REPLACEGROUND MAYBE\nR1 out GND! 1k\n",
        )
        .expect("write included deck");
        let source = "root controls preprocessing\n.include child.inc\n.PRINT OP V(out)\n.OP\n.END\n.PREPROCESS REPLACEGROUND TRUE\n";
        let netlist = Netlist::parse_with_path(source, &root)
            .expect("included invalid control is inert and root TRUE applies");
        std::fs::remove_dir_all(root.parent().expect("root has parent"))
            .expect("remove test directory");

        assert_eq!(netlist.elements[0].nodes, ["OUT", "0"]);
        assert_eq!(netlist.options.replace_ground, Some(true));
    }

    #[test]
    fn included_replaceground_cannot_enable_root_preprocessing() {
        let (root, child) = temporary_include_deck("child-cannot-enable");
        std::fs::write(&child, ".PREPROCESS REPLACEGROUND TRUE\nR1 out GROUND 1k\n")
            .expect("write included deck");
        let source = "child control is inert\n.include child.inc\n.END\n";
        let netlist = Netlist::parse_with_path(source, &root)
            .expect("included control is ignored without changing its ordinary node");
        std::fs::remove_dir_all(root.parent().expect("root has parent"))
            .expect("remove test directory");

        assert_eq!(netlist.elements[0].nodes, ["OUT", "GROUND"]);
        assert_eq!(netlist.options.replace_ground, None);
    }

    #[test]
    fn root_replaceground_is_validated_through_physical_eof() {
        for source in [
            "missing value\nR1 1 0 1k\n.END\n.PREPROCESS REPLACEGROUND\n",
            "unknown value\nR1 1 0 1k\n.END\n.PREPROCESS REPLACEGROUND MAYBE\n",
            "duplicate\n.PREPROCESS REPLACEGROUND FALSE\nR1 1 0 1k\n.END\n.PREPROCESS REPLACEGROUND TRUE\n",
        ] {
            assert!(
                Netlist::parse(source).is_err(),
                "invalid root control must fail even after .END: {source}"
            );
        }

        let netlist = Netlist::parse(
            "extra fields\nR1 1 0 1k\n.END\n.PREPROCESS REPLACEGROUND FALSE ignored\n",
        )
        .expect("extra fields are a warning, including after END");
        assert!(netlist.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "replaceground-extra-parameters" && diagnostic.line == 4
        }));
    }

    #[test]
    fn included_lines_do_not_perturb_root_physical_diagnostic_origin() {
        let (root, child) = temporary_include_deck("root-origin");
        std::fs::write(&child, "R1 1 0 1\nR2 2 0 2\nR3 3 0 3\n").expect("write included deck");
        let source = "physical origin\n.include child.inc\nR4 4 0 4\n.PREPROCESS\n+ REPLACEGROUND MAYBE\n.END\n";
        let error = Netlist::parse_with_path(source, &root)
            .expect_err("invalid root value must retain the root card origin");
        std::fs::remove_dir_all(root.parent().expect("root has parent"))
            .expect("remove test directory");

        assert!(matches!(
            error,
            ParseError::Syntax { line: 4, message }
                if message.contains("Unknown argument MAYBE")
        ));
    }

    #[test]
    fn ground_preprocessing_aborts_inside_one_large_logical_field() {
        let near_miss = format!("GND+{}", "X".repeat(16_384));
        let source =
            format!("abort fixture\n.PREPROCESS REPLACEGROUND TRUE\nR1 out {near_miss} 1\n.END\n");
        let abort = crate::abort_signal::CountingAbort::new(256);
        let result = super::parse_netlist_with_options_and_abort(
            &source,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..Default::default()
            },
            &abort,
        );
        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert!(abort.count() > 256);
    }
}

#[cfg(test)]
mod removeunused_tests {
    use super::{NetlistParseOptions, apply_remove_unused_policy_with_abort};
    use crate::config::ExpressionDialect;
    use crate::netlist::{Netlist, ParseError, RemoveUnusedDeviceType};

    fn xyce_options() -> NetlistParseOptions {
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        }
    }

    fn element_names(netlist: &Netlist) -> Vec<&str> {
        netlist
            .elements
            .iter()
            .map(|element| element.name.as_str())
            .collect()
    }

    fn temporary_include_deck(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice-removeunused-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create test directory");
        (directory.join("root.cir"), directory.join("child.inc"))
    }

    #[test]
    fn selected_two_terminal_families_are_removed_without_false_removal() {
        let netlist = Netlist::parse_with_options(
            "two terminal removal\n\
             .PREPROCESS REMOVEUNUSED C,D,I,L,R,V\n\
             R_DROP same SAME 1\n\
             R_KEEP same other 1\n\
             C_DROP same same 1p\n\
             C_KEEP same other 1p\n\
             D_DROP same same DM\n\
             D_KEEP same other DM\n\
             I_DROP same same 1\n\
             I_KEEP same other 1\n\
             L_DROP same same 1u\n\
             L_KEEP same other 1u\n\
             V_DROP same same 1\n\
             V_KEEP same other 1\n\
             .MODEL DM D\n\
             .END\n",
            xyce_options(),
        )
        .expect("all selected two-terminal families parse");

        assert_eq!(
            element_names(&netlist),
            ["R_KEEP", "C_KEEP", "D_KEEP", "I_KEEP", "L_KEEP", "V_KEEP"]
        );
        let policy = netlist
            .options
            .remove_unused
            .as_ref()
            .expect("typed policy is retained");
        for device_type in [
            RemoveUnusedDeviceType::Capacitor,
            RemoveUnusedDeviceType::Diode,
            RemoveUnusedDeviceType::CurrentSource,
            RemoveUnusedDeviceType::Inductor,
            RemoveUnusedDeviceType::Resistor,
            RemoveUnusedDeviceType::VoltageSource,
        ] {
            assert!(policy.contains(device_type));
        }
    }

    #[test]
    fn mosfet_and_bjt_compare_exactly_the_first_three_nodes() {
        let netlist = Netlist::parse_with_options(
            "three terminal removal\n\
             .PREPROCESS REMOVEUNUSED M Q\n\
             M_DROP n N n bulk NM\n\
             M_KEEP12 n n other bulk NM\n\
             M_KEEP13 n other n bulk NM\n\
             Q_DROP q Q q QM\n\
             Q_KEEP12 q q other QM\n\
             Q_KEEP13 q other q QM\n\
             .MODEL NM NMOS LEVEL=1\n\
             .MODEL QM NPN\n\
             .END\n",
            xyce_options(),
        )
        .expect("M/Q fixtures parse");

        assert_eq!(
            element_names(&netlist),
            ["M_KEEP12", "M_KEEP13", "Q_KEEP12", "Q_KEEP13"]
        );
    }

    #[test]
    fn unselected_and_unsupported_designators_are_never_removed() {
        let netlist = Netlist::parse_with_options(
            "selective removal\n\
             .PREPROCESS REMOVEUNUSED C\n\
             R1 same same 1\n\
             E1 same same same same 1\n\
             C1 same other 1p\n\
             .END\n",
            xyce_options(),
        )
        .expect("unselected devices remain valid");
        assert_eq!(element_names(&netlist), ["R1", "E1", "C1"]);

        let mut synthesized = Netlist::parse_with_options(
            "typed helper\nR_AUTHORED same same 1\n.END\n",
            xyce_options(),
        )
        .expect("typed helper fixture parses");
        synthesized.elements[0].name = "E_SYNTHESIZED_RESISTOR".to_string();
        let mut policy = crate::netlist::RemoveUnusedPolicy::default();
        policy.device_types.insert(RemoveUnusedDeviceType::Resistor);
        apply_remove_unused_policy_with_abort(
            &mut synthesized.elements,
            &mut synthesized.subcircuits,
            &policy,
            &crate::abort_signal::NoAbort,
        )
        .expect("typed helper filtering succeeds");
        assert_eq!(element_names(&synthesized), ["E_SYNTHESIZED_RESISTOR"]);
    }

    #[test]
    fn removal_applies_to_every_subcircuit_definition_depth() {
        let mut netlist = Netlist::parse_with_options(
            "nested removal\n\
             .SUBCKT OUTER a b\n\
             R_OUT_DROP a a 1\n\
             R_OUT_KEEP a b 1\n\
             .ENDS OUTER\n\
             .SUBCKT INNER x y\n\
             R_IN_DROP x x 1\n\
             R_IN_KEEP x y 1\n\
             .ENDS INNER\n\
             .END\n",
            xyce_options(),
        )
        .expect("subcircuit fixtures parse");
        let inner = netlist.subcircuits.remove(1);
        netlist.subcircuits[0].nested_subcircuits.push(inner);
        let mut policy = crate::netlist::RemoveUnusedPolicy::default();
        policy.device_types.insert(RemoveUnusedDeviceType::Resistor);
        apply_remove_unused_policy_with_abort(
            &mut netlist.elements,
            &mut netlist.subcircuits,
            &policy,
            &crate::abort_signal::NoAbort,
        )
        .expect("recursive filtering succeeds");
        let outer = &netlist.subcircuits[0];
        assert_eq!(
            outer
                .only_cards()
                .elements
                .iter()
                .map(|element| element.name.as_str())
                .collect::<Vec<_>>(),
            ["R_OUT_KEEP"]
        );
        let inner = &outer.nested_subcircuits[0];
        assert_eq!(
            inner
                .only_cards()
                .elements
                .iter()
                .map(|element| element.name.as_str())
                .collect::<Vec<_>>(),
            ["R_IN_KEEP"]
        );
    }

    #[test]
    fn continuation_commas_repetition_and_after_end_are_supported() {
        let netlist = Netlist::parse_with_options(
            "continued after end\n\
             R1 same same 1\n\
             C1 same same 1p\n\
             .END\n\
             .PREPROCESS\n\
             + REMOVEUNUSED\n\
             + R, R, c\n",
            xyce_options(),
        )
        .expect("continued control after END applies");
        assert!(netlist.elements.is_empty());

        Netlist::parse_with_options(
            "recognized after end\nR1 1 0 1\n.END\n.PREPROCESS ADDRESISTORS ONETERMINAL 1e12\n",
            xyce_options(),
        )
        .expect("recognized ADDRESISTORS remains non-fatal after END");
    }

    #[test]
    fn replaceground_runs_before_redundancy_comparison_in_either_card_order() {
        for controls in [
            ".PREPROCESS REPLACEGROUND TRUE\n.PREPROCESS REMOVEUNUSED R",
            ".PREPROCESS REMOVEUNUSED R\n.PREPROCESS REPLACEGROUND TRUE",
        ] {
            let source =
                format!("ground ordering\n{controls}\nR_DROP GND 0 1\nR_KEEP GND other 1\n.END\n");
            let netlist = Netlist::parse_with_options(&source, xyce_options())
                .expect("both preprocessing card orders are valid");
            assert_eq!(element_names(&netlist), ["R_KEEP"]);
        }
    }

    #[test]
    fn title_and_indented_controls_are_inert() {
        for source in [
            ".PREPROCESS REMOVEUNUSED R\nR1 same same 1\n.END\n",
            "indented control\n  .PREPROCESS REMOVEUNUSED R\nR1 same same 1\n.END\n",
            "indented invalid control\n\t.PREPROCESS REMOVEUNUSED BOGUS\nR1 same same 1\n.END\n",
        ] {
            let netlist = Netlist::parse_with_options(source, xyce_options())
                .expect("inert title/indented control cannot select or diagnose policy");
            assert_eq!(element_names(&netlist), ["R1"]);
            assert!(netlist.options.remove_unused.is_none());
        }
    }

    #[test]
    fn included_controls_are_inert_but_root_policy_applies_to_included_devices() {
        let (root, child) = temporary_include_deck("included-control");
        std::fs::write(
            &child,
            ".PREPROCESS REMOVEUNUSED BOGUS\nR_CHILD same same 1\nC_CHILD same same 1p\n",
        )
        .expect("write included deck");
        let source = "root policy\n.include child.inc\n.PREPROCESS REMOVEUNUSED C\n.END\n";
        let netlist = Netlist::parse_with_path_and_options(source, &root, xyce_options())
            .expect("child control is inert and root policy is global");
        std::fs::remove_dir_all(root.parent().expect("root has parent"))
            .expect("remove test directory");

        assert_eq!(element_names(&netlist), ["R_CHILD"]);
    }

    #[test]
    fn missing_unknown_and_duplicate_cards_are_fatal_at_physical_origin() {
        for (source, line, expected) in [
            (
                "missing\n.PREPROCESS REMOVEUNUSED\n.END\n",
                2,
                "No remove parameters specified",
            ),
            (
                "commas only\n.PREPROCESS REMOVEUNUSED , ,\n.END\n",
                2,
                "No remove parameters specified",
            ),
            (
                "unknown\n.PREPROCESS REMOVEUNUSED RR\n.END\n",
                2,
                "Unknown argument type RR",
            ),
            (
                "duplicate\n.PREPROCESS REMOVEUNUSED R\nR1 1 0 1\n.END\n.PREPROCESS REMOVEUNUSED C\n",
                5,
                "Multiple .PREPROCESS REMOVEUNUSED",
            ),
            (
                "bare after end\nR1 1 0 1\n.END\n.PREPROCESS\n",
                4,
                ".PREPROCESS requires an operation",
            ),
            (
                "unknown operation after end\nR1 1 0 1\n.END\n.PREPROCESS BOGUS X\n",
                4,
                "Unknown .PREPROCESS operation 'BOGUS'",
            ),
        ] {
            let error = Netlist::parse_with_options(source, xyce_options())
                .expect_err("invalid REMOVEUNUSED card must fail");
            assert!(matches!(
                error,
                ParseError::Syntax { line: actual, message }
                    if actual == line && message.contains(expected)
            ));
        }
    }

    #[test]
    fn included_expansion_does_not_shift_invalid_root_card_origin() {
        let (root, child) = temporary_include_deck("physical-origin");
        std::fs::write(&child, "R1 1 0 1\nR2 2 0 2\nR3 3 0 3\n").expect("write included deck");
        let source =
            "root origin\n.include child.inc\nR4 4 0 4\n.PREPROCESS REMOVEUNUSED X\n.END\n";
        let error = Netlist::parse_with_path_and_options(source, &root, xyce_options())
            .expect_err("invalid root selector must fail");
        std::fs::remove_dir_all(root.parent().expect("root has parent"))
            .expect("remove test directory");
        assert!(matches!(
            error,
            ParseError::Syntax { line: 4, message }
                if message.contains("Unknown argument type X")
        ));
    }

    #[test]
    fn removal_is_transactional_when_cancellation_arrives() {
        let mut netlist = Netlist::parse_with_options(
            "abort removal\n.PREPROCESS REMOVEUNUSED R\nR1 same same 1\nR2 same same 2\n.END\n",
            xyce_options(),
        )
        .expect("fixture parses");
        // Reconstitute authored elements to exercise the private filtering
        // transaction directly; ordinary parsing already applied the policy.
        let authored = Netlist::parse_with_options(
            "authored fixture\nR1 same same 1\nR2 same same 2\n.END\n",
            xyce_options(),
        )
        .expect("authored fixture parses");
        netlist.elements = authored.elements;
        let before = element_names(&netlist)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let policy = netlist
            .options
            .remove_unused
            .clone()
            .expect("policy exists");
        let abort = crate::abort_signal::CountingAbort::new(1);
        let result = apply_remove_unused_policy_with_abort(
            &mut netlist.elements,
            &mut netlist.subcircuits,
            &policy,
            &abort,
        );
        assert!(matches!(
            result,
            Err(crate::netlist::ParseWithAbortError::Aborted)
        ));
        assert_eq!(
            element_names(&netlist)
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>(),
            before
        );
    }

    #[test]
    fn selected_redundant_names_never_enter_duplicate_registry() {
        for device_lines in [
            "R1 same same 1\nR1 same live 2",
            "R1 same live 2\nR1 same same 1",
        ] {
            let source = format!(
                "top duplicate ordering\n.PREPROCESS REMOVEUNUSED R\n{device_lines}\n.END\n"
            );
            let netlist = Netlist::parse_with_options(&source, xyce_options())
                .expect("the selected redundant duplicate is never registered");
            assert_eq!(element_names(&netlist), ["R1"]);
            assert_eq!(netlist.elements[0].nodes, ["SAME", "LIVE"]);
        }

        for device_lines in ["R1 a a 1\nR1 a b 2", "R1 a b 2\nR1 a a 1"] {
            let source = format!(
                "subcircuit duplicate ordering\n.PREPROCESS REMOVEUNUSED R\n.SUBCKT CELL a b\n{device_lines}\n.ENDS\n.END\n"
            );
            let netlist = Netlist::parse_with_options(&source, xyce_options())
                .expect("subcircuit redundant duplicate is never registered");
            assert_eq!(netlist.subcircuits[0].only_cards().elements.len(), 1);
            assert_eq!(netlist.subcircuits[0].only_cards().elements[0].name, "R1");
            assert_eq!(
                netlist.subcircuits[0].only_cards().elements[0].nodes,
                ["A", "B"]
            );
        }
    }

    #[test]
    fn selected_redundant_card_is_skipped_before_tail_parsing_or_synthesis() {
        let netlist = Netlist::parse_with_options(
            "lexical rejection\n\
             .PREPROCESS REMOVEUNUSED R\n\
             R_MALFORMED same same ) this tail is never parsed\n\
             R_PARASITIC same same 1 RPAR=2 CPAR=3 RSER=4\n\
             .END\n",
            xyce_options(),
        )
        .expect("selected redundant cards are rejected before parsing their tails");
        assert!(netlist.elements.is_empty());

        let error = Netlist::parse_with_options(
            "unselected malformed\n.PREPROCESS REMOVEUNUSED C\nR1 same same )\n.END\n",
            xyce_options(),
        )
        .expect_err("an unselected malformed resistor still reaches its parser");
        assert!(matches!(error, ParseError::Syntax { .. }));
    }

    #[test]
    fn generated_passive_helpers_are_never_independently_rejected() {
        let mut netlist = Netlist::parse_with_options(
            "generated parasitic\nR1 a b 1 RPAR=2\n.END\n",
            xyce_options(),
        )
        .expect("passive parasitic fixture parses");
        let helper = netlist
            .elements
            .iter_mut()
            .find(|element| element.name.ends_with("#PAR"))
            .expect("RPAR helper was synthesized");
        helper.nodes[1] = helper.nodes[0].clone();

        let mut policy = crate::netlist::RemoveUnusedPolicy::default();
        policy.device_types.insert(RemoveUnusedDeviceType::Resistor);
        let filtered = super::filter_removeunused_elements_with_abort(
            &netlist.elements,
            &policy,
            &crate::abort_signal::NoAbort,
        )
        .expect("post-flatten defense filters transactionally");
        assert_eq!(filtered.len(), 2);
        assert!(
            filtered
                .iter()
                .any(|element| element.name.ends_with("#PAR"))
        );
    }

    #[test]
    fn unselected_redundant_name_still_participates_in_duplicate_registry() {
        let error = Netlist::parse_with_options(
            "unselected duplicate\n.PREPROCESS REMOVEUNUSED C\nR1 same same 1\nR1 same live 2\n.END\n",
            xyce_options(),
        )
        .expect_err("an unselected resistor remains a real duplicate");
        assert!(matches!(error, ParseError::DuplicateName { .. }));
    }

    #[test]
    fn post_flatten_filter_rechecks_resolved_subcircuit_actual_nodes() {
        let netlist = Netlist::parse_with_options(
            "resolved actual equality\n\
             .PREPROCESS REMOVEUNUSED R\n\
             .SUBCKT CELL a b\n\
             R_BODY a b 1\n\
             .ENDS CELL\n\
             X1 n n CELL\n\
             .END\n",
            xyce_options(),
        )
        .expect("subcircuit fixture parses");
        assert_eq!(netlist.subcircuits[0].only_cards().elements.len(), 1);

        let flattened = crate::netlist::flatten_netlist_with_models(&netlist)
            .expect("subcircuit fixture flattens");
        assert!(flattened.elements.is_empty());
    }

    #[test]
    fn post_flatten_filter_removes_resolved_passive_and_its_synthesized_batch() {
        let netlist = Netlist::parse_with_options(
            "resolved parasitic batch equality\n\
             .PREPROCESS REMOVEUNUSED R\n\
             .SUBCKT CELL a b\n\
             R_BODY a b 1 RSER=2 RPAR=3 CPAR=4\n\
             .ENDS CELL\n\
             X1 n n CELL\n\
             .END\n",
            xyce_options(),
        )
        .expect("passive parasitic subcircuit fixture parses");
        assert_eq!(netlist.subcircuits[0].only_cards().elements.len(), 4);

        let flattened = crate::netlist::flatten_netlist_with_models(&netlist)
            .expect("passive parasitic subcircuit fixture flattens");
        assert!(
            flattened.elements.is_empty(),
            "the redundant authored passive and every synthesized helper form one batch"
        );
    }

    #[test]
    fn rejected_owner_does_not_capture_an_authored_helper_shaped_name() {
        let netlist = Netlist::parse_with_options(
            "authored helper-name collision\n\
             .PREPROCESS REMOVEUNUSED R\n\
             .SUBCKT CELL a b c\n\
             R1 a b 1 RSER=2\n\
             RR1#PAR a c 7\n\
             .ENDS CELL\n\
             X1 n n live CELL\n\
             .END\n",
            xyce_options(),
        )
        .expect("authored helper-shaped element name is legal");

        let flattened = crate::netlist::flatten_netlist_with_models(&netlist)
            .expect("helper-name collision fixture flattens");
        assert_eq!(flattened.elements.len(), 1);
        assert_eq!(flattened.elements[0].name, "X1.RR1#PAR");
        assert_eq!(flattened.elements[0].nodes, ["N", "LIVE"]);
        assert!(matches!(
            flattened.elements[0].provenance,
            crate::netlist::ElementProvenance::Authored
        ));
    }

    #[test]
    fn authored_helper_shaped_name_is_normally_removed_after_binding() {
        let netlist = Netlist::parse_with_options(
            "authored helper-name redundancy\n\
             .PREPROCESS REMOVEUNUSED R\n\
             .SUBCKT CELL a b\n\
             RR1#PAR a b 7\n\
             .ENDS CELL\n\
             X1 n n CELL\n\
             .END\n",
            xyce_options(),
        )
        .expect("authored helper-shaped redundant fixture parses");

        let flattened = crate::netlist::flatten_netlist_with_models(&netlist)
            .expect("authored helper-shaped redundant fixture flattens");
        assert!(flattened.elements.is_empty());
    }
}

#[derive(Debug, Default)]
struct RootPreprocessPolicy {
    replace_ground: Option<bool>,
    replace_ground_extra_lines: Vec<usize>,
    remove_unused: Option<RemoveUnusedPolicy>,
    add_resistors: Option<XyceAddResistorsPolicy>,
    add_resistors_extra_lines: Vec<usize>,
}

/// Whether `text` spells any of the dot `commands` anywhere, in any ASCII
/// case. A dot has one case, so a byte search finds each place one stands and
/// only there are the commands compared: one pass over the text, however many
/// commands are asked about.
pub(crate) fn spells_dot_command(text: &str, commands: &[&str]) -> bool {
    debug_assert!(commands.iter().all(|command| command.starts_with('.')));
    let bytes = text.as_bytes();
    text.match_indices('.').any(|(start, _)| {
        commands.iter().any(|command| {
            bytes
                .get(start..start + command.len())
                .is_some_and(|window| window.eq_ignore_ascii_case(command.as_bytes()))
        })
    })
}

fn prescan_root_preprocess_with_dialect(
    lines: &[&str],
    source_schedule: Option<&SourceEventSchedule>,
    body_start: usize,
    allow_non_semicolon_comments: bool,
    xyce_syntax: bool,
    abort: &dyn AbortSignal,
) -> Result<RootPreprocessPolicy, ParseWithAbortError> {
    let root_path = source_schedule
        .and_then(|schedule| schedule.origin(0))
        .and_then(|origin| origin.path.as_deref());
    let mut policy = RootPreprocessPolicy::default();
    let mut first_replace_ground_line = 0usize;
    let mut first_remove_unused_line = 0usize;
    let mut logical_line = String::new();
    let mut logical_origin_line = 0usize;
    for (index, line) in lines.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        poll_parse_text(abort, line)?;
        // SPICE root records before `body_start` are title text. Xyce consumes
        // them before parsePreprocess(), so title text can never select policy.
        if index < body_start {
            continue;
        }
        let mut physical_line = index + 1;
        if let Some(schedule) = source_schedule {
            let Some(origin) = schedule.origin(index) else {
                continue;
            };
            if !same_source(origin.path.as_deref(), root_path) {
                scan_root_preprocess_logical_line(
                    &logical_line,
                    logical_origin_line,
                    &mut policy,
                    &mut first_replace_ground_line,
                    &mut first_remove_unused_line,
                    abort,
                )?;
                logical_line.clear();
                logical_origin_line = 0;
                continue;
            }
            physical_line = origin.line;
        }
        let without_comment = strip_inline_semicolon_comment_with_non_semicolon_comments(
            line,
            allow_non_semicolon_comments,
        );
        if xyce_syntax && xyce_physical_line_is_comment(without_comment) {
            continue;
        }
        let first_nonblank = without_comment.trim_start_matches([' ', '\t']);
        if first_nonblank.is_empty() || first_nonblank.starts_with('*') {
            continue;
        }
        if let Some(continuation) = first_nonblank.strip_prefix('+') {
            if !logical_line.is_empty() {
                logical_line.push(' ');
                logical_line.push_str(continuation.trim());
            }
            continue;
        }

        // During Xyce's root preprocessing scan, a new physical card that
        // starts with horizontal whitespace is a comment. Whitespace is only
        // significant when the first nonblank byte is the continuation '+'
        // handled above.
        if without_comment.starts_with([' ', '\t']) {
            continue;
        }

        scan_root_preprocess_logical_line(
            &logical_line,
            logical_origin_line,
            &mut policy,
            &mut first_replace_ground_line,
            &mut first_remove_unused_line,
            abort,
        )?;
        logical_line.clear();
        logical_line.push_str(without_comment.trim_end());
        logical_origin_line = physical_line;
    }
    scan_root_preprocess_logical_line(
        &logical_line,
        logical_origin_line,
        &mut policy,
        &mut first_replace_ground_line,
        &mut first_remove_unused_line,
        abort,
    )?;
    ensure_parse_not_aborted(abort)?;
    Ok(policy)
}

fn scan_root_preprocess_logical_line(
    logical_line: &str,
    physical_line: usize,
    policy: &mut RootPreprocessPolicy,
    first_replace_ground_line: &mut usize,
    first_remove_unused_line: &mut usize,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    if !logical_line.trim_start().starts_with('.') {
        return Ok(());
    }
    let fields = xyce_logical_fields_with_abort(logical_line, abort)?;
    if !fields
        .first()
        .is_some_and(|field| field.eq_ignore_ascii_case(".PREPROCESS"))
    {
        return Ok(());
    }
    let Some(operation) = fields.get(1) else {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: ".PREPROCESS requires an operation".to_string(),
        }
        .into());
    };
    if operation.eq_ignore_ascii_case("REPLACEGROUND") {
        return scan_root_replaceground_fields(
            &fields,
            physical_line,
            policy,
            first_replace_ground_line,
        );
    }
    if operation.eq_ignore_ascii_case("REMOVEUNUSED") {
        return scan_root_removeunused_fields(
            &fields,
            physical_line,
            policy,
            first_remove_unused_line,
        );
    }
    if operation.eq_ignore_ascii_case("ADDRESISTORS") {
        return scan_root_addresistors_fields(&fields, physical_line, policy);
    }
    Err(ParseError::Syntax {
        line: physical_line,
        message: format!("Unknown .PREPROCESS operation '{operation}'"),
    }
    .into())
}

fn scan_root_addresistors_fields(
    fields: &[String],
    physical_line: usize,
    policy: &mut RootPreprocessPolicy,
) -> Result<(), ParseWithAbortError> {
    if fields.len() < 4 {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: "Missing resistance value in .PREPROCESS ADDRESISTORS statement".to_string(),
        }
        .into());
    }

    let mode = if fields[2].eq_ignore_ascii_case("ONETERMINAL") {
        XyceAddResistorMode::OneTerminal
    } else if fields[2].eq_ignore_ascii_case("NODCPATH") {
        XyceAddResistorMode::NoDcPath
    } else {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: format!(
                "Unknown argument {} in .PREPROCESS ADDRESISTORS statement",
                fields[2].to_ascii_uppercase()
            ),
        }
        .into());
    };

    let add_resistors = policy
        .add_resistors
        .get_or_insert_with(XyceAddResistorsPolicy::default);
    let destination = match mode {
        XyceAddResistorMode::OneTerminal => &mut add_resistors.one_terminal,
        XyceAddResistorMode::NoDcPath => &mut add_resistors.no_dc_path,
    };
    if let Some(first) = destination.as_ref() {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: format!(
                "Multiple .PREPROCESS ADDRESISTORS {} statements (first at line {})",
                mode.xyce_keyword(),
                first.source_line
            ),
        }
        .into());
    }
    *destination = Some(XyceAddResistorSpec {
        raw_resistance: fields[3].clone(),
        source_line: physical_line,
    });
    if fields.len() > 4 {
        policy.add_resistors_extra_lines.push(physical_line);
    }
    Ok(())
}

fn scan_root_replaceground_fields(
    fields: &[String],
    physical_line: usize,
    policy: &mut RootPreprocessPolicy,
    first_line: &mut usize,
) -> Result<(), ParseWithAbortError> {
    if policy.replace_ground.is_some() {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: format!(
                "Multiple .PREPROCESS REPLACEGROUND statements (first at line {first_line})"
            ),
        }
        .into());
    }
    let Some(value) = fields.get(2) else {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: ".PREPROCESS REPLACEGROUND requires TRUE or FALSE".to_string(),
        }
        .into());
    };
    policy.replace_ground = Some(if value.eq_ignore_ascii_case("TRUE") {
        true
    } else if value.eq_ignore_ascii_case("FALSE") {
        false
    } else {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: format!("Unknown argument {value} in .PREPROCESS REPLACEGROUND statement"),
        }
        .into());
    });
    if fields.len() > 3 {
        policy.replace_ground_extra_lines.push(physical_line);
    }
    *first_line = physical_line;
    Ok(())
}

fn scan_root_removeunused_fields(
    fields: &[String],
    physical_line: usize,
    policy: &mut RootPreprocessPolicy,
    first_line: &mut usize,
) -> Result<(), ParseWithAbortError> {
    if policy.remove_unused.is_some() {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: format!(
                "Multiple .PREPROCESS REMOVEUNUSED statements (first at line {first_line})"
            ),
        }
        .into());
    }

    let mut selected = RemoveUnusedPolicy::default();
    for field in fields.iter().skip(2) {
        if field == "," {
            continue;
        }
        let Some(device_type) = RemoveUnusedDeviceType::from_xyce_selector(field) else {
            return Err(ParseError::Syntax {
                line: physical_line,
                message: format!(
                    "Unknown argument type {} in .PREPROCESS REMOVEUNUSED statement",
                    field.to_ascii_uppercase()
                ),
            }
            .into());
        };
        selected.device_types.insert(device_type);
    }
    if selected.is_empty() {
        return Err(ParseError::Syntax {
            line: physical_line,
            message: "No remove parameters specified in .PREPROCESS REMOVEUNUSED statement"
                .to_string(),
        }
        .into());
    }
    policy.remove_unused = Some(selected);
    *first_line = physical_line;
    Ok(())
}

/// Tokenize one logical record with Xyce's separated-field boundaries. In
/// particular arithmetic punctuation is part of an ordinary field, which is
/// why `GND+X` is not the same field as the exact ground synonym `GND`.
fn xyce_logical_fields_with_abort(
    line: &str,
    abort: &dyn AbortSignal,
) -> Result<Vec<String>, ParseWithAbortError> {
    let mut fields = Vec::new();
    let mut cursor = 0usize;
    while cursor < line.len() {
        poll_parse_abort(abort, cursor)?;
        let character = line[cursor..]
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        if character == ';' {
            break;
        }
        if character.is_whitespace() {
            cursor += character.len_utf8();
            continue;
        }
        if matches!(character, '(' | ')' | '}' | ',' | '=') {
            fields.push(character.to_string());
            cursor += character.len_utf8();
            continue;
        }
        if character == '{' {
            let start = cursor;
            let mut depth = 0usize;
            while cursor < line.len() {
                poll_parse_abort(abort, cursor)?;
                let current = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                cursor += current.len_utf8();
                if current == '{' {
                    depth += 1;
                } else if current == '}' {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
            }
            fields.push(line[start..cursor].to_string());
            continue;
        }
        if matches!(character, '\'' | '"') {
            let quote = character;
            let start = cursor;
            cursor += character.len_utf8();
            while cursor < line.len() {
                poll_parse_abort(abort, cursor)?;
                let current = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                cursor += current.len_utf8();
                if current == quote {
                    break;
                }
            }
            fields.push(line[start..cursor].to_string());
            continue;
        }
        let start = cursor;
        while cursor < line.len() {
            poll_parse_abort(abort, cursor)?;
            let current = line[cursor..]
                .chars()
                .next()
                .expect("cursor remains on a character boundary");
            if current == ';'
                || current.is_whitespace()
                || matches!(current, '(' | ')' | '{' | '}' | ',' | '=' | '\'')
            {
                break;
            }
            cursor += current.len_utf8();
        }
        fields.push(line[start..cursor].to_string());
    }
    ensure_parse_not_aborted(abort)?;
    Ok(fields)
}

fn apply_remove_unused_policy_with_abort(
    elements: &mut Vec<Element>,
    subcircuits: &mut Vec<SubcircuitDef>,
    policy: &RemoveUnusedPolicy,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let staged_elements = filter_removeunused_elements_with_abort(elements, policy, abort)?;
    let staged_subcircuits = stage_removeunused_subcircuits_with_abort(subcircuits, policy, abort)?;
    ensure_parse_not_aborted(abort)?;
    *elements = staged_elements;
    *subcircuits = staged_subcircuits;
    Ok(())
}

fn stage_removeunused_subcircuits_with_abort(
    subcircuits: &[SubcircuitDef],
    policy: &RemoveUnusedPolicy,
    abort: &dyn AbortSignal,
) -> Result<Vec<SubcircuitDef>, ParseWithAbortError> {
    let mut staged = Vec::with_capacity(subcircuits.len());
    for (index, subcircuit) in subcircuits.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        let mut body = subcircuit.body.clone();
        for cards in body.cards_mut() {
            cards.elements =
                filter_removeunused_elements_with_abort(&cards.elements, policy, abort)?;
        }
        let nested_subcircuits = stage_removeunused_subcircuits_with_abort(
            &subcircuit.nested_subcircuits,
            policy,
            abort,
        )?;
        staged.push(SubcircuitDef {
            name: subcircuit.name.clone(),
            ports: clone_slice_with_parse_abort(&subcircuit.ports, abort)?,
            optional_ports: clone_slice_with_parse_abort(&subcircuit.optional_ports, abort)?,
            body,
            params: clone_slice_with_parse_abort(&subcircuit.params, abort)?,
            expr_params: clone_slice_with_parse_abort(&subcircuit.expr_params, abort)?,
            string_params: clone_slice_with_parse_abort(&subcircuit.string_params, abort)?,

            local_options: clone_map_with_parse_abort(&subcircuit.local_options, abort)?,
            library_ref: subcircuit.library_ref.clone(),
            nested_subcircuits,
        });
    }
    ensure_parse_not_aborted(abort)?;
    Ok(staged)
}

fn clone_slice_with_parse_abort<T: Clone>(
    values: &[T],
    abort: &dyn AbortSignal,
) -> Result<Vec<T>, ParseWithAbortError> {
    let mut cloned = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        cloned.push(value.clone());
    }
    ensure_parse_not_aborted(abort)?;
    Ok(cloned)
}

fn clone_map_with_parse_abort<K, V>(
    values: &HashMap<K, V>,
    abort: &dyn AbortSignal,
) -> Result<HashMap<K, V>, ParseWithAbortError>
where
    K: Clone + Eq + std::hash::Hash,
    V: Clone,
{
    let mut cloned = HashMap::with_capacity(values.len());
    for (index, (key, value)) in values.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        cloned.insert(key.clone(), value.clone());
    }
    ensure_parse_not_aborted(abort)?;
    Ok(cloned)
}

fn logical_line_is_selected_redundant_device(
    logical_line: &str,
    policy: &RemoveUnusedPolicy,
    abort: &dyn AbortSignal,
) -> Result<bool, ParseWithAbortError> {
    let fields = xyce_logical_fields_with_abort(logical_line, abort)?;
    let Some(designator) = fields.first().and_then(|name| name.chars().next()) else {
        return Ok(false);
    };
    let Some((device_type, compared_nodes)) = removeunused_designator_type(designator) else {
        return Ok(false);
    };
    if !policy.contains(device_type) || fields.len() <= compared_nodes {
        return Ok(false);
    }
    Ok(fields[1..=compared_nodes]
        .windows(2)
        .all(|pair| pair[0].eq_ignore_ascii_case(&pair[1])))
}

#[allow(clippy::too_many_arguments)]
fn process_source_events_at(
    source_schedule: Option<&mut SourceEventSchedule>,
    before_zero_based_line: usize,
    active_sources: &mut Vec<ActiveSourceFrame>,
    deferred_source_boundaries: &mut Vec<ExpandedSourceItem>,
    continuation: &mut String,
    continuation_line: &mut Option<usize>,
    continuation_origin: &mut Option<NetlistSourceLocation>,
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let Some(source_schedule) = source_schedule else {
        return Ok(());
    };
    for event in source_schedule.take_events(before_zero_based_line) {
        match event {
            ExpandedSourceItem::EnterSource { declaration, .. } => {
                let syntax = match source_schedule.physical_syntax.last() {
                    None => state.params.expression_dialect(),
                    Some(parent) => declaration
                        .and_then(|d| d.profile)
                        .map(super::SpiceInputProfile::dialect)
                        .map_or(*parent, dialect::expression_dialect),
                };
                source_schedule.physical_syntax.push(syntax);
                deferred_source_boundaries.push(event);
            }
            ExpandedSourceItem::ExitSource { .. } => {
                source_schedule.physical_syntax.pop();
                deferred_source_boundaries.push(event);
            }
            ExpandedSourceItem::EndCard { origin } => {
                flush_pending_logical_line(
                    continuation,
                    continuation_line,
                    continuation_origin,
                    state,
                    active_sources.len() > 1,
                    abort,
                )?;
                apply_deferred_source_boundaries(
                    deferred_source_boundaries,
                    false,
                    active_sources,
                    state,
                )?;
                let Some(source) = active_sources.last() else {
                    return Err(ParseError::Syntax {
                        line: origin.line,
                        message: format!("{}: included .END has no active source frame", origin),
                    }
                    .into());
                };
                validate_source_subckt_depth(
                    state,
                    source,
                    origin,
                    MissingSubcircuitEndsBoundary::EndCard,
                )?;
            }
            ExpandedSourceItem::Line { .. } => {
                unreachable!("line items are represented in the rendered source")
            }
        }
    }
    Ok(())
}

fn apply_deferred_source_boundaries(
    deferred_source_boundaries: &mut Vec<ExpandedSourceItem>,
    defer_root_exit: bool,
    active_sources: &mut Vec<ActiveSourceFrame>,
    state: &mut ParseState,
) -> Result<Option<NetlistSourceLocation>, ParseWithAbortError> {
    let mut root_eof = None;
    for event in deferred_source_boundaries.drain(..) {
        match event {
            ExpandedSourceItem::EnterSource { path, declaration } => {
                let scope = declaration
                    .filter(|_| !active_sources.is_empty())
                    .map(|declaration| dialect::Scope::enter(state, declaration));
                active_sources.push(ActiveSourceFrame {
                    scope,
                    path,
                    entry_subckt_depth: state.open_subcircuits().count(),
                });
            }
            ExpandedSourceItem::ExitSource { path, eof_line } => {
                let Some(source) = active_sources.last() else {
                    return Err(ParseError::Syntax {
                        line: eof_line,
                        message: format!(
                            "{}:{}: source exit has no matching source entry",
                            display_source_path(&path),
                            eof_line
                        ),
                    }
                    .into());
                };
                if source.path != path {
                    return Err(ParseError::Syntax {
                        line: eof_line,
                        message: format!(
                            "source expansion boundary mismatch: entered '{}', exited '{}'",
                            display_source_path(&source.path),
                            display_source_path(&path)
                        ),
                    }
                    .into());
                }
                let detected_at = NetlistSourceLocation::in_file(&path, eof_line);
                if defer_root_exit && active_sources.len() == 1 {
                    root_eof = Some(detected_at);
                } else {
                    validate_source_subckt_depth(
                        state,
                        source,
                        detected_at,
                        MissingSubcircuitEndsBoundary::EndOfSource,
                    )?;
                }
                if let Some(scope) = active_sources.pop().and_then(|source| source.scope) {
                    scope.leave(state);
                }
            }
            ExpandedSourceItem::EndCard { .. } | ExpandedSourceItem::Line { .. } => {
                unreachable!("only source entry/exit events are deferred")
            }
        }
    }
    Ok(root_eof)
}

fn flush_pending_logical_line(
    continuation: &mut String,
    continuation_line: &mut Option<usize>,
    continuation_origin: &mut Option<NetlistSourceLocation>,
    state: &mut ParseState,
    source_is_included: bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    if continuation.is_empty() {
        return Ok(());
    }
    let logical_line = continuation_line
        .take()
        .expect("non-empty logical statement records its physical origin");
    let logical_origin = continuation_origin
        .take()
        .unwrap_or_else(|| NetlistSourceLocation::in_memory(logical_line));
    if let Some(policy) = state.options.remove_unused.as_ref()
        && logical_line_is_selected_redundant_device(continuation, policy, abort)?
    {
        continuation.clear();
        return Ok(());
    }
    if state.passes_over(continuation) {
        continuation.clear();
        return Ok(());
    }
    let first_new_diagnostic = state.diagnostics.len();
    let open = state.subckt_stack.len() + state.conditional_stack.len();
    if let Err(error) = process_line_gated(
        continuation,
        logical_line,
        &logical_origin,
        state,
        source_is_included,
        abort,
    ) {
        let opened = state.subckt_stack.len() + state.conditional_stack.len() > open;
        state.read_past(continuation, &logical_origin, opened, error)?;
    }
    source_map_diagnostics(
        &mut state.diagnostics[first_new_diagnostic..],
        &logical_origin,
    );
    continuation.clear();
    Ok(())
}

/// Attribute diagnostics while their physical owner is available, including
/// staged analysis diagnostics that will be published after this line closes.
fn source_map_diagnostics(diagnostics: &mut [ParseDiagnostic], origin: &NetlistSourceLocation) {
    for diagnostic in diagnostics {
        if diagnostic.origin.is_none() {
            diagnostic.line = origin.line;
            diagnostic.origin = Some(origin.clone());
        }
    }
}

/// Preserve the physical owner of typed analysis and ordinary syntax failures
/// after include expansion. `ParseError::Syntax::line` remains source-local,
/// while the stable `path:line` prefix lets downstream diagnostics show
/// an included source without projecting it onto the root editor gutter.
///
/// `expanded_line` counts the lines of the text the parse reads, in which an
/// include's lines stand where its `.include` card was. A card of the deck's
/// own file below an include is therefore further down the expanded text than
/// in its file; its failure names `origin`'s line, the one in its file.
fn source_map_logical_line_error(
    error: ParseError,
    expanded_line: usize,
    origin: &NetlistSourceLocation,
    source_is_included: bool,
) -> ParseError {
    let (line, message) = match error {
        ParseError::AnalysisCard(mut error) => {
            if error.origin.is_none() && error.line == expanded_line {
                error.line = origin.line;
                error.origin = Some(origin.clone());
            }
            return ParseError::AnalysisCard(error);
        }
        ParseError::Syntax { line, message } => (line, message),
        // A value error raised while reading this card has no position of
        // its own (`Undefined parameter: Z`, `Missing closing parenthesis`);
        // name the card, as the command parsers' `line N:` prefix does.
        ParseError::InvalidValue(message) => {
            let location = match (source_is_included, origin.path.is_some()) {
                (true, true) => origin.to_string(),
                (true, false) => format!("line {expanded_line}"),
                (false, _) => format!("line {}", origin.line),
            };
            let located = message.starts_with("line ")
                || message.starts_with(&location)
                || message.starts_with(&origin.to_string());
            return ParseError::InvalidValue(if located {
                message
            } else {
                format!("{location}: {message}")
            });
        }
        other => return other,
    };
    if line != expanded_line {
        return ParseError::Syntax { line, message };
    }
    if !source_is_included {
        return ParseError::Syntax {
            line: origin.line,
            message,
        };
    }
    if origin.path.is_none() {
        return ParseError::Syntax { line, message };
    }
    let prefix = format!("{origin}: ");
    ParseError::Syntax {
        line: origin.line,
        message: if message.starts_with(&prefix) {
            message
        } else {
            format!("{prefix}{message}")
        },
    }
}

#[cfg(test)]
mod source_mapping_tests {
    use super::*;

    /// A card's diagnostics name the card's own line: value errors used to
    /// carry no line at all, an error from re-lexing a field reported the
    /// field's `line 1` inside the card's line, and an empty expression
    /// printed a raw NUL character.
    #[test]
    fn card_diagnostics_name_the_card_line_once() {
        for (card, detail) in [
            ("V1 1 0 {1+(2}", "Missing closing parenthesis"),
            ("V1 1 0 {zz}", "Undefined parameter: ZZ"),
            ("V1 1 0 {}", "Unexpected end of expression"),
            (".param x='2", "Unterminated expression"),
        ] {
            let error = Netlist::parse(&format!("located\nR1 1 0 1k\n{card}\n.op\n.end\n"))
                .expect_err("the card is invalid");
            let message = error.to_string();
            assert!(message.contains(detail), "{card}: {message}");
            assert!(message.contains("line 3"), "{card}: {message}");
            assert!(!message.contains("line 1"), "{card}: {message}");
            assert!(!message.contains("line 0"), "{card}: {message}");
            assert!(!message.contains('\0'), "{card}: {message}");
        }
    }

    #[test]
    fn typed_analysis_origin_is_attached_once_without_changing_the_issue() {
        let issue = AnalysisCardIssue::MissingField { field: "FUND" };
        let original = ParseError::AnalysisCard(Box::new(AnalysisCardError::new(
            AnalysisCard::Pss,
            30,
            issue.clone(),
        )));
        let child = NetlistSourceLocation::in_file("child.inc", 2);
        let once = source_map_logical_line_error(original, 30, &child, true);
        let twice = source_map_logical_line_error(
            once,
            2,
            &NetlistSourceLocation::in_file("root.cir", 99),
            false,
        );
        assert_eq!(twice.source_location(), Some(child));
        let ParseError::AnalysisCard(error) = twice else {
            panic!("typed card")
        };
        assert_eq!(error.line, 2);
        assert_eq!(error.issue, issue);
    }

    #[test]
    fn included_card_syntax_error_retains_included_path_and_physical_line() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice-parser-source-map-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create source-map fixture directory");
        let root = directory.join("root.cir");
        let child = directory.join("child.inc");
        std::fs::write(&child, "R1 out 0 1k FIRST SECOND\n")
            .expect("write invalid included source");

        let error = Netlist::parse_with_path(
            "included syntax mapping\n.include \"child.inc\"\n.end\n",
            &root,
        )
        .expect_err("included malformed resistor must fail");
        let canonical_child = child.canonicalize().expect("canonicalize included source");
        let _ = std::fs::remove_dir_all(&directory);

        // The prefix shows the canonical path the way it would be written:
        // without the Windows verbatim `\\?\` prefix canonicalize() adds.
        let shown_child = canonical_child.display().to_string();
        let shown_child = shown_child.strip_prefix(r"\\?\").unwrap_or(&shown_child);
        match error {
            ParseError::Syntax { line, message } => {
                assert_eq!(line, 1, "source-local line must be retained: {message}");
                assert!(
                    message.starts_with(&format!("{shown_child}:1: ")),
                    "included source identity was not retained: {message}"
                );
                assert!(!message.contains(r"\\?\"), "{message}");
                assert!(
                    message.contains("Unexpected trailing token"),
                    "unexpected syntax detail: {message}"
                );
            }
            other => panic!("expected a source-mapped syntax error, got {other:?}"),
        }
    }

    #[test]
    fn included_card_warning_retains_included_path_and_physical_line() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice-parser-warning-source-map-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create warning fixture directory");
        let root = directory.join("root.cir");
        let child = directory.join("child.inc");
        std::fs::write(&child, "Rchild out 0\n").expect("write warning-producing include");

        let netlist = Netlist::parse_with_path(
            "included warning mapping\n.include \"child.inc\"\n.end\n",
            &root,
        )
        .expect("missing resistor value is warning-only");
        let canonical_child = child.canonicalize().expect("canonicalize included source");
        let warning = netlist
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "xyce_resistor_missing_value")
            .expect("included resistor warning is retained");

        assert_eq!(warning.line, 1);
        assert_eq!(
            warning.origin,
            Some(NetlistSourceLocation::in_file(&canonical_child, 1))
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A deck with an include of three lines on its line 2, and `cards` from
    /// its line 3: what the parse of it from its file fails with.
    fn root_card_error_below_an_include(cards: &str) -> ParseError {
        parsed_below_an_include(cards).expect_err("the deck has a card in error")
    }

    /// A deck with an include of three lines on its line 2, and `cards` from
    /// its line 3, parsed from its file.
    fn parsed_below_an_include(cards: &str) -> Result<Netlist, ParseError> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice-parser-root-line-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create root-line fixture directory");
        std::fs::write(
            directory.join("models.inc"),
            "* models\n.model dmod d\n.model dmod2 d\n",
        )
        .expect("write the include");
        let parsed = Netlist::parse_with_path(
            &format!("root line\n.include \"models.inc\"\n{cards}"),
            &directory.join("main.cir"),
        );
        let _ = std::fs::remove_dir_all(&directory);
        parsed
    }

    /// A card of the deck's own file below an include fails on its line in
    /// that file. It used to fail on its line in the text with the include
    /// read in, so the editor marked a card further down: with a two-line
    /// include, the `X1` card under a short `R2` card.
    #[test]
    fn root_card_error_below_an_include_names_the_card_line_in_its_file() {
        for (cards, line) in [
            ("R1 in 0 1k\nR2 out\nX1 out filt rc\n.end\n", 4),
            ("C2 out\nR1 in 0 1k\n.end\n", 3),
            ("R1 in 0 1k\nL2 out\n.op\n.end\n", 4),
            ("V2 out\n.op\n.end\n", 3),
            ("R1 in 0 1k\nX2\n.op\n.end\n", 4),
            ("R1 in 0 1k\nR2 out\n.end\n", 4),
            ("R1 in 0 1k\nR2 out\n* a comment\n\n.op\n.end\n", 4),
            ("R1 in 0 1k\nR2\n+ out\n+\n.op\n.end\n", 4),
            ("R1 in 0 1k\n.param x='2\n.op\n.end\n", 4),
        ] {
            match root_card_error_below_an_include(cards) {
                ParseError::Syntax {
                    line: reported,
                    message,
                } => {
                    assert_eq!(reported, line, "{cards:?}: {message}");
                }
                other => panic!("{cards:?}: expected a syntax error, got {other:?}"),
            }
        }
    }

    /// A refusal the deck's own lines below an include earn outside any one
    /// card names the line in their file too: a `.DATA` table's, a
    /// Verilog-A source directive continued, a `.CONNECTRULES` card's, each
    /// at the line it is about.
    #[test]
    fn a_refusal_below_an_include_names_the_line_in_its_file() {
        let wrong = [
            (
                "R1 in 0 1k\n.data t1 x\n1\n.data t2 y\n",
                6,
                ".DATA cannot be nested",
            ),
            (
                "R1 in 0 1k\n.data t1 x y\n1 2 3\n.enddata\n.op\n.end\n",
                6,
                "",
            ),
            (
                "R1 in 0 1k\n.if (1)\nR2 in 0 1k\n.op\n",
                4,
                ".if without a matching .endif",
            ),
            (
                "R1 in 0 1k\n.data t1 x\n1\n.op\n.end\n",
                4,
                ".DATA without a matching .ENDDATA",
            ),
            (
                "R1 in 0 1k\n.data t1 x\n1\n",
                4,
                ".DATA without a matching .ENDDATA",
            ),
            ("R1 in 0 1k\n.data\n.op\n", 4, ".DATA requires a table name"),
            (
                "R1 in 0 1k\n.enddata\n.op\n.end\n",
                4,
                ".ENDDATA without matching .DATA",
            ),
            (
                "R1 in 0 1k\n.veriloga \"amp.va\"\n+ extra\n.op\n.end\n",
                5,
                "the Verilog-A source directive on line 4 takes no",
            ),
            (
                "R1 in 0 1k\n.connectrules cr\n+ bogus;\n.op\n.end\n",
                5,
                "holds only connect statements",
            ),
            (
                "R1 in 0 1k\n.connectrules cr\n+ connect a b\n.op\n.end\n",
                4,
                "does not end with ';'",
            ),
        ]
        .into_iter()
        .filter_map(
            |(cards, line, said)| match root_card_error_below_an_include(cards) {
                ParseError::Syntax {
                    line: reported,
                    message,
                } if reported == line && message.contains(said) => None,
                other => Some(format!("{cards:?}: expected line {line}, got {other:?}")),
            },
        )
        .collect::<Vec<_>>();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A continuation line that follows no card below an include is named by
    /// its line in its file.
    #[test]
    fn an_orphan_continuation_below_an_include_is_named_by_its_line_in_its_file() {
        let netlist =
            parsed_below_an_include("R1 in 0 1k\n.data t1 x\n1\n.enddata\n+ orphan\n.op\n.end\n")
                .expect("an orphan continuation is a warning");
        let warning = netlist
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "orphan-continuation")
            .expect("the orphan continuation is reported");
        assert_eq!(warning.line, 7);
        assert!(
            warning.message.contains("continuation line 7 "),
            "{}",
            warning.message
        );
    }

    /// A value error of a card below an include names the card's line in its
    /// file too.
    #[test]
    fn root_card_value_error_below_an_include_names_the_card_line_in_its_file() {
        for card in ["V1 1 0 {1+(2}", "V1 1 0 {}"] {
            let message =
                root_card_error_below_an_include(&format!("R1 in 0 1k\n{card}\n.op\n.end\n"))
                    .to_string();
            assert!(message.contains("line 4"), "{card}: {message}");
            assert!(!message.contains("line 6"), "{card}: {message}");
        }
    }
}

#[cfg(test)]
mod read_as_include_tests {
    use super::*;

    fn read_as_include(text: &str) -> Result<Netlist, ParseError> {
        Netlist::parse_with_options(
            text,
            NetlistParseOptions {
                read_as_include: true,
                ..NetlistParseOptions::default()
            },
        )
    }

    /// An include read on its own starts with a card: a subcircuit, a model
    /// card or a device on its first line is read, where a deck's first line
    /// is its title.
    #[test]
    fn an_include_is_read_from_its_first_line() {
        const SUBCIRCUIT: &str = ".subckt rc a b\nR1 a b 1k\nC1 b 0 1n\n.ends rc\n";
        let subcircuit = read_as_include(SUBCIRCUIT).expect("the subcircuit reads");
        assert_eq!(subcircuit.subcircuits.len(), 1);
        assert!(subcircuit.subcircuits[0].name.eq_ignore_ascii_case("rc"));
        assert!(
            Netlist::parse(SUBCIRCUIT).is_err(),
            "a deck takes the .subckt line for its title"
        );

        let models = read_as_include(".model dmod d\n.model dbig d is=1e-12\n").expect("models");
        assert_eq!(models.models.len(), 2);
        assert!(models.title.is_empty());

        let device = read_as_include("R9 in 0 1k\n").expect("the device reads");
        assert_eq!(device.elements.len(), 1);

        let commented = read_as_include("* models\n.model dmod d\n").expect("a comment first");
        assert_eq!(commented.models.len(), 1);
    }

    /// A card of an include fails on its line in the include, the first line
    /// too.
    #[test]
    fn an_include_card_fails_on_its_own_line() {
        for (text, line) in [("R9 in\nR8 in 0 1k\n", 1), ("R8 in 0 1k\nR9 in\n", 2)] {
            match read_as_include(text) {
                Err(ParseError::Syntax { line: failed, .. }) => {
                    assert_eq!(failed, line, "{text:?}")
                }
                other => panic!("{text:?}: expected a syntax error, got {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod spectre_root_title_tests {
    use super::*;
    use crate::netlist::SealedSourceBundle;

    fn unique_root(name: &str, extension: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "rspice-spectre-root-title-{}-{unique}",
                std::process::id()
            ))
            .join(format!("{name}.{extension}"))
    }

    #[test]
    fn root_scs_first_model_is_not_consumed_as_a_spice_title() {
        let root = unique_root("first-model", "scs");
        let netlist = Netlist::parse_with_path(
            "model diode_a diode is=1e-14\nmodel diode_b diode is=2e-14\n",
            &root,
        )
        .expect("native Spectre roots have no physical title card");

        assert_eq!(
            netlist
                .models
                .iter()
                .map(|model| model.name.to_ascii_lowercase())
                .collect::<Vec<_>>(),
            ["diode_a", "diode_b"]
        );
        assert_eq!(netlist.title, format!("Spectre source: {}", root.display()));
    }

    #[test]
    fn root_scs_first_parameter_is_executable() {
        let root = unique_root("first-parameter", "scs");
        let netlist = Netlist::parse_with_path(
            "parameters first=7 second=8\nR1 (out 0) resistor r=first\n",
            &root,
        )
        .expect("first Spectre parameters statement is executable");

        assert_eq!(netlist.params.get("first"), Some(7.0));
        assert_eq!(netlist.params.get("second"), Some(8.0));
        assert_eq!(netlist.elements.len(), 1);
    }

    #[test]
    fn root_scs_first_subcircuit_is_retained() {
        let root = unique_root("first-subcircuit", "scs");
        let netlist = Netlist::parse_with_path(
            "subckt cell (a b)\nR1 (a b) resistor r=1k\nends cell\nX1 (out 0) cell\n",
            &root,
        )
        .expect("first Spectre subcircuit statement is executable");

        assert_eq!(netlist.subcircuits.len(), 1);
        assert!(netlist.subcircuits[0].name.eq_ignore_ascii_case("cell"));
        assert_eq!(netlist.subcircuits[0].only_cards().elements.len(), 1);
        assert_eq!(netlist.elements.len(), 1);
    }

    #[test]
    fn root_scs_first_instance_is_retained() {
        let root = unique_root("first-instance", "scs");
        let netlist = Netlist::parse_with_path(
            "first (out 0) resistor r=2k\nsecond (out 0) resistor r=3k\n",
            &root,
        )
        .expect("first Spectre instance statement is executable");

        assert_eq!(
            netlist
                .elements
                .iter()
                .map(|element| element.name.to_ascii_lowercase())
                .collect::<Vec<_>>(),
            ["rfirst", "rsecond"]
        );
    }

    #[test]
    fn path_backed_spice_still_consumes_its_first_line_as_title() {
        let root = unique_root("ordinary-title", "cir");
        let netlist = Netlist::parse_with_path("Rtitle 9 0 9\nRbody 1 0 1\n.end\n", &root)
            .expect("ordinary SPICE retains mandatory title semantics");

        assert_eq!(netlist.title, "Rtitle 9 0 9");
        assert_eq!(netlist.elements.len(), 1);
        assert!(netlist.elements[0].name.eq_ignore_ascii_case("Rbody"));
    }

    #[test]
    fn root_scs_first_card_error_retains_physical_line_one() {
        let root = unique_root("root-error", "scs");
        let error = Netlist::parse_with_path("bad (out 0) resistor\n", &root)
            .expect_err("malformed first-card semantics fail closed");

        match error {
            ParseError::Syntax { line, message } => {
                assert_eq!(line, 1, "root physical line must not shift: {message}");
                assert!(
                    message.starts_with(&format!("{}:1:", root.display())),
                    "root source identity was not retained: {message}"
                );
            }
            other => panic!("expected a source-located syntax error, got {other:?}"),
        }
    }

    #[test]
    fn included_scs_first_card_retains_child_path_and_line() {
        let root = unique_root("include-root", "cir");
        let directory = root.parent().expect("root path has a parent");
        std::fs::create_dir_all(directory).expect("create include fixture directory");
        let child = directory.join("child.scs");
        std::fs::write(&child, "bad (out 0) resistor\n")
            .expect("write invalid child Spectre source");

        let error =
            Netlist::parse_with_path("ordinary root title\n.include \"child.scs\"\n.end\n", &root)
                .expect_err("unsupported included first card fails closed");
        let canonical_child = child.canonicalize().expect("canonicalize child source");
        let _ = std::fs::remove_dir_all(directory);
        // Include diagnostics print a canonical path without the Windows
        // verbatim prefix.
        let canonical_child = canonical_child.display().to_string();
        let canonical_child = canonical_child
            .strip_prefix(r"\\?\")
            .unwrap_or(&canonical_child);

        match error {
            ParseError::Syntax { line, message } => {
                assert_eq!(line, 2, "outer include directive remains root line two");
                assert!(
                    message.contains(&format!("{canonical_child}:1:")),
                    "child source identity and physical line were not retained: {message}"
                );
            }
            other => panic!("expected a source-located include error, got {other:?}"),
        }
    }

    #[test]
    fn sealed_spectre_replay_preserves_implicit_title_policy() {
        let root = unique_root("sealed-replay", "SCS");
        let source = "model first diode is=1e-14\nmodel second diode is=2e-14\n";
        let sources = SealedSourceBundle::try_new([(root.clone(), source.to_owned())])
            .expect("construct authenticated source bundle");
        let netlist = Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
            source,
            &root,
            sources,
            NetlistParseOptions::default(),
            &NoAbort,
        )
        .expect("sealed native Spectre root parses");
        let replayed = netlist
            .replay_root_source_with_parameter_overrides_and_abort(
                source,
                NetlistParseOptions::default(),
                &[],
                &NoAbort,
            )
            .expect("sealed native Spectre root replays");

        assert_eq!(replayed.title, netlist.title);
        assert_eq!(replayed.models.len(), 2);
        assert!(replayed.models[0].name.eq_ignore_ascii_case("first"));
    }
}

fn validate_source_subckt_depth(
    state: &ParseState,
    source: &ActiveSourceFrame,
    detected_at: NetlistSourceLocation,
    boundary: MissingSubcircuitEndsBoundary,
) -> Result<(), ParseWithAbortError> {
    match state
        .open_subcircuits()
        .count()
        .cmp(&source.entry_subckt_depth)
    {
        std::cmp::Ordering::Greater => Err(state
            .missing_subcircuit_ends(detected_at, boundary)
            .expect("greater subcircuit depth has an open frame")
            .into()),
        std::cmp::Ordering::Less => Err(ParseError::Syntax {
            line: detected_at.line,
            message: format!(
                "{}: included source closed a .SUBCKT opened by its parent source",
                detected_at
            ),
        }
        .into()),
        std::cmp::Ordering::Equal => Ok(()),
    }
}

fn resolve_top_level_deferred_source_specs_with_abort(
    elements: &mut [Element],
    readings: &crate::netlist::subcircuit_body::DeferredReadings,
    root: &ParamContext,
    origins: &HashMap<String, NetlistSourceLocation>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, element) in elements.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        if !matches!(
            element.kind,
            ElementKind::VoltageSourceDeferred(_) | ElementKind::CurrentSourceDeferred(_)
        ) {
            continue;
        }
        let local = readings.enter(None, &element.name, root);
        let params = local.as_ref().map_or(root, |(params, _)| params.as_ref());
        let source_error = |error: ParseWithAbortError| -> ParseWithAbortError {
            let ParseWithAbortError::Parse(error) = error else {
                return error;
            };
            match origins.get(&element.name) {
                Some(origin) => ParseError::Syntax {
                    line: origin.line,
                    message: format!("{origin}: {error}"),
                }
                .into(),
                None => error.into(),
            }
        };
        let replacement = match &element.kind {
            ElementKind::VoltageSourceDeferred(raw_spec)
                if !params.expression_references_spectre_statistics(raw_spec) =>
            {
                Some(
                    resolve_top_level_source_kind(
                        &element.name,
                        raw_spec,
                        params,
                        true,
                        &mut element.provenance,
                        abort,
                    )
                    .map_err(source_error)?,
                )
            }
            ElementKind::CurrentSourceDeferred(raw_spec)
                if !params.expression_references_spectre_statistics(raw_spec) =>
            {
                Some(
                    resolve_top_level_source_kind(
                        &element.name,
                        raw_spec,
                        params,
                        false,
                        &mut element.provenance,
                        abort,
                    )
                    .map_err(source_error)?,
                )
            }
            _ => None,
        };

        if let Some(mut kind) = replacement {
            crate::netlist::source_defaults::bind_local_defaults(
                &mut kind,
                params.source_rules,
                root.source_rules,
                &element.name,
                0,
            )
            .map_err(|error| source_error(error.into()))?;
            element.kind = kind;
        }
    }

    ensure_parse_not_aborted(abort)
}

/// Resolve root-card fields that cite a `.PARAM` declared later in the file.
///
/// A subcircuit body keeps such expressions for each instance's scope; a root
/// card has only the root scope, and it is complete once the whole deck has
/// been read. ngspice reads the same forward references (numparam evaluates
/// after collecting every `.param`).
fn resolve_top_level_deferred_values_with_abort(
    elements: &mut [Element],
    params: &ParamContext,
    origins: &HashMap<String, NetlistSourceLocation>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, element) in elements.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        let origin = origins.get(&element.name);
        let name = element.name.as_str();
        let failure = |message: String| -> ParseWithAbortError {
            match origin {
                Some(origin) => ParseError::Syntax {
                    line: origin.line,
                    message: format!("{origin}: element '{name}': {message}"),
                }
                .into(),
                None => ParseError::InvalidValue(format!("element '{name}': {message}")).into(),
            }
        };
        let resolve = |expression: &str| -> Result<Value, ParseWithAbortError> {
            crate::netlist::expr::eval_expression(expression, params)
                .map_err(|error| failure(format!("{error}")))
        };
        match &mut element.kind {
            ElementKind::Coupling {
                coefficient,
                coefficient_expr,
                model,
                ..
            } => {
                if let Some(expression) = coefficient_expr.take() {
                    *coefficient = resolve(&expression)?;
                    if let Some(message) =
                        crate::netlist::mutual_inductor::coupling_coefficient_error(
                            *coefficient,
                            model.is_some(),
                        )
                    {
                        return Err(failure(message));
                    }
                }
            }
            ElementKind::TransmissionLine {
                z0,
                td,
                freq,
                nl,
                deferred_params,
                ..
            } => {
                for (field, expression) in std::mem::take(deferred_params) {
                    let value = Some(resolve(&expression)?);
                    match field.as_str() {
                        "Z0" => *z0 = value,
                        "TD" => *td = value,
                        "F" => *freq = value,
                        _ => *nl = value,
                    }
                }
            }
            _ => {}
        }
    }
    ensure_parse_not_aborted(abort)
}

fn resolve_top_level_deferred_transfers_with_abort(
    elements: &mut Vec<Element>,
    params: &ParamContext,
    names: &mut ElementNameRegistry,
    origins: &HashMap<String, NetlistSourceLocation>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    // The cards before the first deferred transfer stay where they are.
    let Some(first) = elements
        .iter()
        .position(|element| matches!(element.kind, ElementKind::DeferredTransfer { .. }))
    else {
        return ensure_parse_not_aborted(abort);
    };
    let source = elements.split_off(first);
    let mut resolved = std::mem::take(elements);
    resolved.reserve(source.len());
    for (index, element) in source.into_iter().enumerate() {
        poll_parse_abort(abort, first + index)?;
        let ElementKind::DeferredTransfer {
            source_line,
            input_expression,
            transfer,
            multiplicity,
            ..
        } = &element.kind
        else {
            resolved.push(element);
            continue;
        };
        let form = transfer.label();
        let refusal = |message: String| ParseError::Syntax {
            line: *source_line,
            message,
        };
        // A refusal names the line of the file that wrote the card.
        let located = |error: ParseWithAbortError| match (error, origins.get(&element.name)) {
            (ParseWithAbortError::Parse(ParseError::Syntax { message, .. }), Some(origin)) => {
                ParseError::Syntax {
                    line: origin.line,
                    message: format!("{origin}: {message}"),
                }
                .into()
            }
            (error, _) => error,
        };

        let resolve_value = |value: &ParametricValue| -> Result<Value, ParseWithAbortError> {
            Ok(match value {
                ParametricValue::Resolved(value) => *value,
                ParametricValue::Expression(expression) => eval_expression(expression, params)
                    .map_err(|error| {
                        refusal(format!(
                            "{form} parameter expression '{expression}' is invalid: {error}"
                        ))
                    })?,
                ParametricValue::String(value) | ParametricValue::StringExpression(value) => {
                    return Err(
                        refusal(format!("{form} parameter '{value}' must be numeric")).into(),
                    );
                }
                ParametricValue::Array(_) => {
                    return Err(refusal(format!(
                        "{form} parameter must be a number, not an array"
                    ))
                    .into());
                }
            })
        };
        let mut multiplicity = multiplicity.clone();
        if let Some(expression) = multiplicity.value_expr.take() {
            multiplicity.value = eval_expression(&expression, params).map_err(|error| {
                located(
                    refusal(format!(
                        "{form} source '{}' M expression '{expression}' is invalid: {error}",
                        element.name
                    ))
                    .into(),
                )
            })?;
        }
        if !multiplicity.value.is_finite()
            || params.expression_dialect() == ExpressionDialect::Xyce && multiplicity.value <= 0.0
        {
            return Err(located(
                refusal(format!(
                    "{form} source '{}' has invalid multiplicity M={}",
                    element.name, multiplicity.value
                ))
                .into(),
            ));
        }

        let realized =
            realize_deferred_transfer(&element, input_expression, &multiplicity, &resolve_value)
                .map_err(located)?;
        names.register_generated_helpers(&element.name, &realized, "TOP_LEVEL", *source_line)?;
        resolved.extend(realized);
    }
    *elements = resolved;
    ensure_parse_not_aborted(abort)
}

fn resolve_top_level_source_kind(
    element_name: &str,
    raw_spec: &str,
    params: &ParamContext,
    voltage_source: bool,
    provenance: &mut super::ElementProvenance,
    abort: &dyn AbortSignal,
) -> Result<ElementKind, ParseWithAbortError> {
    match parse_source_spec_text_with_direction_and_abort(raw_spec, 0, params, None, abort) {
        Ok((spec, _)) if voltage_source => Ok(ElementKind::VoltageSource(spec)),
        Ok((spec, origin)) => {
            *provenance = origin;
            Ok(ElementKind::CurrentSource(spec))
        }
        Err(ParseWithAbortError::Aborted) => Err(ParseWithAbortError::Aborted),
        Err(ParseWithAbortError::Parse(source_error)) => {
            let Some(expression) = grouped_source_expression(raw_spec) else {
                return Err(top_level_source_resolution_error(
                    element_name,
                    raw_spec,
                    source_error,
                )
                .into());
            };
            // A failed constant value remains an error; only runtime quantities
            // justify converting an independent source to a behavioral source.
            let runtime = match super::expr::prepare_behavioral_expression_with_abort(
                expression, params, abort,
            ) {
                Ok(prepared) => behavioral_expression_references_runtime_quantity(&prepared),
                Err(super::expr::BehavioralPreparationError::Aborted) => {
                    return Err(ParseWithAbortError::Aborted);
                }
                Err(super::expr::BehavioralPreparationError::Semantic(_)) => false,
            };
            if !runtime {
                return Err(top_level_source_resolution_error(
                    element_name,
                    raw_spec,
                    source_error,
                )
                .into());
            }
            if voltage_source {
                Ok(ElementKind::BehavioralVoltage {
                    expression: expression.to_string(),
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                })
            } else {
                Ok(ElementKind::BehavioralCurrent {
                    expression: expression.to_string(),
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                })
            }
        }
    }
}

pub(super) fn grouped_source_expression(raw_spec: &str) -> Option<&str> {
    let trimmed = raw_spec.trim();
    let inner = trimmed
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .or_else(|| trimmed.strip_prefix('\'')?.strip_suffix('\''))?
        .trim();
    (!inner.is_empty()).then_some(inner)
}

fn top_level_source_resolution_error(
    element_name: &str,
    raw_spec: &str,
    error: ParseError,
) -> ParseError {
    // The specification is re-read on its own, so a syntax error's line is
    // that text's, not the card's; the caller locates the card.
    let detail = match error {
        ParseError::Syntax { message, .. } => message,
        other => other.to_string(),
    };
    ParseError::InvalidValue(format!(
        "source {element_name} specification '{}' could not be resolved after .PARAM processing: {detail}",
        raw_spec.trim()
    ))
}

/// Load the module each CONSTRAINT and PINDLY device was lowered to, once for
/// every device that shares it, and give a module with a delay selection the
/// one its device's `MNTYMXDLY`, or the circuit's `DIGMNTYMX`, makes: 1, 2 or
/// 3 for the minimum, typical or maximum delays.
fn load_pspice_generated_hdl(state: &mut ParseState) -> Result<(), ParseError> {
    let circuit = state.options.digital_delay_select;
    let models = state.models.clone();
    let mut loaded = HashSet::new();
    let mut includes = Vec::new();
    let mut load = |elements: &mut Vec<Element>| -> Result<(), ParseError> {
        let mut unchecked = HashSet::new();
        for element in elements.iter_mut() {
            if !write_pspice_ram_checks(element, &models, circuit)? {
                unchecked.insert(element.name.clone());
                continue;
            }
            let crate::netlist::ElementProvenance::GeneratedPspiceHdl(device) = &element.provenance
            else {
                continue;
            };
            if device.takes_delay_mode
                && let ElementKind::Subcircuit { params, .. } = &mut element.kind
            {
                let mode = match device.timing.delay_select.mode(circuit) {
                    PspiceUTimingMode::Min => 1.0,
                    PspiceUTimingMode::Typ => 2.0,
                    PspiceUTimingMode::Max => 3.0,
                };
                params.push(("MODE".to_owned(), ParametricValue::Resolved(mode)));
            }
            if loaded.insert(device.module.clone()) {
                includes.push(VerilogAInclude::generated(
                    &device.module,
                    device.source.clone(),
                    device.card.clone(),
                ));
            }
        }
        elements.retain(|element| !unchecked.contains(&element.name));
        Ok(())
    };
    load(&mut state.elements)?;
    let mut refusals = Vec::new();
    let mut subcircuits: Vec<&mut SubcircuitDef> = state.subcircuits.iter_mut().collect();
    while let Some(subcircuit) = subcircuits.pop() {
        for (scope, cards) in subcircuit.scoped_cards_mut() {
            if let Err(error) = load(&mut cards.elements) {
                refusals.push(LateRefusal {
                    scope: Some(scope.to_owned()),
                    element: None,
                    origin: None,
                    error,
                });
            }
        }
        subcircuits.extend(subcircuit.nested_subcircuits.iter_mut());
    }
    state.veriloga_includes.extend(includes);
    leave_late_refusals(&mut state.subcircuits, refusals)?;
    Ok(())
}

/// Load each Verilog-A module of the shipped library the deck instantiates,
/// by its own name or by that of a card of it, and neither defines as a
/// subcircuit nor names a source for.
fn load_library_modules(state: &mut ParseState) {
    let cards = part_cards(&state.models);
    let names = PossibleNames::of(&state.subcircuits);
    let mut named: Vec<&'static crate::builtin_lib::LibraryModule> = Vec::new();
    let mut defined = HashSet::new();
    let mut name = |elements: &mut dyn Iterator<Item = &Element>| {
        for element in elements {
            let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                continue;
            };
            let master = |name: &str| {
                let part = (cards.get(&name.to_ascii_uppercase()))
                    .map_or(name, |&card| state.models[card].model_type.as_str());
                crate::builtin_lib::library_module(part)
            };
            for module in names.masters(subckt_name).into_iter().filter_map(master) {
                if !named.contains(&module) {
                    named.push(module);
                }
            }
        }
    };
    name(&mut state.elements.iter());
    let mut subcircuits: Vec<&SubcircuitDef> = state.subcircuits.iter().collect();
    while let Some(subcircuit) = subcircuits.pop() {
        name(&mut subcircuit.elements());
        defined.insert(subcircuit.name.to_ascii_uppercase());
        subcircuits.extend(&subcircuit.nested_subcircuits);
    }
    for include in &state.veriloga_includes {
        defined.extend(include.declared_model_names().map(str::to_ascii_uppercase));
    }
    state.veriloga_includes.extend(
        named
            .into_iter()
            .filter(|module| !defined.contains(module.name))
            .map(VerilogAInclude::library),
    );
}

/// Write the module of a PSpice RAM's write checks from its URAM card:
/// TSUDEW and TSUAEW, the data's and the address's setup before the write
/// enable rises; THDEW and THAEW, their hold after it falls; TWEWH and
/// TWEWL, its least high and low widths. Each is the minimum, typical or
/// maximum the device's delay selection picks, estimated as a delay is.
/// `false` when the card checks nothing, and the instance goes; `true` for
/// any other element.
fn write_pspice_ram_checks(
    element: &mut Element,
    models: &[ModelDef],
    circuit: Option<PspiceDelaySelect>,
) -> Result<bool, ParseError> {
    let crate::netlist::ElementProvenance::GeneratedPspiceHdl(device) = &mut element.provenance
    else {
        return Ok(true);
    };
    let Some(data) = device.ram_write_checks else {
        return Ok(true);
    };
    let line = device.card.line;
    let Some(card) = device.timing.timing_model.as_deref().and_then(|name| {
        models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(name))
            .filter(|model| model.model_type.eq_ignore_ascii_case("URAM"))
    }) else {
        return Ok(false);
    };
    let ram = element
        .name
        .strip_suffix(elements::PSPICE_RAM_WRITE_CHECKS)
        .unwrap_or(&element.name)
        .to_owned();
    let mode = device.timing.delay_select.mode(circuit);
    let time = |stem: &str| -> Result<Value, ParseError> {
        let [typical, minimum, maximum] = ["TY", "MN", "MX"].map(|level| format!("{stem}{level}"));
        match pspice_timing_delay_estimate(card, &[&typical, &minimum, &maximum], mode) {
            None => Ok(0.0),
            Some(PspiceTimingDelay::Numeric(value)) => Ok(value),
            Some(PspiceTimingDelay::Expr(text)) => Err(ParseError::Syntax {
                line,
                message: format!(
                    "PSpice RAM U-device '{ram}' has {stem} {{{text}}} on its timing card '{}'; \
                     RSpice reads a RAM's setup, hold and width times as numbers",
                    card.name
                ),
            }),
        }
    };
    let enable = &element.nodes[0];
    let data_nodes = element.nodes[1..=data].join(" ");
    let address_nodes = element.nodes[1 + data..].join(" ");
    let address = element.nodes.len() - 1 - data;
    let mut sections = String::new();
    for (stem, edge, nodes, count, field) in [
        ("TSUDEW", "LH", &data_nodes, data, "SETUPTIME"),
        ("TSUAEW", "LH", &address_nodes, address, "SETUPTIME"),
        ("THDEW", "HL", &data_nodes, data, "HOLDTIME"),
        ("THAEW", "HL", &address_nodes, address, "HOLDTIME"),
    ] {
        let value = time(stem)?;
        if value > 0.0 && count > 0 {
            sections.push_str(&format!(
                "SETUP_HOLD: CLOCK {edge} = {enable} DATA({count}) = {nodes} {field} = {value:e}\n"
            ));
        }
    }
    let (high, low) = (time("TWEWH")?, time("TWEWL")?);
    if high > 0.0 || low > 0.0 {
        sections.push_str(&format!("WIDTH: NODE = {enable}"));
        if high > 0.0 {
            sections.push_str(&format!(" MIN_HI = {high:e}"));
        }
        if low > 0.0 {
            sections.push_str(&format!(" MIN_LO = {low:e}"));
        }
        sections.push('\n');
    }
    if sections.is_empty() {
        return Ok(false);
    }
    let names: Vec<String> = element
        .nodes
        .iter()
        .map(|node| node.to_ascii_uppercase())
        .collect();
    let evaluate = |text: &str| {
        parse_spice_value_complete(text).map_err(|_| format!("reads '{text}' as no time"))
    };
    let resolve = |[minimum, typical, maximum]: [Option<Value>; 3]| {
        [minimum, typical, maximum].map(|value| value.unwrap_or(0.0))
    };
    let generated = pspice_hdl::generate(
        pspice_hdl::Pins::Constraint { inputs: &names },
        &sections,
        &evaluate,
        &resolve,
    )
    .map_err(|message| ParseError::Syntax {
        line,
        message: format!("PSpice RAM U-device '{ram}''s write checks {message}"),
    })?;
    device.module = generated.module.clone();
    device.source = generated.source.into();
    device.ports = generated.directions;
    element.kind = ElementKind::Subcircuit {
        subckt_name: generated.module,
        params: Vec::new(),
    };
    element.nodes = generated.ports;
    Ok(true)
}

fn normalize_pspice_u_timing_aliases_with_abort(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let source_models = state.models.clone();
    let mut existing_names: HashSet<String> = state
        .models
        .iter()
        .map(|model| model.name.to_ascii_uppercase())
        .collect();
    let mut generated_models = Vec::new();
    let circuit = state.options.digital_delay_select;
    let start = pspice_u_storage_start(state);
    write_pspice_u_storage_start(&mut state.elements, &source_models, start);
    for subcircuit in &mut state.subcircuits {
        write_pspice_u_storage_start_in_subcircuit(subcircuit, &source_models, start);
    }

    normalize_pspice_u_timing_in_elements_with_abort(
        &mut state.elements,
        "TOP",
        &source_models,
        &mut existing_names,
        &mut generated_models,
        circuit,
        abort,
    )?;
    for (index, subckt) in state.subcircuits.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        normalize_pspice_u_timing_in_subckt_with_abort(
            subckt,
            &source_models,
            &mut existing_names,
            &mut generated_models,
            circuit,
            abort,
        )?;
    }

    state.models.extend(generated_models);
    ensure_parse_not_aborted(abort)
}

/// The `ic` a PSpice flip-flop or latch starts from: 0 or 1 as
/// `.OPTIONS DIGINITSTATE` says, and 2, the X state, by default. ngspice
/// leaves its code models' own start, 0 (frontend/udevices.c names no `ic`).
fn pspice_u_storage_start(state: &ParseState) -> Option<Value> {
    match state.options.digital_start {
        Some(set) => Some(f64::from(u8::from(set))),
        None if state.spice_dialect == crate::config::SpiceDialect::Ngspice => None,
        None => Some(2.0),
    }
}

/// Start every PSpice flip-flop and latch in `elements` as `start` says. A
/// device timed by a Xyce `DIG` card is Xyce's, and starts by its rules.
fn write_pspice_u_storage_start(
    elements: &mut [Element],
    models: &[ModelDef],
    start: Option<Value>,
) {
    let Some(start) = start else { return };
    for element in elements {
        let ElementKind::Xspice {
            model,
            params,
            pspice_u_timing: Some(timing),
            ..
        } = &mut element.kind
        else {
            continue;
        };
        let stores = pspice_u_edge_ff_model_accepts_ueff_timing(model)
            || pspice_u_latch_model_accepts_ugff_timing(model);
        let xyce = timing.timing_model.as_deref().is_some_and(|name| {
            models.iter().any(|card| {
                card.name.eq_ignore_ascii_case(name) && card.model_type.eq_ignore_ascii_case("DIG")
            })
        });
        if stores && !xyce {
            params.push(("ic".to_owned(), start));
        }
    }
}

fn write_pspice_u_storage_start_in_subcircuit(
    subcircuit: &mut SubcircuitDef,
    models: &[ModelDef],
    start: Option<Value>,
) {
    for cards in subcircuit.body.cards_mut() {
        write_pspice_u_storage_start(&mut cards.elements, models, start);
    }
    for nested in &mut subcircuit.nested_subcircuits {
        write_pspice_u_storage_start_in_subcircuit(nested, models, start);
    }
}

fn normalize_pspice_u_timing_in_subckt_with_abort(
    subckt: &mut SubcircuitDef,
    source_models: &[ModelDef],
    existing_names: &mut HashSet<String>,
    generated_models: &mut Vec<ModelDef>,
    circuit: Option<PspiceDelaySelect>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for cards in subckt.body.cards_mut() {
        normalize_pspice_u_timing_in_elements_with_abort(
            &mut cards.elements,
            &subckt.name,
            source_models,
            existing_names,
            generated_models,
            circuit,
            abort,
        )?;
    }
    for (index, nested) in subckt.nested_subcircuits.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        normalize_pspice_u_timing_in_subckt_with_abort(
            nested,
            source_models,
            existing_names,
            generated_models,
            circuit,
            abort,
        )?;
    }
    Ok(())
}

fn normalize_pspice_u_timing_in_elements_with_abort(
    elements: &mut [Element],
    scope: &str,
    source_models: &[ModelDef],
    existing_names: &mut HashSet<String>,
    generated_models: &mut Vec<ModelDef>,
    circuit: Option<PspiceDelaySelect>,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, element) in elements.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        let ElementKind::Xspice {
            model,
            pspice_u_timing,
            ..
        } = &mut element.kind
        else {
            continue;
        };

        let Some(timing_name) = pspice_u_timing
            .as_ref()
            .and_then(|timing| timing.timing_model.as_deref())
        else {
            continue;
        };
        let Some(timing_model) = source_models
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(timing_name))
        else {
            if let Some(params) = pspice_u_builtin_timing_params(timing_name, model) {
                let alias_name =
                    unique_pspice_u_timing_model_name(scope, &element.name, existing_names);
                generated_models.push(ModelDef {
                    name: alias_name.clone(),
                    model_type: model.clone(),
                    params,
                    expr_params: Vec::new(),
                    string_params: Vec::new(),
                    string_vector_params: Vec::new(),
                    real_vector_params: Vec::new(),
                    real_vector_expr_params: Vec::new(),
                    integer_vector_params: Vec::new(),
                    tolerances: Vec::new(),
                });
                *model = alias_name;
            }
            continue;
        };
        if !pspice_u_timing_model_supported(model, timing_model) {
            continue;
        }
        // The record stays: its timing is applied here, and its power pins are
        // the supply the device's analog boundaries convert at.
        let timing = pspice_u_timing
            .as_ref()
            .expect("PSpice U timing metadata should still be present");
        let alias_name = unique_pspice_u_timing_model_name(scope, &element.name, existing_names);
        let alias = pspice_u_timing_alias_model(
            &alias_name,
            model,
            timing_model,
            timing.delay_select.mode(circuit),
        )
        .expect("supported PSpice U timing model should create an alias");

        *model = alias_name;
        generated_models.push(alias);
    }
    Ok(())
}

/// The timing models ngspice-46 supplies for a U device that names one the
/// deck does not define (frontend/udevices.c:1029): D0_GATE, D0_GFF, D0_EFF
/// and D0_TGATE switch in 1 ps, the gate and the tristate inertially.
fn pspice_u_builtin_timing_params(
    timing_model: &str,
    code_model: &str,
) -> Option<Vec<(String, Value)>> {
    let (inertial, names): (bool, &[&str]) = match timing_model.to_ascii_lowercase().as_str() {
        "d0_gate" if pspice_u_gate_model_accepts_ugate_timing(code_model) => {
            (true, &["rise_delay", "fall_delay"])
        }
        "d0_tgate" if pspice_u_tristate_model_accepts_utgate_timing(code_model) => {
            (true, &["delay"])
        }
        "d0_eff" if pspice_u_edge_ff_model_accepts_ueff_timing(code_model) => (
            false,
            &[
                "clk_delay",
                "set_delay",
                "reset_delay",
                "rise_delay",
                "fall_delay",
            ],
        ),
        "d0_gff" if pspice_u_latch_model_accepts_ugff_timing(code_model) => (
            false,
            if code_model.eq_ignore_ascii_case("d_srlatch") {
                &[
                    "sr_delay",
                    "enable_delay",
                    "set_delay",
                    "reset_delay",
                    "rise_delay",
                    "fall_delay",
                ]
            } else {
                &[
                    "data_delay",
                    "enable_delay",
                    "set_delay",
                    "reset_delay",
                    "rise_delay",
                    "fall_delay",
                ]
            },
        ),
        _ => return None,
    };
    let inertial = inertial.then(|| ("inertial_delay".to_string(), 1.0));
    Some(
        inertial
            .into_iter()
            .chain(names.iter().map(|name| (name.to_string(), 1.0e-12)))
            .collect(),
    )
}

fn pspice_u_timing_model_supported(code_model: &str, timing_model: &ModelDef) -> bool {
    (timing_model.model_type.eq_ignore_ascii_case("UGATE")
        && pspice_u_gate_model_accepts_ugate_timing(code_model))
        || (timing_model.model_type.eq_ignore_ascii_case("UEFF")
            && pspice_u_edge_ff_model_accepts_ueff_timing(code_model))
        || (timing_model.model_type.eq_ignore_ascii_case("UTGATE")
            && pspice_u_tristate_model_accepts_utgate_timing(code_model))
        || (timing_model.model_type.eq_ignore_ascii_case("UGFF")
            && pspice_u_latch_model_accepts_ugff_timing(code_model))
        || (timing_model.model_type.eq_ignore_ascii_case("UDLY")
            && pspice_u_delay_line_model_accepts_udly_timing(code_model))
        || (timing_model.model_type.eq_ignore_ascii_case("UADC") && code_model == "adc")
        || (timing_model.model_type.eq_ignore_ascii_case("UDAC") && code_model == "dac")
        || (pspice_memory_timing_model(timing_model) && code_model == "d_ram")
}

/// A PSpice `UROM` or `URAM` timing card, which times a ROM or RAM U-device
/// lowered to `d_ram`.
fn pspice_memory_timing_model(timing_model: &ModelDef) -> bool {
    ["UROM", "URAM"]
        .iter()
        .any(|kind| timing_model.model_type.eq_ignore_ascii_case(kind))
}

fn pspice_u_timing_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> Option<ModelDef> {
    if timing_model.model_type.eq_ignore_ascii_case("UGATE")
        && pspice_u_gate_model_accepts_ugate_timing(code_model)
    {
        return Some(pspice_ugate_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if timing_model.model_type.eq_ignore_ascii_case("UEFF")
        && pspice_u_edge_ff_model_accepts_ueff_timing(code_model)
    {
        return Some(pspice_ueff_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if timing_model.model_type.eq_ignore_ascii_case("UTGATE")
        && pspice_u_tristate_model_accepts_utgate_timing(code_model)
    {
        return Some(pspice_utgate_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if timing_model.model_type.eq_ignore_ascii_case("UGFF")
        && pspice_u_latch_model_accepts_ugff_timing(code_model)
    {
        return Some(pspice_ugff_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if timing_model.model_type.eq_ignore_ascii_case("UDLY")
        && pspice_u_delay_line_model_accepts_udly_timing(code_model)
    {
        return Some(pspice_udly_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if timing_model.model_type.eq_ignore_ascii_case("UADC") && code_model == "adc"
        || timing_model.model_type.eq_ignore_ascii_case("UDAC") && code_model == "dac"
    {
        return Some(pspice_converter_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    if pspice_memory_timing_model(timing_model) && code_model == "d_ram" {
        return Some(pspice_memory_alias_model(
            alias_name,
            code_model,
            timing_model,
            delay_mode,
        ));
    }

    None
}

/// The `d_ram` card of a PSpice `UROM` or `URAM` timing card, for d_ram's
/// PSpice mode: address to data rising and falling (TPADH, TPADL), enable
/// to data out of Z (a ROM's TPEDH and TPEDL, a RAM's TPERDH and TPERDL)
/// and into Z (TPEDHZ and TPEDLZ, or TPERDHZ and TPERDLZ). An unset delay
/// is PSpice's 0. A RAM card's setup, hold and width checks are not read.
fn pspice_memory_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let enable = if timing_model.model_type.eq_ignore_ascii_case("UROM") {
        "TPED"
    } else {
        "TPERD"
    };
    let mut params = Vec::new();
    let mut expr_params = Vec::new();
    for (stem, target) in [
        ("TPADH".to_string(), "address_rise_delay"),
        ("TPADL".to_string(), "address_fall_delay"),
        (format!("{enable}H"), "enable_rise_delay"),
        (format!("{enable}L"), "enable_fall_delay"),
        (format!("{enable}HZ"), "release_high_delay"),
        (format!("{enable}LZ"), "release_low_delay"),
    ] {
        let [typical, minimum, maximum] = ["TY", "MN", "MX"].map(|mode| format!("{stem}{mode}"));
        push_pspice_timing_delay_param(
            timing_model,
            &[&typical, &minimum, &maximum],
            target,
            0.0,
            delay_mode,
            &mut params,
            &mut expr_params,
        );
    }

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

/// The `adc` or `dac` card of a PSpice `UADC` or `UDAC` timing card
/// (PSpice Reference Guide, "Multi-bit A/D converter timing model" and the
/// `UDAC` table). The word follows the convert edge by TPCS + TPSD and
/// status falls TPDS later, so `delay` is their sum and `rdy_delay` is TPDS;
/// a DAC settles in TSW. Unset delays take PSpice's defaults, 0 and 10 ns.
fn pspice_converter_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let delay = |stem: &str, default: Value| {
        let [typical, minimum, maximum] = ["TY", "MN", "MX"].map(|mode| format!("{stem}{mode}"));
        pspice_timing_delay_estimate(timing_model, &[&typical, &minimum, &maximum], delay_mode)
            .unwrap_or(PspiceTimingDelay::Numeric(default))
    };
    let mut params = Vec::new();
    let mut expr_params = Vec::new();
    if code_model == "adc" {
        let text = |delay: PspiceTimingDelay| match delay {
            PspiceTimingDelay::Numeric(value) => format!("{value:e}"),
            PspiceTimingDelay::Expr(expr) => expr,
        };
        let sample = match (delay("TPCS", 0.0), delay("TPSD", 0.0)) {
            (PspiceTimingDelay::Numeric(convert), PspiceTimingDelay::Numeric(data)) => {
                PspiceTimingDelay::Numeric(convert + data)
            }
            (convert, data) => {
                PspiceTimingDelay::Expr(format!("({})+({})", text(convert), text(data)))
            }
        };
        push_pspice_timing_delay("delay", sample, &mut params, &mut expr_params);
        push_pspice_timing_delay(
            "rdy_delay",
            delay("TPDS", 0.0),
            &mut params,
            &mut expr_params,
        );
    } else {
        push_pspice_timing_delay(
            "settle",
            delay("TSW", 10.0e-9),
            &mut params,
            &mut expr_params,
        );
    }

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn pspice_u_gate_model_accepts_ugate_timing(model: &str) -> bool {
    matches!(
        model.to_ascii_lowercase().as_str(),
        "d_and" | "d_buffer" | "d_inverter" | "d_nand" | "d_nor" | "d_or" | "d_xnor" | "d_xor"
    )
}

fn pspice_u_edge_ff_model_accepts_ueff_timing(model: &str) -> bool {
    matches!(
        model.to_ascii_lowercase().as_str(),
        "d_dff" | "d_jkff" | "d_tff"
    )
}

fn pspice_u_tristate_model_accepts_utgate_timing(model: &str) -> bool {
    model.eq_ignore_ascii_case("d_tristate")
}

fn pspice_u_latch_model_accepts_ugff_timing(model: &str) -> bool {
    matches!(
        model.to_ascii_lowercase().as_str(),
        "d_dlatch" | "d_srlatch"
    )
}

fn pspice_u_delay_line_model_accepts_udly_timing(model: &str) -> bool {
    model.eq_ignore_ascii_case("d_buffer")
}

fn pspice_ugate_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    const PSPICE_U_DEFAULT_DELAY: Value = 1.0e-12;

    let mut params = vec![("inertial_delay".to_string(), 1.0)];
    let mut expr_params = Vec::new();
    push_pspice_timing_delay_param(
        timing_model,
        &["TPLHTY", "TPLHMN", "TPLHMX"],
        "rise_delay",
        PSPICE_U_DEFAULT_DELAY,
        delay_mode,
        &mut params,
        &mut expr_params,
    );
    push_pspice_timing_delay_param(
        timing_model,
        &["TPHLTY", "TPHLMN", "TPHLMX"],
        "fall_delay",
        PSPICE_U_DEFAULT_DELAY,
        delay_mode,
        &mut params,
        &mut expr_params,
    );

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn pspice_udly_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let mut params = vec![("inertial_delay".to_string(), 0.0)];
    let mut expr_params = Vec::new();
    let delay =
        pspice_timing_delay_estimate(timing_model, &["DLYTY", "DLYMN", "DLYMX"], delay_mode)
            .unwrap_or(PspiceTimingDelay::Numeric(1.0e-12));

    push_pspice_timing_delay("rise_delay", delay.clone(), &mut params, &mut expr_params);
    push_pspice_timing_delay("fall_delay", delay, &mut params, &mut expr_params);

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn pspice_utgate_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let mut params = vec![("inertial_delay".to_string(), 1.0)];
    let mut expr_params = Vec::new();

    let rising =
        pspice_timing_delay_estimate(timing_model, &["TPLHTY", "TPLHMN", "TPLHMX"], delay_mode);
    let falling =
        pspice_timing_delay_estimate(timing_model, &["TPHLTY", "TPHLMN", "TPHLMX"], delay_mode);
    let delay = pspice_select_shorter_delay(rising, falling)
        .or_else(|| pspice_utgate_enable_delay(timing_model, delay_mode))
        .unwrap_or(PspiceTimingDelay::Numeric(1.0e-12));
    push_pspice_timing_delay("delay", delay, &mut params, &mut expr_params);

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

/// A UTGATE without TPLH or TPHL delays: the shorter of its TPLZ and TPHZ
/// delays against the shorter of its TPZL and TPZH, as ngspice-46 gives
/// d_tristate by its default ps_tpz_delays of 1 (frontend/udevices.c:952,
/// get_delays_utgate :3153).
fn pspice_utgate_enable_delay(
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> Option<PspiceTimingDelay> {
    let estimate = |names: &[&str]| pspice_timing_delay_estimate(timing_model, names, delay_mode);
    let release = pspice_select_shorter_delay(
        estimate(&["TPLZTY", "TPLZMN", "TPLZMX"]),
        estimate(&["TPHZTY", "TPHZMN", "TPHZMX"]),
    );
    let drive = pspice_select_shorter_delay(
        estimate(&["TPZLTY", "TPZLMN", "TPZLMX"]),
        estimate(&["TPZHTY", "TPZHMN", "TPZHMX"]),
    );
    pspice_select_shorter_delay(release, drive)
}

fn pspice_ugff_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let mut params = vec![
        ("rise_delay".to_string(), 1.0e-9),
        ("fall_delay".to_string(), 1.0e-9),
    ];
    let mut expr_params = Vec::new();

    let data_rise = pspice_timing_delay_estimate(
        timing_model,
        &["TPDQLHTY", "TPDQLHMN", "TPDQLHMX"],
        delay_mode,
    );
    let data_fall = pspice_timing_delay_estimate(
        timing_model,
        &["TPDQHLTY", "TPDQHLMN", "TPDQHLMX"],
        delay_mode,
    );
    if let Some(delay) = pspice_select_shorter_delay(data_rise, data_fall) {
        let target = if code_model.eq_ignore_ascii_case("d_srlatch") {
            "sr_delay"
        } else {
            "data_delay"
        };
        push_pspice_timing_delay(target, delay, &mut params, &mut expr_params);
    }

    let gate_rise = pspice_timing_delay_estimate(
        timing_model,
        &["TPGQLHTY", "TPGQLHMN", "TPGQLHMX"],
        delay_mode,
    );
    let gate_fall = pspice_timing_delay_estimate(
        timing_model,
        &["TPGQHLTY", "TPGQHLMN", "TPGQHLMX"],
        delay_mode,
    );
    if let Some(delay) = pspice_select_shorter_delay(gate_rise, gate_fall) {
        push_pspice_timing_delay("enable_delay", delay, &mut params, &mut expr_params);
    }

    push_pspice_pcq_set_reset_delays(timing_model, delay_mode, &mut params, &mut expr_params);

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn pspice_ueff_alias_model(
    alias_name: &str,
    code_model: &str,
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
) -> ModelDef {
    let mut params = vec![
        ("rise_delay".to_string(), 1.0e-9),
        ("fall_delay".to_string(), 1.0e-9),
    ];
    let mut expr_params = Vec::new();

    let clk_rise = pspice_timing_delay_estimate(
        timing_model,
        &["TPCLKQLHTY", "TPCLKQLHMN", "TPCLKQLHMX"],
        delay_mode,
    );
    let clk_fall = pspice_timing_delay_estimate(
        timing_model,
        &["TPCLKQHLTY", "TPCLKQHLMN", "TPCLKQHLMX"],
        delay_mode,
    );
    if let Some(delay) = pspice_select_shorter_delay(clk_rise, clk_fall) {
        push_pspice_timing_delay("clk_delay", delay, &mut params, &mut expr_params);
    }

    push_pspice_pcq_set_reset_delays(timing_model, delay_mode, &mut params, &mut expr_params);

    ModelDef {
        name: alias_name.to_string(),
        model_type: code_model.to_string(),
        params,
        expr_params,
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn push_pspice_pcq_set_reset_delays(
    timing_model: &ModelDef,
    delay_mode: PspiceUTimingMode,
    params: &mut Vec<(String, Value)>,
    expr_params: &mut Vec<(String, String)>,
) {
    let set_delay = pspice_timing_delay_estimate(
        timing_model,
        &["TPPCQLHTY", "TPPCQLHMN", "TPPCQLHMX"],
        delay_mode,
    );
    let reset_delay = pspice_timing_delay_estimate(
        timing_model,
        &["TPPCQHLTY", "TPPCQHLMN", "TPPCQHLMX"],
        delay_mode,
    );
    match (set_delay, reset_delay) {
        (Some(set), Some(reset)) => {
            push_pspice_timing_delay("set_delay", set, params, expr_params);
            push_pspice_timing_delay("reset_delay", reset, params, expr_params);
        }
        (Some(delay), None) | (None, Some(delay)) => {
            push_pspice_timing_delay("set_delay", delay.clone(), params, expr_params);
            push_pspice_timing_delay("reset_delay", delay, params, expr_params);
        }
        (None, None) => {}
    }
}

fn push_pspice_timing_delay_param(
    timing_model: &ModelDef,
    source_names: &[&str],
    target_name: &str,
    default_value: Value,
    delay_mode: PspiceUTimingMode,
    params: &mut Vec<(String, Value)>,
    expr_params: &mut Vec<(String, String)>,
) {
    if let Some(delay) = pspice_timing_delay_estimate(timing_model, source_names, delay_mode) {
        push_pspice_timing_delay(target_name, delay, params, expr_params);
    } else {
        params.push((target_name.to_string(), default_value));
    }
}

#[derive(Clone)]
enum PspiceTimingDelay {
    Numeric(Value),
    Expr(String),
}

/// Which of a delay's typical, minimum and maximum values `delay_mode`
/// takes, as ngspice-46 estimates it (frontend/udevices.c:2972
/// estimate_delay): MNTYMXDLY 1 takes the minimum and 3 the maximum when
/// given; otherwise, and for 2, the typical value, else the mean of the
/// minimum and the maximum, which `mean` makes, else the maximum, else the
/// minimum (:2911 estimate_typ).
pub(super) fn pspice_delay_choice<T>(
    typical: Option<T>,
    minimum: Option<T>,
    maximum: Option<T>,
    delay_mode: PspiceUTimingMode,
    mean: impl FnOnce(T, T) -> T,
) -> Option<T> {
    match delay_mode {
        PspiceUTimingMode::Min if minimum.is_some() => return minimum,
        PspiceUTimingMode::Max if maximum.is_some() => return maximum,
        _ => {}
    }
    if typical.is_some() {
        return typical;
    }
    match (minimum, maximum) {
        (Some(low), Some(high)) => Some(mean(low, high)),
        (minimum, maximum) => maximum.or(minimum),
    }
}

/// The delay a timing model gives by its typical, minimum and maximum
/// parameters (`source_names`, in that order), as [`pspice_delay_choice`]
/// picks it. A value written with a leading `-` counts as not given.
fn pspice_timing_delay_estimate(
    timing_model: &ModelDef,
    source_names: &[&str],
    delay_mode: PspiceUTimingMode,
) -> Option<PspiceTimingDelay> {
    let given = |index: usize| {
        let source_name = source_names.get(index)?;
        if let Some((_, value)) = timing_model
            .params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(source_name))
        {
            return (!value.is_sign_negative()).then_some(PspiceTimingDelay::Numeric(*value));
        }
        timing_model
            .expr_params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(source_name))
            .filter(|(_, expr)| !expr.trim_start().starts_with('-'))
            .map(|(_, expr)| PspiceTimingDelay::Expr(expr.clone()))
    };
    let text = |delay: PspiceTimingDelay| match delay {
        PspiceTimingDelay::Numeric(value) => format!("{value:e}"),
        PspiceTimingDelay::Expr(expr) => expr,
    };
    pspice_delay_choice(
        given(0),
        given(1),
        given(2),
        delay_mode,
        |low, high| match (low, high) {
            (PspiceTimingDelay::Numeric(low), PspiceTimingDelay::Numeric(high)) => {
                PspiceTimingDelay::Numeric((low + high) / 2.0)
            }
            (low, high) => PspiceTimingDelay::Expr(format!("(({})+({}))/2", text(low), text(high))),
        },
    )
}

/// The one delay a code model takes for a rising and a falling one: the
/// shorter, as ngspice-46 picks by default (frontend/udevices.c:3019
/// select_delay under ps_use_mntymx 4, "typ + shorter delays", :955).
fn pspice_select_shorter_delay(
    first: Option<PspiceTimingDelay>,
    second: Option<PspiceTimingDelay>,
) -> Option<PspiceTimingDelay> {
    match (first, second) {
        (Some(PspiceTimingDelay::Numeric(lhs)), Some(PspiceTimingDelay::Numeric(rhs))) => {
            Some(PspiceTimingDelay::Numeric(lhs.min(rhs)))
        }
        (Some(delay), None) | (None, Some(delay)) => Some(delay),
        (Some(delay), Some(_)) => Some(delay),
        (None, None) => None,
    }
}

fn push_pspice_timing_delay(
    target_name: &str,
    delay: PspiceTimingDelay,
    params: &mut Vec<(String, Value)>,
    expr_params: &mut Vec<(String, String)>,
) {
    match delay {
        PspiceTimingDelay::Numeric(value) => params.push((target_name.to_string(), value)),
        PspiceTimingDelay::Expr(expr) => expr_params.push((target_name.to_string(), expr)),
    }
}

fn unique_pspice_u_timing_model_name(
    scope: &str,
    element_name: &str,
    existing_names: &mut HashSet<String>,
) -> String {
    let base = sanitize_pspice_u_generated_model_name(&format!(
        "__RSPICE_PSPICE_U_{scope}_{element_name}"
    ));
    if existing_names.insert(base.to_ascii_uppercase()) {
        return base;
    }

    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if existing_names.insert(candidate.to_ascii_uppercase()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn sanitize_pspice_u_generated_model_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    out
}

/// Fold model parameter expressions that the finished deck can already
/// evaluate back into numeric parameters.
///
/// A `.model` card is parsed in one forward pass, so a parameter citing a
/// `.param` defined later in the expansion cannot be evaluated where it is
/// read and is deferred as an expression. Foundry corner libraries do this
/// routinely — GF180MCU's `.LIB typical` includes its MOS model cards before
/// the `.LIB noise_corner` section that defines the flicker-noise parameters
/// those cards cite — so without this pass a released PDK reaches the builder
/// carrying deferred parameters.
///
/// That matters because the native compact models refuse them: BSIM4, BSIMSOI
/// and their neighbours require finite numeric literals, since a model
/// parameter that changes under the solver is not something their
/// initialisation can honour. The refusal is right; what was missing was
/// resolving the references first.
///
/// Only expressions that evaluate against the *static* parameter context are
/// folded. Anything referencing `TEMP`, `TNOM`, or another simulation-time
/// scalar deliberately fails here and stays deferred, so the builder's
/// temperature-aware resolution keeps its job and this pass cannot freeze a
/// temperature sweep at its nominal value.
fn resolve_static_model_expression_params_with_abort(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;

    let mut context = state.params.clone();
    let definitions = context.random_value_statement_begin();
    crate::netlist::expr::materialize_available_parameter_expressions_with_abort(
        &mut context,
        abort,
    )
    .map_err(|error| match error {
        crate::netlist::expr::ParameterResolutionError::Aborted => ParseWithAbortError::Aborted,
        error => ParseError::InvalidValue(error.to_string()).into(),
    })?;
    if let Some(definitions) = definitions {
        definitions.end_apart();
    }

    for (index, model) in state.models.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        if !model.name.contains("::") {
            resolve_tolerance_values(&mut model.tolerances, &context)?;
        }
        if model.expr_params.is_empty() {
            continue;
        }

        // Subcircuit-local models are off limits. Their parameters are
        // resolved per instance at flatten time against the caller's scope —
        // `.model DM D (IS={is0})` inside a subckt means a different IS for
        // every instantiation — so folding them here against the top-level
        // context would freeze every instance at the enclosing deck's value
        // and silently collapse the scoping. `qualify_local_model_name`
        // marks them with `::`, which is the only signal available at this
        // point.
        if model.name.contains("::") {
            continue;
        }

        // A model's resolved fields belong only to that model. Reusing this
        // context across cards would overwrite deck parameters and make later
        // models depend on the order in which unrelated models were declared.
        let mut context = context.clone();
        let card = context.random_value_statement_begin();

        // Model parameters may cite each other, so keep folding until a pass
        // resolves nothing new. Bounded by the number of deferred parameters:
        // each round either resolves at least one or stops.
        let mut deferred = std::mem::take(&mut model.expr_params);
        let owner = statistical_draws::is_recording()
            .then(|| statistical_draws::DrawOwner::Model(model.name.clone()));
        loop {
            let mut unresolved = Vec::with_capacity(deferred.len());
            let mut progressed = false;

            for (parameter_index, (name, expression)) in deferred.into_iter().enumerate() {
                poll_parse_abort(abort, parameter_index)?;
                // Analysis/runtime quantities (TEMP, TIME, VT, GMIN, and
                // circuit probes) must remain deferred.  Evaluating them
                // against the parser's nominal context would silently freeze
                // a model parameter before the active operating point exists.
                let temperature_dependent = context
                    .model_expression_references_temperature_with_abort(&expression, abort)
                    .map_err(|error| match error {
                        super::expr::BehavioralPreparationError::Aborted => {
                            ParseWithAbortError::Aborted
                        }
                        super::expr::BehavioralPreparationError::Semantic(error) => {
                            ParseError::InvalidValue(error).into()
                        }
                    })?;
                let label = owner.as_ref().and_then(|owner| {
                    statistical_draws::label(
                        owner.clone(),
                        &name,
                        statistical_draws::DrawKind::Process,
                    )
                });
                let reads_statistics = state
                    .spectre_statistics
                    .references_parameter(&expression, &context);
                if crate::netlist::expr::behavioral_expression_references_runtime_quantity(
                    &expression,
                ) || temperature_dependent
                    || reads_statistics
                {
                    // The value waits, but what it draws is drawn once. The
                    // build draws a value that follows the statistics block.
                    let drawn = if temperature_dependent && !reads_statistics {
                        super::expr::draw_waiting_model_expression(&expression, &context, abort)
                            .map_err(|error| match error {
                                super::expr::BehavioralPreparationError::Aborted => {
                                    ParseWithAbortError::Aborted
                                }
                                super::expr::BehavioralPreparationError::Semantic(error) => {
                                    ParseError::InvalidValue(format!(
                                        "Model '{}' parameter '{name}': {error}",
                                        model.name
                                    ))
                                    .into()
                                }
                            })?
                    } else {
                        None
                    };
                    if let (Some(_), Some(label)) = (&drawn, label) {
                        label.commit();
                    }
                    unresolved.push((name, drawn.unwrap_or(expression)));
                    continue;
                }
                match crate::netlist::expr::eval_expression_complex_with_probe_and_abort(
                    &expression,
                    &context,
                    abort,
                ) {
                    Ok(value) if value.re.is_finite() => {
                        let value = crate::netlist::expr::require_real(value).map_err(|error| {
                            ParseError::InvalidValue(format!(
                                "Model '{}' parameter '{}': {error}",
                                model.name, name
                            ))
                        })?;
                        // Keep the enclosing parameter namespace authoritative,
                        // just as when this expression resolves on its card.
                        if !context.has_any_parameter_binding(&name) {
                            context.set(&name, value);
                        }
                        model.params.push((name, value));
                        progressed = true;
                        if let Some(label) = label {
                            label.commit();
                        }
                    }
                    Err(super::expr::ExpressionEvaluationError::Aborted) => {
                        return Err(ParseWithAbortError::Aborted);
                    }
                    _ => unresolved.push((name, expression)),
                }
            }

            deferred = unresolved;
            if !progressed || deferred.is_empty() {
                break;
            }
        }

        model.expr_params = deferred;
        if let Some(read) = card.and_then(|card| card.end_apart()) {
            read.record(crate::netlist::expr::ParameterReachSite::Model {
                name: model.name.clone(),
                names: read.names.clone(),
            });
        }
    }

    // A bare identifier nothing defines is a typo, not a forward reference:
    // the deck has been read, so nothing later can supply it. Failing here
    // keeps the guarantee the parser used to give directly, that
    // `.model dmod D(IS=missing)` is rejected rather than silently letting
    // the model fall back to its default IS.
    //
    // Only the identifiers the parser recorded are checked. A braced
    // `{missing}` is an explicit expression whose resolution belongs to
    // whoever consumes it — the XSPICE resolver rejects its own with a better
    // message — and inferring the difference from expression text after the
    // fact would catch those too.
    if let Some(pending) = state.model_bare_ident_deferrals.iter().find(|pending| {
        context.get(&pending.reference).is_none()
            && !state.models.get(pending.model_index).is_some_and(|model| {
                !model
                    .expr_params
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(&pending.parameter))
                    && model
                        .params
                        .iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case(&pending.parameter))
            })
    }) {
        return Err(ParseError::Syntax {
            line: pending.line,
            message: format!(
                "Expected value for model parameter '{}', found {}",
                pending.parameter, pending.reference
            ),
        }
        .into());
    }

    ensure_parse_not_aborted(abort)
}

/// Whether the deck declares the model a card names, in every subcircuit's
/// scope; one that an `.if` branch declares is there for the instances that
/// take the branch.
fn declares_model(state: &ParseState) -> impl Fn(&str) -> bool + '_ {
    let models = state
        .models
        .iter()
        .map(|model| model.name.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    let names = PossibleNames::of(&state.subcircuits);
    move |name| {
        names
            .meanings(LocalReference::Model(None), name)
            .into_iter()
            .any(|meaning| models.contains(&meaning.to_ascii_uppercase()))
    }
}

fn validate_resistor_model_references_with_abort(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    check_elements(
        state,
        validate_resistor_model_references_in_elements_with_abort,
        abort,
    )
}

/// A check of elements against the models the deck declares.
type ElementCheck =
    fn(&[Element], &dyn Fn(&str) -> bool, &dyn AbortSignal) -> Result<(), ParseWithAbortError>;

/// Run `check` on every element of the deck. What it refuses in an `.if`
/// branch that each instance decides is left to the instances.
fn check_elements(
    state: &mut ParseState,
    check: ElementCheck,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let refusals = refused_elements(state, check, abort)?;
    leave_late_refusals(&mut state.subcircuits, refusals)?;
    ensure_parse_not_aborted(abort)
}

/// What `check` refuses in the deck's subcircuits.
fn refused_elements(
    state: &ParseState,
    check: ElementCheck,
    abort: &dyn AbortSignal,
) -> Result<Vec<LateRefusal>, ParseWithAbortError> {
    let models = declares_model(state);
    check(&state.elements, &models, abort)?;
    let mut refusals = Vec::new();
    for (index, definition) in state.subcircuits.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        for (scope, element) in definition
            .scoped_cards()
            .into_iter()
            .flat_map(|(scope, cards)| cards.elements.iter().map(move |element| (scope, element)))
        {
            match check(std::slice::from_ref(element), &models, abort) {
                Err(ParseWithAbortError::Parse(error)) => refusals.push(LateRefusal::of_element(
                    error,
                    scope,
                    element,
                    &state.element_origins,
                )),
                checked => checked?,
            }
        }
    }
    Ok(refusals)
}

fn validate_resistor_model_references_in_elements_with_abort(
    elements: &[Element],
    models: &dyn Fn(&str) -> bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, element) in elements.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        let ElementKind::Resistor {
            model: Some(model),
            instance_params,
            ..
        } = &element.kind
        else {
            continue;
        };
        if instance_params.iter().any(|(param, _)| {
            param.eq_ignore_ascii_case(crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER)
        }) {
            continue;
        }
        if !models(model) {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!(
                    "Resistor '{}' references unknown model '{}'",
                    element.name,
                    name_without_branches(model)
                ),
            }
            .into());
        }
    }
    Ok(())
}

/// Validate optional nonlinear-core model names on K cards after every model
/// definition has been collected.  Xyce parses a trailing identifier as a
/// model only when it resolves to a declared model; otherwise the token is an
/// unconsumed tail and the mutual-inductor card is malformed.  Delaying this
/// check until the complete deck is available preserves legal forward model
/// references while still rejecting ordinary trailing identifiers.
fn validate_coupling_model_references_with_abort(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    check_elements(
        state,
        validate_coupling_model_references_in_elements_with_abort,
        abort,
    )
}

fn validate_coupling_model_references_in_elements_with_abort(
    elements: &[Element],
    models: &dyn Fn(&str) -> bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    for (index, element) in elements.iter().enumerate() {
        poll_parse_abort(abort, index)?;
        let ElementKind::Coupling {
            model: Some(model), ..
        } = &element.kind
        else {
            continue;
        };
        if models(model) {
            continue;
        }
        return Err(ParseError::Syntax {
            line: 0,
            message: format!(
                "Coupling '{}' references unknown model '{}'",
                element.name,
                name_without_branches(model)
            ),
        }
        .into());
    }
    Ok(())
}

fn is_options_head(head: &str) -> bool {
    head.eq_ignore_ascii_case(".options")
        || head.eq_ignore_ascii_case(".option")
        || head.eq_ignore_ascii_case(".opt")
        || head.eq_ignore_ascii_case(".opts")
}

fn is_dot_command_head(head: &str) -> bool {
    head.strip_prefix('.')
        .and_then(|rest| rest.chars().next())
        .is_some_and(|ch| ch.is_ascii_alphabetic())
}

/// Seed and temperature discovery consume the same complete logical cards as
/// each other, including values split over continuation lines. `is_card`
/// selects the cards by their first word.
fn for_each_card_line_with_abort(
    lines: &[&str],
    body_start: usize,
    allow_non_semicolon_comments: bool,
    xyce_syntax: bool,
    is_card: impl Fn(&str) -> bool,
    abort: &dyn AbortSignal,
    mut inspect: impl FnMut(&str, usize) -> Result<(), ParseError>,
) -> Result<(), ParseWithAbortError> {
    let mut continuation = String::new();
    let mut continuation_line = None;
    let mut in_card = false;
    for (index, line) in lines.iter().enumerate().skip(body_start) {
        poll_parse_abort(abort, index)?;
        poll_parse_text(abort, line)?;
        let line_num = index + 1;
        if xyce_syntax && xyce_physical_line_is_comment(line) {
            continue;
        }
        let stripped = strip_inline_semicolon_comment_with_non_semicolon_comments(
            line,
            allow_non_semicolon_comments,
        );
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix('+') {
            if in_card {
                continuation.push(' ');
                continuation.push_str(rest.trim());
            }
            continue;
        }

        if !continuation.is_empty() {
            let logical_line = continuation_line
                .take()
                .expect("non-empty .OPTIONS statement records its physical origin");
            inspect(&continuation, logical_line).map_err(ParseWithAbortError::from)?;
            continuation.clear();
        }

        let head = trimmed.split_whitespace().next().unwrap_or("");
        in_card = is_card(head);
        if in_card {
            continuation.push_str(trimmed);
            continuation_line = Some(line_num);
        }
    }

    if !continuation.is_empty() {
        let logical_line = continuation_line
            .take()
            .expect("non-empty .OPTIONS statement records its physical origin");
        inspect(&continuation, logical_line).map_err(ParseWithAbortError::from)?;
    }

    ensure_parse_not_aborted(abort)
}

/// Dispatch one logical line through the conditional gate: conditional
/// directives update the block stack, lines inside false branches are
/// skipped, and everything else flows to `process_line`.
///
/// The build draws after what a line outside a subcircuit drew, so no element
/// repeats a number a parameter or a model has. What a subcircuit's own lines
/// draw here is kept by nobody: each instance draws them again.
fn process_line_gated(
    line: &str,
    line_num: usize,
    origin: &NetlistSourceLocation,
    state: &mut ParseState,
    source_is_included: bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let outside = state.subckt_stack.is_empty();
    let drawn = state.params.statistical_draw_count();
    let processed = process_followed_line(line, line_num, origin, state, source_is_included, abort);
    if outside && state.subckt_stack.is_empty() && state.params.statistical_draw_count() != drawn {
        state.params.mark_parse_statistical_draws();
    }
    processed
}

fn process_followed_line(
    line: &str,
    line_num: usize,
    origin: &NetlistSourceLocation,
    state: &mut ParseState,
    source_is_included: bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let Some(statement) = state.params.reach_statement_begin() else {
        return process_card(line, line_num, origin, state, source_is_included, abort);
    };
    let in_subcircuit = !state.subckt_stack.is_empty();
    let first_element = state.elements.len();
    let first_model = state.models.len();
    let processed = process_card(line, line_num, origin, state, source_is_included, abort);
    if let Some(read) = statement.end() {
        if state.params.follows_random_values() {
            for model in state.models.get(first_model..).unwrap_or_default() {
                read.record(crate::netlist::expr::ParameterReachSite::Model {
                    name: model.name.clone(),
                    names: read.names.clone(),
                });
            }
        }
        let sources = read
            .sources
            .iter()
            .map(|(element, text)| crate::netlist::expr::ReachedSourceSpec {
                element: element.clone(),
                text: text.clone(),
                scope: state.params.without_parameter_reach(),
            })
            .collect();
        let site = crate::netlist::expr::ParameterReachSite::Card {
            line: line_num,
            head: line
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase(),
            in_subcircuit,
            elements: state
                .elements
                .get(first_element..)
                .unwrap_or_default()
                .iter()
                .map(|element| element.name.clone())
                .collect(),
            names: read.names.clone(),
            sources,
        };
        read.record(site);
    }
    processed
}

/// One logical card through the conditional gate.
fn process_card(
    line: &str,
    line_num: usize,
    origin: &NetlistSourceLocation,
    state: &mut ParseState,
    source_is_included: bool,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let map_current_error = |error| -> ParseWithAbortError {
        source_map_logical_line_error(error, line_num, origin, source_is_included).into()
    };
    if let Some(directive) = parse_conditional_directive(line) {
        if let Some(capture) = &mut state.parameter_direction {
            capture.has_uncaptured_dependencies = true;
        }
        return state
            .apply_conditional_directive(directive, line_num, origin, source_is_included, abort)
            .map_err(|error| match error {
                ParseWithAbortError::Aborted => ParseWithAbortError::Aborted,
                ParseWithAbortError::Parse(error) => map_current_error(error),
            });
    }
    if state.conditionals_suppress() {
        return Ok(());
    }
    if state
        .unreferenced_models
        .as_ref()
        .is_some_and(|models| models.skips(line))
    {
        state.skipped_model_cards += 1;
        return Ok(());
    }
    let head = line.split_whitespace().next().unwrap_or_default();
    if let Some(refusal) = state.whole_deck_card_refusal(head, line_num) {
        return state
            .leave_to_instances(refusal, line_num, origin, source_is_included)
            .map_err(map_current_error);
    }
    if forward_params::postpone_forward_reference(state, line, line_num, origin, source_is_included)
    {
        return Ok(());
    }
    if line
        .split_whitespace()
        .next()
        .is_some_and(|head| head.eq_ignore_ascii_case(".ends"))
        && !state.subckt_stack.is_empty()
        && let Err(error) = state.temperature_options.resolve_scope(
            &mut state.scopes,
            &mut state.params,
            &mut state.subckt_stack,
            &mut state.options,
            abort,
        )
    {
        state.temperature_options.retain_scope_error(error)?;
    }
    let earlier_warnings = state.diagnostics.len();
    let read = process_line_with_abort(line, line_num, origin, state, abort);
    if let Some(definition) = state.subckt_stack.first_mut() {
        definition.text.read(line);
    }
    state.keep_warnings_with_branch(earlier_warnings);
    let error = match read {
        Err(ParseWithAbortError::Parse(error)) => error,
        read => return read,
    };
    // An `.ends` that closes nothing in a branch leaves the blocks and
    // subcircuits around it unbalanced for every instance, unless its
    // `.subckt` is what could not be read.
    let closes = line
        .split_whitespace()
        .next()
        .is_some_and(|head| head.eq_ignore_ascii_case(".ends"));
    if closes && !state.branch_is_unreadable() {
        return Err(map_current_error(error));
    }
    state
        .leave_to_instances(error, line_num, origin, source_is_included)
        .map_err(map_current_error)
}

/// One logical `.OPTIONS` or `.TEMP` card, with its first physical line.
#[derive(Debug)]
struct ScannedCard {
    text: String,
    line: usize,
}

impl ScannedCard {
    /// The card's text and physical line.
    fn parts(&self) -> (&str, usize) {
        (&self.text, self.line)
    }

    /// The card's first word.
    fn head(&self) -> &str {
        self.text.split_whitespace().next().unwrap_or("")
    }
}

/// The deck's `.OPTIONS` and `.TEMP` cards, gathered in one pass for the
/// prescans that read them: the random seed, the dialect, the temperature.
fn scan_option_and_temperature_cards(
    lines: &[&str],
    body_start: usize,
    allow_non_semicolon_comments: bool,
    xyce_syntax: bool,
    abort: &dyn AbortSignal,
) -> Result<Vec<ScannedCard>, ParseWithAbortError> {
    let mut cards = Vec::new();
    for_each_card_line_with_abort(
        lines,
        body_start,
        allow_non_semicolon_comments,
        xyce_syntax,
        |head| is_options_head(head) || is_temp_head(head),
        abort,
        |card, line| {
            cards.push(ScannedCard {
                text: card.to_owned(),
                line,
            });
            Ok(())
        },
    )?;
    Ok(cards)
}

/// Pre-scan for `.options seed=<n>` (alias `rndseed=<n>`) so the statistical
/// expression functions can be seeded before any parameter evaluation,
/// regardless of where the option appears in the deck.
///
/// Scans `.options` logical lines (including `+` continuations); the last
/// occurrence wins, matching SPICE option-override behavior. `seed=random`
/// is ignored here — `parse_options_command` emits the warning for it.
fn prescan_random_seed(cards: &[ScannedCard]) -> Result<Option<u64>, ParseError> {
    let mut seed = None;
    for card in cards.iter().filter(|card| is_options_head(card.head())) {
        let (text, line) = card.parts();
        scan_options_tokens_for_seed(text, line, &mut seed)?;
    }
    Ok(seed)
}

fn statistical_mode_named(name: &str) -> Option<StatisticalParamMode> {
    match name.to_ascii_uppercase().as_str() {
        "SAMPLE" => Some(StatisticalParamMode::Sample),
        "NOMINAL" => Some(StatisticalParamMode::Nominal),
        _ => None,
    }
}

fn source_simulator_named(name: &str) -> Option<crate::netlist::SourceSimulator> {
    match name.to_ascii_uppercase().as_str() {
        "QSPICE" => Some(crate::netlist::SourceSimulator::Qspice),
        "LTSPICE" => Some(crate::netlist::SourceSimulator::Ltspice),
        _ => None,
    }
}

fn exp_train_dialect_named(name: &str) -> Option<crate::netlist::ExpTrainDialect> {
    match name.to_ascii_uppercase().as_str() {
        "QSPICE" => Some(crate::netlist::ExpTrainDialect::Qspice),
        "LTSPICE" => Some(crate::netlist::ExpTrainDialect::Ltspice),
        _ => None,
    }
}

/// Scan a complete options card using raw lexer spelling. Expressions and
/// quoted strings are single tokens, so their contents cannot invent a seed.
fn scan_options_tokens_for_seed(
    body: &str,
    line_num: usize,
    seed: &mut Option<u64>,
) -> Result<(), ParseError> {
    let tokens = tokenize(body).map_err(|error| lex_to_parse_error(error, line_num))?;
    let mut stream = TokenStream::new(tokens);
    let mut option_package: Option<String> = None;
    let mut follows_equals = false;
    let mut output_positionals = false;
    while !stream.is_eof() {
        if follows_equals {
            stream.advance();
            follows_equals = false;
            continue;
        }
        let TokenKind::Ident(_) = &stream.peek().kind else {
            follows_equals = matches!(stream.advance().kind, TokenKind::Equals);
            continue;
        };
        let (key, key_end) = expect_option_key(&mut stream, line_num)?;
        let key = key.to_ascii_uppercase();
        let has_equals = stream.consume(&TokenKind::Equals);
        if !has_equals && option_package_key_is_known(&key) {
            output_positionals = false;
            option_package = Some(key);
            continue;
        }
        let row = option_name(option_package.as_deref(), &key).map(|row| row.id);
        if matches!(
            row,
            Some(OptionId::OutputInitialInterval | OptionId::OutputTimePoints)
        ) {
            output_positionals = true;
        }
        if row != Some(OptionId::Seed) {
            follows_equals = has_equals;
            continue;
        }
        if let TokenKind::Ident(value) = &stream.peek().kind
            && value.eq_ignore_ascii_case("random")
        {
            stream.advance();
            continue;
        }
        if has_equals || (!output_positionals && stream.peek().span.start > key_end) {
            // Validation belongs to the gated command parser: an invalid
            // value in an inactive branch or after .END is not an option.
            // A bare word may instead be another option's parameter value.
            // Only an actual following integer literal identifies this form.
            // Scoped packages with positional schedules keep their own grammar.
            if let Ok(value) = expect_seed_option(&mut stream, line_num) {
                *seed = Some(value);
            }
        }
    }
    Ok(())
}

//=============================================================================
// Command Parsing
//=============================================================================

//=============================================================================
// Element Parsing
//=============================================================================

//=============================================================================
// Subcircuit Parsing
//=============================================================================

//=============================================================================
// Model Parameter Parsing
//=============================================================================

//=============================================================================
// Helper Functions
//=============================================================================

//=============================================================================
// New Element Type Parsing
//=============================================================================

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod parenthesized_subckt_port_tests {
    use super::*;
    use crate::netlist::flatten_netlist_with_models;

    fn xyce_options() -> NetlistParseOptions {
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..NetlistParseOptions::default()
        }
    }

    fn deck(header: &str) -> String {
        format!("parenthesized subcircuit ports\n{header}\nR1 1 2 10\n.ENDS R\nX1 in 0 R\n.END\n")
    }

    #[test]
    fn balanced_outer_port_parentheses_bind_like_plain_form() {
        let plain = Netlist::parse_with_options(&deck(".SUBCKT R 1 2"), xyce_options())
            .expect("plain formal ports parse");
        for header in [".SUBCKT R (1 2)", ".SUBCKT R ( 1 2 )"] {
            let parenthesized = Netlist::parse_with_options(&deck(header), xyce_options())
                .unwrap_or_else(|error| panic!("{header} should parse: {error}"));
            assert_eq!(parenthesized.subcircuits[0].ports, ["1", "2"]);

            let plain_flat = flatten_netlist_with_models(&plain).expect("plain form flattens");
            let parenthesized_flat =
                flatten_netlist_with_models(&parenthesized).expect("parenthesized form flattens");
            let snapshot = |elements: &[Element]| {
                elements
                    .iter()
                    .map(|element| {
                        (
                            element.name.clone(),
                            element.nodes.clone(),
                            format!("{:?}", element.kind),
                            element.provenance.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                snapshot(&parenthesized_flat.elements),
                snapshot(&plain_flat.elements)
            );
        }
    }

    #[test]
    fn continued_outer_port_parentheses_and_following_parameters_parse() {
        let source = "continued parenthesized ports\n\
                      .SUBCKT R\n\
                      + (\n\
                      + 1 2\n\
                      + )\n\
                      + PARAMS: SCALE=(1+2)*3\n\
                      R1 1 2 {10*SCALE}\n\
                      .ENDS R\n\
                      X1 in 0 R\n\
                      .END\n";
        let parsed = Netlist::parse_with_options(source, xyce_options())
            .expect("continued formal-port wrapper parses as one logical declaration");
        assert_eq!(parsed.subcircuits[0].ports, ["1", "2"]);
        assert!(parsed.subcircuits[0].params.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("SCALE") && value.to_bits() == 9.0f64.to_bits()
        }));
    }

    #[test]
    fn parameter_expression_parentheses_are_not_formal_port_syntax() {
        for header in [
            ".SUBCKT R 1 2 PARAMS: SCALE=(1+2)*3",
            ".SUBCKT R (1 2) PARAMS: SCALE=(1+2)*3",
            ".SUBCKT R (1 2) SCALE=(1+2)*3",
        ] {
            let parsed = Netlist::parse_with_options(&deck(header), xyce_options())
                .unwrap_or_else(|error| panic!("{header} should preserve its expression: {error}"));
            assert!(parsed.subcircuits[0].params.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("SCALE") && value.to_bits() == 9.0f64.to_bits()
            }));
        }
    }

    #[test]
    fn comma_bearing_parameter_functions_remain_one_expression() {
        for header in [
            ".SUBCKT R 1 2 PARAMS: SCALE=pow(2, 3)",
            ".SUBCKT R (1 2) PARAMS: SCALE=pow(2, 3)",
            ".SUBCKT R (1 2) SCALE=pow(2, 3)",
        ] {
            let parsed = Netlist::parse_with_options(&deck(header), xyce_options())
                .unwrap_or_else(|error| panic!("{header} should preserve its expression: {error}"));
            assert!(
                parsed.subcircuits[0]
                    .expr_params
                    .iter()
                    .any(|(name, expression)| {
                        name.eq_ignore_ascii_case("SCALE") && expression == "pow(2, 3)"
                    })
            );
        }
    }

    #[test]
    fn non_xyce_parameter_marker_aliases_remain_supported() {
        for header in [
            ".SUBCKT R (1 2) PARAM: SCALE=(1+2)*3",
            ".SUBCKT R (1 2) PARAMETERS SCALE=(1+2)*3",
            ".SUBCKT R (1 2) OPTIONAL: REF=0 PARAMS: SCALE=(1+2)*3",
        ] {
            let parsed = Netlist::parse(&deck(header))
                .unwrap_or_else(|error| panic!("{header} should parse: {error}"));
            assert_eq!(parsed.subcircuits[0].ports, ["1", "2"]);
            assert!(parsed.subcircuits[0].params.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("SCALE") && value.to_bits() == 9.0f64.to_bits()
            }));
        }
    }

    #[test]
    fn xyce_parenthesized_ports_accept_only_the_canonical_parameter_marker() {
        for header in [
            ".SUBCKT R (1 2) PARAM: SCALE=1",
            ".SUBCKT R (1 2) PARAMETERS: SCALE=1",
            ".SUBCKT R (1 2) OPTIONAL: REF=0 PARAMS: SCALE=1",
        ] {
            let error = Netlist::parse_with_options(&deck(header), xyce_options())
                .expect_err("Xyce recognizes only PARAMS: after a formal-port wrapper");
            assert!(matches!(error, ParseError::Syntax { line: 2, message }
                if message.contains("unexpected token")));
        }
    }

    #[test]
    fn malformed_parenthesized_formal_port_lists_fail_closed() {
        for header in [
            ".SUBCKT R (1 2",
            ".SUBCKT R 1 2)",
            ".SUBCKT R ((1 2))",
            ".SUBCKT (R) 1 2",
            ".SUBCKT R (1 2 PARAMS: P=1)",
            ".SUBCKT R (1 2) 3",
            ".SUBCKT R (1, 2)",
            ".SUBCKT R(1 2)",
            ".SUBCKT R,(1 2)",
            ".SUBCKT R , (1 2)",
            ".SUBCKT , R (1 2)",
            ".SUBCKT R (1 2)PARAMS: P=1",
            ".SUBCKT R (1 2),PARAMS: P=1",
            ".SUBCKT R ()",
            ".SUBCKT R () PARAMS: P=1",
        ] {
            let error = Netlist::parse_with_options(&deck(header), xyce_options())
                .expect_err("malformed parenthesized formal ports must be rejected");
            assert!(
                matches!(error, ParseError::Syntax { .. }),
                "{header} returned {error:?}"
            );
        }
    }

    #[test]
    fn parentheses_inside_a_non_xyce_subcircuit_name_remain_name_characters() {
        let source = "parentheses in a library subcircuit name\n\
                      .SUBCKT S861(C1)_5000/SIE 1 2\n\
                      R1 1 2 10\n\
                      .ENDS S861(C1)_5000/SIE\n\
                      .END\n";
        let parsed = Netlist::parse(source).expect("non-Xyce parenthesized name parses unchanged");
        assert_eq!(parsed.subcircuits[0].name, "S861(C1)_5000/SIE");
        assert_eq!(parsed.subcircuits[0].ports, ["1", "2"]);

        let error = Netlist::parse_with_options(source, xyce_options())
            .expect_err("Xyce tokenization does not preserve parentheses inside names");
        assert!(matches!(error, ParseError::Syntax { line: 2, message }
            if message.contains("name cannot contain parentheses")));
    }

    #[test]
    fn xyce_subcircuit_instance_accepts_one_parenthesized_actual_node_list() {
        let source = "instance parentheses are structural actual nodes\n\
                      .SUBCKT R 1 2\n\
                      R1 1 2 10\n\
                      .ENDS R\n\
                      X1 (in 0) R\n\
                      .END\n";
        let parsed = Netlist::parse_with_options(source, xyce_options())
            .expect("balanced X-instance actual-node wrapper parses");
        assert_eq!(parsed.elements[0].nodes, ["IN", "0"]);

        let flattened = flatten_netlist_with_models(&parsed)
            .expect("parenthesized X-instance actual nodes retain strict flattening semantics");
        assert_eq!(flattened.elements[0].nodes, ["IN", "0"]);
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn seed_reconciliation_replay_remains_cancellable() {
        let source =
            "seed replay\n.if 0\n.options seed=37\n.endif\n.param sample={aunif(0,1)}\n.end\n";
        let counter = crate::abort_signal::CountingAbort::new(usize::MAX);
        let speculative = parse_netlist_impl(
            source,
            NetlistParseOptions::default(),
            None,
            None,
            ParserReplay::default(),
            &[],
            &counter,
        )
        .unwrap();
        assert_ne!(
            speculative.0.params.random().seed(),
            super::super::expr::DEFAULT_RANDOM_SEED
        );
        assert_eq!(speculative.0.options.seed, None);
        // Let the full initial pass finish, then abort as replay starts.
        let abort = crate::abort_signal::CountingAbort::new(counter.count());
        let result =
            parse_netlist_with_options_and_abort(source, NetlistParseOptions::default(), &abort);
        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert_eq!(abort.polls_after_abort(), 0);
    }

    #[test]
    fn parser_aborts_after_multiple_internal_deck_polls() {
        let mut source = String::from("parser cancellation fixture\n");
        for index in 0..4_096 {
            source.push_str(&format!("R{index} n{index} 0 1k\n"));
        }
        source.push_str(".end\n");
        let abort = crate::abort_signal::CountingAbort::new(100);

        let result =
            parse_netlist_with_options_and_abort(&source, NetlistParseOptions::default(), &abort);

        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert!(abort.count() > 100, "parser must poll during deck work");
    }

    #[test]
    fn data_row_tokenization_aborts_inside_one_large_logical_line() {
        let mut builder = DataTableBuilder::new(
            2,
            ".data sweep value",
            crate::resource::ResourceLimits::default(),
            &crate::abort_signal::NoAbort,
        )
        .expect("fixture .DATA header is valid");
        let row = std::iter::repeat_n("1", 8_192)
            .collect::<Vec<_>>()
            .join(" ");
        let abort = crate::abort_signal::CountingAbort::new(7);

        let result = builder.push_line(3, &row, &ParamContext::new(), &abort);

        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert!(
            abort.count() > 7,
            "one large .DATA row must poll beyond its outer line boundary"
        );
    }

    #[test]
    fn only_xyce_ignores_an_enddata_no_data_opened() {
        // Xyce 7.10 runs this deck; ngspice-46 refuses `.enddata` as an
        // unimplemented dot command.
        let source = "stray enddata\nV1 1 0 1\nR1 1 0 1k\n.enddata\n.op\n.end\n";
        let netlist = parse_netlist_with_options(
            source,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..NetlistParseOptions::default()
            },
        )
        .expect("Xyce ignores a stray .ENDDATA");
        assert_eq!(netlist.elements.len(), 2);
        let error = parse_netlist_with_options(source, NetlistParseOptions::default())
            .expect_err("the other dialects refuse a stray .ENDDATA");
        assert!(
            error
                .to_string()
                .contains(".ENDDATA without matching .DATA"),
            "{error}"
        );
    }

    #[test]
    fn inline_data_tables_obey_point_and_value_limits_while_parsing() {
        let source = "bounded data\n.data sweep a b\n1 2\n3 4\n.enddata\n.op\n.end\n";

        let value_error = parse_netlist_with_options(
            source,
            NetlistParseOptions {
                resource_limits: crate::resource::ResourceLimits::default()
                    .with(|limits| limits.max_result_values = 3),
                ..NetlistParseOptions::default()
            },
        )
        .expect_err("four retained values must exceed a limit of three");
        assert!(matches!(
            value_error,
            ParseError::ResourceLimit(crate::resource::ResourceLimitError {
                resource: crate::resource::ResourceKind::ResultValues,
                requested: 4,
                limit: 3,
            })
        ));
    }
}

#[cfg(test)]
mod logical_line_origin_tests {
    use super::*;

    fn assert_dc_trailing_token_line(source: &str, expected_line: usize) {
        let error = parse_netlist(source).expect_err("excess .DC argument must be rejected");
        match error {
            ParseError::Syntax { line, message } => {
                assert_eq!(line, expected_line);
                assert_eq!(message, ".DC has unexpected trailing token Number(4.0)");
            }
            other => panic!("expected syntax error, got {other:?}"),
        }
    }

    #[test]
    fn logical_statement_error_keeps_origin_across_blank_lines() {
        assert_dc_trailing_token_line("blank-line origin\n.DC V1 -8.0 -4.0 0.0 4.0\n\n.end\n", 2);
    }

    #[test]
    fn logical_statement_error_keeps_origin_across_comment_lines() {
        assert_dc_trailing_token_line(
            "comment-line origin\n.DC V1 -8.0 -4.0 0.0 4.0\n* intervening comment\n.end\n",
            2,
        );
    }

    #[test]
    fn continued_statement_error_reports_base_statement_line() {
        assert_dc_trailing_token_line(
            "continuation origin\n.DC V1 -8.0 -4.0 0.0\n+ 4.0\n\n* comment\n.end\n",
            2,
        );
    }

    #[test]
    fn eof_flush_keeps_origin_across_blank_and_comment_lines() {
        assert_dc_trailing_token_line(
            "EOF origin\n.DC V1 -8.0 -4.0 0.0 4.0\n\n* trailing comment\n",
            2,
        );
    }

    #[test]
    fn multi_continuation_statement_reports_base_statement_line() {
        assert_dc_trailing_token_line(
            "multi-continuation origin\n.DC V1 -8.0\n+ -4.0\n+ 0.0 4.0\n\n.end\n",
            2,
        );
    }

    #[test]
    fn temperature_option_error_reports_options_base_line() {
        let source =
            "temperature origin\n.options noop=1\n+ temp=-274\n\n* intervening comment\n.end\n";
        let error = parse_netlist(source).expect_err("invalid active TEMP must be rejected");
        match error {
            ParseError::Syntax { line, message } => {
                assert_eq!(line, 2);
                assert_eq!(
                    message,
                    "TEMP must be finite and above absolute zero, found -274 C"
                );
            }
            other => panic!("expected syntax error, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod runtime_model_expression_tests {
    use super::*;

    #[test]
    fn temperature_dependent_model_parameters_remain_deferred() {
        let source = "dynamic model\n.model copper r (level=2 resistivity={table(temp+273.15, 0, 0.5e-9, 100, 3e-9, 1000, 6.6e-8)} heatcapacity={8.92e3*table(temp+273.15, 0, 1, 1000, 1500)})\n.end\n";
        let netlist = parse_netlist(source).expect("temperature-dependent model parses");
        let model = netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case("copper"))
            .expect("copper model retained");

        assert!(
            !model
                .params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("RESISTIVITY"))
        );
        assert!(
            !model
                .params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("HEATCAPACITY"))
        );
        assert!(
            model
                .expr_params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("RESISTIVITY"))
        );
        assert!(
            model
                .expr_params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("HEATCAPACITY"))
        );
    }
}

#[cfg(test)]
mod model_parameter_identity_tests {
    use super::*;

    fn parse_xyce(source: &str) -> Result<Netlist, ParseError> {
        Netlist::parse_with_options(
            source,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..NetlistParseOptions::default()
            },
        )
    }

    #[test]
    fn duplicate_model_parameters_are_case_insensitive_and_keep_card_origin() {
        let source = "duplicate model parameter\n\
                      .model cd4012_pmos PMOS (LEVEL=3 NFS=5.794e10\n\
                      + nFs=1e10)\n\
                      .end\n";
        let error = parse_xyce(source).expect_err("duplicate NFS must be rejected");
        let ParseError::DuplicateModelParameter(error) = error else {
            panic!("expected typed duplicate-model-parameter error, got {error:?}");
        };
        assert_eq!(error.model_name, "CD4012_PMOS");
        assert_eq!(error.canonical_model_name, "CD4012_PMOS");
        assert_eq!(error.parameter_name, "nFs");
        assert_eq!(error.canonical_parameter_name, "NFS");
        assert_eq!(error.model_origin, NetlistSourceLocation::in_memory(2));
        assert_eq!(
            error.to_string(),
            "line 2: Device model CD4012_PMOS: Duplicate specification of parameter NFS"
        );
    }

    #[test]
    fn duplicate_model_parameter_detection_crosses_value_categories() {
        let source = "cross-category duplicate\n\
                      .model mixed custom (GAIN=1 gain=\"fast\")\n\
                      .end\n";
        let error = parse_xyce(source).expect_err("numeric/string duplicate must be rejected");
        let ParseError::DuplicateModelParameter(error) = error else {
            panic!("expected typed duplicate-model-parameter error, got {error:?}");
        };
        assert_eq!(error.canonical_model_name, "MIXED");
        assert_eq!(error.canonical_parameter_name, "GAIN");
        assert_eq!(error.model_origin, NetlistSourceLocation::in_memory(2));
    }

    #[test]
    fn duplicate_model_parameter_retains_file_backed_card_origin() {
        let source = "file-backed duplicate\n.model local NMOS (NFS=1 NFS=2)\n.end\n";
        let path = std::path::Path::new("models/device.cir");
        let error = Netlist::parse_with_path_and_options(
            source,
            path,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..NetlistParseOptions::default()
            },
        )
        .expect_err("file-backed duplicate must be rejected");
        let ParseError::DuplicateModelParameter(error) = error else {
            panic!("expected typed duplicate-model-parameter error, got {error:?}");
        };

        assert_eq!(error.model_origin, NetlistSourceLocation::in_file(path, 2));
    }

    #[test]
    fn malformed_duplicate_assignment_reports_its_syntax_before_identity() {
        let source = "malformed duplicate\n.model m NMOS (NFS=1 nfs=)\n.end\n";
        let error = parse_xyce(source).expect_err("empty duplicate value must be rejected");

        assert!(matches!(error, ParseError::Syntax { line: 2, message }
            if !message.contains("Duplicate specification")));
    }

    #[test]
    fn repeated_level_selectors_remain_valid_and_source_ordered() {
        let source = "repeated model selector\n\
                      .model model504 NPN (LEVEL=504\n\
                      + level=504.0 BF=100)\n\
                      .end\n";
        let netlist = parse_xyce(source).expect("LEVEL is a repeatable Xyce model selector");
        let model = netlist.models.first().expect("one model");
        let levels = model
            .params
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("LEVEL"))
            .collect::<Vec<_>>();

        assert_eq!(levels.len(), 2);
        assert_eq!(levels[0].0, "LEVEL");
        assert_eq!(levels[1].0, "LEVEL");
        assert_eq!(levels[0].1.to_bits(), 504.0f64.to_bits());
        assert_eq!(levels[1].1.to_bits(), 504.0f64.to_bits());
    }

    #[test]
    fn ako_overrides_and_distinct_parameter_aliases_are_not_duplicates() {
        let source = "distinct model parameter identities\n\
                      .model base NMOS (NFS=1 VTO=0.7)\n\
                      .model derived AKO:base NMOS (NFS=2 VT0=0.8)\n\
                      .end\n";
        let netlist = parse_xyce(source)
            .expect("AKO overrides and differently spelled aliases remain distinct");
        let derived = netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case("derived"))
            .expect("derived model");

        assert_eq!(
            derived
                .params
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("NFS"))
                .count(),
            1
        );
        assert!(
            derived
                .params
                .iter()
                .any(|(name, value)| name == "NFS" && value.to_bits() == 2.0f64.to_bits())
        );
        assert!(derived.params.iter().any(|(name, _)| name == "VTO"));
        assert!(derived.params.iter().any(|(name, _)| name == "VT0"));
    }

    #[test]
    fn subcircuit_local_models_use_the_same_duplicate_policy() {
        let source = "local model duplicate\n\
                      .subckt cell d g s b\n\
                      .model local NMOS (NFS=1 nfs=2)\n\
                      M1 d g s b local\n\
                      .ends cell\n\
                      .end\n";
        let error = parse_xyce(source).expect_err("local duplicate must be rejected");
        let ParseError::DuplicateModelParameter(error) = error else {
            panic!("expected typed duplicate-model-parameter error, got {error:?}");
        };

        assert_eq!(error.canonical_model_name, "LOCAL");
        assert_eq!(error.canonical_parameter_name, "NFS");
        assert_eq!(error.model_origin, NetlistSourceLocation::in_memory(3));
    }

    #[test]
    fn ngspice_dialect_preserves_duplicate_parameter_compatibility() {
        let source = "ngspice duplicate compatibility\n\
                      .model m NMOS (NFS=1 nfs=2)\n\
                      .end\n";

        parse_netlist(source).expect("ngspice permits repeated model parameters");
    }
}

#[cfg(test)]
mod ltspice_source_syntax_tests {
    use super::*;

    fn element<'a>(netlist: &'a Netlist, name: &str) -> &'a Element {
        netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no element {name}"))
    }

    /// LTspice puts `Rser` in series with the source and `Cpar` across its
    /// terminals; LTspice-26 matches this explicit equivalent exactly.
    #[test]
    fn a_voltage_source_rser_and_cpar_become_series_and_parallel_elements() {
        let netlist = Netlist::parse(
            "source parasitics\nV1 a 0 PULSE(0 1 1u 1n 1n 10u 20u) Rser=1k Cpar=1n\nR1 a 0 1k\n\
             .tran 0 10u\n.end\n",
        )
        .expect("Rser and Cpar parse");
        let source = element(&netlist, "V1");
        assert_eq!(source.nodes, ["V1#SER", "0"]);
        assert!(matches!(
            source.kind,
            ElementKind::VoltageSource(SourceSpec::Pulse { .. })
        ));
        let series = element(&netlist, "RV1#SER");
        assert_eq!(series.nodes, ["A", "V1#SER"]);
        assert!(matches!(series.kind, ElementKind::Resistor { value, .. } if value == 1e3));
        let parallel = element(&netlist, "CV1#PAR");
        assert_eq!(parallel.nodes, ["A", "0"]);
        assert!(matches!(parallel.kind, ElementKind::Capacitor { value, .. } if value == 1e-9));
    }

    /// `E n+ n- nc+ nc- Laplace=H(s)` is the PSpice `LAPLACE {V(nc+,nc-)}`
    /// form; LTspice's FFT options do not change the exact realization.
    #[test]
    fn an_ltspice_laplace_source_realizes_the_pspice_transfer() {
        let lowered = |card: &str| {
            let netlist = Netlist::parse(&format!(
                "laplace\nV1 2 0 1\n{card}\nR3 3 0 1k\n.op\n.end\n"
            ))
            .unwrap_or_else(|error| panic!("{card}: {error}"));
            netlist
                .elements
                .iter()
                .map(|element| format!("{} {:?} {:?}", element.name, element.nodes, element.kind))
                .collect::<Vec<_>>()
        };
        let pspice = lowered("E1 3 0 LAPLACE {V(2,0)} = {1/(1+s*1e-3)}");
        assert!(pspice.len() > 3, "{pspice:?}");
        assert_eq!(lowered("E1 3 0 2 0 Laplace=1/(1+s*1e-3)"), pspice);
        assert_eq!(
            lowered("E1 3 0 2 0 Laplace=1/(1+s*1e-3) window=1m nfft=1024"),
            pspice
        );
    }

    /// LTspice steps a parameter no `.param` declares; it reads at its first
    /// stepped value outside the sweep.
    #[test]
    fn a_stepped_undeclared_parameter_starts_at_its_first_value() {
        let deck = "step\nV1 1 0 1\nR2 1 0 {RX}\n.op\n.step param RX list 1k 2k\n.end\n";
        let netlist = Netlist::parse(deck).expect("an undeclared stepped parameter parses");
        assert_eq!(netlist.params.get("RX"), Some(1e3));
        let declared = Netlist::parse(&deck.replace(".op\n", ".op\n.param RX=5k\n"))
            .expect("a declared stepped parameter parses");
        assert_eq!(declared.params.get("RX"), Some(5e3));
    }
}
