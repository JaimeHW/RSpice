//! Verilog-A/AMS Abstract Syntax Tree
//!
//! This module defines the complete AST for Verilog-A LRM 2.4 with
//! Verilog-AMS extensions. The AST is designed for:
//!
//! 1. **Completeness** - Represents all language constructs
//! 2. **Fidelity** - Preserves source locations for error reporting
//! 3. **Traversability** - Easy to walk and transform

use crate::four_state::FourStateLiteral;
use crate::source::Span;
use smol_str::SmolStr;

#[path = "ast_walk.rs"]
mod walk;
pub(crate) use walk::{visit_expression, visit_expression_while};

/// A complete Verilog-A source file
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Named arguments are a contiguous suffix. Bind these once, after
    /// imports are known, without growing every expression in the AST.
    pub(crate) named_arguments: NamedArguments,
    /// All items in the file (modules, disciplines, natures)
    pub items: Vec<Item>,
    /// `config` declarations, in source order (IEEE 1364-2005 section 13.3).
    pub configs: Vec<ConfigDecl>,
    pub(crate) binds: Vec<BindDirective>,
    /// The libraries a library map declares, in declaration order, when the
    /// sources were read under one (IEEE 1364-2005 section 13.2).
    pub library_order: Option<Vec<SmolStr>>,
    /// The directives read past without effect (named without their
    /// backtick), each with its span, for the compiler to warn about.
    pub ignored_directives: Vec<(SmolStr, Span)>,
    /// Span of the entire file
    pub span: Span,
}

/// `[library.]cell`, as a `design`, `cell` or `use` clause writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryCell {
    /// `None` when the clause names the cell alone.
    pub library: Option<SmolStr>,
    pub cell: SmolStr,
    pub span: Span,
}

/// Which instances a configuration rule applies to (IEEE 1364-2005 sections
/// 13.3.1.2 to 13.3.1.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSelection {
    /// `default`: every instance no more specific clause selects.
    Default,
    /// `instance top.u1.u2`: one instance, by its hierarchical name from the
    /// design's top cell.
    Instance(Vec<SmolStr>),
    /// `cell [lib.]cell`: every instance of the cell; with a library, only
    /// those that would otherwise bind to that library's cell.
    Cell(LibraryCell),
}

/// What a configuration rule binds its instances with (IEEE 1364-2005
/// sections 13.3.1.5 and 13.3.1.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigExpansion {
    /// `liblist a b`: the libraries searched for the instance's cell, in
    /// order. The instances below inherit it.
    Liblist(Vec<SmolStr>),
    /// `use [lib.]cell[:config]`. `configuration` is the `:config` suffix,
    /// which names a hierarchical configuration.
    Use {
        cell: LibraryCell,
        configuration: bool,
    },
}

/// One rule of a configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRule {
    pub selection: ConfigSelection,
    pub expansion: ConfigExpansion,
    pub span: Span,
}

/// `config name; design ...; rules... endconfig` (IEEE 1364-2005 section
/// 13.3.1). The library binding pass applies it right after parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDecl {
    pub name: SmolStr,
    /// The library the source that declared it was read into, which a
    /// `design` cell written without one is looked up in (section 13.3.1.1).
    pub library: SmolStr,
    pub design: Vec<LibraryCell>,
    pub rules: Vec<ConfigRule>,
    pub span: Span,
}

/// The library binding a module stands for (IEEE 1364-2005 clause 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleBinding {
    /// `library.cell`, which `%l` prints (section 13.6).
    pub display: SmolStr,
    /// The cell, the name the source declared the module by.
    pub cell: SmolStr,
    /// A module a configuration's binding added, rather than one a source
    /// declared under this name.
    pub copy: bool,
}

/// Top-level item in a source file
#[derive(Debug, Clone)]
pub enum Item {
    /// Global Verilog-AMS default-transition compiler directive. The
    /// preprocessor retains it as a typed top-level item so
    /// declaration-order scope is not lost before semantic analysis.
    DefaultTransition(DefaultTransitionDirective),
    /// Global Verilog-AMS default-discipline compiler directive, retained the
    /// same way and for the same reason.
    DefaultDiscipline(DefaultDisciplineDirective),
    /// Module definition
    Module(Module),
    /// Discipline definition
    Discipline(DisciplineDef),
    /// Nature definition
    Nature(NatureDef),
    /// Connectmodule definition (Verilog-AMS)
    ConnectModule(Module),
    /// Connect specification block (Verilog-AMS LRM 2.4 section 7.7).
    ConnectRules(ConnectRulesDecl),
    /// Paramset definition
    ParamSet(ParamSetDef),
    /// A SystemVerilog `package` (IEEE 1800-2017 section 26.2).
    Package(PackageDecl),
    /// A SystemVerilog declaration outside every design element, in the
    /// compilation-unit scope (section 3.12.1).
    UnitItem(UnitItem),
}

/// `package p; ... endpackage` (IEEE 1800-2017 section 26.2): the
/// declarations other scopes import.
#[derive(Debug, Clone)]
pub struct PackageDecl {
    pub name: SmolStr,
    /// The package's own imports, which its declarations read and which a
    /// scope importing the package does not see (section 26.3).
    pub imports: Vec<ImportDecl>,
    pub nettypes: Vec<NettypeDecl>,
    pub typedefs: Vec<SvTypedef>,
    /// Its parameters, every one of them local (section 26.2).
    pub parameters: Vec<ParameterDecl>,
    pub constants: Vec<DigitalVariableDecl>,
    pub variables: Vec<DigitalVariableDecl>,
    pub functions: Vec<DigitalRoutine>,
    pub span: Span,
}

pub(crate) type PackageVariables =
    Option<std::sync::Arc<std::collections::HashMap<SmolStr, SmolStr>>>;

/// One item of an `import` declaration (IEEE 1800-2017 section 26.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    pub package: SmolStr,
    /// The name imported, or `None` for the wildcard `p::*`.
    pub name: Option<SmolStr>,
    pub span: Span,
}

/// A user-defined net type or an alias of one (IEEE
/// 1800-2017 section 6.6.7).
#[derive(Debug, Clone)]
pub struct NettypeDecl {
    pub name: SmolStr,
    pub data: NettypeData,
    /// The `with` clause's resolution function, as written: the function a
    /// net of this nettype calls to combine the values of its drivers.
    /// `None` for a nettype without one, whose nets take a single driver.
    pub resolution: Option<TypeRef>,
    pub span: Span,
}

/// One nettype's resolution function, bound to its declaration (IEEE
/// 1800-2017 section 6.6.7).
///
/// A net of the nettype takes the value this function returns for the
/// values of the net's drivers. The function is pure: section 6.6.7 gives
/// it one input argument and a result and nothing else, so it reads no net
/// and writes nothing, and this compiler refuses a body that tries.
#[derive(Debug, Clone)]
pub struct NettypeResolver {
    /// The function as the `with` clause named it, qualified by the scope
    /// the declaration was found in (`pk::res_sum`): the name a refusal
    /// about it prints.
    pub name: SmolStr,
    /// The declaration itself. Its one argument is the driver array.
    pub function: DigitalRoutine,
    /// Where the `with` clause stands.
    pub span: Span,
}

impl NettypeResolver {
    /// The name of the driver array, the function's one argument.
    pub fn drivers(&self) -> &SmolStr {
        &self.function.arguments[0].name
    }
}

/// What a nettype declaration says its nets carry.
#[derive(Debug, Clone)]
pub enum NettypeData {
    Real,
    /// A packed data type with its as-written bounds.
    Integral(Box<SvPackedType>),
    /// A type name. Binding distinguishes an alias from a typedef naming new data.
    Alias(TypeRef),
}

/// An overridable SystemVerilog type occupies one ordered argument slot,
/// but never becomes a numeric model parameter.
#[derive(Debug, Clone)]
pub(crate) struct SvTypeParameter {
    pub name: SmolStr,
    pub slot: usize,
    pub required: bool,
    pub span: Span,
}

/// A named data type. A typedef creates an alias, independent of whether
/// an object of that type is a net, port or variable (IEEE 1800-2017 6.18).
#[derive(Debug, Clone)]
pub struct SvTypedef {
    /// Post-name dimensions precede any dimensions inherited from an alias.
    pub dimensions: Vec<ArrayDimension>,
    pub name: SmolStr,
    pub data: SvTypeSpec,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum SvTypeSpec {
    Integral(Box<SvPackedType>),
    Alias(TypeRef),
    /// Packed dimensions outside a named element type, in source order.
    PackedAlias(TypeRef, Vec<VectorRange>),
}

#[derive(Debug, Clone)]
pub struct SvPackedType {
    /// Packed selections needed to reach a named signed element.
    pub signed_element: Option<usize>,
    /// Fixed array axes surrounding this element after resolving a typedef.
    pub unpacked: Vec<ArrayDimension>,
    /// Packed axes following the outer range, in declaration order.
    pub inner: Vec<VectorRange>,
    /// An unpacked record uses a single atomic backing word. Its field
    /// layout makes this storage opaque to integral expressions.
    pub record: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    pub aggregate: Option<std::sync::Arc<SvAggregate>>,
    /// The defining enum is nominal. Aliases of it share the same origin.
    pub enumeration: Option<std::sync::Arc<SvEnumeration>>,
    pub integral: SvIntegralType,
    pub signedness: Signedness,
    pub range: Option<VectorRange>,
}

#[derive(Debug, Clone)]
pub struct SvAggregate {
    pub union: bool,
    pub fields: Vec<SvField>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct SvField {
    pub name: SmolStr,
    /// Packed axes written before the member name, outside its named type.
    pub packed: Vec<VectorRange>,
    pub ty: SvTypeSpec,
    pub span: Span,
}

#[derive(Debug)]
pub struct SvEnumeration {
    pub span: Span,
    pub members: Vec<SvEnumMember>,
}

#[derive(Debug)]
pub struct SvEnumMember {
    pub name: SmolStr,
    pub span: Span,
    pub implicit: bool,
}

pub(crate) type SvEnumValues =
    std::collections::HashMap<Span, Vec<rspice_veriloga_runtime::packed_word::PackedLabel>>;

/// A specialized member before enum values have been evaluated.
#[derive(Debug, Clone)]
pub(crate) struct SvWaveField {
    pub key: SmolStr,
    pub parent: Option<u32>,
    pub name: SmolStr,
    pub offset: u32,
    pub range: Option<(i64, i64)>,
}

#[derive(Debug, Clone)]
pub(crate) struct BoundNettype {
    pub(crate) kind: DigitalNetKind,
    pub(crate) packed: Option<Box<SvPackedType>>,
}

/// Whole packed member references and their nominal types, before each
/// reference is rewritten to a slice or a view of a union.
#[derive(Debug, Clone, Default)]
pub(crate) struct EnumFieldSites {
    pub aliases: std::collections::HashMap<SmolStr, (SmolStr, Span)>,
    // Generate iterations share the written span. The storage symbol
    // disambiguates the concrete object chosen in each scope.
    pub references: std::collections::HashMap<(Span, SmolStr), SmolStr>,
}

/// Module enum declarations create a nominal type per occurrence. Package
/// and compilation-unit declarations retain their single shared identity.
/// Frame indices are needed only when comparing imported types within
/// the referring module. They never enter an executable or a cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EnumOrigin {
    pub declaration: Span,
    pub foreign_instance: Option<usize>,
}

impl From<Span> for EnumOrigin {
    fn from(declaration: Span) -> Self {
        Self {
            declaration,
            foreign_instance: None,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct SvTypes {
    pub foreign_enums: std::collections::BTreeMap<SmolStr, (EnumOrigin, SmolStr)>,
    pub enum_fields: Option<std::sync::Arc<EnumFieldSites>>,
    /// Nettype bindings of authored generate items. Every instance and
    /// iteration shares the declaration's original resolver slot.
    pub generated_nettypes: Option<std::sync::Arc<std::collections::HashMap<Span, BoundNettype>>>,
    pub imported_enums: std::sync::Arc<SvEnumValues>,
    pub packed_fields: std::collections::BTreeMap<SmolStr, Vec<SvWaveField>>,
    /// Enumerators actually visible here, including scoped spellings.
    pub enumerators: std::collections::BTreeMap<SmolStr, Span>,
    pub aliases: std::collections::BTreeMap<SmolStr, SvPackedType>,
    /// Built-in nets declared with a named data type, before specialization.
    pub explicit_net_types: Vec<(SmolStr, Span)>,
    pub objects: std::collections::BTreeMap<SmolStr, SmolStr>,
    /// Only unpacked arrays of enum values. A bit of a packed enum no
    /// longer has enum type, whereas a whole memory element does.
    pub enum_ranks: std::collections::BTreeMap<SmolStr, usize>,
}

/// A type named in a declaration, directly or through a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    /// `p` of the scoped name `p::name`, or `$unit`; `None` for a plain name.
    pub package: Option<SmolStr>,
    pub name: SmolStr,
    pub span: Span,
}

impl TypeRef {
    /// The name as written.
    pub fn written(&self) -> String {
        match &self.package {
            Some(package) => format!("{package}::{}", self.name),
            None => self.name.to_string(),
        }
    }
}

/// A declaration in the compilation-unit scope (IEEE 1800-2017 section
/// 3.12.1).
#[derive(Debug, Clone)]
pub enum UnitItem {
    Import(ImportDecl),
    Nettype(NettypeDecl),
    Typedef(SvTypedef),
    /// A parameter there is local, as in a package.
    Parameter(Box<ParameterDecl>),
    Const(Box<DigitalVariableDecl>),
}

/// One `connectrules` … `endconnectrules` block.
///
/// Verilog-AMS LRM 2.4 Syntax 7-5 (`connectrules_declaration`, from A.1.8).
/// The block is a *specification*: it names which of the declared connect
/// modules the elaborator may auto-insert, and how otherwise-compatible
/// disciplines resolve against one another. It declares no behaviour of its
/// own.
#[derive(Debug, Clone)]
pub struct ConnectRulesDecl {
    /// The `connectrules_identifier` the block is named by.
    pub name: SmolStr,
    /// Items in source order, which is the order section 7.7.2.1's
    /// "first match wins" rule reads them in.
    pub items: Vec<ConnectRulesItem>,
    pub span: Span,
}

/// Syntax 7-5's `connectrules_item`.
#[derive(Debug, Clone)]
pub enum ConnectRulesItem {
    /// Syntax 7-6's `connect_insertion`.
    Insertion(ConnectInsertion),
    /// Syntax 7-7's `connect_resolution`.
    Resolution(ConnectResolution),
}

/// `connect <cm> [merged|split] [#(...)] [<port overrides>] ;`
///
/// Verilog-AMS LRM 2.4 Syntax 7-6.
#[derive(Debug, Clone)]
pub struct ConnectInsertion {
    /// The `connectmodule_identifier` this statement designates.
    pub connect_module: SmolStr,
    /// `None` is section 7.8.3's default, which is [`ConnectMode::Merged`].
    /// Retained as written so a reader of the AST can tell a default from a
    /// spelled-out `merged`.
    pub mode: Option<ConnectMode>,
    /// Section 7.7.3's parameter passing attribute.
    pub parameters: Vec<ParameterOverride>,
    /// Section 7.7.1's `connect_port_overrides`, when written.
    pub port_overrides: Option<ConnectPortOverrides>,
    pub span: Span,
}

/// Syntax 7-6's `connect_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectMode {
    /// One connect module for all the ports a rule applies to (section 7.8.3.1).
    Merged,
    /// One connect module per port (section 7.8.3.2).
    Split,
}

/// Syntax 7-6's `connect_port_overrides`.
///
/// The grammar admits the bare `discipline , discipline` form as well as the
/// three directed forms; both are held here, with `direction: None` for the
/// bare form so the connect module's own port directions stand.
#[derive(Debug, Clone)]
pub struct ConnectPortOverrides {
    pub first: ConnectPortOverride,
    pub second: ConnectPortOverride,
}

/// One side of a [`ConnectPortOverrides`].
#[derive(Debug, Clone)]
pub struct ConnectPortOverride {
    /// `None` is the undirected form.
    pub direction: Option<PortDirection>,
    pub discipline: SmolStr,
    pub span: Span,
}

/// `connect <d> {, <d>} resolveto <d>|exclude ;`
///
/// Verilog-AMS LRM 2.4 Syntax 7-7.
#[derive(Debug, Clone)]
pub struct ConnectResolution {
    /// The `discipline_list` before `resolveto`.
    pub disciplines: Vec<SmolStr>,
    pub target: ConnectResolveTarget,
    pub span: Span,
}

/// Syntax 7-7's `discipline_identifier_or_exclude`.
#[derive(Debug, Clone)]
pub enum ConnectResolveTarget {
    /// The discipline the list resolves to. Section 7.7.2.1: it "need not be
    /// one of the disciplines specified in the discipline list".
    Discipline(SmolStr),
    /// `exclude`: the listed disciplines are declared incompatible, and
    /// finding them on one net is an error.
    Exclude,
}

/// One global default-transition directive.
#[derive(Debug, Clone)]
pub struct DefaultTransitionDirective {
    pub value: Expression,
    pub span: Span,
}

/// One `` `default_discipline `` directive (Verilog-AMS LRM 2.4 section 10.2).
#[derive(Debug, Clone)]
pub struct DefaultDisciplineDirective {
    /// `None` is the reset form: "if this directive is used without a
    /// discipline name, discipline resolution will not use a default
    /// discipline for nets declared after this directive is encountered in
    /// the text stream".
    pub discipline: Option<SmolStr>,
    /// The optional declaration keyword in VAMS 2.4 Syntax 10-1.
    pub qualifier: Option<SmolStr>,
    pub span: Span,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PackedTargets {
    pub names: std::collections::HashSet<SmolStr>,
    // Shadowed locals can have the same name but different element types.
    pub locals: std::collections::BTreeMap<(u32, u32), TypeRef>,
}

pub(crate) type PatternTargets = std::sync::Arc<PackedTargets>;

/// Unpacked extents and element identity after parameter specialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParameterArrayType {
    pub extents: Box<[u32]>,
    pub width: u32,
    pub two_state: bool,
    pub signed: bool,
}

pub(crate) type ParameterArrayTypes =
    Option<std::sync::Arc<std::collections::HashMap<SmolStr, ParameterArrayType>>>;

/// Per-instance packed dimensions for type queries after signal flattening.
/// Declarations sharing the same ranges share the resolved axes as well.
pub(crate) type PackedQueryAxes = std::collections::HashMap<SmolStr, std::sync::Arc<[(i64, i64)]>>;

/// Module definition
#[derive(Debug, Clone)]
pub struct Module {
    /// Snapshot of the type-specific defaults at this declaration, shared
    /// by all specializations and modules until the next scoped directive.
    pub(crate) discipline_defaults:
        Option<std::sync::Arc<std::collections::BTreeMap<SmolStr, SmolStr>>>,
    pub(crate) icarus_parameter_widths: bool,
    /// Timing declaration in effect where this module begins.
    pub time_scale: crate::time_scale::ModuleTimeScale,
    /// Both operands were declared by the module itself.
    pub(crate) local_time_scale: bool,
    /// An explicit compilation-unit precision still contributes to the
    /// design tick when this module overrides it (IEEE 1800-2017 3.14.3).
    pub(crate) compilation_precision: Option<i8>,
    /// Module name
    pub name: SmolStr,
    /// Module ports in declaration order
    pub ports: Vec<Port>,
    /// Port declarations with types
    pub port_declarations: Vec<PortDeclaration>,
    /// Parameters declared by routines or named blocks. Qualified names
    /// participate in defparam lookup but never in ordered port overrides.
    pub(crate) scoped_parameters: std::collections::BTreeSet<SmolStr>,
    /// Parameter declarations
    pub parameters: Vec<ParameterDecl>,
    /// Local parameter declarations
    pub localparams: Vec<ParameterDecl>,
    /// Parameter alias declarations (aliasparam)
    pub aliasparams: Vec<AliasParamDecl>,
    /// Variable declarations
    pub variables: Vec<VariableDecl>,
    /// Net declarations (electrical nodes, etc.)
    pub nets: Vec<NetDecl>,
    /// Branch declarations
    pub branches: Vec<BranchDecl>,
    /// Analog block (main behavioral code)
    pub analog_block: Option<AnalogBlock>,
    /// Analog initial block
    pub analog_initial: Option<AnalogBlock>,
    /// Analog final block (for cleanup)
    pub analog_final: Option<AnalogBlock>,
    /// Module instances
    pub instances: Vec<ModuleInstance>,
    /// SPICE cells this module instantiates, taken out of `instances` when
    /// the host builds them from its own netlist
    /// (`CompilerOptions::external_cells`).
    pub(crate) external_leaves: Vec<crate::external_cells::ExternalLeafInstance>,
    /// `defparam` assignments as written (IEEE 1364-2005 section 12.2.1).
    /// Folded into instance overrides before analysis, so no later pass
    /// reads them.
    pub(crate) defparams: Vec<DefparamAssignment>,
    /// Function definitions
    pub functions: Vec<FunctionDef>,
    /// Discrete-domain net declarations (`wire`), in declaration order
    pub digital_nets: Vec<DigitalNetDecl>,
    /// Digital declarations introduced for storage by the compiler. Keep
    /// their provenance when analyzing a prepared module again.
    pub(crate) synthetic_digital: std::collections::HashSet<SmolStr>,
    /// The net delays those declarations give (`wire #5 w;`, IEEE 1364-2005
    /// section 6.1.3), by net name. A declaration assignment's delay is its
    /// driver's, on the continuous assignment it becomes, and not here.
    pub net_delays: Vec<NetDelay>,
    /// The module path delays of its `specify` blocks (IEEE 1364-2005
    /// section 14), in declaration order.
    pub specify_paths: Vec<SpecifyPath>,
    /// The `PATHPULSE$` specparams (section 14.6.1), in declaration order.
    pub specify_pulse_limits: Vec<SpecifyPulseLimit>,
    /// The pulse style declarations of module path outputs (section
    /// 14.6.4), in declaration order.
    pub specify_pulse_styles: Vec<SpecifyPulseStyle>,
    /// The timing checks of its `specify` blocks (section 15), in
    /// declaration order.
    pub timing_checks: Vec<SpecifyTimingCheck>,
    pub(crate) properties: Vec<ConcurrentAssertion>,
    pub(crate) clocking: Vec<ClockingBlock>,
    /// Discrete-domain variable declarations (`reg`), in declaration order
    pub digital_variables: Vec<DigitalVariableDecl>,
    /// Continuous assignments (`assign`), in declaration order
    pub continuous_assigns: Vec<ContinuousAssign>,
    /// Arrays of gate instances, until expansion turns them into continuous
    /// assignments.
    pub gate_arrays: Vec<GateInstanceArray>,
    /// Every terminal of a gate instance, single or in an array, until the
    /// implicit nets they name are declared (IEEE 1364-2005 section 6.5).
    pub gate_terminals: Vec<Expression>,
    /// Procedural processes (`always`, `initial`), in declaration order.
    ///
    /// Each carries the [`DigitalProcessId`] it was given here, so a later
    /// pass can name a process without depending on its index in this vector.
    pub digital_processes: Vec<DigitalProcess>,
    /// `task` and `function` declarations, in declaration order.
    pub digital_routines: Vec<DigitalRoutine>,
    /// `genvar` declarations (IEEE 1364-2005 section 12.1.3.2).
    ///
    /// Retained after the generate regions are unrolled, because the names are
    /// what a diagnostic about a misused one has to quote.
    pub genvars: Vec<GenvarDecl>,
    /// Generate regions **as written**, before elaboration-time unrolling.
    ///
    /// Empty on executable module item lists. The parser expands defaults at
    /// `endmodule`; parameter specialization repeats expansion from
    /// `generate_template` before analysis and lowering.
    pub generates: Vec<GenerateConstruct>,
    /// Original generate structure, retained for parameter specialization.
    pub generate_template: Option<Box<GenerateTemplate>>,
    /// Authored tokens reserved against internal symbol allocation.
    pub(crate) reserved_identifiers: std::sync::Arc<std::collections::HashSet<SmolStr>>,
    /// Escaped identifiers in this module that could spell array cells.
    pub(crate) escaped_cell_names: std::collections::BTreeSet<SmolStr>,
    /// Unnamed non-ANSI header slots have private positional names only.
    pub(crate) unnamed_ports: Option<std::sync::Arc<std::collections::HashSet<SmolStr>>>,
    /// Non-ANSI empty header positions accept only omitted connections.
    pub(crate) empty_ports: Vec<SmolStr>,
    /// Inner packed ranges of module-scope digital declarations. An empty
    /// entry marks an ordinary vector that needs assignment-pattern sizing.
    /// Its authored range and selects stay intact.
    pub(crate) packed_rows: std::collections::HashMap<SmolStr, Vec<VectorRange>>,
    /// Authored targets for block and routine locals. Shared between
    /// specializations until their ranges have been evaluated.
    pub(crate) pattern_targets: Option<PatternTargets>,
    pub(crate) packed_query_axes: Option<std::sync::Arc<PackedQueryAxes>>,
    /// Element types and declaration-order extents for whole parameter transfers.
    pub(crate) parameter_array_types: ParameterArrayTypes,
    /// Only modules with type or dimension queries need object types in their constant scope.
    pub(crate) queries_bits: bool,
    /// Named and explicitly typed patterns must be resolved against a destination
    /// type before the value can be lowered as a concatenation.
    pub(crate) needs_pattern_types: bool,
    /// A named cast in a generate condition must wait for typedef binding.
    pub(crate) has_type_casts: bool,
    /// Provider data carried through generate expansion and instance specialization.
    pub(crate) noise_resources: Option<std::sync::Arc<crate::noise_spectrum::Resources>>,
    /// Structured source references, interned under collision-free AST symbols.
    pub hierarchical_names: std::collections::BTreeMap<SmolStr, HierarchicalName>,
    /// Concrete source scopes retained for design-level reference binding.
    pub(crate) hierarchical_scopes:
        std::collections::HashMap<Vec<HierarchicalScopeKey>, HierarchicalScope>,
    pub(crate) pending_hierarchical_references:
        std::collections::BTreeMap<SmolStr, ScopedHierarchicalReference>,
    /// Source declarations shared by concrete reference specializations.
    pub(crate) reference_sources: Option<std::sync::Arc<ReferenceSourceCatalog>>,
    /// Concrete path below the selected HDL root, when analyzed in a design.
    pub(crate) reference_context: Option<SmolStr>,
    /// Authored defaults before an external override selects this module as root.
    pub(crate) unspecialized_parameters: Option<Vec<ParameterDecl>>,
    pub(crate) foreign_physical: std::collections::BTreeMap<SmolStr, ForeignPhysicalReference>,
    /// Discrete-domain signals of another scope this module names
    /// hierarchically, under the symbol of the declaration borrowed for them.
    pub(crate) foreign_digital: std::collections::BTreeMap<SmolStr, ForeignDigitalReference>,
    /// Module instances this module names hierarchically as a scope argument
    /// (`$dumpvars(0, top.u1)`): the symbol, and the instance's path, which
    /// is root-relative in a selected context and otherwise relative to the
    /// caller.
    pub(crate) foreign_scopes: std::collections::BTreeMap<SmolStr, SmolStr>,
    /// Hierarchical names that start at another top-level module of the
    /// source (`othertop.flag`), by the parser's symbol.
    pub(crate) foreign_top_levels:
        std::collections::BTreeMap<SmolStr, crate::semantic::DigitalTopLevelReference>,
    pub(crate) hierarchical_parameter_values: std::collections::HashSet<SmolStr>,
    pub(crate) hierarchical_parameter_given: std::collections::HashSet<SmolStr>,
    /// The library the source declaring this module was read into, when a
    /// library map placed it; `None` is the library `work`.
    pub(crate) library: Option<SmolStr>,
    /// What an unconnected input port of this module's instances is pulled
    /// to under `` `unconnected_drive `` (IEEE 1364-2005 section 19.9):
    /// `Some(true)` for `pull1`, `Some(false)` for `pull0`, `None` to float.
    pub(crate) unconnected_drive: Option<bool>,
    /// The library binding this module stands for, once bound.
    pub(crate) binding: Option<ModuleBinding>,
    /// The language the module is written in: the keyword set in force at
    /// its `module` keyword (IEEE 1800-2017 section 22.14), which cannot
    /// change before its `endmodule`.
    pub language: SourceLanguage,
    /// Its `import` declarations, those of its header first (IEEE
    /// 1800-2017 section 26.3).
    pub imports: Vec<ImportDecl>,
    /// The nettypes it declares (section 6.6.7).
    pub nettypes: Vec<NettypeDecl>,
    pub typedefs: Vec<SvTypedef>,
    pub(crate) type_parameters: Vec<SvTypeParameter>,
    /// A concrete interface has the same parameter and storage hierarchy
    /// as a module, but cannot be selected as a simulation root.
    pub(crate) is_interface: bool,
    /// Static interface ports name scopes, never additional storage.
    pub(crate) interface_ports: Vec<InterfacePort>,
    pub(crate) modports: Option<std::sync::Arc<Modports>>,
    /// Read-only hierarchical references, keyed by private symbol, per occurrence.
    pub(crate) modport_inputs: Option<std::sync::Arc<ModportInputs>>,
    /// The bound declarations before a type parameter changes ports,
    /// storage, aliases or member access. Shared by all instances.
    pub(crate) type_template: Option<std::sync::Arc<Module>>,
    /// A pattern may fit every active type argument but not the prototype.
    /// Report any error on the concrete module that reaches semantic analysis.
    pub(crate) typed_packed_error: Option<Box<(Span, String)>>,
    /// Resolved named data types used in this module, shared by its specializations.
    pub(crate) sv_types: Option<std::sync::Arc<SvTypes>>,
    /// The resolution functions its nettype nets resolve through, bound and
    /// checked by the package pass, in the order the nets first name them.
    /// A [`DigitalNetKind::Nettype`] net indexes this list.
    ///
    /// Copied here, rather than left in the package that declares the
    /// function, so that lowering a module never has to look outside it —
    /// the same reason a package parameter a module uses becomes one of its
    /// local parameters.
    pub resolution_functions: Vec<NettypeResolver>,
    /// Each identifier a SystemVerilog module's text names, with the byte
    /// offset of each place it does, outside member and port-connection
    /// names and the parts of a scoped name: what the visibility rules of
    /// section 26.3 count as references. Empty for a Verilog-AMS module.
    pub(crate) identifier_uses: Vec<(SmolStr, Span)>,
    /// Local spelling to package-qualified storage, only on units importing
    /// mutable package state. Template copies share the immutable bindings.
    pub(crate) package_variables: PackageVariables,
    /// Module attributes
    pub attributes: Vec<Attribute>,
    /// Source span
    pub span: Span,
}

/// The language a design element is written in, which its file's name or a
/// `` `begin_keywords `` directive selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceLanguage {
    /// IEEE 1364-2005 without the mixed-language extensions.
    Verilog2005,
    /// Verilog-AMS LRM 2.4, over IEEE 1364-2005.
    #[default]
    VerilogAms,
    /// IEEE 1800-2017 SystemVerilog, in the real-number-modelling subset
    /// this compiler reads.
    SystemVerilog,
}

impl Module {
    /// A SystemVerilog parameter port without a default requires an
    /// instance override. AMS model parameters have independent rules.
    pub(crate) fn missing_parameter_value(&self) -> Option<&ParameterDecl> {
        if self.language != SourceLanguage::SystemVerilog {
            return None;
        }
        self.parameters.iter().find(|p| p.default.is_none())
    }

    /// An unselected branch in the default expansion can become a
    /// diagnostic after the caller chooses a top and binds its parameters.
    pub(crate) fn has_elaboration_tasks(&self) -> bool {
        let has_task = |module: &Module| {
            module
                .digital_processes
                .iter()
                .any(|process| process.kind == DigitalProcessKind::Elaboration)
        };
        self.language == SourceLanguage::SystemVerilog
            && (has_task(self)
                || self.generate_template.as_ref().is_some_and(|template| {
                    template
                        .module
                        .generates
                        .iter()
                        .flat_map(GenerateConstruct::written_blocks)
                        .any(|block| has_task(&block.items))
                }))
    }

    pub(crate) fn has_packed_targets(&self) -> bool {
        !self.packed_rows.is_empty()
            || self.pattern_targets.is_some()
            || self.has_routine_patterns()
    }

    pub(crate) fn has_routine_patterns(&self) -> bool {
        self.digital_routines
            .iter()
            .any(|r| r.pattern_targets.is_some())
    }

    /// Even a purely structural digital module can read a variable
    /// without ever assigning it in a process.
    pub(crate) fn numeric_storage_is_digital(&self) -> bool {
        self.language != SourceLanguage::VerilogAms
            && self.analog_block.is_none()
            && self.analog_initial.is_none()
            && self.analog_final.is_none()
    }

    /// Names declared in this lexical module or generate-item scope.
    pub(crate) fn declared_names(&self) -> std::collections::HashSet<SmolStr> {
        self.ports
            .iter()
            .map(|port| port.name.clone())
            .chain(self.interface_ports.iter().map(|port| port.name.clone()))
            .chain(self.nets.iter().flat_map(|net| net.names.clone()))
            .chain(
                self.digital_nets
                    .iter()
                    .flat_map(|net| net.items.iter().map(|item| item.name.clone())),
            )
            .chain(
                self.digital_variables
                    .iter()
                    .flat_map(|net| net.items.iter().map(|item| item.name.clone())),
            )
            .chain(
                self.variables
                    .iter()
                    .flat_map(|net| net.items.iter().map(|item| item.name.clone())),
            )
            .chain(
                self.parameters
                    .iter()
                    .chain(&self.localparams)
                    .map(|parameter| parameter.name.clone()),
            )
            .chain(
                self.genvars
                    .iter()
                    .flat_map(|declaration| declaration.names.iter().cloned()),
            )
            .chain(self.aliasparams.iter().map(|alias| alias.alias.clone()))
            .chain(self.branches.iter().map(|branch| branch.name.clone()))
            .chain(self.functions.iter().map(|function| function.name.clone()))
            .chain(self.instances.iter().map(|instance| instance.name.clone()))
            .collect()
    }

    /// Whether this module instantiates `name` anywhere, a generate block of
    /// it included.
    pub(crate) fn instantiates(&self, name: &str) -> bool {
        let mut found = std::collections::HashSet::new();
        self.instantiated_modules(&mut found);
        found.contains(name)
    }

    /// Add every module this module instantiates, in a generate block of it
    /// too, to `found`.
    pub(crate) fn instantiated_modules(&self, found: &mut std::collections::HashSet<SmolStr>) {
        let mut modules = vec![self];
        while let Some(module) = modules.pop() {
            found.extend(
                module
                    .instances
                    .iter()
                    .map(|instance| instance.module.clone()),
            );
            if let Some(template) = &module.generate_template {
                modules.push(&template.module);
            }
            let mut constructs: Vec<_> = module.generates.iter().collect();
            while let Some(construct) = constructs.pop() {
                let blocks: Vec<_> = match construct {
                    GenerateConstruct::Loop(value) => vec![&value.body],
                    GenerateConstruct::Conditional(value) => std::iter::once(&value.then_block)
                        .chain(value.else_block.iter())
                        .collect(),
                    GenerateConstruct::Case(value) => value
                        .items
                        .iter()
                        .map(|item| &item.block)
                        .chain(value.default.iter())
                        .collect(),
                    GenerateConstruct::Block(block) => vec![block],
                };
                for block in blocks {
                    modules.push(&block.items);
                    constructs.extend(&block.nested);
                }
            }
        }
    }

    /// Whether the module declares anything from the discrete half of
    /// Verilog-AMS, a timing check among it.
    pub fn has_digital_content(&self) -> bool {
        // A structural SystemVerilog leaf can consist solely of implicit net
        // ports. Its port types still participate in instance binding.
        // A SystemVerilog module can consist entirely of numeric storage.
        // Adding a reader must not change how its declarations are initialized.
        (self.language == SourceLanguage::SystemVerilog
            && self.numeric_storage_is_digital()
            && (!self.port_declarations.is_empty()
                || self
                    .variables
                    .iter()
                    .any(|d| matches!(d.var_type, VarType::Real | VarType::Integer))))
            || !self.timing_checks.is_empty()
            || !self.properties.is_empty()
            || !self.digital_nets.is_empty()
            || !self.digital_variables.is_empty()
            || !self.continuous_assigns.is_empty()
            || !self.digital_processes.is_empty()
            || !self.digital_routines.is_empty()
            || (self
                .port_declarations
                .iter()
                .any(|p| p.direction == PortDirection::Output)
                && self.variables.iter().any(|declaration| {
                    matches!(declaration.var_type, VarType::Integer | VarType::Real)
                        && declaration.items.iter().any(|item| {
                            self.port_declarations
                                .iter()
                                .any(|port| port.names.contains(&item.name))
                        })
                }))
    }

    pub fn new(name: impl Into<SmolStr>, span: Span) -> Self {
        Self {
            discipline_defaults: None,
            time_scale: crate::time_scale::ModuleTimeScale::default(),
            local_time_scale: false,
            icarus_parameter_widths: false,
            compilation_precision: None,
            name: name.into(),
            ports: Vec::new(),
            port_declarations: Vec::new(),
            scoped_parameters: Default::default(),
            parameters: Vec::new(),
            localparams: Vec::new(),
            aliasparams: Vec::new(),
            variables: Vec::new(),
            nets: Vec::new(),
            branches: Vec::new(),
            analog_block: None,
            analog_initial: None,
            analog_final: None,
            instances: Vec::new(),
            external_leaves: Vec::new(),
            defparams: Vec::new(),
            functions: Vec::new(),
            digital_nets: Vec::new(),
            synthetic_digital: Default::default(),
            net_delays: Vec::new(),
            specify_paths: Vec::new(),
            specify_pulse_limits: Vec::new(),
            specify_pulse_styles: Vec::new(),
            timing_checks: Vec::new(),
            properties: Vec::new(),
            clocking: Vec::new(),
            digital_variables: Vec::new(),
            continuous_assigns: Vec::new(),
            gate_arrays: Vec::new(),
            gate_terminals: Vec::new(),
            digital_processes: Vec::new(),
            digital_routines: Vec::new(),
            genvars: Vec::new(),
            generates: Vec::new(),
            generate_template: None,
            hierarchical_names: Default::default(),
            reserved_identifiers: Default::default(),
            escaped_cell_names: Default::default(),
            unnamed_ports: None,
            empty_ports: Vec::new(),
            packed_rows: Default::default(),
            pattern_targets: None,
            packed_query_axes: None,
            parameter_array_types: None,
            queries_bits: false,
            needs_pattern_types: false,
            has_type_casts: false,
            noise_resources: None,
            hierarchical_scopes: Default::default(),
            pending_hierarchical_references: Default::default(),
            reference_sources: None,
            reference_context: None,
            unspecialized_parameters: None,
            foreign_physical: Default::default(),
            foreign_digital: Default::default(),
            foreign_scopes: Default::default(),
            foreign_top_levels: Default::default(),
            hierarchical_parameter_values: Default::default(),
            hierarchical_parameter_given: Default::default(),
            library: None,
            unconnected_drive: None,
            binding: None,
            language: SourceLanguage::VerilogAms,
            imports: Vec::new(),
            nettypes: Vec::new(),
            typedefs: Vec::new(),
            type_parameters: Vec::new(),
            is_interface: false,
            interface_ports: Vec::new(),
            modports: None,
            modport_inputs: None,
            type_template: None,
            typed_packed_error: None,
            sv_types: None,
            resolution_functions: Vec::new(),
            identifier_uses: Vec::new(),
            package_variables: None,
            attributes: Vec::new(),
            span,
        }
    }

    /// Whether a configuration's binding added this module.
    pub(crate) fn is_binding_copy(&self) -> bool {
        self.binding.as_ref().is_some_and(|binding| binding.copy)
    }
}

/// Shared declaration closure, including the physical definitions used by it.
#[derive(Clone, Debug)]
pub(crate) struct ReferenceSourceCatalog {
    pub modules: std::collections::HashMap<SmolStr, Module>,
    pub disciplines: crate::disciplines::DisciplineDb,
    pub design: Option<ReferenceDesign>,
}

/// Bound source occurrences, without back-references to their owning catalog.
#[derive(Clone, Debug)]
pub(crate) struct ReferenceDesign {
    pub root: SmolStr,
    pub root_source: Module,
    pub occurrences: std::collections::HashMap<SmolStr, Module>,
    /// Connections added after domain resolution, keyed by their upper context.
    pub inserted: std::collections::HashMap<SmolStr, Vec<ModuleInstance>>,
    /// Private executable connect types retain their authored scope name.
    pub module_names: std::collections::HashMap<SmolStr, SmolStr>,
}

#[derive(Clone, Debug)]
pub(crate) enum ForeignPhysicalKind {
    Node {
        is_port: bool,
    },
    Branch,
    Unnamed {
        pairs: Vec<(ForeignPhysicalNode, ForeignPhysicalNode)>,
    },
}

impl ForeignPhysicalKind {
    pub fn is_branch(&self) -> bool {
        matches!(self, Self::Branch | Self::Unnamed { .. })
    }
}

/// A net identity before connections collapse module boundaries.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ForeignPhysicalNode {
    /// Root-relative in a selected context, otherwise relative to the branch owner.
    pub path: SmolStr,
    pub name: SmolStr,
}

/// A borrowed declaration, resolved to existing occurrence storage before HIR.
#[derive(Clone, Debug)]
pub(crate) struct ForeignPhysicalReference {
    /// Root-relative in a selected context, otherwise relative to the caller.
    pub path: SmolStr,
    pub lanes: Vec<SmolStr>,
    pub kind: ForeignPhysicalKind,
    pub span: Span,
}

/// A discrete-domain net or variable of another scope, named hierarchically
/// (IEEE 1364-2005 sections 12.5 and 12.6).
///
/// The referring module declares a borrowed copy of the target's declaration
/// under the reference's symbol, so its bodies are checked against the
/// target's type; lowering then binds that symbol to the target's own signal
/// and allocates nothing for the copy.
#[derive(Debug, Clone)]
pub(crate) struct ForeignDigitalReference {
    /// Root-relative in a selected context, otherwise relative to the caller.
    pub path: SmolStr,
    /// The target's name in its own scope.
    pub name: SmolStr,
    pub span: Span,
    /// The item of a task, function or named block the reference names,
    /// which takes its storage only once a reference names it.
    pub local: Option<crate::semantic::DigitalLocalReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HierarchicalScopeKey {
    pub name: SmolStr,
    pub index: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct HierarchicalScope {
    pub members: std::collections::HashMap<SmolStr, SmolStr>,
    pub explicit: bool,
    pub children: std::collections::HashSet<SmolStr>,
}

#[derive(Clone, Debug)]
pub(crate) struct ScopedHierarchicalReference {
    pub source: HierarchicalName,
    pub origin: Vec<HierarchicalScopeKey>,
    pub scopes: Vec<HierarchicalScopeKey>,
    /// Lexically bound index expressions before their values were closed.
    pub index_dependencies: Vec<Expression>,
}

/// Whether `name` is the symbol the parser, or generate expansion after it,
/// gave a hierarchical name. Neither spelling is an identifier an author can
/// write, so no declared name is mistaken for one.
pub(crate) fn is_reference_symbol(name: &str) -> bool {
    name.starts_with("$rspice_reference_") || name.starts_with("$rspice_bound_reference_")
}

/// Private AST conversion. Whitespace is not a legal part of an authored
/// system-function token. Evaluate the row index at its natural width, then
/// extend before converting rows to bit addresses.
pub(crate) const PACKED_ROW_INDEX: &str = "$rspice packed row index";

/// Bound one packed coordinate before forming a flat storage position.
/// The generated name cannot be written as a system-function token.
pub(crate) const PACKED_AXIS_INDEX: &str = "$rspice packed axis index";

/// An unevaluated object followed by its remaining packed dimension pairs.
pub(crate) const PACKED_SUBARRAY: &str = "$rspice packed subarray";

/// A parameter with unpacked axes still present. Like PACKED_SUBARRAY,
/// the reference precedes its bounds, but its indices remain unflattened.
pub(crate) const PARAMETER_SUBARRAY: &str = "$rspice parameter subarray";

/// Packed type bounds of a `$bits` query, paired in declaration order.
pub(crate) const BITS_TYPE: &str = "$rspice bits type";

mod array_query;
pub(crate) use array_query::{ArrayQuery, RangeSelection};

/// Clocking variables can be recognized only after occurrence binding.
/// Preserve whether the author wrote a whole synchronous drive or a
/// cycle-delayed one, even in a generated interface reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchicalUse {
    Reference,
    Drive,
    CycleDrive,
}

/// An authored path. Scope selectors are distinct from terminal vector/array selectors.
#[derive(Debug, Clone)]
pub struct HierarchicalName {
    pub usage: HierarchicalUse,
    pub absolute: bool,
    pub segments: Vec<HierarchicalSegment>,
    pub branch: Option<Box<HierarchicalBranch>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct HierarchicalBranch {
    pub pos: HierarchicalBranchTerminal,
    pub neg: Option<HierarchicalBranchTerminal>,
    pub is_port: bool,
}

#[derive(Debug, Clone)]
pub struct HierarchicalBranchTerminal {
    pub name: HierarchicalName,
    pub prefix: Vec<Expression>,
    pub select: Option<PackedSelect>,
}

#[derive(Debug, Clone)]
pub struct HierarchicalSegment {
    pub name: SmolStr,
    pub index: Option<Expression>,
    pub span: Span,
}

/// Source module before its generate regions were expanded.
#[derive(Debug, Clone)]
pub struct GenerateTemplate {
    /// Instance overrides targeting individual expanded elements. Reapply
    /// after specialization, when those elements exist again.
    pub(crate) defparams: Vec<crate::semantic::defparam::GeneratedOverride>,
    pub module: Module,
    pub next_process_id: u32,
}

/// `genvar i, j;` — IEEE 1364-2005 section 12.1.3.2.
#[derive(Debug, Clone)]
pub struct GenvarDecl {
    pub names: Vec<SmolStr>,
    pub span: Span,
}

/// One construct of a generate region, IEEE 1364-2005 section 12.4.
#[derive(Debug, Clone)]
pub enum GenerateConstruct {
    /// `for (i = 0; i < N; i = i + 1) begin : name ... end` (section 12.4.1).
    Loop(Box<GenerateLoop>),
    /// `if (constant) ... else ...` (section 12.4.2).
    Conditional(Box<GenerateConditional>),
    /// `case (constant) ... endcase` (section 12.4.2).
    Case(Box<GenerateCase>),
    /// A block, or a bare module item, written directly in the region.
    Block(GenerateBlock),
}

impl GenerateConstruct {
    pub fn span(&self) -> Span {
        match self {
            Self::Loop(loop_) => loop_.span,
            Self::Conditional(conditional) => conditional.span,
            Self::Case(case) => case.span,
            Self::Block(block) => block.span,
        }
    }

    /// Every block the construct writes, those of the constructs nested in
    /// them included, in source order: each branch of a conditional or a
    /// case, and a loop's body once, as the source holds them before any is
    /// chosen or unrolled.
    pub fn written_blocks(&self) -> Vec<&GenerateBlock> {
        let mut blocks = Vec::new();
        self.collect_blocks(&mut blocks);
        blocks
    }

    fn collect_blocks<'a>(&'a self, blocks: &mut Vec<&'a GenerateBlock>) {
        let mut visit = |block: &'a GenerateBlock| {
            blocks.push(block);
            for nested in &block.nested {
                nested.collect_blocks(blocks);
            }
        };
        match self {
            Self::Loop(loop_) => visit(&loop_.body),
            Self::Conditional(conditional) => {
                visit(&conditional.then_block);
                if let Some(block) = &conditional.else_block {
                    visit(block);
                }
            }
            Self::Case(case) => {
                for item in &case.items {
                    visit(&item.block);
                }
                if let Some(block) = &case.default {
                    visit(block);
                }
            }
            Self::Block(block) => visit(block),
        }
    }

    /// The keyword that opened it, for a diagnostic that has to name it.
    pub const fn keyword(&self) -> &'static str {
        match self {
            Self::Loop(_) => "for",
            Self::Conditional(_) => "if",
            Self::Case(_) => "case",
            Self::Block(_) => "begin",
        }
    }
}

/// The body of one generate construct.
///
/// The module items are parsed into an ordinary [`Module`] used purely as an
/// item bucket, so that one production reads every module item form and the
/// unroller has one shape to copy out of. Nothing about that inner module is a
/// module: it has no name of its own, no ports, and never reaches semantic
/// analysis.
#[derive(Debug, Clone)]
pub struct GenerateBlock {
    /// Authored block name, or its generated external name after preparation.
    pub name: Option<SmolStr>,
    /// A bare conditional nested directly inside a conditional shares its scope
    /// level with that outer construct (VAMS-2023 6.6.2).
    pub directly_nested: bool,
    /// False for implicit genblk names, which are not source-visible scopes.
    pub explicit_name: bool,
    pub items: Box<Module>,
    /// Generate constructs written inside this block, in declaration order.
    pub nested: Vec<GenerateConstruct>,
    pub span: Span,
}

/// `for (genvar = init; condition; genvar = update) body`
#[derive(Debug, Clone)]
pub struct GenerateLoop {
    /// `for (genvar i = ...; ...)` introduces a loop-local name. A
    /// plain initializer must instead name an enclosing genvar.
    pub declares_genvar: bool,
    pub genvar: SmolStr,
    pub init: Expression,
    pub condition: Expression,
    /// The genvar's next value, as the header's assignment writes it.
    pub update: Expression,
    pub body: GenerateBlock,
    pub span: Span,
}

/// `if (condition) then_block [else else_block]`
#[derive(Debug, Clone)]
pub struct GenerateConditional {
    pub condition: Expression,
    pub then_block: GenerateBlock,
    pub else_block: Option<GenerateBlock>,
    pub span: Span,
}

/// `case (selector) labels: block ... [default: block] endcase`
#[derive(Debug, Clone)]
pub struct GenerateCase {
    pub selector: Expression,
    pub items: Vec<GenerateCaseItem>,
    pub default: Option<GenerateBlock>,
    pub span: Span,
}

/// One arm of a generate case.
#[derive(Debug, Clone)]
pub struct GenerateCaseItem {
    pub labels: Vec<Expression>,
    pub block: GenerateBlock,
    pub span: Span,
}

/// Port in module port list
#[derive(Debug, Clone)]
pub struct Port {
    pub name: SmolStr,
    pub span: Span,
}

/// Port declaration with direction and discipline
#[derive(Debug, Clone)]
pub struct PortDeclaration {
    /// Port direction
    pub direction: PortDirection,
    /// Discipline (electrical, thermal, etc.)
    pub discipline: Option<SmolStr>,
    /// Packed vector range written on the port: `input [7:0] bus;`.
    ///
    /// `None` is a scalar port; continuous vectors expand into physical lanes.
    pub range: Option<VectorRange>,
    /// Whether the port was declared `signed`. Continuous-domain ports never
    /// are.
    pub signedness: Signedness,
    /// The net or variable type written on the port itself.
    ///
    /// IEEE 1364-2005 section 12.3.4 lets a port declaration carry its own
    /// type — `output reg [3:0] q;` — as an alternative to the two-declaration
    /// form `output [3:0] q; reg [3:0] q;`. The two mean the same thing, and
    /// the parser records which spelling was used so the module item can
    /// synthesize the second declaration the compact form stands for.
    ///
    /// `None` is a port with no type of its own, which section 12.3.3 makes an
    /// implicit net.
    pub net_type: Option<PortNetType>,
    /// The nettype a [`PortNetType::Nettype`] port names.
    pub nettype: Option<TypeRef>,
    /// Port names
    pub names: Vec<SmolStr>,
    /// Input defaults or output variable initializers, keyed by port name.
    pub initializers: Vec<(SmolStr, Expression)>,
    /// Attribute instances written on the declaration, before it or after
    /// its type (`inout (* integer inh_conn_prop_name = "vdd"; *) vsup;`).
    /// IEEE 1364-2005 section 3.8: they apply to every name declared.
    pub attributes: Vec<Attribute>,
    /// Source span
    pub span: Span,
}

/// A net or variable type written on a port declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortNetType {
    /// `output wire y;`, or another four-state net type (`inout tri1 b;`).
    Wire(DigitalNetKind),
    /// `output reg [3:0] q;`
    Reg,
    /// SystemVerilog variable port. The direction and the integral
    /// data type are independent of the explicit or implicit port kind.
    Variable(SvIntegralType),
    /// `output integer q;` — a signed 32-bit variable (VAMS-2023 A.2.2.1).
    Integer,
    /// `output time t;` — the other output-variable type of IEEE 1364-2005
    /// section 12.3.3, an unsigned 64-bit variable (section 4.8). It stands
    /// for `output [63:0] t; reg [63:0] t;`, the storage a module-level
    /// `time` declaration already takes.
    Time,
    /// `input wreal in;` — Verilog-AMS LRM 2.4 section 6.5.3's real-valued
    /// port, whose syntax (section 6.5.2) admits `wreal` wherever a net type
    /// may be written.
    Wreal(WrealResolution),
    /// `output real vout;` — a real-valued *variable* port.
    ///
    /// The other half of Verilog-AMS LRM 2.4 section 6.5.2's port grammar: a
    /// port may carry a net type, of which `wreal` is one, or a variable type,
    /// of which `real` is one. IEEE 1364-2005 section 12.3.4 already reads the
    /// variable form for `output reg q;` — a port declaration carrying its own
    /// type, standing for the two-declaration form — and this is exactly that
    /// form with section 3.9's `real` as the type.
    ///
    /// The difference from [`Self::Wreal`] is the difference between a net and
    /// a variable, and it is the whole point of admitting it: section 6.2 lets
    /// a procedural assignment write a variable and not a net, so `output real`
    /// is the port a process can write and `output wreal` is not.
    Real,
    /// `input rnet x;`: a net of a SystemVerilog user-defined nettype (IEEE
    /// 1800-2017 section 23.2.2), which the declaration's
    /// [`PortDeclaration::nettype`] names.
    Nettype,
}

/// Port direction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortDirection {
    Input,
    Output,
    Inout,
}

impl PortDirection {
    /// The keyword that declares this direction.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Inout => "inout",
        }
    }
}

/// Parameter declaration
#[derive(Debug, Clone)]
pub struct ParameterDecl {
    /// Explicit assignment in this elaborated source scope, independent of value.
    pub is_given: bool,
    /// Parameter type (real, integer, string)
    pub param_type: ParamType,
    /// Whether the source selected a scalar ABI type (integer, real, string).
    /// Packed integral declarations retain their exact range and domain below.
    pub type_is_explicit: bool,
    /// SystemVerilog packed integral type, independent of the numeric ABI.
    pub sv_integral: Option<SvIntegralType>,
    /// Resolve a named data type after collecting the compilation unit.
    pub sv_type: Option<Box<TypeRef>>,
    /// Optional packed signing and range, distinct from unpacked array dimensions.
    pub signedness: Option<Signedness>,
    pub packed_range: Option<VectorRange>,
    /// Parameter name
    pub name: SmolStr,
    /// Fixed declaration dimensions. These are retained even on compiler
    /// configurations whose external parameter ABI does not yet implement
    /// array-valued overrides, so they can fail closed with a precise
    /// diagnostic instead of being silently treated as scalars.
    pub dimensions: Vec<ArrayDimension>,
    /// Default value
    pub default: Option<Expression>,
    /// Range constraint
    pub range: Option<ParameterRange>,
    /// Units string
    pub units: Option<SmolStr>,
    /// Description
    pub description: Option<SmolStr>,
    /// Attributes
    pub attributes: Vec<Attribute>,
    /// Source span
    pub span: Span,
}

impl ParameterDecl {
    /// `logic` and `bit` use a synthetic zero range at the keyword span.
    /// A declared `[0:0]` has its own span and one packed axis.
    pub(crate) fn scalar_integral(&self) -> bool {
        matches!(
            self.sv_integral,
            Some(SvIntegralType::Logic | SvIntegralType::Bit)
        ) && self
            .packed_range
            .as_ref()
            .is_some_and(|range| range.span == range.msb.span())
    }
}

/// Parameter alias declaration: `aliasparam alias = target;`
///
/// The alias is an alternate instance-facing name for an existing
/// parameter. Per the LRM it is not a parameter itself - it carries no
/// default and no storage - and the module body may not reference it.
#[derive(Debug, Clone)]
pub struct AliasParamDecl {
    /// Alias name
    pub alias: SmolStr,
    /// Name of the target parameter
    pub target: SmolStr,
    /// Source span
    pub span: Span,
}

/// Parameter type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParamType {
    #[default]
    Real,
    Integer,
    String,
}

/// Parameter range constraint
#[derive(Debug, Clone)]
pub struct ParameterRange {
    /// Range bounds
    pub bounds: Vec<RangeBound>,
    /// Excluded values
    pub exclude: Vec<Expression>,
    /// A string parameter's value sets: `from '{"a", "b"}` and
    /// `exclude '{"a", "b"}` (LRM 2.4 section 3.4.2; `{...}` without the
    /// apostrophe is the older spelling).
    pub string_sets: Vec<StringValueSet>,
    /// Source span
    pub span: Span,
}

/// The strings a `string` parameter may (`from`) or may not (`exclude`) take.
#[derive(Debug, Clone)]
pub struct StringValueSet {
    pub excluded: bool,
    pub values: Vec<SmolStr>,
    pub span: Span,
}

/// Single range bound
#[derive(Debug, Clone)]
pub struct RangeBound {
    /// Whether this interval removes values from the union of `from` intervals.
    pub excluded: bool,
    /// Lower bound (None = -inf)
    pub lower: Option<Expression>,
    /// Lower bound inclusive
    pub lower_inclusive: bool,
    /// Upper bound (None = +inf)
    pub upper: Option<Expression>,
    /// Upper bound inclusive
    pub upper_inclusive: bool,
    /// Source span
    pub span: Span,
}

/// Variable declaration
#[derive(Debug, Clone)]
pub struct VariableDecl {
    /// Variable type
    pub var_type: VarType,
    /// Variable names and optional array dimensions
    pub items: Vec<VariableItem>,
    /// Attribute instances written before the declaration. A module-scope
    /// variable whose attributes give it `desc` or `units` is an
    /// operating-point output of the module.
    pub attributes: Vec<Attribute>,
    /// Source span
    pub span: Span,
}

/// Single variable in a declaration
#[derive(Debug, Clone)]
pub struct VariableItem {
    pub name: SmolStr,
    /// Array dimensions (empty for scalar)
    pub dimensions: Vec<ArrayDimension>,
    /// Initial value
    pub init: Option<Expression>,
    /// Source span
    pub span: Span,
}

/// Variable type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarType {
    Real,
    Integer,
    String,
}

/// Array dimension
#[derive(Debug, Clone)]
pub struct ArrayDimension {
    pub start: Expression,
    /// Right bound for `[left:right]`, or the count itself for `[size]`.
    /// Keep the count intact until instance parameters have been applied.
    pub end: Expression,
    pub by_size: bool,
    pub span: Span,
}

impl ArrayDimension {
    /// IEEE 1800-2017 7.4.2. Test the count before subtracting, so zero
    /// cannot become a valid descending range or wrap in an unsigned type.
    pub(crate) fn size_bounds(count: i64) -> Option<(i64, i64)> {
        (count > 0).then(|| (0, count - 1))
    }
}

/// Net declaration (nodes, wires, etc.)
#[derive(Debug, Clone)]
pub struct NetDecl {
    /// Post-name array dimensions, retained separately for each declared net.
    pub dimensions: Vec<(SmolStr, Vec<ArrayDimension>)>,
    /// Authored physical/discrete vector range, resolved after parameters.
    pub range: Option<VectorRange>,
    /// Explicit discipline (electrical, thermal, etc.). An untyped ground
    /// declaration inherits the net's discipline during semantic analysis.
    pub discipline: Option<SmolStr>,
    /// Net names
    pub names: Vec<SmolStr>,
    /// Whether this is a ground node
    pub is_ground: bool,
    /// Whether this is an internal node (not in port list)
    pub is_internal: bool,
    /// Attribute instances written on the declaration, before it or after
    /// its discipline (`electrical (* integer inh_conn_def_value = "vdd"; *)
    /// vsup;`). They apply to every name declared.
    pub attributes: Vec<Attribute>,
    /// Source span
    pub span: Span,
}

/// Branch declaration
#[derive(Debug, Clone)]
pub struct BranchDecl {
    /// Array coordinates preceding the terminal's final selection.
    pub pos_prefix: Vec<Expression>,
    pub neg_prefix: Vec<Expression>,
    /// Branch name
    pub name: SmolStr,
    /// Positive terminal
    pub pos: SmolStr,
    /// Negative terminal (empty for the reference node).
    pub neg: SmolStr,
    /// Constant terminal selections, resolved before solver allocation.
    pub pos_select: Option<PackedSelect>,
    pub neg_select: Option<PackedSelect>,
    /// Authored branch coordinates; omitted vector ranges start at zero.
    pub range: Option<VectorRange>,
    /// A port branch measures flow through the module boundary.
    pub is_port: bool,
    /// Source span
    pub span: Span,
}

/// Analog block
#[derive(Debug, Clone)]
pub struct AnalogBlock {
    /// Statements in the analog block
    pub statements: Vec<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// Analog statement
#[derive(Debug, Clone)]
pub enum AnalogStatement {
    /// Contribution statement: I(p, n) <+ expr
    Contribution(ContributionStmt),
    /// Indirect contribution: V(p, n) : expr == target
    IndirectContribution(IndirectContributionStmt),
    /// Conditional: if (cond) stmt else stmt
    Conditional(ConditionalStmt),
    /// Case statement
    Case(CaseStmt),
    /// For loop
    For(ForStmt),
    /// While loop
    While(WhileStmt),
    /// Repeat loop
    Repeat(RepeatStmt),
    /// Block: begin ... end
    Block(BlockStmt),
    /// Assignment: var = expr
    Assignment(AssignmentStmt),
    /// Event control: @(event) stmt
    EventControl(EventControlStmt),
    /// Function/task call
    Call(CallStmt),
    /// Disable statement
    Disable(DisableStmt),
    /// Null statement (just semicolon)
    Null(Span),
}

impl AnalogStatement {
    /// Where the statement is written.
    pub fn span(&self) -> Span {
        match self {
            Self::Contribution(statement) => statement.span,
            Self::IndirectContribution(statement) => statement.span,
            Self::Conditional(statement) => statement.span,
            Self::Case(statement) => statement.span,
            Self::For(statement) => statement.span,
            Self::While(statement) => statement.span,
            Self::Repeat(statement) => statement.span,
            Self::Block(statement) => statement.span,
            Self::Assignment(statement) => statement.span,
            Self::EventControl(statement) => statement.span,
            Self::Call(statement) => statement.span,
            Self::Disable(statement) => statement.span,
            Self::Null(span) => *span,
        }
    }
}

/// Contribution statement: I(a, b) <+ expression
#[derive(Debug, Clone)]
pub struct ContributionStmt {
    /// Branch access being contributed to
    pub target: BranchAccess,
    /// Contributed expression
    pub value: Expression,
    /// Source span
    pub span: Span,
}

/// Indirect contribution (implicit equations)
#[derive(Debug, Clone)]
pub struct IndirectContributionStmt {
    /// Branch access
    pub branch: BranchAccess,
    /// Left side of equation
    pub lhs: Expression,
    /// Right side of equation (target value)
    pub rhs: Expression,
    /// Source span
    pub span: Span,
}

/// A nature's physical role in the accessed branch's discipline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AccessKind {
    Potential,
    Flow,
}

/// Branch access: `V(a)`, `V(a, b)`, `I(a)`, `I(a, b)`, `I(<branch>)`
#[derive(Debug, Clone)]
pub enum BranchAccess {
    /// Access by node(s): V(a) or V(a, b)
    Nodes {
        /// Access function (V, I, etc.)
        access: SmolStr,
        /// Resolved by semantic analysis, never inferred from the spelling.
        kind: Option<AccessKind>,
        /// Positive node
        pos: SmolStr,
        /// Authored node coordinates; cleared after physical lane resolution.
        pos_indices: Vec<Expression>,
        /// Authored negative-terminal node coordinates.
        neg_indices: Vec<Expression>,
        /// Negative node (None for single-ended)
        neg: Option<SmolStr>,
        /// Source span
        span: Span,
    },
    /// Access by named branch: I(<branch_name>)
    Branch {
        /// Access function
        access: SmolStr,
        /// Resolved by semantic analysis, never inferred from the spelling.
        kind: Option<AccessKind>,
        /// Branch or port name.
        name: SmolStr,
        /// Authored vector coordinate, cleared during physical resolution.
        index: Option<Box<Expression>>,
        /// Source span
        span: Span,
    },
}

impl BranchAccess {
    pub fn kind(&self) -> Option<AccessKind> {
        match self {
            Self::Nodes { kind, .. } | Self::Branch { kind, .. } => *kind,
        }
    }

    pub fn with_kind(&self, resolved: AccessKind) -> Self {
        let mut result = self.clone();
        match &mut result {
            Self::Nodes { kind, .. } | Self::Branch { kind, .. } => *kind = Some(resolved),
        }
        result
    }

    pub fn span(&self) -> Span {
        match self {
            BranchAccess::Nodes { span, .. } | BranchAccess::Branch { span, .. } => *span,
        }
    }
}

/// Conditional statement
#[derive(Debug, Clone)]
pub struct ConditionalStmt {
    /// Condition expression
    pub condition: Expression,
    /// Then branch
    pub then_branch: Box<AnalogStatement>,
    /// Optional else branch
    pub else_branch: Option<Box<AnalogStatement>>,
    /// Source span
    pub span: Span,
}

/// Case statement
#[derive(Debug, Clone)]
pub struct CaseStmt {
    /// Expression to match
    pub expr: Expression,
    /// Case items
    pub items: Vec<CaseItem>,
    /// Default case
    pub default: Option<Box<AnalogStatement>>,
    /// Source span
    pub span: Span,
}

/// Case item
#[derive(Debug, Clone)]
pub struct CaseItem {
    /// Match expressions
    pub matches: Vec<Expression>,
    /// Statement to execute
    pub statement: Box<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// For loop
#[derive(Debug, Clone)]
pub struct ForStmt {
    /// Loop variable
    pub var: SmolStr,
    /// Initial value
    pub init: Expression,
    /// Condition
    pub condition: Expression,
    /// Update assignment
    pub update: Box<AssignmentStmt>,
    /// Loop body
    pub body: Box<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// While loop
#[derive(Debug, Clone)]
pub struct WhileStmt {
    /// Condition
    pub condition: Expression,
    /// Loop body
    pub body: Box<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// Repeat loop
#[derive(Debug, Clone)]
pub struct RepeatStmt {
    /// Count expression
    pub count: Expression,
    /// Loop body
    pub body: Box<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// Block statement
#[derive(Debug, Clone)]
pub struct BlockStmt {
    /// Optional block name
    pub name: Option<SmolStr>,
    /// Block statements
    pub statements: Vec<AnalogStatement>,
    /// Local variables
    pub variables: Vec<VariableDecl>,
    /// Local parameters (LRM 2.4 section 5.3.2 admits `parameter` and
    /// `localparam` among a block's declarations). Both are constants of the
    /// block: nothing outside it can override one.
    pub parameters: Vec<ParameterDecl>,
    /// Source span
    pub span: Span,
}

/// Assignment statement
#[derive(Debug, Clone)]
pub struct AssignmentStmt {
    /// Target variable
    pub target: LValue,
    /// Value expression
    pub value: Expression,
    /// Source span
    pub span: Span,
}

impl AssignmentStmt {
    /// Name of the assignment target (array element targets return the
    /// array name)
    pub fn target_name(&self) -> &SmolStr {
        match &self.target {
            LValue::Variable { name, .. } | LValue::ArrayAccess { name, .. } => name,
        }
    }
}

/// Left-hand side of assignment
#[derive(Debug, Clone)]
pub enum LValue {
    /// Simple variable
    Variable { name: SmolStr, span: Span },
    /// Array element
    ArrayAccess {
        /// Compiler-inserted flattened address; source assignments leave this false.
        normalized: bool,
        name: SmolStr,
        index: Box<Expression>,
        additional_indices: Vec<Expression>,
        span: Span,
    },
}

/// Event control statement
#[derive(Debug, Clone)]
pub struct EventControlStmt {
    /// Event expression
    pub event: EventExpr,
    /// Controlled statement
    pub statement: Box<AnalogStatement>,
    /// Source span
    pub span: Span,
}

/// Event expression
#[derive(Debug, Clone)]
pub enum EventExpr {
    /// Posedge of a signal
    Posedge { signal: Expression, span: Span },
    /// Negedge of a signal
    Negedge { signal: Expression, span: Span },
    /// A bare expression: a change of its value, the state change event of
    /// Verilog-AMS LRM 2.4 section 5.10.5 (IEEE 1364-2005 section 9.7.1).
    Change { signal: Expression, span: Span },
    /// Cross event
    Cross {
        signal: Expression,
        direction: Option<Box<Expression>>,
        time_tol: Option<Box<Expression>>,
        expr_tol: Option<Box<Expression>>,
        enable: Option<Box<Expression>>,
        span: Span,
    },
    /// Above threshold event
    Above {
        signal: Expression,
        time_tol: Option<Box<Expression>>,
        expr_tol: Option<Box<Expression>>,
        enable: Option<Box<Expression>>,
        span: Span,
    },
    /// Timer event: timer(start [, period [, time_tol [, enable]]])
    Timer {
        start: Expression,
        period: Option<Box<Expression>>,
        time_tol: Option<Box<Expression>>,
        enable: Option<Box<Expression>>,
        span: Span,
    },
    /// First accepted point of an analysis, optionally filtered by analysis name.
    InitialStep {
        analyses: Vec<StringLit>,
        span: Span,
    },
    /// Last accepted point of an analysis, optionally filtered by analysis name.
    FinalStep {
        analyses: Vec<StringLit>,
        span: Span,
    },
    /// Or of events
    Or {
        left: Box<EventExpr>,
        right: Box<EventExpr>,
        span: Span,
    },
}

/// Function/task call statement
#[derive(Debug, Clone)]
pub struct CallStmt {
    /// Function name
    pub name: SmolStr,
    /// Arguments
    pub args: Vec<Expression>,
    /// Source span
    pub span: Span,
}

/// Disable statement
#[derive(Debug, Clone)]
pub struct DisableStmt {
    /// Block name to disable
    pub name: SmolStr,
    /// Source span
    pub span: Span,
}

/// Expression
#[derive(Debug, Clone)]
pub enum Expression {
    /// Numeric literal
    Number(NumberLit),
    /// String literal
    StringLit(StringLit),
    /// Identifier reference
    Identifier(Identifier),
    /// System function ($temperature, $vt, etc.)
    SystemFunction(SystemFunction),
    /// Binary operation
    Binary(BinaryExpr),
    /// Unary operation
    Unary(UnaryExpr),
    /// Conditional expression: cond ? then : else
    Conditional(ConditionalExpr),
    /// Function call
    Call(CallExpr),
    /// Explicitly omitted positional argument (for example the null zeros
    /// operand in `zi_zp(x,,p,T)`). Legality is operator-specific and is
    /// checked by semantic analysis.
    NullArgument(Span),
    /// Branch access: V(a, b), I(a, b)
    BranchAccess(BranchAccess),
    /// Array access: `arr[i]`
    ArrayAccess(ArrayAccessExpr),
    /// Array/concatenation literal: {a, b, c}
    ArrayLiteral(ArrayLiteralExpr),
    /// Analog operator (ddt, idt, ddx, etc.)
    AnalogOperator(AnalogOperator),
    /// Noise source
    NoiseSource(NoiseSource),
    /// An expression form that exists only in the discrete (IEEE 1364) half
    /// of Verilog-AMS.
    ///
    /// One variant, rather than one per form, so every continuous-domain
    /// consumer has exactly one arm to refuse. Semantic analysis stops these
    /// before any executable lowering runs, so nothing downstream of the
    /// analyzer ever observes one.
    Digital(DigitalExpr),
}

impl Expression {
    pub(crate) fn is_real_member(&self) -> bool {
        matches!(self, Self::Digital(DigitalExpr::IntegralCast(cast))
            if matches!(cast.target, IntegralCastTarget::RealMember))
    }

    pub fn span(&self) -> Span {
        match self {
            Expression::Number(n) => n.span,
            Expression::StringLit(s) => s.span,
            Expression::Identifier(i) => i.span,
            Expression::SystemFunction(s) => s.span,
            Expression::Binary(b) => b.span,
            Expression::Unary(u) => u.span,
            Expression::Conditional(c) => c.span,
            Expression::Call(c) => c.span,
            Expression::NullArgument(span) => *span,
            Expression::BranchAccess(b) => b.span(),
            Expression::ArrayAccess(a) => a.span,
            Expression::ArrayLiteral(a) => a.span,
            Expression::AnalogOperator(o) => o.span(),
            Expression::NoiseSource(n) => n.span(),
            Expression::Digital(d) => d.span(),
        }
    }
}

/// Expression forms belonging to the discrete half of Verilog-AMS.
#[derive(Debug, Clone)]
pub enum DigitalExpr {
    /// Four-state literal: `4'b10x1`, `8'hzF`, `'bx`.
    FourState(FourStateLit),
    /// Constant part-select of a vector: `bus[7:4]`.
    PartSelect(PartSelectExpr),
    /// Indexed part-select: `bus[base +: width]`, `bus[base -: width]`, also
    /// of an unpacked array element (IEEE 1364-2005 section 5.2.1).
    IndexedPartSelect(IndexedPartSelectExpr),
    /// Packed bit or constant part of an unpacked array element.
    ArraySelect(ArraySelectExpr),
    /// Bitwise XNOR: `a ~^ b`, `a ^~ b` (IEEE 1364-2005 section 5.1.9).
    ///
    /// Here rather than as a [`BinaryOp`] because the continuous half of the
    /// language has no XNOR: its bitwise operators run on machine integers and
    /// reach a bytecode instruction, a native x86-64 encoding, and a WebAssembly
    /// opcode, none of which has one. A [`BinaryOp`] variant would therefore
    /// have to be given a continuous-domain meaning in four backends to gain a
    /// discrete-domain one here, and the standard's own answer — `~(a ^ b)` — is
    /// already spellable there.
    Xnor(XnorExpr),
    /// Case equality: `a === b`, `a !== b` (section 5.1.8).
    CaseEquality(CaseEqualityExpr),
    /// Asymmetric SystemVerilog comparison, `==?` or `!=?`.
    WildcardEquality(CaseEqualityExpr),
    /// SystemVerilog set membership, `value inside {items}`.
    Inside(InsideExpr),
    /// Inclusive interval used only in a set or `case (...) inside`.
    ValueRange(ValueRangeExpr),
    /// A reduction operator: `&a`, `~&a`, `|a`, `~|a`, `^a`, `~^a` (section
    /// 5.1.10).
    Reduction(ReductionExpr),
    /// SystemVerilog integral type, size, or signing cast (IEEE 1800 section 6.24.1).
    IntegralCast(IntegralCastExpr),
    EnumStep(Box<EnumStepExpr>),
    /// Arithmetic right shift: `a >>> b` (section 5.1.12).
    ///
    /// Here rather than as a [`BinaryOp`] for the reason [`Self::Xnor`] gives.
    /// The continuous half of the language shifts machine integers through a
    /// bytecode instruction, a native encoding and a WebAssembly opcode; a
    /// [`BinaryOp`] variant would have to be given a meaning in each of those
    /// to gain a discrete-domain one here. There is no `<<<` variant, because
    /// section 5.1.12 makes `<<<` the same operation as `<<` and the lexer
    /// spells them one token.
    ArithmeticShiftRight(ArithmeticShiftExpr),
}

impl DigitalExpr {
    pub fn span(&self) -> Span {
        match self {
            Self::FourState(literal) => literal.span,
            Self::PartSelect(select) => select.span,
            Self::IndexedPartSelect(select) => select.span,
            Self::ArraySelect(select) => select.span,
            Self::Xnor(xnor) => xnor.span,
            Self::CaseEquality(equality) | Self::WildcardEquality(equality) => equality.span,
            Self::Inside(set) => set.span,
            Self::ValueRange(range) => range.span,
            Self::Reduction(reduction) => reduction.span,
            Self::IntegralCast(cast) => cast.span,
            Self::EnumStep(step) => step.span,
            Self::ArithmeticShiftRight(shift) => shift.span,
        }
    }

    /// Name of the construct, for diagnostics that must say what they refused.
    pub const fn construct(&self) -> &'static str {
        match self {
            Self::FourState(_) => "four-state literal",
            Self::PartSelect(_) => "part-select",
            Self::IndexedPartSelect(_) => "indexed part-select",
            Self::ArraySelect(_) => "array element or packed select",
            Self::Xnor(_) => "bitwise XNOR operator",
            Self::CaseEquality(_) => "case equality operator",
            Self::WildcardEquality(_) => "wildcard equality operator",
            Self::Inside(_) => "inside operator",
            Self::ValueRange(_) => "inside value range",
            Self::Reduction(_) => "reduction operator",
            Self::IntegralCast(_) => "integral cast",
            Self::EnumStep(_) => "enum step",
            Self::ArithmeticShiftRight(_) => "arithmetic right shift operator",
        }
    }

    /// [`Self::construct`] with its indefinite article, for prose.
    pub fn described(&self) -> String {
        let construct = self.construct();
        let article = if construct.starts_with(['a', 'e', 'i', 'o', 'u']) {
            "an"
        } else {
            "a"
        };
        format!("{article} {construct}")
    }

    /// Sub-expressions, so a generic expression walk can descend without
    /// knowing the discrete forms.
    pub fn children(&self) -> Vec<&Expression> {
        match self {
            Self::FourState(_) => Vec::new(),
            Self::PartSelect(select) => vec![&select.msb, &select.lsb],
            Self::IndexedPartSelect(select) => select.children(),
            Self::ArraySelect(select) => select.children(),
            Self::Xnor(xnor) => vec![&xnor.left, &xnor.right],
            Self::CaseEquality(equality) | Self::WildcardEquality(equality) => {
                vec![&equality.left, &equality.right]
            }
            Self::Inside(set) => std::iter::once(set.value.as_ref())
                .chain(&set.items)
                .collect(),
            Self::ValueRange(range) => range
                .lower
                .as_deref()
                .into_iter()
                .chain(range.upper.as_deref())
                .collect(),
            Self::Reduction(reduction) => vec![&reduction.operand],
            Self::EnumStep(step) => vec![&step.current, &step.count],
            Self::IntegralCast(cast) => match &cast.target {
                IntegralCastTarget::Width(width) => vec![width, &cast.operand],
                _ => vec![&cast.operand],
            },
            Self::ArithmeticShiftRight(shift) => vec![&shift.left, &shift.right],
        }
    }

    /// The signal this expression reads, when it names one.
    ///
    /// Named vector and array-element selections do. Operators name no signal of their own —
    /// whatever they read is in [`Self::children`], which is where a walk that
    /// wants every read has to look.
    pub fn base_name(&self) -> Option<&SmolStr> {
        match self {
            Self::FourState(_)
            | Self::Xnor(_)
            | Self::CaseEquality(_)
            | Self::WildcardEquality(_)
            | Self::Inside(_)
            | Self::ValueRange(_)
            | Self::Reduction(_)
            | Self::IntegralCast(_)
            | Self::EnumStep(_)
            | Self::ArithmeticShiftRight(_) => None,
            Self::PartSelect(select) => Some(&select.name),
            Self::IndexedPartSelect(select) => Some(&select.name),
            Self::ArraySelect(select) => Some(&select.name),
        }
    }
}

/// Bitwise XNOR: `a ~^ b` or `a ^~ b`.
#[derive(Debug, Clone)]
pub struct XnorExpr {
    pub left: Box<Expression>,
    pub right: Box<Expression>,
    pub span: Span,
}

/// Arithmetic right shift: `a >>> b`.
///
/// The left operand is context-determined and carries the result size; the
/// right is a number of positions and is self-determined, exactly as for `>>`
/// (IEEE 1364-2005 table 5-22). What differs is only the fill, and only when
/// the shift's own expression is signed.
#[derive(Debug, Clone)]
pub struct ArithmeticShiftExpr {
    pub left: Box<Expression>,
    pub right: Box<Expression>,
    pub span: Span,
}

/// SystemVerilog 11.4.13, a nonempty set of values or inclusive intervals.
#[derive(Debug, Clone)]
pub struct InsideExpr {
    pub value: Box<Expression>,
    pub items: Vec<Expression>,
    pub span: Span,
}

/// A missing endpoint is `$`, the open bound on that side.
#[derive(Debug, Clone)]
pub struct ValueRangeExpr {
    pub lower: Option<Box<Expression>>,
    pub upper: Option<Box<Expression>>,
    pub span: Span,
}

/// Operands shared by case equality and wildcard equality.
#[derive(Debug, Clone)]
pub struct CaseEqualityExpr {
    pub left: Box<Expression>,
    pub right: Box<Expression>,
    /// `true` for `!==` or `!=?`.
    pub negate: bool,
    pub span: Span,
}

/// A reduction operator applied to one operand.
#[derive(Debug, Clone)]
pub struct ReductionExpr {
    pub op: ReductionOp,
    pub operand: Box<Expression>,
    pub span: Span,
}

/// Which reduction operator, IEEE 1364-2005 section 5.1.10.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReductionOp {
    And,
    Nand,
    Or,
    Nor,
    Xor,
    Xnor,
}

impl ReductionOp {
    /// The operator as the source spells it.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::And => "&",
            Self::Nand => "~&",
            Self::Or => "|",
            Self::Nor => "~|",
            Self::Xor => "^",
            Self::Xnor => "~^",
        }
    }

    /// Whether the folded result is inverted on the way out.
    ///
    /// Section 4.1.10: "The reduction nand, reduction nor, and reduction xnor
    /// operators shall be computed as the reduction and, reduction or, and
    /// reduction xor operators, respectively, followed by inverting the
    /// single-bit result."
    pub const fn inverts(self) -> bool {
        matches!(self, Self::Nand | Self::Nor | Self::Xnor)
    }
}

/// A decoded four-state literal at a source position.
#[derive(Debug, Clone)]
pub struct FourStateLit {
    pub value: FourStateLiteral,
    pub span: Span,
}

/// Constant part-select: `name[msb:lsb]`.
#[derive(Debug, Clone)]
pub struct PartSelectExpr {
    pub name: SmolStr,
    pub msb: Box<Expression>,
    pub lsb: Box<Expression>,
    pub span: Span,
}

/// Indexed part-select `name[base +: width]` or `name[base -: width]`, with
/// the unpacked coordinates of an array element before it when the name is an
/// array: `mem[i][base +: width]` (IEEE 1364-2005 section 5.2.1).
///
/// The width is a positive constant; the base may vary at run time. `+:`
/// names `width` bits counting up in index from `base`, `-:` counting down.
#[derive(Debug, Clone)]
pub struct IndexedPartSelectExpr {
    pub name: SmolStr,
    /// Set during specialization if a subscript must stay within a packed field.
    pub member: Option<Box<IndexedPartMember>>,
    /// Unpacked coordinates before the select; empty for a vector.
    pub indices: Vec<Expression>,
    pub base: Box<Expression>,
    pub width: Box<Expression>,
    /// `+:` when true, `-:` when false.
    pub ascending: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct IndexedPartMember {
    pub bounds: (i64, i64),
    pub offset: IndexedPartOrigin,
    pub coerce: bool,
}

#[derive(Debug, Clone)]
pub enum IndexedPartOrigin {
    Fixed(u32),
    Dynamic {
        expr: Box<Expression>,
        field: Option<IndexedPartField>,
    },
}

/// A member of one record (zero stride) or a packed array of records.
#[derive(Debug, Clone, Copy)]
pub struct IndexedPartField {
    pub offset: u32,
    pub width: u32,
    pub stride: u32,
}

impl IndexedPartSelectExpr {
    pub(crate) fn dynamic_origin(&self) -> Option<&Expression> {
        match &self.member.as_deref()?.offset {
            IndexedPartOrigin::Dynamic { expr, .. } => Some(expr),
            IndexedPartOrigin::Fixed(_) => None,
        }
    }

    pub fn children(&self) -> Vec<&Expression> {
        let mut children: Vec<&Expression> = self.indices.iter().collect();
        children.extend(self.dynamic_origin());
        children.extend([self.base.as_ref(), self.width.as_ref()]);
        children
    }

    pub fn children_mut(&mut self) -> Vec<&mut Expression> {
        let mut children: Vec<&mut Expression> = self.indices.iter_mut().collect();
        if let Some(member) = self.member.as_deref_mut()
            && let IndexedPartOrigin::Dynamic { expr, .. } = &mut member.offset
        {
            children.push(expr.as_mut());
        }
        children.extend([self.base.as_mut(), self.width.as_mut()]);
        children
    }
}

/// The packed selection applied after choosing an unpacked array element.
#[derive(Debug, Clone)]
pub enum PackedSelect {
    Bit(Box<Expression>),
    Part {
        msb: Box<Expression>,
        lsb: Box<Expression>,
    },
}

/// Multiple subscripts, resolved against the declaration's unpacked rank.
/// The final bracket may select an unpacked element or packed bits.
#[derive(Debug, Clone)]
pub struct ArraySelectExpr {
    pub name: SmolStr,
    pub index: Box<Expression>,
    pub additional_indices: Vec<Expression>,
    pub select: PackedSelect,
    pub span: Span,
}

impl ArraySelectExpr {
    /// Resolve the brackets without confusing an unpacked coordinate with a bit.
    pub fn split(&self, rank: usize) -> Option<(Vec<&Expression>, Option<&PackedSelect>)> {
        let mut indices = vec![self.index.as_ref()];
        indices.extend(&self.additional_indices);
        if rank == indices.len() {
            Some((indices, Some(&self.select)))
        } else if rank == indices.len() + 1 {
            let PackedSelect::Bit(last) = &self.select else {
                return None;
            };
            indices.push(last);
            Some((indices, None))
        } else {
            None
        }
    }

    pub fn children(&self) -> Vec<&Expression> {
        let mut children = vec![self.index.as_ref()];
        children.extend(&self.additional_indices);
        match &self.select {
            PackedSelect::Bit(bit) => children.push(bit),
            PackedSelect::Part { msb, lsb } => children.extend([msb.as_ref(), lsb.as_ref()]),
        }
        children
    }
    pub fn children_mut(&mut self) -> Vec<&mut Expression> {
        let mut children = vec![self.index.as_mut()];
        children.extend(&mut self.additional_indices);
        match &mut self.select {
            PackedSelect::Bit(bit) => children.push(bit),
            PackedSelect::Part { msb, lsb } => children.extend([msb.as_mut(), lsb.as_mut()]),
        }
        children
    }
}

/// Number literal
#[derive(Debug, Clone)]
pub struct NumberLit {
    /// The numeric value
    pub value: f64,
    /// Raw text representation
    pub raw: SmolStr,
    /// Source span
    pub span: Span,
}

/// String literal
#[derive(Debug, Clone)]
pub struct StringLit {
    pub value: SmolStr,
    pub span: Span,
}

/// Identifier
#[derive(Debug, Clone)]
pub struct Identifier {
    pub name: SmolStr,
    pub span: Span,
}

/// System function call
#[derive(Debug, Clone)]
pub struct SystemFunction {
    /// Function name (with $ prefix)
    pub name: SmolStr,
    /// Arguments
    pub args: Vec<Expression>,
    /// Source span
    pub span: Span,
}

/// A SystemVerilog expression update. Keep the operand in the expression
/// tree for scope and sensitivity walks. As for the packed-index helpers,
/// the internal spelling cannot be lexed as a user system function.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExpressionStep {
    pub prefix: bool,
    pub increment: bool,
}

impl ExpressionStep {
    pub(crate) fn apply(self, operand: Expression, span: Span) -> Expression {
        let name = match (self.prefix, self.increment) {
            (true, true) => "$rspice pre ++",
            (true, false) => "$rspice pre --",
            (false, true) => "$rspice post ++",
            (false, false) => "$rspice post --",
        };
        Expression::SystemFunction(SystemFunction {
            name: name.into(),
            args: vec![operand],
            span,
        })
    }
}

impl SystemFunction {
    pub(crate) fn expression_step(&self) -> Option<ExpressionStep> {
        let (prefix, increment) = match self.name.as_str() {
            "$rspice pre ++" => (true, true),
            "$rspice pre --" => (true, false),
            "$rspice post ++" => (false, true),
            "$rspice post --" => (false, false),
            _ => return None,
        };
        Some(ExpressionStep { prefix, increment })
    }
}

/// Binary expression
#[derive(Debug, Clone)]
pub struct BinaryExpr {
    pub op: BinaryOp,
    pub left: Box<Expression>,
    pub right: Box<Expression>,
    pub span: Span,
}

/// Binary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    // Arithmetic
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    // Type-resolved signed integer arithmetic, inserted by semantic analysis.
    IntAdd,
    IntSub,
    IntMul,
    IntDiv,
    IntMod,
    IntPow,
    // Comparison
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    // Logical
    And,
    Or,
    // Bitwise
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// Internal AD operation: validate the left primal and return the right derivative.
    CheckedValue,
    /// Validate the left discrete-input validity flag and return the right numeric value.
    DiscreteValue,
}

impl BinaryOp {
    pub(crate) fn integer_arithmetic_from_name(
        name: &str,
    ) -> Option<crate::integer_runtime::IntegerArithmeticOperation> {
        use crate::integer_runtime::IntegerArithmeticOperation as Op;
        Some(match name {
            "IntAdd" => Op::Add,
            "IntSub" => Op::Sub,
            "IntMul" => Op::Mul,
            "IntDiv" => Op::Div,
            "IntMod" => Op::Mod,
            "IntPow" => Op::Pow,
            _ => return None,
        })
    }

    pub(crate) fn integer_arithmetic(
        self,
    ) -> Option<crate::integer_runtime::IntegerArithmeticOperation> {
        use crate::integer_runtime::IntegerArithmeticOperation as Op;
        Some(match self {
            Self::IntAdd => Op::Add,
            Self::IntSub => Op::Sub,
            Self::IntMul => Op::Mul,
            Self::IntDiv => Op::Div,
            Self::IntMod => Op::Mod,
            Self::IntPow => Op::Pow,
            _ => return None,
        })
    }
}

/// Unary expression
#[derive(Debug, Clone)]
pub struct UnaryExpr {
    pub op: UnaryOp,
    pub operand: Box<Expression>,
    pub span: Span,
}

/// Unary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// Internal checked conversion from an authored array coordinate to its offset.
    ArrayIndex {
        lower: i64,
        len: u32,
    },
    /// Compiler-inserted assignment conversion; never parsed as an operator.
    ToInteger,
    /// Compiler-inserted numeric assignment conversion to real.
    ToReal,
    Neg,    // -
    Pos,    // +
    Not,    // !
    BitNot, // ~
}

/// Conditional expression
///
/// A right-nested chain `a ? x : b ? y : c` is one `ConditionalExpr` per arm,
/// each holding the next in `else_expr`. Such a chain has no length limit, so
/// whatever walks one walks it in a loop: [`Self::chain`], and this type's `Clone` and `Drop`.
#[derive(Debug)]
pub struct ConditionalExpr {
    pub condition: Box<Expression>,
    pub then_expr: Box<Expression>,
    pub else_expr: Box<Expression>,
    pub span: Span,
}

impl ConditionalExpr {
    /// The arms of the right-nested chain this conditional starts, outermost
    /// first, and the expression its last else-branch holds.
    pub fn chain(&self) -> (Vec<&ConditionalExpr>, &Expression) {
        let mut arms = vec![self];
        let mut tail = &*self.else_expr;
        while let Expression::Conditional(next) = tail {
            arms.push(next);
            tail = &next.else_expr;
        }
        (arms, tail)
    }

    /// Every operand of the chain this conditional starts, in source order:
    /// each arm's condition and then-branch, then the last else-branch.
    pub fn operands(&self) -> impl Iterator<Item = &Expression> {
        let (arms, tail) = self.chain();
        arms.into_iter()
            .flat_map(|arm| [&*arm.condition, &*arm.then_expr])
            .chain(std::iter::once(tail))
    }

    /// The right-nested chain of `arms`, each `(condition, then-branch,
    /// span)`, outermost first, whose last else-branch is `tail`; `tail`
    /// itself when there are no arms.
    pub fn from_arms(
        arms: impl DoubleEndedIterator<Item = (Expression, Expression, Span)>,
        tail: Expression,
    ) -> Expression {
        arms.rev()
            .fold(tail, |else_expr, (condition, then_expr, span)| {
                Expression::Conditional(Self {
                    condition: Box::new(condition),
                    then_expr: Box::new(then_expr),
                    else_expr: Box::new(else_expr),
                    span,
                })
            })
    }

    /// Rebuild the chain this conditional starts with every operand passed
    /// through `map`, in source order; the first error stops the walk.
    pub fn try_map<E>(
        &self,
        mut map: impl FnMut(&Expression) -> Result<Expression, E>,
    ) -> Result<Expression, E> {
        let (arms, tail) = self.chain();
        let mut mapped = Vec::with_capacity(arms.len());
        for arm in arms {
            mapped.push((map(&arm.condition)?, map(&arm.then_expr)?, arm.span));
        }
        Ok(Self::from_arms(mapped.into_iter(), map(tail)?))
    }
}

impl Clone for ConditionalExpr {
    fn clone(&self) -> Self {
        let (arms, tail) = self.chain();
        let else_expr = Self::from_arms(
            arms[1..].iter().map(|arm| {
                let condition = (*arm.condition).clone();
                (condition, (*arm.then_expr).clone(), arm.span)
            }),
            tail.clone(),
        );
        Self {
            condition: self.condition.clone(),
            then_expr: self.then_expr.clone(),
            else_expr: Box::new(else_expr),
            span: self.span,
        }
    }
}

impl Drop for ConditionalExpr {
    fn drop(&mut self) {
        // Unlink the chain one arm at a time, so dropping it never recurses
        // down its else-branches.
        let placeholder = Expression::NullArgument(self.span);
        let mut next = std::mem::replace(&mut *self.else_expr, placeholder);
        while let Expression::Conditional(mut arm) = next {
            next = std::mem::replace(&mut *arm.else_expr, Expression::NullArgument(arm.span));
        }
    }
}

/// Function call expression
#[derive(Debug, Clone)]
pub struct CallExpr {
    /// The declaring scope has resolved this call to a built-in. Imported
    /// function bodies must not capture a caller's same-named user function.
    pub resolved_builtin: bool,
    pub name: SmolStr,
    pub args: Vec<Expression>,
    pub span: Span,
}

/// Array access expression
#[derive(Debug, Clone)]
pub struct ArrayAccessExpr {
    /// Compiler-normalized multidimensional coordinate; source reads leave this false.
    pub normalized: bool,
    /// Compiler-generated packed read. Source parsing leaves this empty.
    pub packed: Option<PackedArrayIndex>,
    pub array: SmolStr,
    /// Paired availability array for a numeric discrete read; shares this index.
    pub discrete_validity: Option<SmolStr>,
    pub index: Box<Expression>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct PackedArrayIndex {
    pub bit: Box<Expression>,
    pub layout: rspice_veriloga_runtime::array_index::PackedArrayLayout,
}

impl ArrayAccessExpr {
    pub fn children(&self) -> impl Iterator<Item = &Expression> {
        std::iter::once(self.index.as_ref())
            .chain(self.packed.iter().map(|packed| packed.bit.as_ref()))
    }

    pub fn children_mut(&mut self) -> impl Iterator<Item = &mut Expression> {
        std::iter::once(self.index.as_mut())
            .chain(self.packed.iter_mut().map(|packed| packed.bit.as_mut()))
    }
}

/// One item inside a concatenation or assignment pattern.
///
/// Replication remains recursive in the syntax tree.  The parser must never
/// expand the repeat count because it is an expression and because even a
/// constant count can exceed every practical compiler work budget.
#[derive(Debug, Clone)]
pub enum ArrayLiteralElement {
    /// An ordinary expression item.
    Value(Expression),
    /// A Verilog replication item such as `4{value}`.
    Replication(ReplicationExpr),
}

impl ArrayLiteralElement {
    pub fn span(&self) -> Span {
        match self {
            Self::Value(expression) => expression.span(),
            Self::Replication(replication) => replication.span,
        }
    }

    /// Return the first retained replication at or below this item.
    pub fn first_replication(&self) -> Option<&ReplicationExpr> {
        match self {
            Self::Value(Expression::ArrayLiteral(array)) => array.first_replication(),
            Self::Value(_) => None,
            Self::Replication(replication) => Some(replication),
        }
    }
}

/// Recursive replication item: `count{element, ...}`.
#[derive(Debug, Clone)]
pub struct ReplicationExpr {
    pub count: Box<Expression>,
    pub elements: Vec<ArrayLiteralElement>,
    pub span: Span,
}

/// Array/concatenation literal expression: `{a, b, c}` or `'{a, b, c}`.
#[derive(Debug, Clone)]
pub struct ArrayLiteralExpr {
    pub elements: Vec<ArrayLiteralElement>,
    /// Field keys in source order for a named struct or union pattern.
    pub keys: Option<Box<[SmolStr]>>,
    /// True for the Verilog-AMS assignment-pattern opener `'{`, and for a
    /// brace list read as an unpacked array's value; false for an ordinary
    /// concatenation `{`.
    pub assignment_pattern: bool,
    pub span: Span,
}

impl ArrayLiteralExpr {
    /// Return the first recursive replication without expanding it.
    pub fn first_replication(&self) -> Option<&ReplicationExpr> {
        self.elements
            .iter()
            .find_map(ArrayLiteralElement::first_replication)
    }

    /// Read this list as the value of an unpacked array of `rank` dimensions:
    /// a brace list `{...}` there means what `'{...}` means. Verilog-AMS
    /// before 2.3 had no other spelling, Spectre still accepts it, and
    /// SystemVerilog calls it an unpacked array concatenation. A nested list
    /// is a row, down to the array's last dimension.
    pub fn read_as_unpacked_array(&mut self, rank: usize) {
        if rank == 0 {
            return;
        }
        self.assignment_pattern = true;
        for element in &mut self.elements {
            element.read_as_unpacked_rows(rank - 1);
        }
    }
}

impl ArrayLiteralElement {
    fn read_as_unpacked_rows(&mut self, rank: usize) {
        match self {
            Self::Value(Expression::ArrayLiteral(row)) => row.read_as_unpacked_array(rank),
            Self::Value(_) => {}
            // A replicated row sits at the level of the list that holds it.
            Self::Replication(replication) => {
                for element in &mut replication.elements {
                    element.read_as_unpacked_rows(rank);
                }
            }
        }
    }
}

impl Expression {
    /// This expression as the value of an unpacked array of `rank`
    /// dimensions; see [`ArrayLiteralExpr::read_as_unpacked_array`].
    pub fn into_unpacked_array_value(mut self, rank: usize) -> Self {
        if let Self::ArrayLiteral(literal) = &mut self {
            literal.read_as_unpacked_array(rank);
        }
        self
    }
}

/// Analog operator
#[derive(Debug, Clone)]
pub enum AnalogOperator {
    /// Stateful Newton limiter. This internal form is produced by semantic
    /// lowering for named `$limit` calls; the parser never constructs it.
    Limit {
        /// Raw proposed value at the call site.
        proposed: Box<Expression>,
        /// Inlined limiter function body. Its implicit arguments are carried
        /// by `LimiterArgument` nodes so they cannot collide with source names.
        candidate: Box<Expression>,
        /// Xyce typed-limiter polarity metadata. `None` is the untyped ABI.
        type_metadata: Option<Box<Expression>>,
        /// Canonical selector retained for diagnostics and artifacts.
        selector: SmolStr,
        span: Span,
    },
    /// Implicit argument inside the inlined body of a named limiter.
    LimiterArgument {
        argument: LimiterArgument,
        span: Span,
    },
}

impl AnalogOperator {
    pub fn span(&self) -> Span {
        match self {
            AnalogOperator::Limit { span, .. } | AnalogOperator::LimiterArgument { span, .. } => {
                *span
            }
        }
    }
}

/// Implicit named-`$limit` function inputs supplied by the simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimiterArgument {
    Proposed,
    Previous,
}

/// Noise source
#[derive(Debug, Clone)]
pub enum NoiseSource {
    /// White noise: white_noise(pwr, name)
    White {
        /// Dense identity assigned by semantic lowering. Parsed ASTs carry
        /// `None`; every executable analyzed module carries `Some`.
        process_id: Option<u32>,
        power: Box<Expression>,
        name: Option<SmolStr>,
        span: Span,
    },
    /// Flicker noise: flicker_noise(pwr, exp, name)
    Flicker {
        process_id: Option<u32>,
        power: Box<Expression>,
        exponent: Box<Expression>,
        name: Option<SmolStr>,
        span: Span,
    },
    /// Noise table: noise_table(vector, name)
    Table {
        process_id: Option<u32>,
        data: Vec<Expression>,
        /// `true` for `noise_table_log`, `false` for `noise_table`.
        log_interp: bool,
        name: Option<SmolStr>,
        span: Span,
    },
}

impl NoiseSource {
    pub fn span(&self) -> Span {
        match self {
            NoiseSource::White { span, .. }
            | NoiseSource::Flicker { span, .. }
            | NoiseSource::Table { span, .. } => *span,
        }
    }
}

/// Discipline definition
#[derive(Debug, Clone)]
pub struct DisciplineDef {
    pub name: SmolStr,
    pub potential: Option<SmolStr>,
    pub flow: Option<SmolStr>,
    pub domain: Option<DomainKind>,
    /// `potential.abstol = 1e-9;`: attributes of a bound nature the
    /// discipline overrides (LRM 2.4 section 3.6.2.5).
    pub overrides: Vec<NatureOverride>,
    pub span: Span,
}

/// One attribute a discipline overrides on the nature it binds.
#[derive(Debug, Clone)]
pub struct NatureOverride {
    /// The flow nature's attribute, else the potential nature's.
    pub flow: bool,
    pub attribute: SmolStr,
    pub value: Expression,
    pub span: Span,
}

/// The internal call `net.potential.abstol` parses to (LRM 2.4 section
/// 5.5.3): the net, `"potential"` or `"flow"`, and the attribute's name.
pub(crate) const NATURE_ATTRIBUTE_REFERENCE: &str = "$rspice_nature_attribute";

/// The internal call `s.len()` and `s.substr(i, j)` parse to (IEEE
/// 1800-2017 section 6.16): the string, the method's name, its arguments.
pub(crate) const STRING_METHOD: &str = "$rspice_string_method";

/// Domain kind
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainKind {
    Continuous,
    Discrete,
}

/// Nature definition
#[derive(Debug, Clone)]
pub struct NatureDef {
    pub name: SmolStr,
    pub base: Option<SmolStr>,
    pub access: Option<SmolStr>,
    pub units: Option<SmolStr>,
    pub abstol: Option<Expression>,
    pub idt_nature: Option<SmolStr>,
    pub ddt_nature: Option<SmolStr>,
    /// Attributes beyond the predefined ones (`maxval = 1e4;`), which LRM
    /// 2.4 section 3.6.1 lets a nature declare.
    pub attributes: Vec<(SmolStr, Expression)>,
    pub span: Span,
}

/// Paramset definition
#[derive(Debug, Clone)]
pub struct ParamSetDef {
    pub name: SmolStr,
    pub module: SmolStr,
    pub parameters: Vec<ParameterDecl>,
    pub span: Span,
}

/// Module instance
/// IEEE 1800-2017 23.11. Resolve paths on specialized occurrences,
/// without changing the source shared by every instance of a module.
#[derive(Debug, Clone)]
pub(crate) struct BindDirective {
    pub owner: Option<SmolStr>,
    pub target: SmolStr,
    pub instances: Vec<(SmolStr, Span)>,
    pub checker: ModuleInstance,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ModuleInstance {
    pub module: SmolStr,
    pub(crate) type_arguments: Vec<(SmolStr, SvTypeSpec)>,
    pub name: SmolStr,
    pub connections: Vec<Connection>,
    pub parameters: Vec<ParameterOverride>,
    pub span: Span,
    /// Set when the instance is declared as, or is one element of, an array
    /// of instances (IEEE 1364-2005 section 12.1.2).
    pub(crate) array: Option<InstanceArray>,
}

/// An array of instances (IEEE 1364-2005 section 12.1.2).
#[derive(Debug, Clone)]
pub(crate) enum InstanceArray {
    /// `u[left:right]` as written. Generate expansion replaces the instance
    /// with one instance per element once the bounds are constant.
    Range {
        left: Box<Expression>,
        right: Box<Expression>,
        by_size: bool,
    },
    /// One element, `position` counting from the left bound, of `count`.
    /// Its connections are still the array's own; elaboration takes this
    /// element's slice of each, by section 12.1.3, once port widths are known.
    Element { position: u32, count: u32 },
}

/// One `hierarchical_parameter_identifier = constant_expression` of a
/// `defparam` (IEEE 1364-2005 section 12.2.1). `path` ends with the
/// parameter's name; every name before it is an instance.
#[derive(Debug, Clone)]
pub(crate) struct DefparamAssignment {
    /// Indices remain expressions until generate expansion binds genvars.
    pub indices: Vec<(usize, Expression)>,
    pub origin: Option<Vec<HierarchicalScopeKey>>,
    pub path: Vec<(SmolStr, Span)>,
    pub value: Expression,
    pub span: Span,
}

impl DefparamAssignment {
    /// The target as written, `u1.l.P`.
    pub(crate) fn target(&self) -> String {
        self.path
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(".")
    }
}

/// Parameter override on a module instance. `name == None` is an ordered
/// override; named and ordered overrides are retained distinctly so later
/// elaboration never has to reconstruct source intent from a synthetic name.
#[derive(Debug, Clone)]
pub struct ParameterOverride {
    pub name: Option<SmolStr>,
    /// An unambiguous built-in data type. An identifier is disambiguated
    /// only once the child module's parameter declarations are available.
    pub data_type: Option<Box<SvTypeSpec>>,
    pub value: Expression,
    pub span: Span,
}

/// Authored named connection form. Implicit connections are resolved only
/// after the child has been specialized, and never declare implicit nets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedPortSyntax {
    Explicit,
    Implicit,
    Wildcard,
}

pub(crate) type ModportInputs = std::collections::BTreeMap<SmolStr, SmolStr>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModportMember {
    Clocking,
    Signal(PortDirection),
}
pub(crate) type Modports =
    std::collections::BTreeMap<SmolStr, std::collections::BTreeMap<SmolStr, (ModportMember, Span)>>;

/// A reference to an interface instance. `position` counts all the authored
/// ports, including ordinary terminals. A generic port has no named type.
#[derive(Debug, Clone)]
pub(crate) struct InterfacePort {
    pub dimension: Option<Box<ArrayDimension>>,
    pub position: usize,
    pub name: SmolStr,
    pub interface: Option<SmolStr>,
    pub modport: Option<SmolStr>,
    pub span: Span,
}

/// Port connection
#[derive(Debug, Clone)]
pub enum Connection {
    /// Ordered connection. `None` retains an explicitly unconnected port.
    Ordered {
        signal: Option<Expression>,
        span: Span,
    },
    /// Named connection. A wildcard has no individual port name.
    Named {
        syntax: NamedPortSyntax,
        port: SmolStr,
        /// Only explicit connections carry expressions. `.port()` has none.
        signal: Option<Expression>,
        span: Span,
    },
}

/// Function definition
#[derive(Debug, Clone)]
pub struct FunctionDef {
    pub name: SmolStr,
    pub return_type: VarType,
    pub params: Vec<FunctionParam>,
    /// Both parameter and localparam declarations are read-only here.
    pub localparams: Vec<ParameterDecl>,
    /// Function-local variable declarations
    pub locals: Vec<VariableDecl>,
    pub body: AnalogBlock,
    pub span: Span,
}

/// Function parameter
#[derive(Debug, Clone)]
pub struct FunctionParam {
    pub name: SmolStr,
    pub param_type: VarType,
    pub direction: ParamDirection,
    /// The unpacked axes of an array argument; empty for a single value.
    pub dimensions: Vec<ArrayDimension>,
    /// The direction line's own range when the type line gives one too. Both
    /// must resolve to the same bounds.
    pub direction_dimensions: Vec<ArrayDimension>,
    pub span: Span,
}

/// Parameter direction for functions
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamDirection {
    Input,
    Output,
    Inout,
}

/// Attribute
#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: SmolStr,
    pub value: Option<Expression>,
    pub span: Span,
}

impl Attribute {
    /// The value as text, when it is a string or a bare identifier:
    /// `(* supplySensitivity = "vdd" *)` and `(* supplySensitivity = vdd *)`
    /// both read `vdd`.
    pub fn text_value(&self) -> Option<&str> {
        match self.value.as_ref()? {
            Expression::StringLit(literal) => Some(literal.value.as_str()),
            Expression::Identifier(identifier) => Some(identifier.name.as_str()),
            _ => None,
        }
    }
}

// ============================================================================
// Discrete-domain (IEEE 1364-2005) syntax tree
// ============================================================================
//
// Verilog-AMS is a superset of Verilog, so these nodes live in the same tree
// as the analog ones and are produced by the same parser. Three properties are
// deliberate, because the process IR that consumes them must not have to
// re-parse or re-infer anything:
//
//  1. **Source-faithful.** `always @(posedge clk) q <= d;` is a process whose
//     body is a timing-controlled statement — not a desugared analog event,
//     not a hoisted sensitivity list with the control removed. The suspension
//     points a process IR needs are exactly the `@`/`#` nodes the author
//     wrote, in the positions the author wrote them.
//  2. **Identified.** Every process carries a [`DigitalProcessId`], assigned
//     in module declaration order at parse time and stable for the life of the
//     module. A later pass names a process by its id rather than by its index
//     in a vector it does not own.
//  3. **Derivable, not duplicated.** Sensitivity is not stored twice.
//     [`DigitalProcess::event_control`] reads it back off the body when the
//     process opens with one, which is the only shape from which a static
//     sensitivity list is meaningful.
//
// Nothing here shares a node with the analog event grammar
// ([`EventExpr`]). An analog `@(cross(...))` lowers to a continuous-time
// guard that is evaluated on every Newton iteration; a digital `@(posedge c)`
// suspends a process until an edge occurs. Giving them one node would put two
// unrelated execution models behind one `match`.

/// Signedness qualifier on a net, variable, or port declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Signedness {
    #[default]
    Unsigned,
    Signed,
}

impl Signedness {
    pub const fn is_signed(self) -> bool {
        matches!(self, Self::Signed)
    }
}

/// Packed vector range `[msb:lsb]`.
///
/// Both bounds are retained as written. IEEE 1364-2005 section 5.2.1 permits
/// either direction (`[7:0]` and `[0:7]` are both legal and are not the same
/// declaration), so normalizing to an ascending pair here would discard the
/// author's bit ordering.
#[derive(Debug, Clone)]
pub struct VectorRange {
    pub msb: Expression,
    pub lsb: Expression,
    pub span: Span,
}

/// One name in a discrete-domain declaration.
#[derive(Debug, Clone)]
pub struct DigitalDeclItem {
    pub name: SmolStr,
    /// Unpacked (memory) dimensions: `reg [7:0] mem [0:255];`
    pub dimensions: Vec<ArrayDimension>,
    /// Declaration-site initializer, as in `wire w = a & b;`.
    pub init: Option<Expression>,
    pub span: Span,
}

/// How a net with more than one driver combines their contributions.
///
/// Verilog-AMS LRM 2.4 section 6.5.3 says of a real-valued net that "there can
/// be a maximum of one driver of a real-valued net", and section 3.7 gives no
/// resolution function for one — the LRM has none to give. So [`Self::Single`]
/// is the standard's own reading and the only one a `wreal` declaration
/// selects: a second driver on such a net is refused rather than combined.
///
/// The other four spellings are **not** Accellera's. `wrealsum`, `wrealavg`,
/// `wrealmin` and `wrealmax` are the de facto real-number-modelling extension
/// that Cadence AMS Designer introduced and that RNM libraries are written
/// against; RSpice implements them under those names, opt-in at the
/// declaration, so that a design which asks for a resolution gets the one it
/// named and a design which does not gets the LRM's refusal. Nothing here is
/// reached by writing `wreal`.
///
/// The spelling mechanism is the **net type keyword**, and only that. The
/// alternative — selecting a resolution through a discipline attribute — is
/// refused by name at the declaration, because a design that could say the same
/// thing two ways can say two different things in one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrealResolution {
    /// `wreal`: one driver, per LRM 2.4 section 6.5.3.
    Single,
    /// `wrealsum`: the sum of every driver's contribution.
    Sum,
    /// `wrealavg`: the sum divided by the number of drivers the net has.
    Average,
    /// `wrealmin`: the least contribution.
    Minimum,
    /// `wrealmax`: the greatest contribution.
    Maximum,
    /// `wreal4state`: numbers, unknown and high impedance.
    FourState,
}

impl WrealResolution {
    /// The net-type keyword that selects this resolution.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Single => "wreal",
            Self::Sum => "wrealsum",
            Self::Average => "wrealavg",
            Self::Minimum => "wrealmin",
            Self::Maximum => "wrealmax",
            Self::FourState => "wreal4state",
        }
    }

    /// The resolution a net-type keyword names, if it names one.
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        Some(match keyword {
            "wreal" => Self::Single,
            "wrealsum" => Self::Sum,
            "wrealavg" => Self::Average,
            "wrealmin" => Self::Minimum,
            "wrealmax" => Self::Maximum,
            "wreal4state" => Self::FourState,
            _ => return None,
        })
    }
}

/// Net type keyword.
///
/// `wire` / `tri` and the other IEEE 1364-2005 section 4.6 net types;
/// [`Self::Wreal`] is Verilog-AMS LRM 2.4 section 3.7's real net.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalNetKind {
    /// These spellings have separate discipline defaults. Resolution uses
    /// their equivalent wire types once the declaration has been read.
    Tri,
    Triand,
    Trior,
    /// `trireg` (section 4.6.3): a charge storage net, with its charge
    /// strength (section 4.4.1) and its charge decay time (section 7.14.2).
    Trireg {
        charge: crate::canonical_ir::digital::DigitalStrengthLevel,
        decay: Option<ChargeDecay>,
    },
    Wire,
    /// `wand` / `triand`.
    Wand,
    /// `wor` / `trior`.
    Wor,
    Tri0,
    Tri1,
    Supply0,
    Supply1,
    /// `uwire`: a wire that admits one driver (section 4.6.2).
    Uwire,
    /// A real-valued net: `wreal`, and the four resolved spellings.
    Wreal(WrealResolution),
    /// A net of a SystemVerilog user-defined nettype (IEEE 1800-2017
    /// section 6.6.7): `rnet y;` after `nettype real rnet;`. The nettype it
    /// names is the declaration's [`DigitalNetDecl::nettype`].
    ///
    /// The type is bound before elaboration. An alias keeps the position of
    /// the original declaration in the expanded compilation unit.
    Nettype {
        declaration: u32,
        integral: Option<SvIntegralType>,
        /// The nettype's resolution function, as an index into the module's
        /// [`Module::resolution_functions`]; filled in by the package pass,
        /// which binds the `with` clause and follows the nettype's aliases.
        /// `None` for a nettype without one, whose nets take one driver.
        resolution: Option<u32>,
    },
}

impl DigitalNetKind {
    pub(crate) const fn resolved_kind(self) -> Self {
        match self {
            Self::Tri => Self::Wire,
            Self::Triand => Self::Wand,
            Self::Trior => Self::Wor,
            _ => self,
        }
    }
    pub(crate) const UNBOUND_NETTYPE: Self = Self::Nettype {
        declaration: u32::MAX,
        integral: None,
        resolution: None,
    };

    pub(crate) fn bound_nettype(self) -> bool {
        self.user_declaration().is_some() && self != Self::UNBOUND_NETTYPE
    }

    pub(crate) const fn user_declaration(self) -> Option<u32> {
        match self {
            Self::Nettype { declaration, .. } => Some(declaration),
            _ => None,
        }
    }

    /// Default type of an implicit net. A charge storage net with no
    /// declaration has the ordinary medium charge strength and no decay.
    pub(crate) fn implicit_type(keyword: &str) -> Option<Self> {
        match keyword {
            "trireg" => Some(Self::Trireg {
                charge: crate::canonical_ir::digital::DigitalStrengthLevel::Medium,
                decay: None,
            }),
            "supply0" | "supply1" => None,
            _ => Self::from_keyword(keyword),
        }
    }

    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Tri => "tri",
            Self::Triand => "triand",
            Self::Trior => "trior",
            Self::Wire => "wire",
            Self::Wand => "wand",
            Self::Wor => "wor",
            Self::Tri0 => "tri0",
            Self::Tri1 => "tri1",
            Self::Supply0 => "supply0",
            Self::Supply1 => "supply1",
            Self::Uwire => "uwire",
            Self::Trireg { .. } => "trireg",
            Self::Wreal(resolution) => resolution.keyword(),
            Self::Nettype { .. } => "nettype",
        }
    }

    /// The four-state net type a net-type keyword names, if it names one.
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        Some(match keyword {
            "wire" => Self::Wire,
            "wand" => Self::Wand,
            "wor" => Self::Wor,
            "tri" => Self::Tri,
            "triand" => Self::Triand,
            "trior" => Self::Trior,
            "tri0" => Self::Tri0,
            "tri1" => Self::Tri1,
            "supply0" => Self::Supply0,
            "supply1" => Self::Supply1,
            "uwire" => Self::Uwire,
            _ => return None,
        })
    }

    /// Whether the net carries a real value rather than four-state bits.
    pub const fn is_real(self) -> bool {
        matches!(self, Self::Wreal(_) | Self::Nettype { integral: None, .. })
    }

    /// How the net combines its drivers, for a real net.
    ///
    /// A nettype net with a resolution function has no answer here: its
    /// drivers are combined by the author's function, which no
    /// [`WrealResolution`] names. Ask [`Self::nettype_resolution`] for it.
    pub const fn resolution(self) -> Option<WrealResolution> {
        match self {
            Self::Wreal(resolution) => Some(resolution),
            // One driver, as section 6.6.7 gives a nettype with no
            // resolution function.
            Self::Nettype {
                integral: None,
                resolution: None,
                ..
            } => Some(WrealResolution::Single),
            _ => None,
        }
    }

    /// The resolution function of a nettype net, by its index in the
    /// module's [`Module::resolution_functions`].
    pub const fn nettype_resolution(self) -> Option<u32> {
        match self {
            Self::Nettype { resolution, .. } => resolution,
            _ => None,
        }
    }
}

/// A `trireg`'s charge decay time (IEEE 1364-2005 section 7.14.2), the third
/// delay of its declaration, in its module's time units. Kept as the bits of
/// the number so that the net kind stays `Copy` and `Eq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChargeDecay(u64);

impl ChargeDecay {
    /// A decay time, if it is a positive finite number of units.
    pub fn new(units: f64) -> Option<Self> {
        (units.is_finite() && units > 0.0).then(|| Self(units.to_bits()))
    }

    pub const fn units(self) -> f64 {
        f64::from_bits(self.0)
    }
}

/// `wire [msb:lsb] a, b;`
#[derive(Debug, Clone)]
pub struct DigitalNetDecl {
    pub kind: DigitalNetKind,
    pub signedness: Signedness,
    pub range: Option<VectorRange>,
    pub items: Vec<DigitalDeclItem>,
    /// The nettype a [`DigitalNetKind::Nettype`] declaration names.
    pub nettype: Option<TypeRef>,
    pub span: Span,
}

/// Variable type keyword for a discrete-domain variable declaration.
///
/// Module-level numeric declarations retain their [`VariableDecl`] syntax;
/// ownership analysis selects their discrete storage kind when a process writes
/// them. An integer has the implicit signed range [31:0].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalVariableKind {
    Reg,
    Integral(SvIntegralType),
    Integer,
    /// `real`, as a variable of the *discrete* domain.
    ///
    /// The same keyword the continuous domain declares its variables with, and
    /// deliberately the same keyword: IEEE 1364-2005 section 3.9 defines one
    /// `real` variable type, and Verilog-AMS does not fork it. What differs is
    /// which half of the language owns the storage, which is a question about
    /// the module rather than about the declaration — see the ownership rule in
    /// [`crate::canonical_ir::digital_lower`].
    ///
    /// A declaration reaches this kind two ways: an `output real` port, where
    /// the discrete domain is what the port grammar was asking for, and a
    /// module-level `real` promoted out of the continuous domain because a
    /// process writes it and nothing analog can.
    Real,
    /// A named event (IEEE 1364-2005 section 9.7.3). It carries no value an
    /// expression can read; its storage is one bit that `->` toggles, so a
    /// trigger is a change every `@event` waiter sees.
    Event,
}

impl DigitalVariableKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Reg => "reg",
            Self::Integral(ty) => ty.keyword(),
            Self::Integer => "integer",
            Self::Real => "real",
            Self::Event => "event",
        }
    }

    pub const fn is_two_state(self) -> bool {
        matches!(self, Self::Integral(ty) if ty.is_two_state())
    }

    /// Whether the variable carries a real rather than four-state bits.
    pub const fn is_real(self) -> bool {
        matches!(self, Self::Real)
    }
}

/// Integral data type of a SystemVerilog declaration. The type fixes the
/// value domain and defaults. Signing and packed dimensions are properties
/// of the declaration after overrides, independent of storage and lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvIntegralType {
    Logic,
    Bit,
    Byte,
    ShortInt,
    Int,
    LongInt,
}

impl SvIntegralType {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Logic => "logic",
            Self::Bit => "bit",
            Self::Byte => "byte",
            Self::ShortInt => "shortint",
            Self::Int => "int",
            Self::LongInt => "longint",
        }
    }

    pub const fn is_two_state(self) -> bool {
        !matches!(self, Self::Logic)
    }

    /// Atoms are signed by default and do not allow a packed range.
    pub const fn atom_width(self) -> Option<u32> {
        match self {
            Self::Bit | Self::Logic => None,
            Self::Byte => Some(8),
            Self::ShortInt => Some(16),
            Self::Int => Some(32),
            Self::LongInt => Some(64),
        }
    }
}

/// A bound next or prev call. The surrounding cast retains the nominal
/// enum type. The two expression operands are evaluated just once.
#[derive(Debug, Clone)]
pub struct EnumStepExpr {
    pub current: Expression,
    pub count: Expression,
    pub previous: bool,
    pub table: std::sync::Arc<crate::canonical_ir::digital_value::EnumTable>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct IntegralCastExpr {
    pub target: IntegralCastTarget,
    /// Optional override on a built-in data type, e.g. `byte unsigned`.
    pub signing: Option<Signedness>,
    pub operand: Box<Expression>,
    pub span: Span,
}

impl IntegralCastExpr {
    /// A bare name before the quote can also be an integer size expression.
    /// Resolve just the type name, leaving the operand in normal value scope.
    pub(crate) fn type_name(&self, types: Option<&SvTypes>) -> Option<&Identifier> {
        let IntegralCastTarget::Width(expr) = &self.target else {
            return None;
        };
        let Expression::Identifier(id) = expr.as_ref() else {
            return None;
        };
        types?.aliases.contains_key(&id.name).then_some(id)
    }
}

#[derive(Debug, Clone)]
pub enum IntegralCastTarget {
    Integral(SvIntegralType),
    Integer,
    Time,
    /// Keep the operand's width and bit pattern.
    Signing(bool),
    /// Read one element of a packed two-state array, retaining its full width.
    TwoStateElement,
    /// A member read retains the signedness of its declaration after
    /// flattening to an unsigned slice. The selected storage is writable.
    SignedMember,
    /// A real field viewed through its writable IEEE 754 storage.
    RealMember,
    /// Assignment to an integral field accepts a real operand and rounds
    /// directly to the field's width before any two-state conversion.
    RecordField {
        width: u32,
        signed: bool,
        two_state: bool,
    },
    /// A constant positive size. Keep the operand's signedness.
    Width(Box<Expression>),
}

impl IntegralCastTarget {
    pub(crate) fn is_storage_view(&self) -> bool {
        matches!(
            self,
            Self::TwoStateElement | Self::SignedMember | Self::RealMember
        )
    }

    pub(crate) fn apply(self, value: Expression) -> Expression {
        Expression::Digital(DigitalExpr::IntegralCast(IntegralCastExpr {
            target: self,
            span: value.span(),
            signing: None,
            operand: Box::new(value),
        }))
    }
}

/// When the declaration initializer of a read-only variable runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstLifetime {
    Static,
    Automatic,
}

#[derive(Debug, Clone)]
pub struct DigitalVariableDecl {
    /// Inner packed axes of a procedural local, until its lexical scope is bound.
    pub local_packed: Option<std::sync::Arc<[VectorRange]>>,
    /// A const variable accepts only its declaration initializer.
    pub const_lifetime: Option<ConstLifetime>,
    pub kind: DigitalVariableKind,
    pub signedness: Signedness,
    pub range: Option<VectorRange>,
    pub items: Vec<DigitalDeclItem>,
    pub span: Span,
}

/// `assign [#delay] lvalue = expression;`
#[derive(Debug, Clone)]
pub struct ContinuousAssign {
    pub target: DigitalLValue,
    pub value: Expression,
    /// Delay written between `assign` and the target, or the gate's.
    pub delay: Option<Delay3>,
    /// Drive strength (IEEE 1364-2005 section 6.1.4); `None` drives strong.
    pub strength: Option<crate::canonical_ir::digital::DigitalDriveStrength>,
    /// A three-state gate or MOS switch (sections 7.5 and 7.6). Its `value`
    /// is then the concatenation `{enable, data}`, so every pass that reads
    /// the value reads both operands.
    pub gate: Option<crate::canonical_ir::digital::DigitalGateKind>,
    pub span: Span,
}

/// `nand g[3:0] (y, a, b);`: an array of gate instances (IEEE 1364-2005
/// section 7.1.5).
///
/// Kept whole until the module is parsed, because section 7.1.6 shares a
/// terminal out by its width: a one-bit terminal reaches every instance and a
/// terminal as wide as the array gives each instance one bit.
#[derive(Debug, Clone)]
pub struct GateInstanceArray {
    /// The gate keyword.
    pub primitive: SmolStr,
    pub left: Expression,
    pub right: Expression,
    pub terminals: Vec<Expression>,
    pub delay: Option<Delay3>,
    pub strength: Option<crate::canonical_ir::digital::DigitalDriveStrength>,
    pub span: Span,
}

/// The delay of a gate, a continuous assignment or a net (IEEE 1364-2005
/// A.2.2.3 `delay3` and `delay2`): `#d`, or `#(rise, fall, turn_off)` with
/// one to three values. Section 7.14 says which value a transition takes.
#[derive(Debug, Clone)]
pub struct Delay3 {
    /// One to three values, in the order written.
    pub values: Vec<Expression>,
    pub span: Span,
}

/// A net delay (`wire #5 w;`, IEEE 1364-2005 section 6.1.3) on one net.
#[derive(Debug, Clone)]
pub struct NetDelay {
    pub name: SmolStr,
    pub delay: Delay3,
}

/// A module path delay declared in a `specify` block (IEEE 1364-2005 section
/// 14.2): `(a => y) = 2;`, `(posedge c => (q +: d)) = (3, 2);`,
/// `if (s) (a *> y) = 4;` or `ifnone (a => y) = 5;`.
///
/// The parser reads a path's polarity and an edge-sensitive path's data
/// source and keeps neither: neither changes when or how the destination
/// changes. A select of a terminal names the whole port, whose least
/// significant bit decides the transition (as Icarus Verilog does).
#[derive(Debug, Clone)]
pub struct SpecifyPath {
    /// `posedge` or `negedge` before the sources: the path counts only that
    /// edge of a source (section 14.2.4.2).
    pub edge: Option<EdgeKind>,
    /// A full connection (`*>`) rather than a parallel one (`=>`), which
    /// joins a source and a destination of the same width (section 14.2.5).
    pub full: bool,
    /// The sources, each a module input or inout port.
    pub sources: Vec<SpecifyTerminal>,
    /// The destinations, each a module output or inout port.
    pub destinations: Vec<SpecifyTerminal>,
    /// The state-dependent path's condition, as the one-bit net the parser
    /// declared for it and drives from the condition (section 14.2.4.3).
    pub condition: Option<SmolStr>,
    /// `ifnone`: the path applies when no conditional path to its
    /// destination is active.
    pub ifnone: bool,
    /// One, two, three, six or twelve delays (section 14.3.1), in the order
    /// written.
    pub delays: Vec<Expression>,
    pub span: Span,
}

/// A path's source or destination port.
#[derive(Debug, Clone)]
pub struct SpecifyTerminal {
    pub name: SmolStr,
    /// The select written after the name. A module path takes the whole
    /// signal whatever it is; a timing check event takes the bits it selects,
    /// and a delayed signal and the signal it copies a bit-select's bit (IEEE
    /// 1364-2005 A.7.5.2 and A.7.5.3).
    pub select: Option<TerminalSelect>,
    pub span: Span,
}

/// A specify terminal's select.
#[derive(Debug, Clone)]
pub enum TerminalSelect {
    /// One bit: `d[0]`'s index, and the index as written.
    Bit {
        index: Box<Expression>,
        text: SmolStr,
    },
    /// A part-select (A.7.5.3 `constant_range_expression`): `[first:second]`,
    /// or `[first +: second]` and `[first -: second]`, `indexed` saying
    /// whether the indexed form ascends; and the select as written.
    Part {
        first: Box<Expression>,
        second: Box<Expression>,
        indexed: Option<bool>,
        text: SmolStr,
    },
}

/// A `PATHPULSE$` specparam (IEEE 1364-2005 section 14.6.1): the pulse
/// limits of the module paths from `input` to `output`, or with no
/// terminals, of every path of the module without limits of its own.
#[derive(Debug, Clone)]
pub struct SpecifyPulseLimit {
    /// `PATHPULSE$input$output`'s input and output.
    pub terminals: Option<(SmolStr, SmolStr)>,
    /// A pulse narrower than this is rejected.
    pub reject: Expression,
    /// A pulse narrower than this, and not rejected, shows `x`; the reject
    /// limit when absent.
    pub error: Option<Expression>,
    pub span: Span,
}

/// How a module path output shows a pulse (IEEE 1364-2005 section 14.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseStyle {
    /// `pulsestyle_onevent`: a pulse shown as `x` starts at its leading
    /// edge's due time (the default).
    OnEvent,
    /// `pulsestyle_ondetect`: it starts when the pulse is detected.
    OnDetect,
    /// `showcancelled`: a trailing edge due before its leading edge shows
    /// `x` between them.
    ShowCancelled,
    /// `noshowcancelled`: such a pulse vanishes (the default).
    NoShowCancelled,
}

/// A timing check of a `specify` block (IEEE 1364-2005 section 15).
#[derive(Debug, Clone)]
pub struct SpecifyTimingCheck {
    pub kind: TimingCheckKind,
    pub reference: TimingCheckEvent,
    /// The data event; `$period` and `$width` have none (`$width`'s is the
    /// reference's opposite edge).
    pub data: Option<TimingCheckEvent>,
    /// The limits in argument order: `$setuphold`'s setup and hold,
    /// `$recrem`'s recovery and removal, `$nochange`'s start and end edge
    /// offsets, `$width`'s limit and threshold, or the one limit.
    pub limits: Vec<Expression>,
    /// The `reg` the check toggles on a violation (section 15.5).
    pub notifier: Option<SpecifyTerminal>,
    /// `$setuphold`'s and `$recrem`'s timestamp and timecheck conditions
    /// (sections 15.2.3, 15.2.6 and 15.5.2): an event records its time only
    /// while the first holds, and checks against the other event's time
    /// only while the second does.
    pub timestamp_condition: Option<TimingCheckCondition>,
    pub timecheck_condition: Option<TimingCheckCondition>,
    /// `$setuphold`'s and `$recrem`'s delayed reference and data nets
    /// (section 15.8), each driven by a delayed copy of its signal.
    pub delayed_reference: Option<SpecifyTerminal>,
    pub delayed_data: Option<SpecifyTerminal>,
    /// `$timeskew`'s and `$fullskew`'s `event_based_flag` and
    /// `remain_active_flag` (section 15.3 and A.7.5.2), constant
    /// expressions.
    pub event_based_flag: Option<Expression>,
    pub remain_active_flag: Option<Expression>,
    pub span: Span,
}

/// Which timing check (IEEE 1364-2005 sections 15.2 and 15.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingCheckKind {
    Setup,
    Hold,
    SetupHold,
    Recovery,
    Removal,
    RecRem,
    Skew,
    TimeSkew,
    FullSkew,
    Period,
    Width,
    NoChange,
}

impl TimingCheckKind {
    /// The system task name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Setup => "$setup",
            Self::Hold => "$hold",
            Self::SetupHold => "$setuphold",
            Self::Recovery => "$recovery",
            Self::Removal => "$removal",
            Self::RecRem => "$recrem",
            Self::Skew => "$skew",
            Self::TimeSkew => "$timeskew",
            Self::FullSkew => "$fullskew",
            Self::Period => "$period",
            Self::Width => "$width",
            Self::NoChange => "$nochange",
        }
    }
}

/// A timing check's reference or data event (section 15.1): a terminal, the
/// transitions of it that count, and an `&&&` condition.
#[derive(Debug, Clone)]
pub struct TimingCheckEvent {
    /// The transitions of the terminal's least significant bit that count,
    /// one bit per transition in table 14-3's order (01, 10, 0z, z1, 1z, z0,
    /// 0x, x1, 1x, x0, xz, zx); `None` counts every change of the terminal.
    pub edges: Option<u16>,
    /// `posedge`, `negedge` or `edge[...]` as written, for messages.
    pub edge_text: Option<SmolStr>,
    pub terminal: SpecifyTerminal,
    /// The `&&&` condition (section 15.6).
    pub condition: Option<TimingCheckCondition>,
}

/// Prefix of a synthetic net carrying a timing check's condition expression.
pub(crate) const CHECK_CONDITION_PREFIX: &str = "specify$tc";

/// A timing check condition (IEEE 1364-2005 section 15.6): an expression,
/// `~` it, or it compared with a scalar constant, on the least significant
/// bit of the expression.
#[derive(Debug, Clone)]
pub struct TimingCheckCondition {
    /// The conditioning signal, whose least significant bit counts: the
    /// expression's one signal, or the one-bit net the module drives from
    /// it.
    pub signal: SpecifyTerminal,
    /// The value of the signal that enables the check.
    pub enabling: bool,
    /// Whether `x` or `z` on the signal enables the check: so for the
    /// nondeterministic `==` and `!=`, but not for a bare signal, `~`, `===`
    /// or `!==` (OVI Verilog LRM 1.0 B.9.10).
    pub unknown_enables: bool,
    /// The condition as a violation's message writes it: `en === 1'b1`.
    pub text: SmolStr,
}

impl TimingCheckEvent {
    /// `posedge` (section 9.7.2, table 9-2): 01, 0z, z1, 0x and x1.
    pub const POSEDGE: u16 = 0b0000_1100_1101;
    /// `negedge`: 10, 1z, z0, 1x and x0.
    pub const NEGEDGE: u16 = 0b0011_0011_0010;
}

/// One output of a pulse style declaration.
#[derive(Debug, Clone)]
pub struct SpecifyPulseStyle {
    pub output: SmolStr,
    pub style: PulseStyle,
    pub span: Span,
}

/// Stable identity of a process within its module.
///
/// Assigned by the parser in declaration order, starting at zero. It survives
/// every later pass, so a process IR, a diagnostic, and a runtime schedule can
/// all name the same process without agreeing on a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DigitalProcessId(pub u32);

impl std::fmt::Display for DigitalProcessId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which procedural process this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalProcessKind {
    /// A module or generate item checked at elaboration, never scheduled.
    Elaboration,
    /// `always`: restarts as soon as it finishes (IEEE 1364-2005 section 9.9.2).
    Always,
    /// `initial`: runs once (IEEE 1364-2005 section 9.9.1).
    Initial,
    /// SystemVerilog specialized procedures (IEEE 1800-2017 section 9.2.2).
    AlwaysFf,
    AlwaysComb,
    AlwaysLatch,
    /// Runs once, in zero time, at normal termination (section 9.2.3).
    Final,
}

impl DigitalProcessKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Elaboration => "elaboration system task",
            Self::Always => "always",
            Self::Initial => "initial",
            Self::AlwaysFf => "always_ff",
            Self::AlwaysComb => "always_comb",
            Self::AlwaysLatch => "always_latch",
            Self::Final => "final",
        }
    }
}

/// One `always` or `initial` process.
#[derive(Debug, Clone)]
pub struct DigitalProcess {
    pub id: DigitalProcessId,
    pub kind: DigitalProcessKind,
    /// Statement the process executes, exactly as written. A process opening
    /// with a timing control has that control as its outermost node.
    pub body: DigitalStatement,
    /// The generate blocks the process was written in, below its module, as
    /// `%m` names them: `L[0].genblk1` (IEEE 1364-2005 section 12.4). `None`
    /// for a process written in the module itself.
    pub generate_scope: Option<SmolStr>,
    pub span: Span,
}

impl DigitalProcess {
    /// The event control this process opens with, if it opens with one.
    ///
    /// This is the static sensitivity list: a process whose body begins with
    /// `@(...)` suspends there on every pass, which is what makes the list
    /// meaningful. A process that reaches a timing control later, or has
    /// several, has no single static list and reports `None`.
    pub fn event_control(&self) -> Option<&EventControl> {
        match &self.body {
            DigitalStatement::Timing(timing) => match &timing.control {
                TimingControl::Event(event) => Some(event),
                TimingControl::Delay(_) => None,
            },
            _ => None,
        }
    }
}

/// A statement inside a procedural process.
#[derive(Debug, Clone)]
pub enum DigitalStatement {
    /// `begin ... end`, optionally named, optionally with local declarations.
    Block(DigitalBlock),
    /// `lvalue = [timing] expression;`
    BlockingAssign(DigitalAssign),
    /// `lvalue <= [timing] expression;`
    NonblockingAssign(DigitalAssign),
    /// `if (cond) stmt [else stmt]`
    Conditional(DigitalConditional),
    /// `case`, `casez`, or `casex`.
    Case(DigitalCase),
    /// `for (init; cond; update) stmt`
    For(DigitalFor),
    /// `while (cond) stmt`
    While(DigitalWhile),
    /// `repeat (count) stmt`
    Repeat(DigitalRepeat),
    /// `forever stmt`
    Forever(DigitalForever),
    /// `@(...) stmt` or `#delay stmt`, the process's suspension points.
    Timing(DigitalTiming),
    /// A system task enable, `$display(...);` or `$finish;` (IEEE 1364-2005
    /// section 17). An empty argument (`$display(a,,b)`) is
    /// [`Expression::NullArgument`].
    SystemTask(SystemFunction),
    /// A user task enable, `name(args);` or `name;` (IEEE 1364-2005 section
    /// 10.2.2).
    TaskEnable(DigitalTaskEnable),
    /// `fork [: name] ... join` (section 9.8.2): each statement is a branch.
    Fork(DigitalBlock),
    /// `disable name;` (section 10.3).
    Disable(DigitalDisable),
    /// Structured transfer in the current procedural thread.
    Jump(DigitalJump, Span),
    /// `wait (condition) statement` (section 9.7.6).
    Wait(DigitalWaitStatement),
    /// `-> event;` (section 9.7.3).
    EventTrigger(DigitalEventTrigger),
    /// `force`, `release`, procedural `assign` or `deassign` (section 9.3).
    ProceduralContinuous(DigitalProceduralContinuous),
    /// A lone `;`.
    Null(Span),
}

#[derive(Debug, Clone)]
pub enum DigitalJump {
    Break,
    Continue,
    Return(Option<Box<Expression>>),
}

/// Which procedural continuous assignment statement (IEEE 1364-2005 section
/// 9.3): the two that install an override and the two that remove one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProceduralContinuousKind {
    /// `assign v = e;` (section 9.3.1).
    Assign,
    /// `deassign v;` (section 9.3.1).
    Deassign,
    /// `force t = e;` (section 9.3.2).
    Force,
    /// `release t;` (section 9.3.2).
    Release,
}

impl ProceduralContinuousKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Assign => "assign",
            Self::Deassign => "deassign",
            Self::Force => "force",
            Self::Release => "release",
        }
    }

    /// Whether the statement installs an override with a right-hand side.
    pub const fn installs(self) -> bool {
        matches!(self, Self::Assign | Self::Force)
    }
}

/// `force t = e;`, `release t;`, `assign v = e;` or `deassign v;`.
#[derive(Debug, Clone)]
pub struct DigitalProceduralContinuous {
    pub kind: ProceduralContinuousKind,
    pub target: DigitalLValue,
    /// The right-hand side of `force`/`assign`; `None` for `release`/`deassign`.
    pub value: Option<Expression>,
    pub span: Span,
}

/// `name(args);` — a user task enable.
#[derive(Debug, Clone)]
pub struct DigitalTaskEnable {
    pub name: SmolStr,
    pub args: Vec<Expression>,
    pub span: Span,
}

/// `disable name;`, naming a block or a task.
#[derive(Debug, Clone)]
pub struct DigitalDisable {
    pub target: SmolStr,
    pub span: Span,
}

/// `wait (condition) statement`; a null statement is `None`.
#[derive(Debug, Clone)]
pub struct DigitalWaitStatement {
    pub condition: Expression,
    pub statement: Option<Box<DigitalStatement>>,
    pub span: Span,
}

/// `-> event;`
#[derive(Debug, Clone)]
pub struct DigitalEventTrigger {
    pub target: DigitalLValue,
    pub span: Span,
}

/// Whether a routine is a task or a function, and a function's result type.
#[derive(Debug, Clone)]
pub enum DigitalRoutineKind {
    Task,
    VoidFunction,
    Function(Box<DigitalRoutineType>),
}

/// The value type of a routine argument, local or function result.
#[derive(Debug, Clone)]
pub struct DigitalRoutineType {
    pub record: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    /// Resolved at the declaration, before routine analysis and lowering.
    pub named: Option<Box<TypeRef>>,
    pub kind: DigitalRoutineValueKind,
    pub signedness: Signedness,
    pub range: Option<VectorRange>,
}

/// What a routine argument or result holds (IEEE 1364-2005 sections 10.2.1
/// and 10.4.1). `time` is an unsigned 64-bit `reg`; `realtime` is `real`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalRoutineValueKind {
    Reg,
    Integral(SvIntegralType),
    Integer,
    Real,
    Time,
}

/// One argument of a task or function, in declaration order.
#[derive(Debug, Clone)]
pub struct DigitalRoutineArgument {
    /// SystemVerilog default evaluated when an input is omitted.
    pub default: Option<Box<Expression>>,
    pub direction: PortDirection,
    pub ty: DigitalRoutineType,
    pub name: SmolStr,
    /// The argument was written `name[]`: an unpacked dynamic array, whose
    /// length the caller fixes (IEEE 1800-2017 section 7.5). The one
    /// argument this compiler reads a dynamic array for is the driver array
    /// of a nettype's resolution function (section 6.6.7).
    pub dynamic_array: bool,
    pub span: Span,
}

pub(crate) type NamedArguments = std::collections::BTreeMap<u32, Box<[(SmolStr, Span)]>>;

/// A `task` or `function` declared in a module (IEEE 1364-2005 section 10).
#[derive(Debug, Clone)]
pub struct DigitalRoutine {
    pub(crate) enums: Option<std::sync::Arc<RoutineEnums>>,
    pub(crate) pattern_targets: Option<PatternTargets>,
    pub(crate) typed: Option<Box<TypedRoutine>>,
    pub kind: DigitalRoutineKind,
    /// Keep the defining dialect when another module imports this routine.
    pub(crate) language: SourceLanguage,
    /// A package function has one definition and one static store, even
    /// when multiple modules import it under different spellings.
    pub(crate) package_origin: Option<SmolStr>,
    /// The actual generate scope segments and terminal identifier,
    /// retained separately from the display name (which may contain dots).
    pub generated_path: Option<std::sync::Arc<[SmolStr]>>,
    /// `automatic`: arguments and locals live in a per-activation frame.
    pub automatic: bool,
    pub name: SmolStr,
    pub arguments: Vec<DigitalRoutineArgument>,
    /// Routine-local `integer`/`real` declarations.
    pub variables: Vec<VariableDecl>,
    /// Routine-local `reg`/`time`/`event` declarations.
    pub digital_variables: Vec<DigitalVariableDecl>,
    pub body: DigitalStatement,
    pub span: Span,
}

/// Only enum-valued routines need nominal type metadata in addition to
/// the packed storage shape. A typedef alias retains the original span.
#[derive(Debug, Clone, Default)]
pub(crate) struct RoutineEnums {
    /// A package routine owns its member sites even when the caller
    /// never imports the enclosing record type by name.
    pub fields: std::collections::HashMap<Span, (SmolStr, Span)>,
    pub variables: std::collections::HashMap<SmolStr, Span>,
    pub result: Option<Span>,
}

/// Local type references are bound in the declaration's own scope.
/// Keep driver member expressions out of hierarchy elaboration.
#[derive(Debug, Clone, Default)]
pub(crate) struct TypedRoutine {
    pub locals: Vec<(usize, TypeRef)>,
    pub members: std::collections::BTreeMap<SmolStr, HierarchicalName>,
}

impl DigitalRoutine {
    pub const fn is_function(&self) -> bool {
        !matches!(self.kind, DigitalRoutineKind::Task)
    }
}

impl DigitalStatement {
    pub fn span(&self) -> Span {
        match self {
            Self::Block(block) => block.span,
            Self::BlockingAssign(assign) | Self::NonblockingAssign(assign) => assign.span,
            Self::Conditional(conditional) => conditional.span,
            Self::Case(case) => case.span,
            Self::For(statement) => statement.span,
            Self::While(statement) => statement.span,
            Self::Repeat(statement) => statement.span,
            Self::Forever(statement) => statement.span,
            Self::Timing(timing) => timing.span,
            Self::SystemTask(task) => task.span,
            Self::TaskEnable(task) => task.span,
            Self::Fork(block) => block.span,
            Self::Disable(disable) => disable.span,
            Self::Jump(_, span) => *span,
            Self::Wait(wait) => wait.span,
            Self::EventTrigger(trigger) => trigger.span,
            Self::ProceduralContinuous(statement) => statement.span,
            Self::Null(span) => *span,
        }
    }
}

/// `begin [: name] ... end`
#[derive(Debug, Clone)]
pub struct DigitalBlock {
    pub name: Option<SmolStr>,
    /// Block-local continuous-domain declarations (`integer`, `real`).
    pub variables: Vec<VariableDecl>,
    /// Block-local `reg` declarations.
    pub digital_variables: Vec<DigitalVariableDecl>,
    pub statements: Vec<DigitalStatement>,
    pub span: Span,
}

/// A procedural assignment, blocking or nonblocking.
#[derive(Debug, Clone)]
pub struct DigitalAssign {
    /// The left operand is a read of the target whose indices are shared by the write.
    pub read_modify_write: bool,
    pub target: DigitalLValue,
    /// Intra-assignment timing control: `q <= #5 d;` or `q = @(posedge c) d;`
    /// (IEEE 1364-2005 section 9.2.2).
    pub timing: Option<TimingControl>,
    pub value: Expression,
    pub span: Span,
}

/// Assignment target inside a process or a continuous assignment.
#[derive(Debug, Clone)]
pub enum DigitalLValue {
    /// A whole signal: `q`
    Identifier { name: SmolStr, span: Span },
    /// A single bit or memory word: `q[3]`
    BitSelect {
        name: SmolStr,
        index: Box<Expression>,
        span: Span,
    },
    /// A constant part-select: `bus[7:4]`
    PartSelect {
        name: SmolStr,
        msb: Box<Expression>,
        lsb: Box<Expression>,
        span: Span,
    },
    /// Packed selection inside an unpacked array element.
    ArraySelect(ArraySelectExpr),
    /// An indexed part-select: `bus[i +: 4]`, `mem[j][i -: 2]`.
    IndexedPartSelect(IndexedPartSelectExpr),
    /// A concatenation of targets: `{carry, sum}`
    Concat {
        elements: Vec<DigitalLValue>,
        span: Span,
    },
}

impl DigitalLValue {
    /// Retain each member's declared type after capturing its selectors.
    pub(crate) fn read_with_view(&self, source: &Expression) -> Expression {
        if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = source
            && cast.target.is_storage_view()
        {
            cast.target.clone().apply(self.read_expression())
        } else if let Expression::ArrayLiteral(parts) = source {
            self.read_storage(&parts.elements)
        } else {
            self.read_expression()
        }
    }

    /// The expression that reads exactly what an assignment target writes.
    pub(crate) fn read_expression(&self) -> Expression {
        self.read_storage(&[])
    }

    fn read_storage(&self, views: &[ArrayLiteralElement]) -> Expression {
        match self {
            DigitalLValue::Identifier { name, span } => Expression::Identifier(Identifier {
                name: name.clone(),
                span: *span,
            }),
            DigitalLValue::BitSelect { name, index, span } => {
                Expression::ArrayAccess(ArrayAccessExpr {
                    normalized: false,
                    packed: None,
                    discrete_validity: None,
                    array: name.clone(),
                    index: index.clone(),
                    span: *span,
                })
            }
            DigitalLValue::PartSelect {
                name,
                msb,
                lsb,
                span,
            } => Expression::Digital(DigitalExpr::PartSelect(PartSelectExpr {
                name: name.clone(),
                msb: msb.clone(),
                lsb: lsb.clone(),
                span: *span,
            })),
            DigitalLValue::ArraySelect(select) => {
                Expression::Digital(DigitalExpr::ArraySelect(select.clone()))
            }
            DigitalLValue::IndexedPartSelect(select) => {
                Expression::Digital(DigitalExpr::IndexedPartSelect(select.clone()))
            }
            DigitalLValue::Concat { elements, span } => {
                Expression::ArrayLiteral(ArrayLiteralExpr {
                    elements: elements
                        .iter()
                        .enumerate()
                        .map(|(i, element)| {
                            let read = match views.get(i) {
                                Some(ArrayLiteralElement::Value(view)) => {
                                    element.read_with_view(view)
                                }
                                _ => element.read_expression(),
                            };
                            ArrayLiteralElement::Value(read)
                        })
                        .collect(),
                    keys: None,
                    assignment_pattern: false,
                    span: *span,
                })
            }
        }
    }

    pub fn span(&self) -> Span {
        match self {
            Self::Identifier { span, .. }
            | Self::BitSelect { span, .. }
            | Self::PartSelect { span, .. }
            | Self::Concat { span, .. } => *span,
            Self::ArraySelect(select) => select.span,
            Self::IndexedPartSelect(select) => select.span,
        }
    }

    /// Every signal name this target writes, in source order.
    pub fn written_names(&self) -> Vec<(&SmolStr, Span)> {
        let mut names = Vec::new();
        self.collect_written_names(&mut names);
        names
    }

    fn collect_written_names<'a>(&'a self, names: &mut Vec<(&'a SmolStr, Span)>) {
        match self {
            Self::Identifier { name, span }
            | Self::BitSelect { name, span, .. }
            | Self::PartSelect { name, span, .. } => names.push((name, *span)),
            Self::ArraySelect(select) => names.push((&select.name, select.span)),
            Self::IndexedPartSelect(select) => names.push((&select.name, select.span)),
            Self::Concat { elements, .. } => {
                for element in elements {
                    element.collect_written_names(names);
                }
            }
        }
    }
}

/// SystemVerilog 12.4.2 and 12.5.3. Applies to an entire decision chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum DecisionQualifier {
    Unique,
    Unique0,
    Priority,
}

/// `if (condition) then_branch [else else_branch]`
#[derive(Debug, Clone)]
pub struct DigitalConditional {
    pub qualifier: Option<DecisionQualifier>,
    pub condition: Expression,
    pub then_branch: Box<DigitalStatement>,
    pub else_branch: Option<Box<DigitalStatement>>,
    pub span: Span,
}

/// Which of the three case forms was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseKind {
    /// `case (...) inside`, using asymmetric membership comparisons.
    Inside,
    /// `case`: `x` and `z` in a label match only themselves.
    Exact,
    /// `casez`: `z` and `?` in either operand are don't-care.
    WildcardZ,
    /// `casex`: `x`, `z`, and `?` in either operand are don't-care.
    WildcardXZ,
}

impl CaseKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Exact => "case",
            Self::Inside => "case inside",
            Self::WildcardZ => "casez",
            Self::WildcardXZ => "casex",
        }
    }
}

/// `case (selector) item... [default: stmt] endcase`
#[derive(Debug, Clone)]
pub struct DigitalCase {
    pub qualifier: Option<DecisionQualifier>,
    pub kind: CaseKind,
    pub selector: Expression,
    pub items: Vec<DigitalCaseItem>,
    pub default: Option<Box<DigitalStatement>>,
    pub span: Span,
}

/// One `label[, label]*: statement` arm of a case statement.
#[derive(Debug, Clone)]
pub struct DigitalCaseItem {
    pub labels: Vec<Expression>,
    pub statement: Box<DigitalStatement>,
    pub span: Span,
}

/// A foreach introduces one read-only index per named dimension. Its
/// outer loop checks the rank once, including any omitted dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalForKind {
    /// An ordinary for loop using variables declared outside its header.
    Explicit,
    /// The enclosing implicit block declares this loop's automatic variables.
    Declared,
    Foreach {
        rank: u32,
    },
    ForeachInner,
}

/// `for (init; condition; update) body`
#[derive(Debug, Clone)]
pub struct DigitalFor {
    pub kind: DigitalForKind,
    pub init: Box<[DigitalAssign]>,
    pub condition: Expression,
    pub update: Box<[DigitalAssign]>,
    pub body: Box<DigitalStatement>,
    pub span: Span,
}

/// `while (condition) body`
#[derive(Debug, Clone)]
pub struct DigitalWhile {
    /// The do/while form checks the condition after the first iteration.
    pub post_test: bool,
    pub condition: Expression,
    pub body: Box<DigitalStatement>,
    pub span: Span,
}

/// `repeat (count) body`
#[derive(Debug, Clone)]
pub struct DigitalRepeat {
    pub count: Expression,
    pub body: Box<DigitalStatement>,
    pub span: Span,
}

/// `forever body`
#[derive(Debug, Clone)]
pub struct DigitalForever {
    pub body: Box<DigitalStatement>,
    pub span: Span,
}

/// A timing control and the statement it guards.
#[derive(Debug, Clone)]
pub struct DigitalTiming {
    pub control: TimingControl,
    /// `None` for a bare `@(posedge clk);`, which suspends and does nothing.
    pub statement: Option<Box<DigitalStatement>>,
    pub span: Span,
}

/// `@(...)` or `#delay`.
#[derive(Debug, Clone)]
pub enum TimingControl {
    Event(EventControl),
    Delay(DelayControl),
}

impl TimingControl {
    pub fn span(&self) -> Span {
        match self {
            Self::Event(event) => event.span,
            Self::Delay(delay) => delay.span,
        }
    }
}

/// `#expression`
#[derive(Debug, Clone)]
pub struct DelayControl {
    pub value: Expression,
    pub span: Span,
}

/// A digital event control: the sensitivity list of a suspension point.
#[derive(Debug, Clone)]
pub struct EventControl {
    /// True for a clocking cycle control rather than a repeated signal event.
    pub cycle: bool,
    /// Intra-assignment repeat or procedural cycle count, sampled once before waiting.
    pub repeat: Option<Expression>,
    pub sensitivity: Sensitivity,
    pub span: Span,
}

/// How the event control names the signals it waits on.
#[derive(Debug, Clone)]
pub enum Sensitivity {
    /// `@*` or `@(*)`: every signal read by the guarded statement
    /// (IEEE 1364-2005 section 9.7.5). The list is *not* materialized here —
    /// computing it requires reading the statement, which is a later pass's
    /// job, and storing a stale copy would be worse than storing none.
    Implicit,
    /// An explicit list. Terms are separated by `or` or `,`, which
    /// IEEE 1364-2005 section 9.7.4 makes synonyms.
    Explicit(Vec<EventTerm>),
}

/// One term of an explicit sensitivity list.
#[derive(Debug, Clone)]
pub struct EventTerm {
    /// `None` is a level-sensitive term: any value change triggers it.
    pub edge: Option<EdgeKind>,
    pub signal: Expression,
    pub span: Span,
}

/// `posedge` or `negedge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Posedge,
    Negedge,
}

pub(crate) const MAX_PROPERTY_DELAY: u16 = 4096;

#[derive(Debug, Clone)]
pub(crate) struct ClockingBlock {
    pub name: Identifier,
    pub clock: Identifier,
    pub edge: EdgeKind,
    pub signals: Vec<ClockingSignal>,
}

#[derive(Debug, Clone)]
pub(crate) struct ClockingSignal {
    pub name: SmolStr,
    pub source: Identifier,
    pub storage: SmolStr,
    pub skew: ClockingSkew,
}

#[derive(Debug, Clone)]
pub(crate) enum ClockingSkew {
    Input { observed: bool },
    Output { delay: Option<Box<Expression>> },
}

/// A single-clock concurrent assertion. Delay bounds count clock ticks
/// from the start of each attempt, including any non-overlap offset.
#[derive(Debug, Clone)]
pub(crate) struct ConcurrentAssertion {
    pub assumption: bool,
    pub label: Option<SmolStr>,
    pub generate_scope: Option<SmolStr>,
    pub clock: Identifier,
    pub edge: EdgeKind,
    pub disable: Option<Expression>,
    pub antecedent: Option<Expression>,
    pub consequent: Expression,
    pub window: (u16, u16),
    /// Required consecutive matches of the terminal Boolean operand.
    pub repeat: u16,
    pub failure: Option<DigitalStatement>,
    pub span: Span,
}

impl EdgeKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Posedge => "posedge",
            Self::Negedge => "negedge",
        }
    }
}
