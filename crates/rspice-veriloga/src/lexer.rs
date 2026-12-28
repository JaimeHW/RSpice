//! Verilog-A/AMS Lexer
//!
//! Tokenizes Verilog-A source code according to the LRM 2.4 specification.
//! Handles all lexical elements including:
//!
//! - Keywords (module, endmodule, analog, parameter, etc.)
//! - Operators (arithmetic, comparison, contribution `<+`)
//! - Identifiers and system identifiers ($temperature, $vt)
//! - Numeric literals (integer, real, with scale factors)
//! - String literals
//! - Comments (line and block)
//! - Compiler directives (`include, `define, etc.)

use crate::error::{LexerError, LexerErrorKind};
use crate::numeric_literal::parse_integer_literal;
use crate::source::{SourceId, Span};

/// Token produced by the lexer
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// The raw text of the token (for identifiers, numbers, strings)
    pub text: Option<String>,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self {
            kind,
            span,
            text: None,
        }
    }

    pub fn with_text(kind: TokenKind, span: Span, text: impl Into<String>) -> Self {
        Self {
            kind,
            span,
            text: Some(text.into()),
        }
    }

    /// How a diagnostic names this token: its source text in quotes, or
    /// [`TokenKind::spelling`] for a token whose text is not worth quoting.
    pub fn describe(&self) -> String {
        match (&self.text, self.kind) {
            (_, TokenKind::Eof | TokenKind::StringLiteral) | (None, _) => {
                self.kind.spelling().to_owned()
            }
            (Some(text), _) => format!("'{text}'"),
        }
    }
}

/// Token kinds for Verilog-A/AMS
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // === Literals ===
    /// Integer literal: 123, 0xFF, 0b101
    IntegerLiteral,
    /// A based literal with unknown bits or too wide for the analog integer IR.
    ///
    /// Kept apart from [`TokenKind::IntegerLiteral`] so its bit planes and
    /// declared width cannot be lost through the analog integer representation.
    FourStateLiteral,
    /// Real literal: 1.5, 1e-3, 2.5M
    RealLiteral,
    /// SystemVerilog integer or fixed-point number with an adjacent time unit.
    TimeLiteral,
    /// One simulation precision step in a clocking skew.
    OneStep,
    /// String literal: "hello"
    StringLiteral,

    // === Identifiers ===
    /// Regular identifier: foo, bar123
    Identifier,
    /// System identifier: $temperature, $vt
    SystemIdentifier,
    /// Escaped identifier: \foo+bar
    EscapedIdentifier,

    // === Keywords - Module Structure ===
    Module,
    Macromodule,
    Endmodule,
    Connectmodule,

    // === Keywords - SystemVerilog (IEEE 1800-2017), reserved only under its
    // keyword set; see `crate::keyword_sets` ===
    /// `package` (section 26.2).
    Package,
    /// `endpackage`.
    Endpackage,
    /// `import` (section 26.3).
    Import,
    /// `nettype` (section 6.6.7).
    Nettype,
    /// An IEEE 1800-2017 reserved word outside the SystemVerilog subset this
    /// compiler reads. The token's `text` carries the word, so the refusal can
    /// name it; like [`TokenKind::AmsDigital`] it is never accepted as a name.
    SvReserved,

    // === Keywords - Connect rules (Verilog-AMS section 7.7) ===
    /// `connectrules`, opening a connect specification block.
    Connectrules,
    /// `endconnectrules`.
    Endconnectrules,
    /// `connect`, opening either form of connect specification statement.
    Connect,
    /// `resolveto`, which makes a `connect` statement the resolution form
    /// rather than the auto-insertion form.
    Resolveto,
    /// `merged`, one of the two `connect_mode` spellings.
    Merged,
    /// `split`, the other.
    Split,

    // === Keywords - Ports ===
    Input,
    Output,
    Inout,

    // === Keywords - Types ===
    Real,
    Integer,
    String,
    Genvar,

    // === Keywords - Parameter ===
    Parameter,
    Localparam,
    Aliasparam,

    // === Keywords - Disciplines (Verilog-AMS) ===
    Discipline,
    Enddiscipline,
    Nature,
    Endnature,
    Potential,
    Flow,
    Domain,
    Discrete,
    Continuous,

    // === Keywords - Nets ===
    Wire,
    /// `reg`: the IEEE 1364-2005 procedural variable type.
    Reg,
    /// Real nets share the grammar of LRM 2.4 Syntax 3-8. The token's
    /// spelling selects the value domain and resolution.
    Wreal,
    Ground,
    Electrical, // Common discipline
    Voltage,    // Common discipline
    Current,    // Common discipline

    // === Keywords - Analog Block ===
    Analog,
    Initial,
    Begin,
    End,
    Fork,
    Join,

    // === Keywords - Digital Processes (IEEE 1364) ===
    /// `always`: opens a procedural process that re-executes forever.
    Always,
    /// `signed` / `unsigned` range qualifiers on a net, variable, or port.
    ///
    /// Both remain reported by [`TokenKind::is_keyword`], so a Verilog-A
    /// source that already declares `real signed;` keeps that name.
    Signed,
    Unsigned,

    // === Keywords - Control Flow ===
    If,
    Else,
    Case,
    Casex,
    Casez,
    Endcase,
    Default,
    For,
    While,
    Repeat,
    Forever,
    Disable,

    // === Keywords - Events ===
    Posedge,
    Negedge,
    Cross,
    Above,
    Timer,
    Final,

    // === Keywords - Other ===
    Function,
    Endfunction,
    Task,
    Endtask,
    Specify,
    Endspecify,
    Assign,
    Deassign,
    Force,
    Release,
    Generate,
    Endgenerate,
    Exclude,
    From,
    Inf,
    Abstol,
    Access,
    Units,
    #[allow(non_camel_case_types)]
    Idt_Nature,
    #[allow(non_camel_case_types)]
    Ddt_Nature,

    // === Keywords - Verilog-AMS digital (IEEE 1364) ===
    /// A reserved digital keyword this compiler recognizes only so that it can
    /// be refused by name.
    ///
    /// RSpice compiles the continuous (analog) subset of Verilog-AMS. The
    /// digital half of the language lexes here so that `always @(posedge clk)`
    /// stops at `always` with a construct-specific diagnostic, instead of
    /// reaching the parser as an ordinary identifier and dying as an
    /// unrecognized module item — or worse, being silently absorbed into some
    /// analog production.
    ///
    /// One kind covers the whole set because every member has exactly one
    /// behavior: refusal. The token's `text` carries the exact keyword, so the
    /// diagnostic can name it.
    ///
    /// Deliberately **not** reported by [`TokenKind::is_keyword`]: that
    /// predicate is what lets a keyword stand in as an identifier, and these
    /// keywords must never be accepted in an identifier position.
    AmsDigital,

    // === Operators - Arithmetic ===
    Plus,     // +
    Minus,    // -
    Star,     // *
    Slash,    // /
    Percent,  // %
    StarStar, // ** (power)

    // === Operators - Comparison ===
    Eq, // ==
    Ne, // !=
    /// `===`, the case-equality operator of IEEE 1364-2005 section 5.1.8.
    ///
    /// A different operator from [`TokenKind::Eq`], not a spelling of it: `===`
    /// compares `x` and `z` as ordinary values and always yields a definite
    /// bit, where `==` yields `x` as soon as either operand has one.
    CaseEq, // ===
    /// `!==`, the negation of [`TokenKind::CaseEq`].
    CaseNe, // !==
    WildcardEq, // ==?
    WildcardNe, // !=?
    Lt, // <
    Le, // <=
    Gt, // >
    Ge, // >=

    // === Operators - Logical ===
    And, // &&
    Or,  // ||
    Not, // !

    // === Operators - Bitwise ===
    BitAnd, // &
    BitOr,  // |
    BitXor, // ^
    /// `~^` or `^~`, the bitwise XNOR of IEEE 1364-2005 section 5.1.9.
    ///
    /// One kind for both spellings because the standard defines them as one
    /// operator; the source text stays on the token for a diagnostic that has
    /// to quote what the author wrote.
    BitXnor,
    BitNot, // ~
    Shl,    // <<
    Shr,    // >>
    /// `>>>`, the arithmetic right shift of IEEE 1364-2005 section 5.1.12.
    ///
    /// `<<<` has no token of its own: the standard makes it the same operation
    /// as `<<`, so the lexer spells it [`Self::Shl`] and nothing downstream has
    /// to be told that two names mean one shift.
    ArithShr,

    // === Operators - Assignment ===
    Assign_, // =

    // === Operators - Contribution (Verilog-A specific) ===
    Contribute, // <+

    // === Operators - Conditional ===
    Question, // ?
    Colon,    // :
    At,       // @

    // === Delimiters ===
    LParen,                 // (
    RParen,                 // )
    LBracket,               // [
    RBracket,               // ]
    LBrace,                 // {
    AssignmentPatternStart, // '{
    CastQuote,              // SystemVerilog type'(expression)
    RBrace,                 // }
    Comma,                  // ,
    Semicolon,              // ;
    Dot,                    // .
    Hash,                   // #
    DoubleHash,             // ##
    OverlappedImplication,
    NonoverlappedImplication,
    /// `::`, the class scope resolution operator of IEEE 1800-2017 section
    /// 26.3 (`p::x`). Lexed only under the SystemVerilog keyword set.
    ColonColon,

    // === Compiler Directives ===
    Directive, // `include, `define, etc.
    /// Where the keyword set in force changes: the token's `text` is the
    /// specifier of the set the text that follows is read under. Only ever
    /// between design elements; see `crate::keyword_sets`.
    KeywordSet,

    // === Special ===
    Eof,
    Error,
}

impl TokenKind {
    /// Get the keyword for a string, if it matches
    pub fn keyword(s: &str) -> Option<TokenKind> {
        Some(match s {
            // Module structure
            "module" => TokenKind::Module,
            "macromodule" => TokenKind::Macromodule,
            "endmodule" => TokenKind::Endmodule,
            "connectmodule" => TokenKind::Connectmodule,

            // Connect rules. All six are reserved words in Verilog-AMS LRM 2.4
            // Annex B, and Annex C.16 lists them among the keywords Verilog-A
            // does not use — which is why none of them was reserved before the
            // grammar that needs them existed.
            "connectrules" => TokenKind::Connectrules,
            "endconnectrules" => TokenKind::Endconnectrules,
            "connect" => TokenKind::Connect,
            "resolveto" => TokenKind::Resolveto,
            "merged" => TokenKind::Merged,
            "split" => TokenKind::Split,

            // Ports
            "input" => TokenKind::Input,
            "output" => TokenKind::Output,
            "inout" => TokenKind::Inout,

            // Types
            "real" => TokenKind::Real,
            "integer" => TokenKind::Integer,
            "string" => TokenKind::String,
            "genvar" => TokenKind::Genvar,

            // Parameters
            "parameter" => TokenKind::Parameter,
            "localparam" => TokenKind::Localparam,
            "aliasparam" => TokenKind::Aliasparam,

            // Disciplines
            "discipline" => TokenKind::Discipline,
            "enddiscipline" => TokenKind::Enddiscipline,
            "nature" => TokenKind::Nature,
            "endnature" => TokenKind::Endnature,
            "potential" => TokenKind::Potential,
            "flow" => TokenKind::Flow,
            "domain" => TokenKind::Domain,
            "discrete" => TokenKind::Discrete,
            "continuous" => TokenKind::Continuous,

            // Nets
            // The IEEE 1364-2005 section 4.6 net types share one kind; the
            // parser reads which one back off the token's text.
            "wire" | "tri" | "wand" | "triand" | "wor" | "trior" | "tri0" | "tri1" | "supply0"
            | "supply1" | "uwire" => TokenKind::Wire,
            "reg" => TokenKind::Reg,
            "wreal" | "wrealsum" | "wrealavg" | "wrealmin" | "wrealmax" | "wreal4state" => {
                TokenKind::Wreal
            }
            "signed" => TokenKind::Signed,
            "unsigned" => TokenKind::Unsigned,
            "ground" => TokenKind::Ground,
            "electrical" => TokenKind::Electrical,
            "voltage" => TokenKind::Voltage,
            "current" => TokenKind::Current,

            // Analog block
            "analog" => TokenKind::Analog,
            "initial" => TokenKind::Initial,
            "always" => TokenKind::Always,
            "begin" => TokenKind::Begin,
            "end" => TokenKind::End,
            "fork" => TokenKind::Fork,
            "join" => TokenKind::Join,

            // Control flow
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "case" => TokenKind::Case,
            "casex" => TokenKind::Casex,
            "casez" => TokenKind::Casez,
            "endcase" => TokenKind::Endcase,
            "default" => TokenKind::Default,
            "for" => TokenKind::For,
            "while" => TokenKind::While,
            "repeat" => TokenKind::Repeat,
            "forever" => TokenKind::Forever,
            "disable" => TokenKind::Disable,

            // Events
            "posedge" => TokenKind::Posedge,
            "negedge" => TokenKind::Negedge,
            "cross" => TokenKind::Cross,
            "above" => TokenKind::Above,
            "timer" => TokenKind::Timer,
            "final" => TokenKind::Final,

            // Other
            "function" => TokenKind::Function,
            "endfunction" => TokenKind::Endfunction,
            "task" => TokenKind::Task,
            "endtask" => TokenKind::Endtask,
            "specify" => TokenKind::Specify,
            "endspecify" => TokenKind::Endspecify,
            "assign" => TokenKind::Assign,
            "deassign" => TokenKind::Deassign,
            "force" => TokenKind::Force,
            "release" => TokenKind::Release,
            "generate" => TokenKind::Generate,
            "endgenerate" => TokenKind::Endgenerate,
            "exclude" => TokenKind::Exclude,
            "from" => TokenKind::From,
            "inf" => TokenKind::Inf,
            "abstol" => TokenKind::Abstol,
            "access" => TokenKind::Access,
            "units" => TokenKind::Units,
            "idt_nature" => TokenKind::Idt_Nature,
            "ddt_nature" => TokenKind::Ddt_Nature,

            // IEEE 1364 / Verilog-AMS digital keywords. Reserved here purely so
            // the parser can refuse them by name; see [`TokenKind::AmsDigital`].
            //
            // Excluded on purpose:
            //   * `table` / `endtable` and gate-primitive names (`and`, `or`,
            //     `not`, `buf`, `nmos`, `tran`, ...). `table` is only reachable
            //     inside a `primitive`, whose parser reads it by its text; a
            //     gate name is recognized by its text in instance position.
            //     Reserving them would buy no fail-closed coverage while
            //     stealing identifier space from plausible model variable
            //     names.
            //   * `disable`, `assign`, `force`, `release`, `wire`, `task`,
            //     `fork`, `casex`, ... — these already have their own token
            //     kinds above and are refused by the parser at the positions
            //     where they are constructs, while remaining usable as
            //     identifiers exactly where they are today.
            //   * `always`, `reg`, `signed`, `unsigned` — the wave-1 digital
            //     grammar has productions for these now, so they carry their
            //     own kinds above instead of a blanket refusal.
            "defparam" => TokenKind::AmsDigital,
            "edge" => TokenKind::AmsDigital,
            "event" => TokenKind::AmsDigital,
            "primitive" => TokenKind::AmsDigital,
            "endprimitive" => TokenKind::AmsDigital,
            "realtime" => TokenKind::AmsDigital,
            "scalared" => TokenKind::AmsDigital,
            "time" => TokenKind::AmsDigital,
            "trireg" => TokenKind::AmsDigital,
            "vectored" => TokenKind::AmsDigital,
            "wait" => TokenKind::AmsDigital,

            _ => return None,
        })
    }

    /// How a diagnostic names a token of this kind: the source text of a
    /// keyword, operator or delimiter in quotes, and a description of the
    /// kinds whose text varies.
    pub fn spelling(self) -> &'static str {
        match self {
            TokenKind::IntegerLiteral => "an integer",
            TokenKind::FourStateLiteral => "a based literal",
            TokenKind::RealLiteral => "a real number",
            TokenKind::TimeLiteral => "a time literal such as 1ns or 250ps",
            TokenKind::OneStep => "'1step'",
            TokenKind::StringLiteral => "a string",
            TokenKind::Identifier | TokenKind::EscapedIdentifier => "an identifier",
            TokenKind::SystemIdentifier => "a system task or function name",
            TokenKind::Module => "'module'",
            TokenKind::Macromodule => "'macromodule'",
            TokenKind::Endmodule => "'endmodule'",
            TokenKind::Connectmodule => "'connectmodule'",
            TokenKind::Connectrules => "'connectrules'",
            TokenKind::Endconnectrules => "'endconnectrules'",
            TokenKind::Connect => "'connect'",
            TokenKind::Resolveto => "'resolveto'",
            TokenKind::Merged => "'merged'",
            TokenKind::Split => "'split'",
            TokenKind::Input => "'input'",
            TokenKind::Output => "'output'",
            TokenKind::Inout => "'inout'",
            TokenKind::Real => "'real'",
            TokenKind::Integer => "'integer'",
            TokenKind::String => "'string'",
            TokenKind::Genvar => "'genvar'",
            TokenKind::Parameter => "'parameter'",
            TokenKind::Localparam => "'localparam'",
            TokenKind::Aliasparam => "'aliasparam'",
            TokenKind::Discipline => "'discipline'",
            TokenKind::Enddiscipline => "'enddiscipline'",
            TokenKind::Nature => "'nature'",
            TokenKind::Endnature => "'endnature'",
            TokenKind::Potential => "'potential'",
            TokenKind::Flow => "'flow'",
            TokenKind::Domain => "'domain'",
            TokenKind::Discrete => "'discrete'",
            TokenKind::Continuous => "'continuous'",
            TokenKind::Wire => "'wire'",
            TokenKind::Reg => "'reg'",
            TokenKind::Wreal => "'wreal'",
            TokenKind::Ground => "'ground'",
            TokenKind::Electrical => "'electrical'",
            TokenKind::Voltage => "'voltage'",
            TokenKind::Current => "'current'",
            TokenKind::Analog => "'analog'",
            TokenKind::Initial => "'initial'",
            TokenKind::Begin => "'begin'",
            TokenKind::End => "'end'",
            TokenKind::Fork => "'fork'",
            TokenKind::Join => "'join'",
            TokenKind::Always => "'always'",
            TokenKind::Signed => "'signed'",
            TokenKind::Unsigned => "'unsigned'",
            TokenKind::If => "'if'",
            TokenKind::Else => "'else'",
            TokenKind::Case => "'case'",
            TokenKind::Casex => "'casex'",
            TokenKind::Casez => "'casez'",
            TokenKind::Endcase => "'endcase'",
            TokenKind::Default => "'default'",
            TokenKind::For => "'for'",
            TokenKind::While => "'while'",
            TokenKind::Repeat => "'repeat'",
            TokenKind::Forever => "'forever'",
            TokenKind::Disable => "'disable'",
            TokenKind::Posedge => "'posedge'",
            TokenKind::Negedge => "'negedge'",
            TokenKind::Cross => "'cross'",
            TokenKind::Above => "'above'",
            TokenKind::Timer => "'timer'",
            TokenKind::Final => "'final'",
            TokenKind::Function => "'function'",
            TokenKind::Endfunction => "'endfunction'",
            TokenKind::Task => "'task'",
            TokenKind::Endtask => "'endtask'",
            TokenKind::Specify => "'specify'",
            TokenKind::Endspecify => "'endspecify'",
            TokenKind::Assign => "'assign'",
            TokenKind::Deassign => "'deassign'",
            TokenKind::Force => "'force'",
            TokenKind::Release => "'release'",
            TokenKind::Generate => "'generate'",
            TokenKind::Endgenerate => "'endgenerate'",
            TokenKind::Exclude => "'exclude'",
            TokenKind::From => "'from'",
            TokenKind::Inf => "'inf'",
            TokenKind::Abstol => "'abstol'",
            TokenKind::Access => "'access'",
            TokenKind::Units => "'units'",
            TokenKind::Idt_Nature => "'idt_nature'",
            TokenKind::Ddt_Nature => "'ddt_nature'",
            TokenKind::AmsDigital => "a digital keyword",
            TokenKind::Package => "'package'",
            TokenKind::Endpackage => "'endpackage'",
            TokenKind::Import => "'import'",
            TokenKind::Nettype => "'nettype'",
            TokenKind::SvReserved => "a SystemVerilog keyword",
            TokenKind::ColonColon => "'::'",
            TokenKind::KeywordSet => "a keyword-set change",
            TokenKind::Plus => "'+'",
            TokenKind::Minus => "'-'",
            TokenKind::Star => "'*'",
            TokenKind::Slash => "'/'",
            TokenKind::Percent => "'%'",
            TokenKind::StarStar => "'**'",
            TokenKind::Eq => "'=='",
            TokenKind::Ne => "'!='",
            TokenKind::CaseEq => "'==='",
            TokenKind::CaseNe => "'!=='",
            TokenKind::WildcardEq => "'==?'",
            TokenKind::WildcardNe => "'!=?'",
            TokenKind::Lt => "'<'",
            TokenKind::Le => "'<='",
            TokenKind::Gt => "'>'",
            TokenKind::Ge => "'>='",
            TokenKind::And => "'&&'",
            TokenKind::Or => "'||'",
            TokenKind::Not => "'!'",
            TokenKind::BitAnd => "'&'",
            TokenKind::BitOr => "'|'",
            TokenKind::BitXor => "'^'",
            TokenKind::BitXnor => "'~^'",
            TokenKind::BitNot => "'~'",
            TokenKind::Shl => "'<<'",
            TokenKind::Shr => "'>>'",
            TokenKind::ArithShr => "'>>>'",
            TokenKind::Assign_ => "'='",
            TokenKind::Contribute => "'<+'",
            TokenKind::Question => "'?'",
            TokenKind::Colon => "':'",
            TokenKind::At => "'@'",
            TokenKind::LParen => "'('",
            TokenKind::RParen => "')'",
            TokenKind::LBracket => "'['",
            TokenKind::RBracket => "']'",
            TokenKind::LBrace => "'{'",
            TokenKind::AssignmentPatternStart => "''{'",
            TokenKind::CastQuote => "cast apostrophe",
            TokenKind::RBrace => "'}'",
            TokenKind::Comma => "','",
            TokenKind::Semicolon => "';'",
            TokenKind::Dot => "'.'",
            TokenKind::Hash => "'#'",
            TokenKind::DoubleHash => "'##'",
            TokenKind::OverlappedImplication => "'|->'",
            TokenKind::NonoverlappedImplication => "'|=>'",
            TokenKind::Directive => "a compiler directive",
            TokenKind::Eof => "end of file",
            TokenKind::Error => "an invalid token",
        }
    }

    /// Check if this token kind is a keyword
    pub fn is_keyword(self) -> bool {
        matches!(
            self,
            TokenKind::Module
                | TokenKind::Macromodule
                | TokenKind::Endmodule
                | TokenKind::Connectmodule
                | TokenKind::Connectrules
                | TokenKind::Endconnectrules
                | TokenKind::Connect
                | TokenKind::Resolveto
                | TokenKind::Merged
                | TokenKind::Split
                | TokenKind::Input
                | TokenKind::Output
                | TokenKind::Inout
                | TokenKind::Real
                | TokenKind::Integer
                | TokenKind::String
                | TokenKind::Genvar
                | TokenKind::Parameter
                | TokenKind::Localparam
                | TokenKind::Aliasparam
                | TokenKind::Discipline
                | TokenKind::Enddiscipline
                | TokenKind::Nature
                | TokenKind::Endnature
                | TokenKind::Potential
                | TokenKind::Flow
                | TokenKind::Domain
                | TokenKind::Discrete
                | TokenKind::Continuous
                | TokenKind::Wire
                // `signed` and `unsigned` are reserved by IEEE 1364, but this
                // compiler accepted them as ordinary names before the digital
                // grammar existed. They are read as range qualifiers only in
                // the declaration positions that ask for one, so a source with
                // `real signed;` keeps working.
                | TokenKind::Signed
                | TokenKind::Unsigned
                | TokenKind::Ground
                | TokenKind::Electrical
                | TokenKind::Voltage
                | TokenKind::Current
                | TokenKind::Analog
                | TokenKind::Initial
                | TokenKind::Begin
                | TokenKind::End
                | TokenKind::Fork
                | TokenKind::Join
                | TokenKind::If
                | TokenKind::Else
                | TokenKind::Case
                | TokenKind::Casex
                | TokenKind::Casez
                | TokenKind::Endcase
                | TokenKind::Default
                | TokenKind::For
                | TokenKind::While
                | TokenKind::Repeat
                | TokenKind::Forever
                | TokenKind::Disable
                | TokenKind::Posedge
                | TokenKind::Negedge
                | TokenKind::Cross
                | TokenKind::Above
                | TokenKind::Timer
                | TokenKind::Final
                | TokenKind::Function
                | TokenKind::Endfunction
                | TokenKind::Task
                | TokenKind::Endtask
                | TokenKind::Specify
                | TokenKind::Endspecify
                | TokenKind::Assign
                | TokenKind::Deassign
                | TokenKind::Force
                | TokenKind::Release
                | TokenKind::Generate
                | TokenKind::Endgenerate
                | TokenKind::Exclude
                | TokenKind::From
                | TokenKind::Inf
                | TokenKind::Abstol
                | TokenKind::Access
                | TokenKind::Units
                | TokenKind::Idt_Nature
                | TokenKind::Ddt_Nature
        )
    }
}

/// Lexer for Verilog-A/AMS source code
pub struct Lexer<'a> {
    source: &'a str,
    source_id: SourceId,
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    pos: usize,
    /// In `q = #5'hfa` and `q <= #5'hfa` the apostrophe starts the RHS.
    /// Standalone delays still accept a sized literal such as `#64'hff`.
    after_assignment: bool,
    intra_assignment_delay: bool,
    /// The reserved-word set in force (IEEE 1800-2017 section 22.14), which
    /// the preprocessor's markers set.
    keywords: crate::keyword_sets::KeywordSet,
    /// The design element the tokens so far have opened and not closed: its
    /// keyword and, once lexed, its name.
    element: Option<(&'static str, Option<String>)>,
}

impl<'a> Lexer<'a> {
    /// Create a new lexer for the given source
    pub fn new(source: &'a str, source_id: SourceId) -> Self {
        Self {
            source,
            source_id,
            chars: source.char_indices().peekable(),
            pos: 0,
            after_assignment: false,
            intra_assignment_delay: false,
            keywords: crate::keyword_sets::KeywordSet::VerilogAms,
            element: None,
        }
    }

    /// Collect all tokens from the source
    pub fn collect_tokens(mut self) -> Result<Vec<Token>, LexerError> {
        let mut tokens = Vec::new();
        loop {
            let token = self.next_token()?;
            let is_eof = token.kind == TokenKind::Eof;
            tokens.push(token);
            if is_eof {
                break;
            }
        }
        Ok(tokens)
    }

    /// Get the next token
    pub fn next_token(&mut self) -> Result<Token, LexerError> {
        loop {
            if let Some(token) = self.next_token_or_marker()? {
                self.intra_assignment_delay =
                    self.after_assignment && token.kind == TokenKind::Hash;
                self.after_assignment = matches!(token.kind, TokenKind::Assign_ | TokenKind::Le);
                self.track_element(&token);
                return Ok(token);
            }
        }
    }

    /// Which design element `token` opens or closes, if any (IEEE 1800-2017
    /// section 22.14 allows a keyword-set change only between them).
    fn track_element(&mut self, token: &Token) {
        let text = token.text.as_deref();
        let opens = match token.kind {
            TokenKind::Module => Some("module"),
            TokenKind::Macromodule => Some("macromodule"),
            TokenKind::Connectmodule => Some("connectmodule"),
            TokenKind::Package => Some("package"),
            TokenKind::AmsDigital if text == Some("primitive") => Some("primitive"),
            _ => None,
        };
        if let Some(keyword) = opens {
            self.element = Some((keyword, None));
            return;
        }
        match token.kind {
            TokenKind::Endmodule | TokenKind::Endpackage => self.element = None,
            TokenKind::AmsDigital if text == Some("endprimitive") => self.element = None,
            TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                if let Some((_, name @ None)) = &mut self.element {
                    *name = token.text.clone();
                }
            }
            _ => {}
        }
    }

    /// The next token, or `None` after a keyword-set marker that changes
    /// nothing.
    fn next_token_or_marker(&mut self) -> Result<Option<Token>, LexerError> {
        self.skip_whitespace_and_comments()?;
        let marker = format!("`{}", crate::keyword_sets::KEYWORD_MARKER);
        if self.source[self.pos..].starts_with(&marker)
            && !self.source[self.pos + marker.len()..]
                .starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return self.keyword_marker(marker.len());
        }
        self.scan_token().map(Some)
    }

    /// Read a keyword-set marker, `` `__rspice_keywords "<set>" "<cause>" ``,
    /// and switch to the set it names. A change is a [`TokenKind::KeywordSet`]
    /// token, so the parser knows each design element's language; a marker
    /// that changes nothing is no token at all.
    fn keyword_marker(&mut self, length: usize) -> Result<Option<Token>, LexerError> {
        let start = self.pos;
        for _ in 0..length {
            self.advance();
        }
        let mut operands = Vec::new();
        while operands.len() < 2 {
            while self.peek_char().is_some_and(|ch| ch == ' ' || ch == '\t') {
                self.advance();
            }
            if self.peek_char() != Some('"') {
                break;
            }
            let quote = self.pos;
            self.advance();
            operands.push(self.scan_string(quote)?.text.unwrap_or_default());
        }
        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        let set = operands
            .first()
            .and_then(|specifier| crate::keyword_sets::KeywordSet::from_marker(specifier))
            .ok_or_else(|| {
                LexerError::new(
                    LexerErrorKind::InvalidDirective(crate::keyword_sets::KEYWORD_MARKER.into()),
                    span,
                )
            })?;
        if set == self.keywords {
            return Ok(None);
        }
        if let Some((keyword, name)) = &self.element {
            return Err(LexerError::new(
                LexerErrorKind::KeywordSetInsideElement(Box::new(crate::error::KeywordSetChange {
                    element: match name {
                        Some(name) => format!("{keyword} `{name}`"),
                        None => (*keyword).to_owned(),
                    },
                    cause: operands.get(1).cloned().unwrap_or_default(),
                    specifier: set.specifier().to_owned(),
                })),
                span,
            ));
        }
        self.keywords = set;
        Ok(Some(Token::with_text(
            TokenKind::KeywordSet,
            span,
            set.specifier(),
        )))
    }

    /// One token of the source, from the cursor.
    fn scan_token(&mut self) -> Result<Token, LexerError> {
        let start = self.pos;
        let Some((_, ch)) = self.advance() else {
            return Ok(Token::new(
                TokenKind::Eof,
                Span::new(self.source_id, start as u32, self.pos as u32),
            ));
        };

        let kind = match ch {
            // Single character tokens
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            ',' => TokenKind::Comma,
            ';' => TokenKind::Semicolon,
            '.' if self.peek_char().is_some_and(|next| next.is_ascii_digit()) => {
                return self.scan_number(start, ch);
            }
            '.' => TokenKind::Dot,
            '@' => TokenKind::At,
            '?' => TokenKind::Question,
            ':' if self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
                && self.peek_char() == Some(':') =>
            {
                self.advance();
                TokenKind::ColonColon
            }
            ':' => TokenKind::Colon,
            // IEEE 1364-2005 annex A lexes by maximal munch, so `~^` is the
            // XNOR operator rather than a negation applied to an XOR. The two
            // readings agree for every four-state operand — `~(a ^ b)` and
            // `a ~^ b` run complementary tables — so nothing observable turns
            // on the choice; following the standard is what keeps a source
            // written for another tool reading the same way here.
            '~' if self.peek_char() == Some('^') => {
                self.advance();
                TokenKind::BitXnor
            }
            '~' => TokenKind::BitNot,
            '%' => TokenKind::Percent,

            // Multi-character operators
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => {
                if self.peek_char() == Some('*') {
                    self.advance();
                    TokenKind::StarStar
                } else {
                    TokenKind::Star
                }
            }
            '/' => TokenKind::Slash,
            '=' => {
                if self.peek_char() == Some('=') {
                    self.advance();
                    if self.peek_char() == Some('=') {
                        self.advance();
                        TokenKind::CaseEq
                    } else if self.peek_char() == Some('?')
                        && self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
                    {
                        self.advance();
                        TokenKind::WildcardEq
                    } else {
                        TokenKind::Eq
                    }
                } else {
                    TokenKind::Assign_
                }
            }
            '!' => {
                if self.peek_char() == Some('=') {
                    self.advance();
                    if self.peek_char() == Some('=') {
                        self.advance();
                        TokenKind::CaseNe
                    } else if self.peek_char() == Some('?')
                        && self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
                    {
                        self.advance();
                        TokenKind::WildcardNe
                    } else {
                        TokenKind::Ne
                    }
                } else {
                    TokenKind::Not
                }
            }
            '<' => {
                if self.peek_char() == Some('+') {
                    self.advance();
                    TokenKind::Contribute
                } else if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::Le
                } else if self.peek_char() == Some('<') {
                    self.advance();
                    // IEEE 1364-2005 section 5.1.12 defines `<<<` as the same
                    // operation as `<<` — both fill the vacated positions with
                    // zero — so the third `<` is consumed and the two spellings
                    // become one token.
                    if self.peek_char() == Some('<') {
                        self.advance();
                    }
                    TokenKind::Shl
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.peek_char() == Some('=') {
                    self.advance();
                    TokenKind::Ge
                } else if self.peek_char() == Some('>') {
                    self.advance();
                    if self.peek_char() == Some('>') {
                        self.advance();
                        TokenKind::ArithShr
                    } else {
                        TokenKind::Shr
                    }
                } else {
                    TokenKind::Gt
                }
            }
            '&' => {
                if self.peek_char() == Some('&') {
                    self.advance();
                    TokenKind::And
                } else {
                    TokenKind::BitAnd
                }
            }
            '|' if self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
                && self.source[self.pos..].starts_with("->") =>
            {
                self.advance();
                self.advance();
                TokenKind::OverlappedImplication
            }
            '|' if self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
                && self.source[self.pos..].starts_with("=>") =>
            {
                self.advance();
                self.advance();
                TokenKind::NonoverlappedImplication
            }
            '|' => {
                if self.peek_char() == Some('|') {
                    self.advance();
                    TokenKind::Or
                } else {
                    TokenKind::BitOr
                }
            }
            '^' => {
                if self.peek_char() == Some('~') {
                    self.advance();
                    TokenKind::BitXnor
                } else {
                    TokenKind::BitXor
                }
            }
            '#' => {
                if self.peek_char() == Some('#') {
                    self.advance();
                    TokenKind::DoubleHash
                } else {
                    TokenKind::Hash
                }
            }
            // Assignment pattern `'{ ... }` (distinct from concatenation).
            '\'' if self.peek_char() == Some('{') => {
                self.advance();
                TokenKind::AssignmentPatternStart
            }
            '\'' if self.is_cast_quote(self.chars.clone().next().map(|(_, ch)| ch)) => {
                TokenKind::CastQuote
            }
            // Unsized based integer literal (`'hff`, `'sb10`, ...).
            '\'' => return self.scan_based_number(start),

            // Compiler directive
            '`' => return self.scan_directive(start),

            // String literal
            '"' => return self.scan_string(start),

            // System identifier
            '$' => return self.scan_system_identifier(start),

            // Escaped identifier
            '\\' => return self.scan_escaped_identifier(start),

            // Number or identifier
            _ => {
                if ch.is_ascii_digit() {
                    return self.scan_number(start, ch);
                } else if ch.is_ascii_alphabetic() || ch == '_' {
                    return self.scan_identifier(start);
                } else {
                    return Err(LexerError::new(
                        LexerErrorKind::UnexpectedChar(ch),
                        Span::new(self.source_id, start as u32, self.pos as u32),
                    ));
                }
            }
        };

        Ok(Token::new(
            kind,
            Span::new(self.source_id, start as u32, self.pos as u32),
        ))
    }

    fn advance(&mut self) -> Option<(usize, char)> {
        let result = self.chars.next();
        if let Some((i, ch)) = result {
            self.pos = i + ch.len_utf8();
        }
        result
    }

    fn peek_char(&mut self) -> Option<char> {
        self.chars.peek().map(|(_, ch)| *ch)
    }

    fn skip_whitespace_and_comments(&mut self) -> Result<(), LexerError> {
        loop {
            // Skip whitespace
            while let Some(ch) = self.peek_char() {
                if ch.is_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }

            // Check for comments - peek first to see if it's // or /*
            if self.peek_char() == Some('/') {
                // We need to look ahead another character WITHOUT consuming
                // Clone the iterator to peek ahead
                let mut lookahead = self.chars.clone();
                lookahead.next(); // skip the '/'
                let next_char = lookahead.next().map(|(_, c)| c);

                if next_char == Some('/') {
                    // Line comment
                    let _start = self.pos;
                    self.advance(); // consume '/'
                    self.advance(); // consume second '/'
                    while let Some(ch) = self.peek_char() {
                        if ch == '\n' {
                            break;
                        }
                        self.advance();
                    }
                } else if next_char == Some('*') {
                    // Block comment
                    let start = self.pos;
                    self.advance(); // consume '/'
                    self.advance(); // consume '*'
                    loop {
                        match self.advance() {
                            Some((_, '*')) if self.peek_char() == Some('/') => {
                                self.advance();
                                break;
                            }
                            Some(_) => {}
                            None => {
                                return Err(LexerError::new(
                                    LexerErrorKind::UnterminatedComment,
                                    Span::new(self.source_id, start as u32, self.pos as u32),
                                ));
                            }
                        }
                    }
                } else {
                    // Not a comment, just a slash operator - don't consume it
                    break;
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn scan_identifier(&mut self, start: usize) -> Result<Token, LexerError> {
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
                self.advance();
            } else {
                break;
            }
        }

        let text = &self.source[start..self.pos];
        let span = Span::new(self.source_id, start as u32, self.pos as u32);

        // Check for keywords - preserve text for parser to use as identifier if needed
        if let Some(keyword) = self.keywords.keyword(text) {
            Ok(Token::with_text(keyword, span, text))
        } else {
            Ok(Token::with_text(TokenKind::Identifier, span, text))
        }
    }

    fn scan_system_identifier(&mut self, start: usize) -> Result<Token, LexerError> {
        // Already consumed '$'. IEEE 1364-2005 section 3.9 (A.9.3): later
        // characters may include `$`, which `$test$plusargs` and
        // `$value$plusargs` need.
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
                self.advance();
            } else {
                break;
            }
        }

        let text = &self.source[start..self.pos];
        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        Ok(Token::with_text(TokenKind::SystemIdentifier, span, text))
    }

    fn scan_escaped_identifier(&mut self, start: usize) -> Result<Token, LexerError> {
        // Already consumed '\'
        while let Some(ch) = self.peek_char() {
            if ch.is_whitespace() {
                break;
            }
            self.advance();
        }

        let text = &self.source[start..self.pos];
        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        Ok(Token::with_text(TokenKind::EscapedIdentifier, span, text))
    }

    fn scan_number(&mut self, start: usize, first: char) -> Result<Token, LexerError> {
        let mut has_dot = first == '.';
        let mut has_exp = false;

        // Continue scanning decimal digits. The LRM permits underscores
        // anywhere after the first character of a number, including between
        // digits in the width of a based literal.
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_digit() || ch == '_' {
                self.advance();
            } else if !self.intra_assignment_delay
                && !has_dot
                && !has_exp
                && (ch == '\'' || ch.is_whitespace())
                && self.based_literal_apostrophe_follows()
            {
                while self.peek_char().is_some_and(char::is_whitespace) {
                    self.advance();
                }
                self.advance(); // apostrophe established by the lookahead
                return self.scan_based_number(start);
            } else if ch == '.' && !has_dot && !has_exp {
                self.advance();
                if !self.peek_char().is_some_and(|next| next.is_ascii_digit()) {
                    let text = &self.source[start..self.pos];
                    return Err(LexerError::new(
                        LexerErrorKind::InvalidNumber(format!(
                            "{text} needs a digit after the decimal point, for example {text}0"
                        )),
                        Span::new(self.source_id, start as u32, self.pos as u32),
                    ));
                }
                has_dot = true;
            } else if (ch == 'e' || ch == 'E') && !has_exp {
                has_exp = true;
                self.advance();
                // Optional sign after exponent
                if let Some(sign) = self.peek_char()
                    && (sign == '+' || sign == '-')
                {
                    self.advance();
                }
                while self.peek_char() == Some('_') {
                    self.advance();
                }
                if !self.peek_char().is_some_and(|next| next.is_ascii_digit()) {
                    let text = self.source[start..self.pos].to_string();
                    return Err(LexerError::new(
                        LexerErrorKind::InvalidNumber(text),
                        Span::new(self.source_id, start as u32, self.pos as u32),
                    ));
                }
            } else {
                break;
            }
        }

        // IEEE 1800-2017 section 5.8. Recognize the complete unit before
        // Verilog-AMS can take its first letter as a scale factor.
        if self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
            && !has_exp
            && first != '.'
        {
            if &self.source[start..self.pos] == "1"
                && let Some(rest) = self.source[self.pos..].strip_prefix("step")
                && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
            {
                for _ in 0..4 {
                    self.advance();
                }
                return Ok(Token::with_text(
                    TokenKind::OneStep,
                    Span::new(self.source_id, start as u32, self.pos as u32),
                    "1step",
                ));
            }
            let len = match self.source.as_bytes().get(self.pos..) {
                Some([b's', ..]) => 1,
                Some([b'm' | b'u' | b'n' | b'p' | b'f', b's', ..]) => 2,
                _ => 0,
            };
            if len != 0 {
                for _ in 0..len {
                    self.advance();
                }
                return Ok(Token::with_text(
                    TokenKind::TimeLiteral,
                    Span::new(self.source_id, start as u32, self.pos as u32),
                    &self.source[start..self.pos],
                ));
            }
        }

        // Check for scale factors (T, G, M, k, m, u, n, p, f, a)
        let mut has_scale = false;
        if let Some(ch) = self.peek_char()
            && matches!(
                ch,
                'T' | 'G' | 'M' | 'k' | 'K' | 'm' | 'u' | 'n' | 'p' | 'f' | 'a'
            )
            // A bare delay can touch its next identifier, as in `#1next=0;`.
            // Its first letter is not a Verilog-AMS scale factor.
            && (self.keywords != crate::keyword_sets::KeywordSet::SystemVerilog2017
                || !self.source.as_bytes().get(self.pos + 1).is_some_and(|c| {
                    c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$'
                })
                || self.source.as_bytes()[self.pos..].get(..3).is_some_and(|suffix| {
                    suffix.eq_ignore_ascii_case(b"meg")
                }))
        {
            has_scale = true;
            self.advance();
            // SPICE-compatible 'meg' suffix: only consume "eg" as a unit so
            // that "1me" is never mangled into a phantom scale factor.
            if ch == 'm' || ch == 'M' {
                let mut lookahead = self.chars.clone();
                let next1 = lookahead.next().map(|(_, c)| c);
                let next2 = lookahead.next().map(|(_, c)| c);
                if matches!(next1, Some('e' | 'E')) && matches!(next2, Some('g' | 'G')) {
                    self.advance();
                    self.advance();
                }
            }
        }

        let text = &self.source[start..self.pos];
        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        if first == '.' {
            return Err(LexerError::new(
                LexerErrorKind::InvalidNumber(format!(
                    "{text} needs a digit before the decimal point, for example 0{text}"
                )),
                span,
            ));
        }
        // Numbers with scale factors, dot, or exponent are real literals
        let kind = if has_dot || has_exp || has_scale {
            TokenKind::RealLiteral
        } else {
            TokenKind::IntegerLiteral
        };

        Ok(Token::with_text(kind, span, text))
    }

    /// Finish a based integer after its apostrophe has been consumed.
    fn scan_based_number(&mut self, start: usize) -> Result<Token, LexerError> {
        // A SystemVerilog unbased fill has just the apostrophe and one bit.
        // Stop before whitespace so the next identifier remains a token.
        if self.pos == start + 1
            && matches!(self.peek_char(), Some('0' | '1' | 'x' | 'X' | 'z' | 'Z'))
        {
            self.advance();
            return Ok(Token::with_text(
                TokenKind::FourStateLiteral,
                Span::new(self.source_id, start as u32, self.pos as u32),
                &self.source[start..self.pos],
            ));
        }
        if self
            .peek_char()
            .is_some_and(|character| matches!(character, 's' | 'S'))
        {
            self.advance();
        }
        if self
            .peek_char()
            .is_some_and(|character| character.is_ascii_alphabetic())
        {
            self.advance();
        }
        while self.peek_char().is_some_and(char::is_whitespace) {
            self.advance();
        }
        while self.peek_char().is_some_and(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '?'
        }) {
            self.advance();
        }

        let text = &self.source[start..self.pos];
        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        // A literal with an `x`, `z`, or `?` digit has no integer value at all,
        // so it never reaches the integer decoder. It becomes its own token
        // kind: the analog grammar has no production for one, which is how a
        // four-state value stays out of continuous-domain expressions.
        if crate::four_state::digits_are_four_state(text) {
            return match crate::four_state::decode(text) {
                Ok(_) => Ok(Token::with_text(TokenKind::FourStateLiteral, span, text)),
                Err(detail) => Err(LexerError::new(
                    LexerErrorKind::InvalidNumber(format!("{text}: {detail}")),
                    span,
                )),
            };
        }
        match parse_integer_literal(text) {
            Ok(Some(_)) => Ok(Token::with_text(TokenKind::IntegerLiteral, span, text)),
            Ok(None) => Err(LexerError::new(
                LexerErrorKind::InvalidNumber(text.to_string()),
                span,
            )),
            Err(detail) => match crate::four_state::decode(text) {
                Ok(_) => Ok(Token::with_text(TokenKind::FourStateLiteral, span, text)),
                Err(_) => Err(LexerError::new(
                    LexerErrorKind::InvalidNumber(format!("{text}: {detail}")),
                    span,
                )),
            },
        }
    }

    // The base letter (or signing prefix) of a number must immediately
    // follow the apostrophe. A cast may have trivia before its parenthesis.
    fn is_cast_quote(&self, next: Option<char>) -> bool {
        self.keywords == crate::keyword_sets::KeywordSet::SystemVerilog2017
            && next.is_some_and(|ch| ch == '(' || ch == '/' || ch.is_whitespace())
    }

    fn based_literal_apostrophe_follows(&self) -> bool {
        let mut lookahead = self.chars.clone();
        while lookahead
            .peek()
            .is_some_and(|(_, character)| character.is_whitespace())
        {
            lookahead.next();
        }
        // A quote followed by `{` opens the next assignment-pattern token,
        // including directly after an intra-assignment delay such as #50'{...}.
        lookahead
            .next()
            .is_some_and(|(_, character)| character == '\'')
            && lookahead
                .next()
                .is_none_or(|(_, ch)| ch != '{' && !self.is_cast_quote(Some(ch)))
    }

    fn scan_string(&mut self, start: usize) -> Result<Token, LexerError> {
        // Already consumed opening '"'
        let mut value = String::new();

        loop {
            match self.advance() {
                Some((_, '"')) => break,
                Some((_, '\\')) => {
                    // Escape sequence or line continuation
                    match self.advance() {
                        Some((_, 'n')) => value.push('\n'),
                        Some((_, 't')) => value.push('\t'),
                        Some((_, 'r')) => value.push('\r'),
                        Some((_, '\\')) => value.push('\\'),
                        Some((_, '"')) => value.push('"'),
                        // Octal escape: \d, \dd, or \ddd (LRM 2.6.3)
                        Some((_, ch @ '0'..='7')) => {
                            let mut code = ch as u32 - '0' as u32;
                            for _ in 0..2 {
                                match self.peek_char() {
                                    Some(next @ '0'..='7') => {
                                        code = code * 8 + (next as u32 - '0' as u32);
                                        self.advance();
                                    }
                                    _ => break,
                                }
                            }
                            value.push(char::from_u32(code).unwrap_or('\0'));
                        }
                        // Line continuation: backslash followed by newline
                        Some((_, '\n')) => {
                            // Skip the newline and continue on next line
                            // This is Verilog-A line continuation syntax
                        }
                        Some((_, '\r')) => {
                            // Handle Windows-style line endings: \r\n
                            if let Some((_, '\n')) = self.chars.clone().next() {
                                self.advance(); // consume the \n
                            }
                            // Skip both and continue on next line
                        }
                        Some((_, ch)) => {
                            value.push(ch);
                        }
                        None => {
                            return Err(LexerError::new(
                                LexerErrorKind::UnterminatedString,
                                Span::new(self.source_id, start as u32, self.pos as u32),
                            ));
                        }
                    }
                }
                Some((_, ch)) => value.push(ch),
                None => {
                    return Err(LexerError::new(
                        LexerErrorKind::UnterminatedString,
                        Span::new(self.source_id, start as u32, self.pos as u32),
                    ));
                }
            }
        }

        let span = Span::new(self.source_id, start as u32, self.pos as u32);
        Ok(Token::with_text(TokenKind::StringLiteral, span, value))
    }

    fn scan_directive(&mut self, start: usize) -> Result<Token, LexerError> {
        // Already consumed '`'
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                self.advance();
            } else {
                break;
            }
        }

        let text = &self.source[start..self.pos];
        let name_end = self.pos;
        // A directive that opens its line owns the rest of that line, which is
        // the preprocessor's own rule: it treats a line whose first non-blank
        // character is a backtick as a directive line and hands everything
        // after the name to the directive as its operand (`Preprocessor::run`'s
        // `trimmed.starts_with('`')` test, and `split_directive`). Only the
        // directives that stage does not know reach here, so the span is
        // widened rather than the operand being consumed: the operand's tokens
        // stay in the stream and `parser::Parser::skip_directive` drops exactly
        // the ones this span covers. Widening only — a backtick *inside* a line
        // is a macro invocation the preprocessor could not expand, and the code
        // after it on that line is code.
        let end = if self.directive_opens_its_line(start) {
            self.source[name_end..]
                .find('\n')
                .map_or(self.source.len(), |offset| name_end + offset)
        } else {
            name_end
        };
        let span = Span::new(self.source_id, start as u32, end as u32);
        Ok(Token::with_text(TokenKind::Directive, span, text))
    }

    /// Whether the backtick at `start` is the first non-blank character on its
    /// line.
    ///
    /// A keyword-set marker the preprocessor wrote at the start of the line
    /// counts as blank: it stands where a file begins, and the directive
    /// after it is still the first thing the author wrote on the line.
    fn directive_opens_its_line(&self, start: usize) -> bool {
        let line_start = self.source[..start]
            .rfind('\n')
            .map_or(0, |offset| offset + 1);
        let mut prefix = self.source[line_start..start].trim_start_matches([' ', '\t', '\r']);
        while let Some(rest) = prefix
            .strip_prefix('`')
            .and_then(|rest| rest.strip_prefix(crate::keyword_sets::KEYWORD_MARKER))
        {
            prefix = skip_quoted_operands(rest);
        }
        prefix
            .chars()
            .all(|ch| ch == ' ' || ch == '\t' || ch == '\r')
    }
}

/// `text` after the blank-separated string literals that open it.
fn skip_quoted_operands(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start_matches([' ', '\t']);
        let Some(body) = trimmed.strip_prefix('"') else {
            return trimmed;
        };
        let mut escaped = false;
        let Some(end) = body.char_indices().find_map(|(offset, ch)| {
            let closes = ch == '"' && !escaped;
            escaped = ch == '\\' && !escaped;
            closes.then_some(offset)
        }) else {
            return "";
        };
        text = &body[end + 1..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(source: &str) -> Vec<Token> {
        Lexer::new(source, SourceId::new(0))
            .collect_tokens()
            .expect("lexing failed")
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        lex(source).iter().map(|t| t.kind).collect()
    }

    #[test]
    fn tokenizes_module_skeleton() {
        let toks = kinds("module r(p, n); endmodule");
        assert_eq!(
            toks,
            vec![
                TokenKind::Module,
                TokenKind::Identifier,
                TokenKind::LParen,
                TokenKind::Identifier,
                TokenKind::Comma,
                TokenKind::Identifier,
                TokenKind::RParen,
                TokenKind::Semicolon,
                TokenKind::Endmodule,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn contribution_operator_lexes_before_le() {
        assert_eq!(
            kinds("<+ <= < <<"),
            vec![
                TokenKind::Contribute,
                TokenKind::Le,
                TokenKind::Lt,
                TokenKind::Shl,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn multibyte_comment_does_not_break_positions() {
        // Non-ASCII text in comments (common in vendor model headers) must not
        // desynchronize byte positions for following tokens.
        let toks = lex("/* Modèle © Fabrikant µA */ module");
        assert_eq!(toks[0].kind, TokenKind::Module);
        assert_eq!(toks[0].text.as_deref(), Some("module"));
    }

    #[test]
    fn multibyte_string_contents_round_trip() {
        let toks = lex("\"héllo µ\" x");
        assert_eq!(toks[0].kind, TokenKind::StringLiteral);
        assert_eq!(toks[0].text.as_deref(), Some("héllo µ"));
        assert_eq!(toks[1].text.as_deref(), Some("x"));
    }

    #[test]
    fn scale_factors_lex_as_real_literals() {
        for src in ["1.5k", "2u", "3n", "4p", "5f", "6a", "7T", "8G", "9M"] {
            let toks = lex(src);
            assert_eq!(toks[0].kind, TokenKind::RealLiteral, "for {src}");
            assert_eq!(toks[0].text.as_deref(), Some(src), "for {src}");
        }
    }

    #[test]
    fn meg_suffix_consumed_only_as_unit() {
        let toks = lex("1meg");
        assert_eq!(toks[0].kind, TokenKind::RealLiteral);
        assert_eq!(toks[0].text.as_deref(), Some("1meg"));

        // "1m" followed by identifier must leave the identifier intact.
        let toks = lex("1m eg");
        assert_eq!(toks[0].text.as_deref(), Some("1m"));
        assert_eq!(toks[1].kind, TokenKind::Identifier);
        assert_eq!(toks[1].text.as_deref(), Some("eg"));

        // "2me" is the real "2m" then the identifier "e".
        let toks = lex("2me");
        assert_eq!(toks[0].text.as_deref(), Some("2m"));
        assert_eq!(toks[1].kind, TokenKind::Identifier);
        assert_eq!(toks[1].text.as_deref(), Some("e"));
    }

    #[test]
    fn exponent_notation_is_real() {
        for src in ["1e3", "1.5e-12", "2E+6"] {
            let toks = lex(src);
            assert_eq!(toks[0].kind, TokenKind::RealLiteral, "for {src}");
        }
        assert_eq!(lex("42")[0].kind, TokenKind::IntegerLiteral);
    }

    #[test]
    fn based_signed_and_underscored_integer_literals_are_single_tokens() {
        for src in [
            "8'b1111_0000",
            "12'o7_123",
            "16'd65_535",
            "32'h7fff_ffff",
            "8'shFF",
            "4'Sb1000",
            "'hCAFE",
            "'sHffff_ffff",
            "8'h_FF__",
            "32 'h 12ab_f001",
            "'h 837FF",
            "8'h1FF",
        ] {
            let toks = lex(src);
            assert_eq!(toks[0].kind, TokenKind::IntegerLiteral, "for {src}");
            assert_eq!(toks[0].text.as_deref(), Some(src), "for {src}");
            assert_eq!(toks[1].kind, TokenKind::Eof, "for {src}");
        }
    }

    #[test]
    fn underscores_are_retained_in_decimal_and_real_literals() {
        for (src, expected_kind) in [
            ("1_000_000", TokenKind::IntegerLiteral),
            ("1_2.3_4", TokenKind::RealLiteral),
            ("1.0e1_2", TokenKind::RealLiteral),
            ("2_5k", TokenKind::RealLiteral),
            ("1__000__", TokenKind::IntegerLiteral),
            ("1__2.3__4__", TokenKind::RealLiteral),
            ("1e__3__", TokenKind::RealLiteral),
            ("1.0__", TokenKind::RealLiteral),
        ] {
            let toks = lex(src);
            assert_eq!(toks[0].kind, expected_kind, "for {src}");
            assert_eq!(toks[0].text.as_deref(), Some(src), "for {src}");
        }
    }

    #[test]
    fn malformed_based_literals_fail_closed() {
        for src in [
            "0'h0",
            "131073'h1",
            "8'",
            "8's",
            "8'q1",
            "8'h",
            "8'b102",
            "8'o8",
            "8'dA",
        ] {
            let error = Lexer::new(src, SourceId::new(0))
                .collect_tokens()
                .expect_err("malformed based literal must be rejected");
            assert!(
                matches!(error.kind, LexerErrorKind::InvalidNumber(_)),
                "unexpected error for {src}: {error}"
            );
        }

        for source in ["65'h1", "'h1_0000_0000_0000_0000"] {
            let tokens = Lexer::new(source, SourceId::new(0))
                .collect_tokens()
                .unwrap();
            assert_eq!(tokens[0].kind, TokenKind::FourStateLiteral);
        }
    }

    /// A literal with an `x`, `z`, or `?` digit lexes as its own kind rather
    /// than failing here.
    ///
    /// It used to be a lexer error, because the integer decoder is the only
    /// decoder there was and four-state values have no integer value. The
    /// refusal has moved, not gone: the token has no analog production, so a
    /// four-state literal written in a continuous-domain expression is now
    /// refused by semantic analysis, by name, at its own span.
    #[test]
    fn four_state_based_literals_lex_as_their_own_kind() {
        for src in ["8'hx1", "8'b10?1", "8'oz", "4'sb10x1", "'bx", "1'dz"] {
            let tokens = lex(src);
            assert_eq!(tokens[0].kind, TokenKind::FourStateLiteral, "for {src}");
            assert_eq!(tokens[0].text.as_deref(), Some(src), "for {src}");
        }

        // Malformed four-state literals still stop at the lexer.
        for src in ["0'bx", "8'qx", "131073'bx", "4'd1x"] {
            let error = Lexer::new(src, SourceId::new(0))
                .collect_tokens()
                .expect_err("malformed four-state literal must be rejected");
            assert!(
                matches!(error.kind, LexerErrorKind::InvalidNumber(_)),
                "unexpected error for {src}: {error}"
            );
        }
    }

    #[test]
    fn assignment_pattern_start_is_distinct_from_concatenation() {
        assert_eq!(
            kinds("'{1.0} {1.0}"),
            vec![
                TokenKind::AssignmentPatternStart,
                TokenKind::RealLiteral,
                TokenKind::RBrace,
                TokenKind::LBrace,
                TokenKind::RealLiteral,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn decimal_literals_require_digits_on_both_sides_of_the_point() {
        for src in [".5", ".5e-3", ".5k", "9.", "9.e2"] {
            let error = Lexer::new(src, SourceId::new(0))
                .collect_tokens()
                .expect_err("malformed real literal must be rejected");
            assert!(
                matches!(error.kind, LexerErrorKind::InvalidNumber(_)),
                "unexpected error for {src}: {error}"
            );
        }
    }

    #[test]
    fn exponent_requires_digits() {
        for src in ["1e", "1e+", "1E-"] {
            let err = Lexer::new(src, SourceId::new(0))
                .collect_tokens()
                .expect_err("malformed exponent must be rejected");
            assert!(matches!(err.kind, LexerErrorKind::InvalidNumber(_)));
        }
    }

    #[test]
    fn octal_escapes_in_strings() {
        let toks = lex(r#""a\101b\0c""#);
        assert_eq!(toks[0].text.as_deref(), Some("aAb\0c"));
    }

    #[test]
    fn non_special_string_escapes_preserve_character() {
        let toks = lex(r#""hisimsoi\_fb""#);
        assert_eq!(toks[0].kind, TokenKind::StringLiteral);
        assert_eq!(toks[0].text.as_deref(), Some("hisimsoi_fb"));
    }

    #[test]
    fn line_continuation_in_string() {
        let toks = lex("\"ab\\\ncd\"");
        assert_eq!(toks[0].text.as_deref(), Some("abcd"));
    }

    #[test]
    fn system_identifiers_and_directives() {
        let toks = lex("$temperature `include");
        assert_eq!(toks[0].kind, TokenKind::SystemIdentifier);
        assert_eq!(toks[0].text.as_deref(), Some("$temperature"));
        assert_eq!(toks[1].kind, TokenKind::Directive);
        assert_eq!(toks[1].text.as_deref(), Some("`include"));
    }

    #[test]
    fn unterminated_block_comment_errors() {
        let result = Lexer::new("/* never closed", SourceId::new(0)).collect_tokens();
        assert!(result.is_err());
    }

    #[test]
    fn block_comment_with_stars_terminates() {
        let toks = lex("/* ** stars ** */ x");
        assert_eq!(toks[0].kind, TokenKind::Identifier);
    }

    /// A keyword-set marker switches the table the words after it are read
    /// under, and is a token only where the set changes.
    #[test]
    fn keyword_markers_switch_the_reserved_words() {
        let source = "package analog a::b `__rspice_keywords \"1800-2017\" \"x\" \
                      endpackage analog a::b logic \
                      `__rspice_keywords \"1800-2017\" \"y\" \
                      `__rspice_keywords \"1364-2005\" \"z\" package analog";
        let toks = lex(source);
        let kinds: Vec<_> = toks.iter().map(|token| token.kind).collect();
        assert_eq!(
            kinds,
            [
                TokenKind::Identifier,
                TokenKind::Analog,
                TokenKind::Identifier,
                TokenKind::Colon,
                TokenKind::Colon,
                TokenKind::Identifier,
                TokenKind::KeywordSet,
                TokenKind::Endpackage,
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::ColonColon,
                TokenKind::Identifier,
                TokenKind::SvReserved,
                TokenKind::KeywordSet,
                TokenKind::Identifier,
                TokenKind::Analog,
                TokenKind::Eof,
            ]
        );
        assert_eq!(toks[6].text.as_deref(), Some("1800-2017"));
        assert_eq!(toks[12].text.as_deref(), Some("logic"));
        assert_eq!(toks[13].text.as_deref(), Some("1364-2005"));
    }

    /// IEEE 1800-2017 section 22.14: the keyword set changes only between
    /// design elements, so a marker that would change it inside one is
    /// refused, naming the element and what changed the set.
    #[test]
    fn a_keyword_set_change_inside_a_module_is_refused() {
        let error = Lexer::new(
            "module m; `__rspice_keywords \"1800-2017\" \"the SystemVerilog file `x.svh`\" \
             endmodule",
            SourceId::new(0),
        )
        .collect_tokens()
        .expect_err("refused");
        assert_eq!(error.kind.code(), "VA-LEX-KEYWORDS-INSIDE-ELEMENT");
        let message = error.kind.to_string();
        assert!(message.contains("inside module `m`"), "{message}");
        assert!(message.contains("`x.svh`"), "{message}");
        // The same set is no change, and after `endmodule` a change is fine.
        lex(
            "module m; `__rspice_keywords \"1364-2005\" \"x\" endmodule \
             `__rspice_keywords \"1800-2017\" \"y\" package p; endpackage",
        );
    }

    /// A marker at the start of a line leaves the directive after it the
    /// first thing on its line, so the directive still owns its operand.
    #[test]
    fn a_marker_does_not_take_a_directive_off_its_line() {
        let toks = lex("`__rspice_keywords \"1800-2017\" \"x\" `default_nettype none\nm");
        assert_eq!(toks[1].kind, TokenKind::Directive);
        assert!(toks[1].span.end as usize > toks[2].span.start as usize);
    }
}
