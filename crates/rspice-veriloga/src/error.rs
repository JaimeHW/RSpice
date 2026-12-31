//! Compiler error types and result aliases
//!
//! Provides comprehensive error types for all compilation phases with
//! rich diagnostic information for user-friendly error messages.

use crate::source::Span;
use thiserror::Error;

/// Result type alias for compiler operations
pub type CompileResult<T> = Result<T, CompileError>;

/// Main compiler error type
#[derive(Debug, Error)]
pub enum CompileError {
    /// I/O error (file not found, permission denied, etc.)
    #[error("I/O error: {message}")]
    IoError { message: String },

    /// Preprocessing refused the source: an undefined macro, a missing
    /// include file, a resource limit. Shown as the preprocessor states it.
    #[error("{0}")]
    Preprocess(Box<crate::preprocessor::PreprocessorError>),

    /// Lexical analysis error
    #[error("{}", .0)]
    Lexer(#[from] LexerError),

    /// Parsing error
    #[error("{}", .0)]
    Parser(#[from] ParseError),

    /// Semantic analysis error
    #[error("{}", .0)]
    Semantic(#[from] SemanticError),

    /// Code generation error
    #[error("{}", .0)]
    CodeGen(#[from] CodeGenError),

    /// Module selection error: the requested module does not exist, or a
    /// multi-module file was compiled without naming a module
    #[error("{0}")]
    ModuleSelection(String),

    /// Invalid or unsafe file-system-free source bundle.
    #[error("Virtual source error: {0}")]
    VirtualSource(#[from] crate::virtual_source::VirtualSourceError),

    /// A caller-required optimized runtime backend was unavailable or rejected
    /// the compiled model, and interpreter fallback was explicitly disabled.
    #[error(transparent)]
    BackendQualification(#[from] crate::runtime_report::BackendQualificationError),

    /// Compilation was stopped at a cooperative cancellation checkpoint.
    #[error(transparent)]
    Cancelled(#[from] crate::metrics::PipelineCancelled),

    /// The compiler itself failed while reading `module` at `span`. The
    /// compile ends with this one error, and the program that asked for it
    /// carries on.
    #[error(
        "The compiler failed on an internal fault while reading {}. This is a fault in RSpice, \
         not in the source; please report it with this file.",
        .module.as_deref().map_or_else(|| "the source".to_owned(), |module| format!("module '{module}'"))
    )]
    Fault {
        module: Option<String>,
        span: Option<Span>,
    },

    /// A source nested deeper than this machine or browser can compile:
    /// every level of nesting costs the compiler stack.
    #[error("{}", nesting_too_deep(*.levels, .limit))]
    NestingTooDeep {
        levels: usize,
        limit: NestingLimit,
        span: Span,
    },

    /// Multiple errors collected during compilation. The display enumerates
    /// every collected diagnostic: the whole point of accumulating instead of
    /// stopping at the first error is that the author sees all of them.
    #[error("Compilation failed with {} error(s):\n{}", .0.len(), join_collected_errors(.0))]
    Multiple(Vec<CompileError>),
}

/// What stops a source nested `levels` deep from being compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestingLimit {
    /// Its compile would need more stack than the machine has memory.
    Memory {
        needed_bytes: u64,
        installed_bytes: u64,
    },
    /// Maximum depth for simple operators on the fixed browser stack.
    Browser(usize),
}

fn nesting_too_deep(levels: usize, limit: &NestingLimit) -> String {
    let gigabytes = |bytes: u64| bytes as f64 / f64::from(1u32 << 30);
    match limit {
        NestingLimit::Memory {
            needed_bytes,
            installed_bytes,
        } => format!(
            "This source nests up to {levels} levels deep here (blocks, statements, brackets and \
             chained operators together). Compiling it needs about {:.1} GB of memory for the \
             compiler's stack, more than the {:.1} GB this machine has. Split the expression or \
             the statement into smaller ones.",
            gigabytes(*needed_bytes),
            gigabytes(*installed_bytes)
        ),
        NestingLimit::Browser(limit) => format!(
            "At {levels} levels of nesting this source exceeds the browser's compiler stack \
             budget. The maximum is {limit} levels for simple operators and fewer for nested \
             calls, brackets and statements. Split the expression or statement into smaller \
             ones, or compile it in the desktop app."
        ),
    }
}

/// A message as the sentence it is shown as: a capital first letter and a
/// closing full stop. Messages are written as sentences; this keeps one that
/// begins with a placeholder or ends with a quoted name a sentence too. A
/// first word that is code (`ddx()`, `noise_table`) keeps its case.
pub(crate) fn sentence(text: &str) -> String {
    let mut sentence = String::with_capacity(text.len() + 1);
    let first_word = text.split(' ').next().unwrap_or_default();
    let prose = first_word.chars().all(|c| c.is_ascii_lowercase());
    let mut chars = text.chars();
    if let Some(first) = chars.next() {
        if prose {
            sentence.extend(first.to_uppercase());
        } else {
            sentence.push(first);
        }
        sentence.push_str(chars.as_str());
    }
    if !sentence.ends_with(['.', '?', '!']) {
        sentence.push('.');
    }
    sentence
}

/// One collected diagnostic per line, in the order the analyzer recorded them.
fn join_collected_errors(errors: &[CompileError]) -> String {
    errors
        .iter()
        .map(|error| format!("  - {error}"))
        .collect::<Vec<_>>()
        .join("\n")
}

impl CompileError {
    /// Create an I/O error
    pub fn io_error(message: impl Into<String>) -> Self {
        Self::IoError {
            message: message.into(),
        }
    }

    /// The refusal of a source that declares several modules, compiled
    /// without naming one.
    pub(crate) fn unselected_module(modules: &[&str]) -> Self {
        Self::ModuleSelection(format!(
            "the file declares multiple modules: {}; {SELECT_ONE_BY_NAME}",
            modules.join(", ")
        ))
    }

    /// A preprocessing refusal, reported as the preprocessor states it
    /// (it used to read "I/O error: Preprocessor error: ...").
    pub fn preprocess(error: crate::preprocessor::PreprocessorError) -> Self {
        Self::Preprocess(Box::new(error))
    }

    /// Create a multiple error from a vec of errors
    pub fn multiple(errors: Vec<CompileError>) -> Self {
        if errors.len() == 1 {
            errors.into_iter().next().unwrap()
        } else {
            Self::Multiple(errors)
        }
    }
}

/// Lexer error with source location
#[derive(Debug, Error)]
#[error("{kind}")]
pub struct LexerError {
    pub kind: LexerErrorKind,
    pub span: Span,
}

impl LexerError {
    pub fn new(kind: LexerErrorKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Types of lexer errors
#[derive(Debug, Error)]
pub enum LexerErrorKind {
    #[error("Unexpected character: '{0}'")]
    UnexpectedChar(char),

    #[error("Unterminated string literal")]
    UnterminatedString,

    #[error("Unterminated block comment")]
    UnterminatedComment,

    #[error("Invalid number literal: {0}")]
    InvalidNumber(String),

    #[error("Invalid preprocessor directive: `{0}")]
    InvalidDirective(String),

    /// A keyword-set change between `module` and `endmodule` (or another
    /// design element's ends).
    #[error("{0}")]
    KeywordSetInsideElement(Box<KeywordSetChange>),
}

/// What [`LexerErrorKind::KeywordSetInsideElement`] refuses.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{cause} changes the keyword set to \"{specifier}\" inside {element}; IEEE 1800-2017 \
     section 22.14 allows the keyword set to change only outside a design element, so \
     include a SystemVerilog file, or write `begin_keywords and `end_keywords, between \
     design elements"
)]
pub struct KeywordSetChange {
    /// The element, as `module `m``.
    pub element: String,
    /// What changed the set: an included SystemVerilog file, the end of
    /// one, or a directive.
    pub cause: String,
    /// The specifier of the set it changed to.
    pub specifier: String,
}

/// Parser error with source location
#[derive(Debug, Error)]
#[error("{kind}")]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub span: Span,
}

impl ParseError {
    pub fn new(kind: ParseErrorKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn expected(expected: impl Into<String>, found: impl Into<String>, span: Span) -> Self {
        Self::new(
            ParseErrorKind::Expected {
                expected: expected.into(),
                found: found.into(),
            },
            span,
        )
    }
}

/// Types of parser errors
#[derive(Debug, Error)]
pub enum ParseErrorKind {
    #[error("Expected {expected}, found {found}")]
    Expected { expected: String, found: String },

    #[error("Unexpected token: {0}")]
    UnexpectedToken(String),

    #[error("Unexpected end of input")]
    UnexpectedEof,

    #[error("Invalid port declaration")]
    InvalidPort,

    /// A port declared with unpacked dimensions. See
    /// [`SemanticErrorKind::UnpackedPortArray`].
    #[error(
        "Port '{name}' is declared as an unpacked array; IEEE 1364-2005 section 12.3.3 \
         declares a port with no unpacked dimensions"
    )]
    UnpackedPortArray { name: String },

    #[error("{}", sentence(.0))]
    InvalidParameter(String),

    #[error("Invalid analog statement")]
    InvalidAnalogStatement,

    /// A whole clause naming the event control's fault.
    #[error("{0}")]
    InvalidEventExpression(String),

    #[error("Invalid expression")]
    InvalidExpression,

    #[error("Invalid number literal: {0}")]
    InvalidNumber(String),

    #[error("Duplicate {kind} declaration: '{name}'")]
    Duplicate { kind: String, name: String },

    #[error("Unsupported {context}: {found}")]
    UnsupportedConstruct { context: String, found: String },

    /// An `endgenerate` with no region open.
    ///
    /// `generate` and `genvar` have productions of their own — a region is read
    /// and unrolled at `endmodule`, per IEEE 1364-2005 section 12.4 — so what
    /// is left here is a terminator with nothing to terminate, which is refused
    /// by name rather than reported as an unrecognized module item.
    #[error("Unsupported construct '{keyword}': there is no open generate region for it to close")]
    UnsupportedGenerate { keyword: String },

    /// A reserved IEEE 1364 / Verilog-AMS *digital* keyword, refused at the
    /// position where it introduces its construct.
    ///
    /// RSpice compiles the continuous subset of Verilog-AMS. The digital
    /// keywords are lexed so that a digital source stops on the construct the
    /// author has to remove, rather than being mistaken for an identifier and
    /// dying as an unrecognized module item.
    #[error("Verilog-AMS digital construct not yet supported: `{keyword}`")]
    UnsupportedAmsConstruct { keyword: String },

    /// An IEEE 1800-2017 reserved word that opens a construct outside the
    /// SystemVerilog subset this compiler reads.
    #[error("SystemVerilog construct `{word}` is outside the RSpice SV-RNM subset")]
    SvOutsideSubset { word: String },

    /// A SystemVerilog construct of the subset's own words that this
    /// compiler does not read yet, refused by what it is: a package variable,
    /// `export` or a declaration of an unsupported nettype data type.
    #[error("{0}")]
    SvRefused(String),

    /// Verilog-AMS analog content in a SystemVerilog design element.
    #[error(
        "Verilog-AMS analog constructs are not SystemVerilog; put module `{module}` in a `.vams` \
         file and instantiate it"
    )]
    SvAnalog { module: String },

    /// A construct written where the language does not allow it, said in a
    /// sentence that names where it belongs.
    #[error("{0}")]
    Misplaced(String),

    /// A block whose terminator never comes, reported at the opener so the
    /// location says where the unclosed construct began.
    #[error("{construct} has no matching {terminator}; {found} comes first")]
    Unclosed {
        construct: String,
        terminator: &'static str,
        found: String,
    },
}

impl LexerErrorKind {
    /// Stable diagnostic code for this error kind.
    ///
    /// A code is compiler-owned diagnostic identity: editors group, filter and
    /// document a diagnostic by its code, so a shipped code never changes even
    /// when the rendered message does.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnexpectedChar(_) => "VA-LEX-UNEXPECTED-CHARACTER",
            Self::UnterminatedString => "VA-LEX-UNTERMINATED-STRING",
            Self::UnterminatedComment => "VA-LEX-UNTERMINATED-COMMENT",
            Self::InvalidNumber(_) => "VA-LEX-INVALID-NUMBER",
            Self::InvalidDirective(_) => "VA-LEX-INVALID-DIRECTIVE",
            Self::KeywordSetInsideElement(_) => "VA-LEX-KEYWORDS-INSIDE-ELEMENT",
        }
    }
}

impl ParseErrorKind {
    /// Stable diagnostic code for this error kind. See [`LexerErrorKind::code`].
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Expected { .. } => "VA-PARSE-EXPECTED",
            Self::UnexpectedToken(_) => "VA-PARSE-UNEXPECTED-TOKEN",
            Self::UnexpectedEof => "VA-PARSE-UNEXPECTED-EOF",
            Self::InvalidPort => "VA-PARSE-INVALID-PORT",
            Self::UnpackedPortArray { .. } => "VA-PARSE-UNPACKED-PORT-ARRAY",
            Self::InvalidParameter(_) => "VA-PARSE-INVALID-PARAMETER",
            Self::InvalidAnalogStatement => "VA-PARSE-INVALID-ANALOG-STATEMENT",
            Self::InvalidEventExpression(_) => "VA-PARSE-INVALID-EVENT-EXPRESSION",
            Self::InvalidExpression => "VA-PARSE-INVALID-EXPRESSION",
            Self::InvalidNumber(_) => "VA-PARSE-INVALID-NUMBER",
            Self::Duplicate { .. } => "VA-PARSE-DUPLICATE-DECLARATION",
            Self::UnsupportedConstruct { .. } => "VA-PARSE-UNSUPPORTED-CONSTRUCT",
            Self::UnsupportedGenerate { .. } => "VA-PARSE-UNSUPPORTED-GENERATE",
            Self::UnsupportedAmsConstruct { .. } => "VA-PARSE-UNSUPPORTED-AMS-DIGITAL",
            Self::SvOutsideSubset { .. } => "VA-PARSE-SV-OUTSIDE-SUBSET",
            Self::SvAnalog { .. } => "VA-SV-ANALOG",
            Self::SvRefused(_) => "VA-PARSE-SV-UNSUPPORTED",
            Self::Unclosed { .. } => "VA-PARSE-UNCLOSED",
            Self::Misplaced(_) => "VA-PARSE-MISPLACED",
        }
    }
}

/// Semantic analysis error
#[derive(Debug, Error)]
#[error("{kind}")]
pub struct SemanticError {
    pub kind: SemanticErrorKind,
    pub span: Span,
}

/// The only hierarchical names left without a declaration name a named block
/// whole, which only a scope argument may (IEEE 1364-2005 section 12.5).
fn undeclared_symbol(name: &str) -> String {
    if crate::ast::is_reference_symbol(name) {
        "a hierarchical name here names a named block, not a net, variable or function".into()
    } else {
        format!("Undeclared symbol: '{name}'")
    }
}

impl SemanticError {
    pub fn new(kind: SemanticErrorKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Types of semantic errors
#[derive(Debug, Error)]
pub enum SemanticErrorKind {
    #[error("{}", undeclared_symbol(name))]
    UndeclaredSymbol { name: smol_str::SmolStr },

    /// A SystemVerilog package, import or scoped name that the visibility
    /// rules of IEEE 1800-2017 section 26.3 refuse.
    #[error("{0}")]
    SvPackage(String),

    /// A SystemVerilog net type name that names no visible nettype (IEEE
    /// 1800-2017 section 6.6.7).
    #[error("{0}")]
    SvNettype(String),

    /// A Verilog-AMS discipline typing a net of a SystemVerilog module.
    #[error(
        "Verilog-AMS analog constructs are not SystemVerilog; put module `{module}` in a \
         `.vams` file and instantiate it"
    )]
    SvAnalog { module: String },

    #[error("Undefined module: '{0}'")]
    UndefinedModule(String),

    #[error("Undefined discipline: '{0}'")]
    UndefinedDiscipline(String),

    #[error("Type mismatch in {context}: expected {expected}, found {found}")]
    TypeMismatch {
        expected: String,
        found: String,
        context: String,
    },

    #[error("Duplicate symbol: '{name}' already defined")]
    DuplicateSymbol {
        name: smol_str::SmolStr,
        first_defined: Span,
    },

    /// A port given unpacked dimensions, in its port declaration or in the net
    /// or variable declaration that completes it.
    ///
    /// IEEE 1364-2005 section 12.3.3 declares a port as a list of plain
    /// identifiers, so a port is a scalar or a vector and never an array.
    /// Arrays of ports are SystemVerilog (IEEE 1800-2017 section 23.2.2), which
    /// this front end does not read.
    #[error(
        "Port '{name}' is declared as an unpacked array; IEEE 1364-2005 section 12.3.3 \
         declares a port with no unpacked dimensions"
    )]
    UnpackedPortArray { name: smol_str::SmolStr },

    /// An `input` or `inout` port declared as a variable: a `reg`, `integer`,
    /// `time` or `real`.
    ///
    /// IEEE 1364-2005 section 12.3.3 lets only an output port be a variable.
    /// The rule belongs to the module, so it holds for a root as much as for a
    /// child.
    #[error(
        "Port '{name}' is declared both `{direction}` and `{variable}`; IEEE 1364-2005 section \
         12.3.3 lets only an output port be a variable"
    )]
    VariableInputPort {
        name: smol_str::SmolStr,
        direction: &'static str,
        variable: &'static str,
    },

    /// A name of the list of ports that no `input`, `output` or `inout`
    /// declaration gives a direction, completed by a variable declaration.
    ///
    /// IEEE 1364-2005 section 12.3.3 declares every port of the list of ports
    /// with a direction; a variable declaration alone does not make one.
    #[error(
        "Port '{name}' has no direction declaration; IEEE 1364-2005 section 12.3.3 declares \
         each port as input, output or inout"
    )]
    PortWithoutDirection { name: smol_str::SmolStr },

    /// A port whose direction declaration and net or variable declaration
    /// state different ranges.
    ///
    /// IEEE 1364-2005 section 12.3.3: "the range specification between the
    /// two declarations of a port shall be identical."
    #[error(
        "Port '{name}' is declared {ranges}; IEEE 1364-2005 section 12.3.3 makes the ranges \
         of a port's two declarations identical"
    )]
    PortRangeMismatch {
        name: smol_str::SmolStr,
        /// "<port range> and redeclared <declared range>", in one field so
        /// that the error stays small.
        ranges: String,
    },

    /// A configuration or library map that binds no cell, or binds one two
    /// ways (IEEE 1364-2005 clause 13).
    #[error("{}", sentence(.0))]
    LibraryBinding(String),

    /// The message is a whole clause: either "cannot contribute to …" naming
    /// the target, or a sentence stating the rule the contribution breaks.
    /// It is shown as it stands, with no category in front.
    #[error("{0}")]
    InvalidContribution(String),

    /// A procedural assignment whose target is not a variable, as a whole
    /// clause ("cannot assign to …").
    #[error("{0}")]
    InvalidAssignment(String),

    /// A whole clause naming what is wrong with the branch.
    #[error("{0}")]
    InvalidBranch(String),

    #[error("Invalid node reference: '{name}' is a {kind}, not a node")]
    InvalidNodeReference {
        name: smol_str::SmolStr,
        kind: String,
    },

    /// A string parameter's value lies outside its `from '{...}` set or
    /// inside an `exclude` one. `detail` names the value and why, in one
    /// string so the variant is no wider than the others.
    #[error("String parameter '{name}' {detail}")]
    StringParameterValue {
        name: smol_str::SmolStr,
        detail: String,
    },

    #[error("Invalid condition type: expected boolean, found {found}")]
    InvalidCondition { found: String },

    #[error("Incompatible disciplines: {0} and {1}")]
    IncompatibleDisciplines(String, String),

    /// A whole clause naming the analog operator and what it may not do.
    #[error("{0}")]
    InvalidAnalogOperator(String),

    #[error("{}", sentence(.0))]
    InvalidExpression(String),

    #[error("{message}")]
    Elaboration { fatal: bool, message: String },

    #[error("Circular dependency in {0}")]
    CircularDependency(String),

    #[error("Missing required attribute: {0}")]
    MissingAttribute(String),

    #[error("Function '{name}' expects {expected} argument(s), got {got}")]
    ArgumentCountMismatch {
        name: String,
        expected: String,
        got: usize,
    },

    #[error("Unknown function: '{0}'")]
    UnknownFunction(String),

    /// A `$name` that no standard defines; `role` is "task" or "function".
    #[error("Unknown system {role}: '{name}'")]
    UnknownSystemName { role: &'static str, name: String },

    #[error("{}", sentence(.0))]
    UnsupportedFeature(String),

    #[error("{}", sentence(.0))]
    IndexOutOfBounds(String),

    /// A `connectmodule` or `connectrules` block that does not hold together.
    ///
    /// The refusal carries its own Verilog-AMS clause, so it is passed through
    /// rather than restated here. Boxed because it is the widest variant of
    /// this enum by some way — several of its cases name four disciplines —
    /// and this enum travels inside every compile result.
    #[error(transparent)]
    ConnectRules(#[from] Box<crate::connect::ConnectError>),
}

impl SemanticErrorKind {
    /// Stable diagnostic code for this error kind. See [`LexerErrorKind::code`].
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UndeclaredSymbol { .. } => "VA-SEM-UNDECLARED-SYMBOL",
            Self::SvPackage(_) => "VA-SEM-SV-PACKAGE",
            Self::SvNettype(_) => "VA-SEM-SV-NETTYPE",
            Self::SvAnalog { .. } => "VA-SV-ANALOG",
            Self::UndefinedModule(_) => "VA-SEM-UNDEFINED-MODULE",
            Self::UndefinedDiscipline(_) => "VA-SEM-UNDEFINED-DISCIPLINE",
            Self::TypeMismatch { .. } => "VA-SEM-TYPE-MISMATCH",
            Self::DuplicateSymbol { .. } => "VA-SEM-DUPLICATE-SYMBOL",
            Self::UnpackedPortArray { .. } => "VA-SEM-UNPACKED-PORT-ARRAY",
            Self::VariableInputPort { .. } => "VA-SEM-VARIABLE-INPUT-PORT",
            Self::PortWithoutDirection { .. } => "VA-SEM-PORT-WITHOUT-DIRECTION",
            Self::PortRangeMismatch { .. } => "VA-SEM-PORT-RANGE-MISMATCH",
            Self::LibraryBinding(_) => "VA-SEM-LIBRARY-BINDING",
            Self::InvalidContribution(_) => "VA-SEM-INVALID-CONTRIBUTION",
            Self::InvalidAssignment(_) => "VA-SEM-INVALID-ASSIGNMENT",
            Self::InvalidBranch(_) => "VA-SEM-INVALID-BRANCH",
            Self::InvalidNodeReference { .. } => "VA-SEM-INVALID-NODE-REFERENCE",
            Self::StringParameterValue { .. } => "VA-SEM-STRING-PARAMETER-VALUE",
            Self::InvalidCondition { .. } => "VA-SEM-INVALID-CONDITION",
            Self::IncompatibleDisciplines(_, _) => "VA-SEM-INCOMPATIBLE-DISCIPLINES",
            Self::InvalidAnalogOperator(_) => "VA-SEM-INVALID-ANALOG-OPERATOR",
            Self::InvalidExpression(_) => "VA-SEM-INVALID-EXPRESSION",
            Self::Elaboration { fatal: true, .. } => "VA-SEM-ELABORATION-FATAL",
            Self::Elaboration { fatal: false, .. } => "VA-SEM-ELABORATION-ERROR",
            Self::CircularDependency(_) => "VA-SEM-CIRCULAR-DEPENDENCY",
            Self::MissingAttribute(_) => "VA-SEM-MISSING-ATTRIBUTE",
            Self::ArgumentCountMismatch { .. } => "VA-SEM-ARGUMENT-COUNT",
            Self::UnknownFunction(_) => "VA-SEM-UNKNOWN-FUNCTION",
            Self::UnknownSystemName { .. } => "VA-SEM-UNKNOWN-SYSTEM-NAME",
            Self::UnsupportedFeature(_) => "VA-SEM-UNSUPPORTED-FEATURE",
            Self::IndexOutOfBounds(_) => "VA-SEM-INDEX-OUT-OF-BOUNDS",
            Self::ConnectRules(_) => "VA-SEM-CONNECT-RULES",
        }
    }
}

/// Code generation error
#[derive(Debug, Error)]
#[error("{kind}")]
pub struct CodeGenError {
    pub kind: CodeGenErrorKind,
    pub span: Option<Span>,
}

impl CodeGenError {
    pub fn new(kind: CodeGenErrorKind) -> Self {
        Self { kind, span: None }
    }

    pub fn with_span(kind: CodeGenErrorKind, span: Span) -> Self {
        Self {
            kind,
            span: Some(span),
        }
    }
}

/// Types of code generation errors
#[derive(Debug, Error)]
pub enum CodeGenErrorKind {
    #[error("{}", sentence(.0))]
    UnsupportedFeature(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("{}", sentence(.0))]
    InvalidExpression(String),

    /// A module that parsed and passed semantic analysis, but carries
    /// discrete-domain (IEEE 1364) content that no backend can execute yet.
    ///
    /// This is the fail-closed boundary of the digital front end. The grammar
    /// accepts `always`, `initial`, `reg`, `wire`, and `assign` so that a
    /// digital source is read, resolved, and diagnosed properly; every path
    /// that would have to *run* one refuses here, naming the construct, rather
    /// than compiling a device with the author's digital behavior missing.
    #[error(
        "Verilog-AMS digital construct `{construct}` has no executable form in this compiler \
         yet: {detail}. Remove the digital section or compile the continuous-domain module \
         on its own"
    )]
    UnsupportedDigitalExecution { construct: String, detail: String },

    /// A module whose emitted state slots cannot be told which canonical
    /// operator site owns them.
    ///
    /// The runtimes address one analog-operator record per *site*, and the
    /// bytecode generator numbers them per *emission*; the compiler rewrites
    /// the second numbering into the first. When that rewrite is not
    /// well defined for a module — a program whose slot count disagrees with
    /// its canonical expression, an emitted slot two sites claim, a slot no
    /// site claims — the module refuses to compile rather than run with a
    /// record read at one number and written at another.
    #[error("{0}")]
    StateRenumbering(#[from] crate::codegen::StateRenumberingError),
}

impl CodeGenErrorKind {
    /// Stable diagnostic code for this error kind. See [`LexerErrorKind::code`].
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedFeature(_) => "VA-CODEGEN-UNSUPPORTED-FEATURE",
            Self::Internal(_) => "VA-CODEGEN-INTERNAL",
            Self::InvalidExpression(_) => "VA-CODEGEN-INVALID-EXPRESSION",
            Self::UnsupportedDigitalExecution { .. } => "VA-CODEGEN-UNSUPPORTED-AMS-DIGITAL",
            Self::StateRenumbering(_) => "VA-CODEGEN-STATE-RENUMBERING",
        }
    }
}

/// Diagnostic code for a failure that carries no phase-specific error kind.
const COMPILE_INPUT_CODE: &str = "VA-INPUT-IO";
/// Diagnostic code for an invalid or unsafe virtual source bundle.
const COMPILE_VIRTUAL_SOURCE_CODE: &str = "VA-INPUT-VIRTUAL-SOURCE";
/// Diagnostic code for a cooperative cancellation checkpoint.
const COMPILE_CANCELLED_CODE: &str = "VA-INPUT-CANCELLED";
/// Diagnostic code for a module that could not be selected.
pub(crate) const COMPILE_MODULE_SELECTION_CODE: &str = "VA-MODULE-SELECTION";
/// How the refusal of a source that declares several modules ends when the
/// compile named none. A host replaces it with how its users name one
/// ([`crate::SourceCompileDiagnostic::explain_module_selection`]).
pub(crate) const SELECT_ONE_BY_NAME: &str = "select one by name";
/// Diagnostic code for a required backend that did not qualify.
const COMPILE_BACKEND_QUALIFICATION_CODE: &str = "VA-BACKEND-QUALIFICATION";
/// Diagnostic code for a source nested deeper than can be compiled here.
const COMPILE_NESTING_CODE: &str = "VA-INPUT-NESTING";
/// Diagnostic code for a fault of the compiler itself.
const COMPILE_FAULT_CODE: &str = "VA-COMPILER-FAULT";
/// Diagnostic code for a collected failure that carries no errors of its own.
const COMPILE_MULTIPLE_CODE: &str = "VA-COMPILE-FAILED";

impl CompileError {
    /// Create a semantic error
    pub fn semantic(error: SemanticError) -> Self {
        Self::Semantic(error)
    }

    /// Stable diagnostic code for this failure. See [`LexerErrorKind::code`].
    ///
    /// [`Self::Multiple`] reports the code of its first collected error: a
    /// collection is not itself a diagnosable condition, and every caller that
    /// needs each code flattens the collection through
    /// [`crate::compile_diagnostics`] instead.
    pub fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::IoError { .. } => COMPILE_INPUT_CODE,
            Self::Preprocess(error) => error.code(),
            Self::Lexer(error) => error.kind.code(),
            Self::Parser(error) => error.kind.code(),
            Self::Semantic(error) => error.kind.code(),
            Self::CodeGen(error) => error.kind.code(),
            Self::ModuleSelection(_) => COMPILE_MODULE_SELECTION_CODE,
            Self::VirtualSource(_) => COMPILE_VIRTUAL_SOURCE_CODE,
            Self::BackendQualification(_) => COMPILE_BACKEND_QUALIFICATION_CODE,
            Self::Cancelled(_) => COMPILE_CANCELLED_CODE,
            Self::Fault { .. } => COMPILE_FAULT_CODE,
            Self::NestingTooDeep { .. } => COMPILE_NESTING_CODE,
            Self::Multiple(errors) => errors
                .first()
                .map_or(COMPILE_MULTIPLE_CODE, Self::diagnostic_code),
        }
    }
}

// Convenient From implementations for building errors
impl From<std::io::Error> for CompileError {
    fn from(e: std::io::Error) -> Self {
        Self::IoError {
            message: e.to_string(),
        }
    }
}
