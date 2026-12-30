//! Parser state containers and line-command contexts.

use super::*;

/// An element name as the first card that took it spelled it, the same name
/// as any spelling of it in another ASCII case.
#[derive(Debug, Clone)]
struct CaselessName(String);

impl PartialEq for CaselessName {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for CaselessName {}

impl std::hash::Hash for CaselessName {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for byte in self.0.bytes() {
            state.write_u8(byte.to_ascii_uppercase());
        }
        state.write_u8(0xff);
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct ElementNameRegistry {
    /// Fx-hashed: every element of the deck is keyed here once, with the
    /// line of the card that took its name.
    origins: rustc_hash::FxHashMap<CaselessName, usize>,
}

impl ElementNameRegistry {
    pub(super) fn reserve(&mut self, additional: usize) {
        self.origins.reserve(additional);
    }

    pub(super) fn register(
        &mut self,
        elements: &[Element],
        authored_name: Option<&str>,
        scope: &str,
        line: usize,
    ) -> Result<(), ParseError> {
        self.register_inside(&[], elements, authored_name, scope, line)
    }

    /// [`Self::register`], for the cards of an `.if` branch, which cannot
    /// take a name written before it in the bodies `around` it.
    pub(super) fn register_inside(
        &mut self,
        around: &[SubcktFrame],
        elements: &[Element],
        authored_name: Option<&str>,
        scope: &str,
        line: usize,
    ) -> Result<(), ParseError> {
        for (index, element) in elements.iter().enumerate() {
            let spelling = authored_name
                .filter(|name| index == 0 && name.eq_ignore_ascii_case(&element.name))
                .unwrap_or(&element.name);
            let name = CaselessName(spelling.to_owned());
            let duplicate = |first: &CaselessName, first_line: usize| ParseError::DuplicateName {
                canonical_name: first.0.to_ascii_uppercase(),
                first_name: first.0.clone(),
                duplicate_name: spelling.to_string(),
                scope: scope.to_string(),
                first_line,
                duplicate_line: line,
            };
            let around = around.iter().rev();
            if let Some((first, line)) = around
                .filter_map(|frame| frame.element_names.origins.get_key_value(&name))
                .next()
            {
                return Err(duplicate(first, *line));
            }
            match self.origins.entry(name) {
                std::collections::hash_map::Entry::Occupied(first) => {
                    return Err(duplicate(first.key(), *first.get()));
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(line);
                }
            }
        }
        Ok(())
    }

    pub(super) fn register_generated_helpers(
        &mut self,
        owner: &str,
        elements: &[Element],
        scope: &str,
        line: usize,
    ) -> Result<(), ParseError> {
        for element in elements
            .iter()
            .filter(|element| !element.name.eq_ignore_ascii_case(owner))
        {
            self.register(std::slice::from_ref(element), None, scope, line)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn contains_canonical(&self, name: &str) -> bool {
        self.origins.contains_key(&CaselessName(name.to_owned()))
    }
}

/// What the cards of a subcircuit say, as a number that two definitions share
/// when they differ in spacing and letter case alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DefinitionText(u64);

impl Default for DefinitionText {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl DefinitionText {
    /// Take in one more card.
    pub(super) fn read(&mut self, card: &str) {
        let mut take = |byte: u8| self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        for word in card.split_whitespace() {
            word.bytes()
                .for_each(|byte| take(byte.to_ascii_lowercase()));
            take(b' ');
        }
        take(b'\n');
    }
}

/// A subcircuit being read, or a branch of an `.if` in it that each instance
/// decides, whose cards are kept apart.
#[derive(Debug, Clone)]
pub(super) struct SubcktFrame {
    pub(super) role: FrameRole,
    /// What the cards read so far say, where no subcircuit is around it.
    pub(super) text: DefinitionText,
    /// The definition; a branch has the header of the subcircuit it is in.
    pub(super) def: SubcircuitDef,
    /// What the names and elements written here are filed under.
    pub(super) qualified_name: String,
    pub(super) opened_at: NetlistSourceLocation,
    pub(super) local_params: ParamContext,
    /// The names its own cards take.
    pub(super) element_names: ElementNameRegistry,
    /// What the cards read so far define that an instance can change.
    pub(super) varying: instance_choice::VaryingNames,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FrameRole {
    Subcircuit,
    Branch(OpenBranch),
}

impl FrameRole {
    /// Of the frames `around` one of this role, those whose cards an instance
    /// can have beside its own.
    pub(super) fn bodies_around<'a>(&self, around: &'a [SubcktFrame]) -> &'a [SubcktFrame] {
        if *self == Self::Subcircuit {
            return &[];
        }
        let subcircuit = around
            .iter()
            .rposition(|frame| frame.role == Self::Subcircuit);
        &around[subcircuit.unwrap_or_default()..]
    }
}

/// What is known of a branch besides its cards while they are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OpenBranch {
    /// The condition as the deck writes it; `None` for `.else`.
    pub(super) condition: Option<String>,
    /// The first card that could not be read.
    pub(super) unread: Option<UnreadCard>,
    pub(super) warnings: Vec<ParseDiagnostic>,
}

#[derive(Debug)]
pub(super) struct ParseState {
    pub(super) parameter_overrides: Vec<ParameterOverride>,
    pub(super) root_redefinitions: RootRedefinitions,
    pub(super) parameter_direction: Option<Box<ParameterDirectionCapture>>,
    pub(super) elements: Vec<Element>,
    pub(super) element_names: ElementNameRegistry,
    pub(super) analyses: Vec<AnalysisCommand>,
    pub(super) analysis_cards: commands::analysis::AnalysisCardPlan,
    pub(super) startup_cards: startup_cards::StartupCardPlan,
    pub(super) scopes: scopes::LexicalScopes,
    /// Root source specifications that could not bind on their authored card.
    /// The completion pass reports their physical owner, including includes.
    pub(super) deferred_source_origins: HashMap<String, NetlistSourceLocation>,
    pub(super) monte_carlo_source_cards: Vec<monte_carlo_identity::SourceCard>,
    pub(super) lin_analysis: Option<LinAnalysis>,
    pub(super) fft_analyses: Vec<FftAnalysis>,
    pub(super) data_tables: Vec<DataTable>,
    pub(super) models: Vec<ModelDef>,
    /// Unresolved bare model references, retaining their owning model card.
    pub(super) model_bare_ident_deferrals: Vec<PendingModelParameterReference>,
    pub(super) pending_xyce_diode_model_warnings: Vec<PendingXyceDiodeModelWarning>,
    pub(super) pending_ako_models: Vec<PendingAkoModel>,
    pub(super) subcircuits: Vec<SubcircuitDef>,
    /// Where each name in `subcircuits` was first defined outside a
    /// subcircuit, and what that definition says until another one is said to
    /// differ from it, by the name in capitals.
    pub(super) root_definitions: HashMap<String, (NetlistSourceLocation, Option<DefinitionText>)>,
    pub(super) params: ParamContext,
    pub(super) spectre_statistics: SpectreStatisticsPlan,
    pub(super) initial_conditions: Vec<InitialCondition>,
    pub(super) device_initial_conditions: Option<DeviceInitialConditionDirective>,
    pub(super) node_sets: Vec<NodeSet>,
    pub(super) startup_directives: Vec<StartupDirectiveRecord>,
    pub(super) global_nodes: HashSet<String>,
    pub(super) veriloga_includes: Vec<VerilogAInclude>,
    pub(super) connect_rules: Vec<crate::netlist::DeckConnectRules>,
    pub(super) spef_includes: Vec<String>,
    pub(super) measurements: Vec<MeasureStatement>,
    pub(super) assertions: Vec<crate::netlist::AssertStatement>,
    pub(super) vector_files: Vec<crate::netlist::VectorFileReference>,
    pub(super) bias_files: crate::netlist::BiasFileCards,
    pub(super) wave_files: Vec<crate::netlist::WaveFile>,
    pub(super) saves: SaveSet,
    pub(super) output_requests: Vec<OutputRequest>,
    pub(super) options: super::SimulationOptions,
    pub(super) temperature_options: temperature::TemperatureOptionPlan,
    /// Parser resource ceiling for vector-valued analysis schedules.
    pub(super) diagnostics: Vec<ParseDiagnostic>,
    /// Number of successfully parsed, authored PSpice E/G CHEBYSHEV cards.
    ///
    /// This is parser-owned metadata: a single card can lower into multiple
    /// dynamic helper elements, so the synthesized element count cannot
    /// recover the authored-source cardinality.
    pub(super) pspice_chebyshev_source_count: usize,
    /// Xyce warns and ignores an unmatched top-level `.ENDS`; other dialects
    /// retain the strict parser error for this malformed subcircuit card.
    pub(super) allow_unmatched_subckt_ends: bool,
    /// The compatibility dialect this deck is read in: the parse option, else
    /// the deck's own `.options rspice_dialect=`, else best-available.
    pub(super) spice_dialect: crate::config::SpiceDialect,
    pub(super) dialect_defaults: super::dialect::Defaults,
    /// Xyce closes the current subcircuit on `.ENDS` without validating an
    /// optional terminator name; other dialects retain strict name matching.
    pub(super) enforce_subckt_end_names: bool,
    pub(super) subckt_stack: Vec<SubcktFrame>,
    /// Open `.if`/`.elseif`/`.else` blocks, innermost last.
    pub(super) conditional_stack: Vec<ConditionalFrame>,
    /// Source lines skipped so far, and why.
    pub(super) unread_source: Vec<UnreadSourceRegion>,
    /// Where each authored card was read; see `Netlist::element_origins`.
    pub(super) element_origins: crate::netlist::ElementOrigins,
    /// See `Netlist::expression_origins`.
    pub(super) expression_origins: crate::netlist::ExpressionOrigins,
    pub(super) root_reading: crate::netlist::subcircuit_body::ExpressionReading,
    pub(super) deferred_readings: crate::netlist::subcircuit_body::DeferredReadings,
    pub(super) mutual_inductor_records: Vec<MutualInductorSemanticRecord>,
    /// Unknown dot-commands and `.options` keys already warned about, so a
    /// deck repeating one card does not flood the log.
    pub(super) unknown_warned: HashSet<String>,
    /// The `.machine` block being read, if any.
    pub(super) open_machine: Option<super::machine::OpenMachine>,
    /// How many `.machine` blocks have been read, which numbers their names.
    pub(super) machine_count: usize,
    /// Root element cards that name a `.param` declared later in the deck.
    pub(super) forward_parameters: super::forward_params::ForwardParameters,
    /// URC lines held in place until every model card is read.
    pub(super) urc_lines: super::urc::UrcLines,
    /// The `.model` cards nothing names, when the parse skips them.
    pub(super) unreferenced_models:
        Option<std::sync::Arc<super::model_references::UnreferencedModels>>,
    /// How many `.model` cards were skipped.
    pub(super) skipped_model_cards: usize,
    /// The named devices the deck took from the RSpice library.
    pub(super) library_models: Vec<super::LibraryModel>,
    /// What the deck's instances set, when a subcircuit holds an `.if`.
    pub(super) instance_names: Option<std::sync::Arc<super::instance_names::InstanceNames>>,
    /// What the branches its instances decide are filed under, in upper case.
    pub(super) branch_scopes: rustc_hash::FxHashSet<String>,
    /// The cards refused so far, in a parse that reads past them.
    pub(super) refused_cards: Option<super::refused_cards::RefusedCards>,
}

impl ParseState {
    pub(super) fn new() -> Self {
        Self {
            parameter_overrides: Vec::new(),
            root_redefinitions: RootRedefinitions::default(),
            parameter_direction: None,
            elements: Vec::new(),
            element_names: ElementNameRegistry::default(),
            analyses: Vec::new(),
            analysis_cards: commands::analysis::AnalysisCardPlan::default(),
            startup_cards: startup_cards::StartupCardPlan::default(),
            scopes: scopes::LexicalScopes::default(),
            deferred_source_origins: HashMap::new(),
            monte_carlo_source_cards: Vec::new(),
            lin_analysis: None,
            fft_analyses: Vec::new(),
            data_tables: Vec::new(),
            models: Vec::new(),
            model_bare_ident_deferrals: Vec::new(),
            pending_xyce_diode_model_warnings: Vec::new(),
            pending_ako_models: Vec::new(),
            subcircuits: Vec::new(),
            params: ParamContext::new(),
            spectre_statistics: SpectreStatisticsPlan::default(),
            initial_conditions: Vec::new(),
            device_initial_conditions: None,
            node_sets: Vec::new(),
            startup_directives: Vec::new(),
            global_nodes: HashSet::new(),
            veriloga_includes: Vec::new(),
            connect_rules: Vec::new(),
            spef_includes: Vec::new(),
            measurements: Vec::new(),
            assertions: Vec::new(),
            vector_files: Vec::new(),
            bias_files: crate::netlist::BiasFileCards::default(),
            wave_files: Vec::new(),
            saves: SaveSet::default(),
            output_requests: Vec::new(),
            options: super::SimulationOptions::default(),
            temperature_options: temperature::TemperatureOptionPlan::default(),
            diagnostics: Vec::new(),
            pspice_chebyshev_source_count: 0,
            allow_unmatched_subckt_ends: false,
            spice_dialect: crate::config::SpiceDialect::BestAvailable,
            dialect_defaults: Default::default(),
            enforce_subckt_end_names: true,
            root_definitions: HashMap::new(),
            subckt_stack: Vec::new(),
            conditional_stack: Vec::new(),
            unread_source: Vec::new(),
            element_origins: crate::netlist::ElementOrigins::default(),
            expression_origins: crate::netlist::ExpressionOrigins::default(),
            root_reading: Default::default(),
            deferred_readings: Default::default(),
            mutual_inductor_records: Vec::new(),
            unknown_warned: HashSet::new(),
            open_machine: None,
            machine_count: 0,
            forward_parameters: Default::default(),
            urc_lines: Default::default(),
            unreferenced_models: None,
            skipped_model_cards: 0,
            library_models: Vec::new(),
            instance_names: None,
            branch_scopes: Default::default(),
            refused_cards: None,
        }
    }

    pub(super) fn push_veriloga_include(&mut self, include: VerilogAInclude) {
        self.veriloga_includes.push(include);
    }

    pub(super) fn into_netlist(
        mut self,
        title: String,
        input: &str,
        detected_at: NetlistSourceLocation,
        abort: &dyn AbortSignal,
    ) -> Result<Netlist, ParseWithAbortError> {
        if let Some(machine) = &self.open_machine {
            return Err(ParseError::Syntax {
                line: machine.opened_at(),
                message: format!(
                    "the .machine block opened at line {} has no .endmachine",
                    machine.opened_at()
                ),
            }
            .into());
        }
        if let Some(frame) = self.open_subcircuit() {
            return Err(Self::missing_subcircuit_ends_error(
                frame,
                detected_at,
                MissingSubcircuitEndsBoundary::EndOfSource,
            )
            .into());
        }
        instance_choice::check_couplings(&mut self, abort)?;
        let params = self.params;

        let mut analyses = self.analyses;
        resolve_implicit_step_targets(&mut analyses, &params);
        let mut data_tables = self.data_tables;
        data_tables.extend_from_slice(self.analysis_cards.frequency_tables());
        let step_card_lines = self.analysis_cards.step_card_lines().to_vec();
        let small_signal_states = self.analysis_cards.into_small_signal_states(&analyses)?;

        let mut options = self.options;
        if options.replace_ground == Some(false) {
            // FALSE is the semantic default; explicit spelling must not split
            // transient checkpoint identity from an omitted directive.
            options.replace_ground = None;
        }
        let mut elements = self.elements;
        let mut subcircuits = self.subcircuits;
        super::special_function::restore_xspice_readings(
            &mut elements,
            &mut subcircuits,
            &self.models,
        );
        let mut models = self.models;
        let unmatched = self.spectre_statistics.apply_model_variations(&mut models);
        if let Some(missing) = unmatched.first() {
            return Err(ParseError::Syntax {
                line: 0,
                message: format!("{missing} is not a parameter of a model card the deck reads"),
            }
            .into());
        }
        let mut netlist = Netlist {
            title,
            elements,
            analyses,
            lin_analysis: self.lin_analysis,
            fft_analyses: self.fft_analyses,
            small_signal_states,
            data_tables,
            models,
            subcircuits,
            params,
            spectre_statistics: self.spectre_statistics,
            bound_statistics: None,
            spectre_statistical_coordinate: None,
            tolerance_trial: None,
            spectre_mismatch_override: None,
            initial_conditions: self.initial_conditions,
            device_initial_conditions: self.device_initial_conditions,
            node_sets: self.node_sets,
            startup_directives: self.startup_directives,
            global_nodes: self.global_nodes,
            measurements: self.measurements,
            assertions: self.assertions,
            vector_files: self.vector_files,
            bias_files: self.bias_files,
            wave_files: self.wave_files,
            saves: self.saves,
            output_requests: self.output_requests,
            options,
            veriloga_includes: self.veriloga_includes,
            connect_rules: self.connect_rules,
            spef_includes: self.spef_includes,
            diagnostics: self.diagnostics,
            // The control-region walk runs ahead of this builder and attaches
            // its record to the finished netlist; the parser only ever sees
            // the sanitized deck.
            control_dispositions: Vec::new(),
            control_script: None,
            unread_source: self.unread_source,
            element_origins: self.element_origins,
            expression_origins: self.expression_origins,
            deferred_readings: self.deferred_readings,
            pspice_chebyshev_source_count: self.pspice_chebyshev_source_count,
            source_text: Some(input.to_string()),
            monte_carlo_source_cards: self.monte_carlo_source_cards,
            source_path: None,
            included_source_paths: Default::default(),
            resolved_includes: Default::default(),
            replay_context: None,
            ast_overlay: Default::default(),
            parameter_direction: self.parameter_direction,
            parse_dialect: self.spice_dialect,
            skip_unreferenced_models: false,
            refused_cards: Default::default(),
            skipped_model_cards: self.skipped_model_cards,
            library_models: self.library_models,
            replay_source: None,
            ambient: None,
        };
        if self.spice_dialect == crate::config::SpiceDialect::Ngspice {
            dialect_instances::apply_ngspice_instance_readings(&mut netlist);
        }
        apply_temp_directive_to_options(&mut netlist);
        apply_step_data_rule(&mut netlist, &step_card_lines)?;
        if self.spice_dialect == crate::config::SpiceDialect::Xyce {
            super::super::output_wildcards::expand_xyce_device_wildcards_with_abort(
                &mut netlist,
                abort,
            )?;
        }
        let ground_policy = netlist.ground_policy();
        netlist.saves.apply_ground_policy(ground_policy);
        for measurement in &mut netlist.measurements {
            measurement.apply_ground_policy(ground_policy);
        }
        for analysis in &mut netlist.analyses {
            if let AnalysisCommand::Four { outputs, .. } = analysis {
                for output in outputs {
                    *output = super::super::apply_ground_policy_to_probe_references(
                        output,
                        ground_policy,
                    );
                }
            }
        }
        validate_startup_directives_with_abort(&mut netlist, abort)?;
        Ok(netlist)
    }

    /// The subcircuits being read, outermost first.
    pub(super) fn open_subcircuits(&self) -> impl DoubleEndedIterator<Item = &SubcktFrame> {
        self.subckt_stack
            .iter()
            .filter(|frame| frame.role == FrameRole::Subcircuit)
    }

    /// The subcircuit the next card is in.
    pub(super) fn open_subcircuit(&self) -> Option<&SubcktFrame> {
        self.open_subcircuits().next_back()
    }

    pub(super) fn missing_subcircuit_ends(
        &self,
        detected_at: NetlistSourceLocation,
        boundary: MissingSubcircuitEndsBoundary,
    ) -> Option<ParseError> {
        self.open_subcircuit()
            .map(|frame| Self::missing_subcircuit_ends_error(frame, detected_at, boundary))
    }

    fn missing_subcircuit_ends_error(
        frame: &SubcktFrame,
        detected_at: NetlistSourceLocation,
        boundary: MissingSubcircuitEndsBoundary,
    ) -> ParseError {
        ParseError::MissingSubcircuitEnds(Box::new(MissingSubcircuitEndsError {
            authored_name: frame.def.name.clone(),
            canonical_name: frame.def.name.to_ascii_uppercase(),
            qualified_name: frame.qualified_name.to_ascii_uppercase(),
            opened_at: frame.opened_at.clone(),
            detected_at,
            boundary,
        }))
    }
}

/// Resolve an unqualified `.STEP name ...` after the full deck is known.
///
/// Xyce records the authored name and resolves it at execution time. Global
/// parameters precede natural device/model parameters in that lookup. RSpice
/// keeps an explicit target in the AST, so it defers only the ambiguous bare
/// name until all `.PARAM` declarations have been parsed. Explicit `PARAM`,
/// `MODEL`, `TEMP`, and `device:param` spellings are already unambiguous.
fn resolve_implicit_step_targets(analyses: &mut [AnalysisCommand], params: &ParamContext) {
    for analysis in analyses {
        let AnalysisCommand::Step(command) = analysis else {
            continue;
        };
        if command.target != StepTarget::Device || command.param_name.is_some() {
            continue;
        }
        if params.has_any_parameter_binding(&command.name) {
            command.target = StepTarget::Param;
        }
    }
}

/// Step a deck with a `.STEP DATA=` card as Xyce does.
///
/// `.STEP DATA=` is Xyce syntax. Xyce turns each column of a stepped table
/// into a TABLE sweep and, once one is present, clears every other `.STEP`
/// sweep (N_ANP_SweepParam.C:664-667, `convertData`). A TABLE sweep reads
/// `valList[stepNumber]` (N_ANP_SweepParam.C:128-131), so several tables step
/// together, row by row, and Xyce refuses tables whose row counts differ
/// ("For the TABLE all parameters must have matching number of points",
/// N_ANP_SweepParam.C:478-493). RSpice does the same, but warns for each card
/// it drops, and folds several tables into one table stepped at the first
/// `.STEP DATA=` card. A table that does not resolve is left to the run
/// planner, which refuses it.
fn apply_step_data_rule(
    netlist: &mut Netlist,
    step_card_lines: &[(usize, usize)],
) -> Result<(), ParseError> {
    let line_of = |index: usize| {
        step_card_lines
            .iter()
            .find(|(card, _)| *card == index)
            .map_or(0, |(_, line)| *line)
    };
    let data_cards = netlist
        .analyses
        .iter()
        .enumerate()
        .filter_map(|(index, analysis)| match analysis {
            AnalysisCommand::Step(StepCommand {
                sweep: StepSweep::Data { table_name },
                ..
            }) => Some((index, table_name.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    let Some((first_index, first_table)) = data_cards.first().cloned() else {
        return Ok(());
    };
    for (index, analysis) in netlist.analyses.iter().enumerate() {
        let AnalysisCommand::Step(command) = analysis else {
            continue;
        };
        if matches!(command.sweep, StepSweep::Data { .. }) {
            continue;
        }
        netlist.diagnostics.push(ParseDiagnostic::warning(
            line_of(index),
            "xyce-step-data-drops-step",
            format!(
                "{} is ignored: a deck with a .STEP DATA= card steps only its .DATA tables, \
                 as Xyce does",
                step_card_spelling(command)
            ),
        ));
    }

    let mut folded = None;
    if data_cards.len() > 1 {
        let mut tables = Vec::with_capacity(data_cards.len());
        for (_, name) in &data_cards {
            let mut matching = netlist
                .data_tables
                .iter()
                .filter(|table| table.name.eq_ignore_ascii_case(name));
            match (matching.next(), matching.next()) {
                (Some(table), None) => tables.push(table),
                _ => break,
            }
        }
        if tables.len() == data_cards.len() {
            let rows = tables[0].rows.len();
            for ((index, name), table) in data_cards.iter().zip(&tables).skip(1) {
                if table.rows.len() != rows {
                    return Err(ParseError::Syntax {
                        line: line_of(*index),
                        message: format!(
                            ".STEP DATA={name} has {} row(s) and .STEP DATA={first_table} has \
                             {rows}; the tables step together, row by row, so their row \
                             counts must match, as Xyce requires",
                            table.rows.len()
                        ),
                    });
                }
            }
            let name = data_cards
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>()
                .join("+");
            let params = tables
                .iter()
                .flat_map(|table| table.params.iter().cloned())
                .collect();
            let rows = (0..rows)
                .map(|row| {
                    tables
                        .iter()
                        .flat_map(|table| table.rows[row].iter().cloned())
                        .collect()
                })
                .collect();
            folded = Some(DataTable { name, params, rows });
        }
    }

    if let Some(table) = folded {
        if let Some(AnalysisCommand::Step(command)) = netlist.analyses.get_mut(first_index) {
            command.name.clone_from(&table.name);
            command.sweep = StepSweep::Data {
                table_name: table.name.clone(),
            };
        }
        netlist.data_tables.push(table);
        netlist.retain_analyses(|index, analysis| {
            !matches!(analysis, AnalysisCommand::Step(_)) || index == first_index
        });
    } else {
        netlist.retain_analyses(|_, analysis| match analysis {
            AnalysisCommand::Step(command) => matches!(command.sweep, StepSweep::Data { .. }),
            _ => true,
        });
    }
    Ok(())
}

/// A `.STEP` card as a diagnostic names it.
fn step_card_spelling(command: &StepCommand) -> String {
    match (command.target, command.param_name.as_deref()) {
        (StepTarget::Temp, _) => ".STEP TEMP".to_string(),
        (StepTarget::Param, _) => format!(".STEP PARAM {}", command.name),
        (StepTarget::Model, Some(param)) => format!(".STEP MODEL {} {param}", command.name),
        (StepTarget::Model, None) => format!(".STEP MODEL {}", command.name),
        (StepTarget::Device, Some(param)) => format!(".STEP {}:{param}", command.name),
        (StepTarget::Device, None) => format!(".STEP {}", command.name),
    }
}

/// Fold a `.TEMP` card into the run temperature that `.OPTIONS TEMP` names.
///
/// ngspice reads `.temp` out of the whole deck and applies it once the circuit
/// exists (`inp.c`, `inp_spsource`), so the card wins over `.options temp` in
/// either authored order and the last `.temp` is the one that lands. Resolving
/// it here rather than at the callers keeps one source of truth for circuit
/// temperature: `.step temp` and `.dc temp` already drive the same field.
///
/// A multi-valued `.temp` is a temperature sweep, which ngspice does not
/// accept at all and RSpice expands in the runners. Its per-point temperature
/// is theirs to set, so the single-run temperature is left alone here.
fn apply_temp_directive_to_options(netlist: &mut Netlist) {
    if let Some(AnalysisCommand::Temp { temperatures }) = netlist
        .analyses
        .iter()
        .rev()
        .find(|analysis| matches!(analysis, AnalysisCommand::Temp { .. }))
        && let [single] = temperatures.as_slice()
    {
        netlist.options.temp = Some(*single);
    }
}

pub(super) struct ParseLineContext<'a> {
    pub(super) abort: &'a dyn AbortSignal,
    pub(super) analysis_cards: &'a mut commands::analysis::AnalysisCardPlan,
    pub(super) startup_cards: &'a mut startup_cards::StartupCardPlan,
    pub(super) scopes: &'a mut scopes::LexicalScopes,
    pub(super) parameter_direction: Option<&'a mut ParameterDirectionCapture>,
    pub(super) parameter_overrides: &'a [ParameterOverride],
    /// Root-scope redefinition record; `None` inside a subcircuit body.
    pub(super) root_redefinitions: Option<&'a mut RootRedefinitions>,
    pub(super) analyses: &'a mut Vec<AnalysisCommand>,
    pub(super) monte_carlo_source_cards: &'a mut Vec<monte_carlo_identity::SourceCard>,
    pub(super) lin_analysis: &'a mut Option<LinAnalysis>,
    pub(super) fft_analyses: &'a mut Vec<FftAnalysis>,
    pub(super) unknown_warned: &'a mut HashSet<String>,
    pub(super) models: &'a mut Vec<ModelDef>,
    pub(super) initial_conditions: &'a mut Vec<InitialCondition>,
    pub(super) device_initial_conditions: &'a mut Option<DeviceInitialConditionDirective>,
    pub(super) node_sets: &'a mut Vec<NodeSet>,
    pub(super) startup_directives: &'a mut Vec<StartupDirectiveRecord>,
    pub(super) startup_scope: StartupDirectiveScope,
    pub(super) global_nodes: &'a mut HashSet<String>,
    /// The deck's `.ASSERT` cards; `None` inside a subcircuit body, where
    /// the card is refused.
    pub(super) assertions: Option<&'a mut Vec<crate::netlist::AssertStatement>>,
    /// The deck's `.VEC` cards; `None` inside a subcircuit body, where the
    /// card is refused.
    pub(super) vector_files: Option<&'a mut Vec<crate::netlist::VectorFileReference>>,
    /// The deck's `.SAVEBIAS` and `.LOADBIAS` cards; `None` inside a
    /// subcircuit body, where the cards are refused.
    pub(super) bias_files: Option<&'a mut crate::netlist::BiasFileCards>,
    /// The deck's `.WAVE` cards; `None` inside a subcircuit body, where the
    /// card is refused.
    pub(super) wave_files: Option<&'a mut Vec<crate::netlist::WaveFile>>,
    pub(super) saves: &'a mut SaveSet,
    pub(super) output_requests: &'a mut Vec<OutputRequest>,
    pub(super) options: &'a mut super::SimulationOptions,
    pub(super) temperature_options: temperature::TemperatureOptionSink<'a>,
    pub(super) diagnostics: &'a mut Vec<ParseDiagnostic>,
    pub(super) pspice_chebyshev_source_count: &'a mut usize,
    pub(super) spef_includes: &'a mut Vec<String>,
    pub(super) origin: &'a NetlistSourceLocation,
    /// The compatibility dialect the deck is read in.
    pub(super) spice_dialect: crate::config::SpiceDialect,
    /// Options schedule the whole deck, including when read in an include.
    pub(super) root_dialect: crate::config::SpiceDialect,
    pub(super) deferred_body_params: Option<&'a mut Vec<(String, String)>>,
    /// Sink for  parameters written as an unresolvable bare
    /// identifier, carrying the parameter name, the reference, and the line.
    pub(super) model_bare_ident_deferrals: &'a mut Vec<PendingModelParameterReference>,
    pub(super) pending_xyce_diode_model_warnings: &'a mut Vec<PendingXyceDiodeModelWarning>,
    pub(super) pending_ako_models: &'a mut Vec<PendingAkoModel>,
    pub(super) urc_lines: &'a mut super::urc::UrcLines,
}

pub(super) struct ParseCommandContext<'a> {
    pub(super) analysis_cards: &'a mut commands::analysis::AnalysisCardPlan,
    pub(super) startup_cards: &'a mut startup_cards::StartupCardPlan,
    pub(super) scopes: &'a mut scopes::LexicalScopes,
    pub(super) parameter_direction: Option<&'a mut ParameterDirectionCapture>,
    pub(super) parameter_overrides: &'a [ParameterOverride],
    /// Root-scope redefinition record; `None` inside a subcircuit body.
    pub(super) root_redefinitions: Option<&'a mut RootRedefinitions>,
    /// Complete logical card text used for byte-exact output operand slices.
    pub(super) logical_line: &'a str,
    pub(super) analyses: &'a mut Vec<AnalysisCommand>,
    pub(super) monte_carlo_source_cards: &'a mut Vec<monte_carlo_identity::SourceCard>,
    pub(super) lin_analysis: &'a mut Option<LinAnalysis>,
    pub(super) fft_analyses: &'a mut Vec<FftAnalysis>,
    pub(super) unknown_warned: &'a mut HashSet<String>,
    pub(super) models: &'a mut Vec<ModelDef>,
    pub(super) params: &'a mut ParamContext,
    pub(super) initial_conditions: &'a mut Vec<InitialCondition>,
    pub(super) device_initial_conditions: &'a mut Option<DeviceInitialConditionDirective>,
    pub(super) node_sets: &'a mut Vec<NodeSet>,
    pub(super) startup_directives: &'a mut Vec<StartupDirectiveRecord>,
    pub(super) startup_scope: StartupDirectiveScope,
    pub(super) global_nodes: &'a mut HashSet<String>,
    pub(super) measurements: &'a mut Vec<MeasureStatement>,
    pub(super) assertions: Option<&'a mut Vec<crate::netlist::AssertStatement>>,
    pub(super) vector_files: Option<&'a mut Vec<crate::netlist::VectorFileReference>>,
    /// The deck's `.SAVEBIAS` and `.LOADBIAS` cards; `None` inside a
    /// subcircuit body, where the cards are refused.
    pub(super) bias_files: Option<&'a mut crate::netlist::BiasFileCards>,
    /// The deck's `.WAVE` cards; `None` inside a subcircuit body, where the
    /// card is refused.
    pub(super) wave_files: Option<&'a mut Vec<crate::netlist::WaveFile>>,
    pub(super) saves: &'a mut SaveSet,
    pub(super) output_requests: &'a mut Vec<OutputRequest>,
    pub(super) options: &'a mut super::SimulationOptions,
    pub(super) temperature_options: temperature::TemperatureOptionSink<'a>,
    pub(super) diagnostics: &'a mut Vec<ParseDiagnostic>,
    pub(super) spef_includes: &'a mut Vec<String>,
    pub(super) origin: &'a NetlistSourceLocation,
    /// The compatibility dialect the deck is read in.
    pub(super) spice_dialect: crate::config::SpiceDialect,
    pub(super) root_dialect: crate::config::SpiceDialect,
    pub(super) defer_scoped_values: bool,
    pub(super) deferred_body_params: Option<&'a mut Vec<(String, String)>>,
    /// Sink for `.model` parameters written as an unresolvable bare
    /// identifier, carrying the parameter name, the reference, and the line.
    ///
    /// A bare identifier is a forward reference until the deck ends and a
    /// typo afterwards; only end-of-parse validation can tell which, and it
    /// needs the line to report the second case the way the parser used to.
    pub(super) model_bare_ident_deferrals: &'a mut Vec<PendingModelParameterReference>,
    pub(super) pending_xyce_diode_model_warnings: &'a mut Vec<PendingXyceDiodeModelWarning>,
    pub(super) pending_ako_models: &'a mut Vec<PendingAkoModel>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resistor(name: &str) -> Element {
        Element {
            name: name.to_string(),
            kind: ElementKind::Resistor {
                value: 1.0,
                value_expr: None,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            nodes: vec!["1".to_string(), "0".to_string()],
            provenance: crate::netlist::ElementProvenance::Authored,
        }
    }

    #[test]
    fn element_registry_tracks_every_name_from_one_synthesized_append_batch() {
        let mut registry = ElementNameRegistry::default();
        registry
            .register(
                &[resistor("P1"), resistor("__RSPICE_P1_Z0")],
                Some("P1"),
                "TOP_LEVEL",
                2,
            )
            .expect("authored RF port and synthesized termination register together");

        let error = registry
            .register(
                &[resistor("__RSPICE_P1_Z0")],
                Some("__rspice_p1_z0"),
                "TOP_LEVEL",
                3,
            )
            .expect_err("later name must collide with synthesized termination");
        match error {
            ParseError::DuplicateName {
                canonical_name,
                first_name,
                duplicate_name,
                scope,
                first_line,
                duplicate_line,
            } => {
                assert_eq!(canonical_name, "__RSPICE_P1_Z0");
                assert_eq!(first_name, "__RSPICE_P1_Z0");
                assert_eq!(duplicate_name, "__rspice_p1_z0");
                assert_eq!(scope, "TOP_LEVEL");
                assert_eq!(first_line, 2);
                assert_eq!(duplicate_line, 3);
            }
            other => panic!("expected synthesized-name collision, got {other:?}"),
        }
    }

    const STEP_DATA_TABLES: &str = ".data tab\n+ a b\n+ 1 1\n+ 2 2\n+ 3 3\n.enddata\n\
                                    .data tab2\n+ c\n+ 4\n+ 5\n+ 6\n.enddata\n";

    fn step_data_deck(cards: &str) -> String {
        format!(
            "step data\n.param a=1 b=1 c=1\nV1 1 0 {{a+10*b+100*c}}\nR1 1 0 1k\n{cards}\
             {STEP_DATA_TABLES}.tran 0 1u\n.end\n"
        )
    }

    fn step_cards(netlist: &Netlist) -> Vec<&StepCommand> {
        netlist
            .analyses
            .iter()
            .filter_map(|analysis| match analysis {
                AnalysisCommand::Step(command) => Some(command),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_step_data_card_drops_every_other_step_card_and_names_each_one() {
        // Xyce runs this deck as three steps with c=1, whichever card comes
        // first: N_ANP_SweepParam.C convertData clears the other sweeps.
        for (cards, param_line) in [
            (
                ".step c list 1 2\n.step data=tab\n.step temp list 25 26\n",
                5,
            ),
            (
                ".step data=tab\n.step c list 1 2\n.step temp list 25 26\n",
                6,
            ),
        ] {
            let netlist = Netlist::parse(&step_data_deck(cards)).expect("deck parses");
            assert!(
                matches!(
                    step_cards(&netlist).as_slice(),
                    [StepCommand { sweep: StepSweep::Data { table_name }, .. }]
                        if table_name.eq_ignore_ascii_case("tab")
                ),
                "{cards}: {:?}",
                netlist.analyses
            );
            let dropped = netlist
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "xyce-step-data-drops-step")
                .map(|diagnostic| (diagnostic.line, diagnostic.message.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(dropped.len(), 2, "{cards}: {dropped:?}");
            assert_eq!(dropped[0].0, param_line, "{cards}");
            assert!(
                dropped[0].1.starts_with(".STEP PARAM C is ignored"),
                "{dropped:?}"
            );
            assert_eq!(dropped[1].0, 7, "{cards}");
            assert!(
                dropped[1].1.starts_with(".STEP TEMP is ignored"),
                "{dropped:?}"
            );
        }
    }

    #[test]
    fn a_deck_without_a_step_data_card_keeps_its_step_cards() {
        let netlist = Netlist::parse(&step_data_deck(".step c list 1 2\n.step temp list 25 26\n"))
            .expect("deck parses");
        assert_eq!(step_cards(&netlist).len(), 2);
        assert!(
            netlist
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "xyce-step-data-drops-step")
        );
    }

    #[test]
    fn several_step_data_tables_fold_into_one_table_stepped_row_by_row() {
        // Xyce steps the tables together (TABLE takes valList[stepNumber]):
        // its .prn holds three steps, (a, b, c) = (1, 1, 4), (2, 2, 5), (3, 3, 6).
        let netlist = Netlist::parse(&step_data_deck(".step data=tab\n.step data=tab2\n"))
            .expect("deck parses");
        let [
            StepCommand {
                sweep: StepSweep::Data { table_name },
                ..
            },
        ] = step_cards(&netlist).as_slice()
        else {
            panic!(
                "expected one folded .STEP DATA card: {:?}",
                netlist.analyses
            );
        };
        assert!(table_name.eq_ignore_ascii_case("tab+tab2"), "{table_name}");
        let table = netlist
            .data_tables
            .iter()
            .find(|table| table.name == *table_name)
            .expect("folded table");
        assert_eq!(
            table
                .params
                .iter()
                .map(|param| param.to_ascii_lowercase())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(
            table.rows,
            [[1.0, 1.0, 4.0], [2.0, 2.0, 5.0], [3.0, 3.0, 6.0]]
        );
        assert!(
            netlist
                .data_tables
                .iter()
                .any(|table| table.name.eq_ignore_ascii_case("tab"))
        );
    }

    #[test]
    fn step_data_tables_with_different_row_counts_are_refused_as_xyce_refuses_them() {
        let deck = step_data_deck(".step data=tab\n.step data=tab2\n").replace("+ 6\n", "");
        match Netlist::parse(&deck) {
            Err(ParseError::Syntax { line, message }) => {
                assert_eq!(line, 6);
                assert!(message.contains("row counts must match"), "{message}");
            }
            other => panic!("expected the row-count refusal, got {other:?}"),
        }
    }
}
