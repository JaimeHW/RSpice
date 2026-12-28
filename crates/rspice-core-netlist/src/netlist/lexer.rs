//! SPICE netlist lexer/tokenizer using nom
//!
//! Provides robust tokenization for SPICE netlists, handling:
//! - Engineering notation (1k, 1MEG, 1u, 1n, 1p)
//! - Sloppy syntax (commas, missing spaces around `=`)
//! - Parenthesized expressions (PULSE(...), SIN(...))
//! - Parameter expressions ({value+1k})

use crate::Value;
use crate::spice_number::{parse_spice_suffix, scaled_spice_value};

//=============================================================================
// Token Types
//=============================================================================

/// A token with source location information
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    pub lexeme: String,
}

/// Source location span
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

/// Token variants
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// Identifier (R1, VCC, node_name)
    Ident(String),
    /// Numeric value with optional suffix (1k = 1000, 1u = 1e-6)
    Number(Value),
    /// String literal "..."
    StringLit(String),
    /// Expression in braces {expr}
    Expression(String),
    /// Equals sign
    Equals,
    /// Comma (treated as whitespace in SPICE)
    Comma,
    /// Left parenthesis
    LParen,
    /// Right parenthesis
    RParen,
    /// Plus sign (for line continuation or expressions)
    Plus,
    /// Minus sign
    Minus,
    /// Asterisk (multiplication or comment start)
    Star,
    /// Forward slash (division)
    Slash,
    /// At sign (for device parameter references `@device[param]`)
    AtSign,
    /// Tilde (for inverted XSPICE digital event ports)
    Tilde,
    /// Left bracket (for parameter indexing)
    LBracket,
    /// Right bracket
    RBracket,
    /// Non-delimiter punctuation, kept for parser contexts such as liberal
    /// ngspice-style XSPICE net names.
    Other(char),
    /// Newline (significant for line structure)
    Newline,
    /// End of input
    Eof,
}

impl std::fmt::Display for TokenKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenKind::Ident(s) => write!(f, "{}", s),
            TokenKind::Number(v) => write!(f, "{}", v),
            TokenKind::StringLit(s) => write!(f, "\"{}\"", s),
            TokenKind::Expression(s) => write!(f, "{{{}}}", s),
            TokenKind::Equals => write!(f, "="),
            TokenKind::Comma => write!(f, ","),
            TokenKind::LParen => write!(f, "("),
            TokenKind::RParen => write!(f, ")"),
            TokenKind::Plus => write!(f, "+"),
            TokenKind::Minus => write!(f, "-"),
            TokenKind::Star => write!(f, "*"),
            TokenKind::Slash => write!(f, "/"),
            TokenKind::AtSign => write!(f, "@"),
            TokenKind::Tilde => write!(f, "~"),
            TokenKind::LBracket => write!(f, "["),
            TokenKind::RBracket => write!(f, "]"),
            TokenKind::Other(c) => write!(f, "{}", c),
            TokenKind::Newline => write!(f, "\\n"),
            TokenKind::Eof => write!(f, "EOF"),
        }
    }
}

//=============================================================================
// Lexer State
//=============================================================================

/// Lexer for SPICE netlists
pub struct Lexer<'a> {
    input: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> Lexer<'a> {
    /// Create a new lexer for the given input
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            line: 1,
        }
    }

    /// Tokenize the entire input
    pub fn tokenize(&mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();

        while self.pos < self.input.len() {
            // Skip horizontal whitespace (not newlines)
            self.skip_whitespace();

            if self.pos >= self.input.len() {
                break;
            }

            let remaining = &self.input[self.pos..];
            let start_pos = self.pos;
            let start_line = self.line;

            // Try to match a token
            let (kind, consumed) = self.next_token(remaining)?;

            // Every token must advance the cursor. A zero-width match would
            // otherwise push tokens forever and exhaust memory rather than
            // reporting the offending character, so fail closed here instead
            // of trusting each `next_token` branch to make progress.
            if consumed == 0 {
                return Err(LexError::UnexpectedChar(
                    remaining.chars().next().unwrap_or('\0'),
                    self.line,
                ));
            }

            let span = Span {
                start: start_pos,
                end: start_pos + consumed,
                line: start_line,
            };
            let lexeme = self.input[start_pos..span.end].to_string();

            // Track newlines for line counting
            if matches!(kind, TokenKind::Newline) {
                self.line += 1;
            }

            tokens.push(Token { kind, span, lexeme });
            self.pos += consumed;
        }

        // Add EOF token
        tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span {
                start: self.pos,
                end: self.pos,
                line: self.line,
            },
            lexeme: String::new(),
        });

        Ok(tokens)
    }

    /// Tokenize one card, carrying on past text that does not lex.
    ///
    /// Each piece that fails is returned as its error with the bytes it
    /// covers: an unterminated expression or string runs to the end of the
    /// input, anything else to the next separator. An editor reading a card
    /// that is being typed still sees every token after the bad one. No
    /// newline or end-of-input token is returned.
    pub fn tokenize_recovering(&mut self) -> Vec<Result<Token, (Span, LexError)>> {
        let mut tokens = Vec::new();
        while self.pos < self.input.len() {
            self.skip_whitespace();
            if self.pos >= self.input.len() {
                break;
            }
            let remaining = &self.input[self.pos..];
            let start = self.pos;
            let line = self.line;
            match self.next_token(remaining) {
                Ok((kind, consumed)) if consumed > 0 => {
                    let end = start + consumed;
                    if matches!(kind, TokenKind::Newline) {
                        self.line += 1;
                    } else {
                        tokens.push(Ok(Token {
                            kind,
                            span: Span { start, end, line },
                            lexeme: self.input[start..end].to_string(),
                        }));
                    }
                    self.pos = end;
                }
                result => {
                    let error = match result {
                        Err(error) => error,
                        Ok(_) => LexError::UnexpectedChar(
                            remaining.chars().next().unwrap_or('\0'),
                            self.line,
                        ),
                    };
                    let consumed = match error {
                        LexError::UnterminatedExpression(_) | LexError::UnterminatedString(_) => {
                            remaining.find('\n').unwrap_or(remaining.len())
                        }
                        _ => remaining
                            .char_indices()
                            .skip(1)
                            .find(|(_, c)| is_field_separator(*c) || *c == '\n')
                            .map_or(remaining.len(), |(at, _)| at),
                    };
                    let end =
                        start + consumed.max(remaining.chars().next().map_or(1, char::len_utf8));
                    tokens.push(Err((Span { start, end, line }, error)));
                    self.pos = end;
                }
            }
        }
        tokens
    }

    /// Whether the character before the cursor ends a name, with no blank
    /// between them.
    fn follows_name_character(&self) -> bool {
        self.input[..self.pos]
            .chars()
            .next_back()
            .is_some_and(|before| before.is_alphanumeric() || before == '_')
    }

    /// Skip horizontal whitespace (every separator but the newline).
    ///
    /// A no-break space or a Unicode next-line character pasted from a
    /// document separates fields like a space: the reader cannot tell them
    /// apart on screen.
    ///
    /// `\x1A` is the DOS end-of-file marker. Model files written on DOS-era
    /// tooling still carry it — vendor libraries in the wild routinely end
    /// with one — and it is meaningless once such a file is concatenated
    /// or `.include`d into a larger deck. ngspice ignores it, so it is skipped
    /// here rather than rejected as an unexpected character.
    fn skip_whitespace(&mut self) {
        while self.pos < self.input.len() {
            let c = self.input[self.pos..].chars().next().unwrap();
            if is_field_separator(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    /// Parse the next token, returning (TokenKind, bytes_consumed)
    fn next_token(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let c = input.chars().next().unwrap();

        match c {
            '\n' => Ok((TokenKind::Newline, 1)),
            '=' => Ok((TokenKind::Equals, 1)),
            ',' => Ok((TokenKind::Comma, 1)),
            '(' => Ok((TokenKind::LParen, 1)),
            ')' => Ok((TokenKind::RParen, 1)),
            '+' => Ok((TokenKind::Plus, 1)),
            '-' => {
                // Could be minus or start of negative number
                if input.len() > 1 {
                    let next = input[1..].chars().next();
                    if matches!(next, Some('0'..='9')) {
                        let number = self.parse_number_or_ident(input);
                        // A hyphen joined to the name before it, followed by
                        // text that is no number, is part of that name: the
                        // model `CMDSH-4E`.
                        if number.is_err() && self.follows_name_character() {
                            return Ok((TokenKind::Minus, 1));
                        }
                        return number;
                    }
                }
                Ok((TokenKind::Minus, 1))
            }
            '*' => Ok((TokenKind::Star, 1)),
            '/' => Ok((TokenKind::Slash, 1)),
            '@' => Ok((TokenKind::AtSign, 1)),
            '~' => Ok((TokenKind::Tilde, 1)),
            '[' => Ok((TokenKind::LBracket, 1)),
            ']' => Ok((TokenKind::RBracket, 1)),
            '{' => self.parse_expression(input),
            '\'' => self.parse_quoted_expression(input), // ngspice-style '1+2'
            '"' => self.parse_string(input),
            '.' => {
                // Could be a dot-command (.PARAM, .OP) or a decimal number
                if input.len() > 1 {
                    let next = input[1..].chars().next();
                    if matches!(next, Some('0'..='9')) {
                        // It's a decimal number like .5
                        self.parse_deck_number(input)
                    } else {
                        // It's a dot-command like .PARAM
                        self.parse_ident(input)
                    }
                } else {
                    Err(LexError::InvalidNumber(".".to_string(), self.line))
                }
            }
            '0'..='9' => self.parse_number_or_ident(input),
            _ if is_ident_start(c) => self.parse_ident(input),
            _ if is_other_token_char(c) => Ok((TokenKind::Other(c), c.len_utf8())),
            _ => Err(LexError::UnexpectedChar(c, self.line)),
        }
    }

    /// Parse an identifier
    fn parse_ident(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let mut end = 0;
        let allow_trailing_bang = input
            .chars()
            .next()
            .is_some_and(|first| !first.is_ascii_digit());
        for c in input.chars() {
            if is_ident_char(c) || (c == '!' && allow_trailing_bang) {
                end += c.len_utf8();
            } else {
                break;
            }
        }

        let ident = &input[..end];
        // Case folds ASCII only, like ngspice and like every parameter and
        // node table downstream: `é` and `É` remain distinct names.
        Ok((TokenKind::Ident(ident.to_ascii_uppercase()), end))
    }

    /// Try to parse a number, but keep digit-leading alphanumeric tokens as
    /// identifiers in ambiguous cases. Parser value contexts call
    /// `parse_spice_value` for numeric-looking identifiers, while node/model
    /// contexts need to preserve names like `1A` and `1N4148`.
    fn parse_number_or_ident(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        // Nothing below reads more than three characters past the sign and
        // the leading digits, so only that prefix is collected. Collecting
        // the whole remaining input for every number made a deck's lexing
        // quadratic in the length of a long line, such as a Xyce time list.
        let sign = usize::from(input.starts_with(['-', '+']));
        let digits = input[sign..].bytes().take_while(u8::is_ascii_digit).count();
        let chars: Vec<char> = input.chars().take(sign + digits + 3).collect();
        let mut i = 0;

        // Skip optional leading sign
        let mut had_sign = false;
        if i < chars.len() && (chars[i] == '-' || chars[i] == '+') {
            had_sign = true;
            i += 1;
        }

        // Skip digits
        let digit_start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }

        // Unsigned digit-leading names are legal SPICE node/model names
        // (`1A`, `2N2222`). Preserve them as identifiers; value parsers still
        // resolve `1A`, `4U`, `10V`, etc. through parse_spice_value. Keep
        // scientific notation on the numeric path. An unsigned Fortran
        // exponent (`1d3`) stays a name here and resolves as a value through
        // parse_spice_value; a signed one (`1d-3`) would otherwise split at
        // its sign, so it takes the numeric path like `1e-3`.
        if !had_sign && i < chars.len() && i > digit_start {
            let next_char = chars[i].to_ascii_uppercase();
            let sci_exp = (next_char == 'E'
                && i + 1 < chars.len()
                && (chars[i + 1].is_ascii_digit() || chars[i + 1] == '+' || chars[i + 1] == '-'))
                || (next_char == 'D'
                    && i + 2 < chars.len()
                    && (chars[i + 1] == '+' || chars[i + 1] == '-')
                    && chars[i + 2].is_ascii_digit());
            if next_char.is_ascii_alphabetic() && !sci_exp {
                return self.parse_ident(input);
            }
        }

        // `-4k7`, which LTspice and QSPICE read as -4700. The unsigned one is
        // a name until a value position reads it.
        if had_sign && crate::spice_number::number_reading().decimals_after_scale {
            let (whole, tail) = input.split_at(sign + digits);
            if crate::spice_number::decimals_after_scale(whole, tail).is_some_and(|(_, end)| {
                !tail[end..].starts_with(|next: char| next.is_alphanumeric() || next == '_')
            }) {
                return self.parse_number(input);
            }
        }

        // If followed by a letter that's NOT a valid SPICE suffix start or E (exponent),
        // it's likely a model name like 1N4148
        if i < chars.len() && i > digit_start {
            let next_char = chars[i].to_ascii_uppercase();
            // Check if it could be a model name pattern (digit + letter + more alphanumeric)
            if next_char.is_ascii_alphabetic() && i + 1 < chars.len() {
                let after = chars[i + 1].to_ascii_uppercase();
                // If the letter is followed by more alphanumeric, it's likely a model name
                // E.g., "1N4148" - after 'N' we have '4' which makes it a model name
                // vs "1n" which is just 1 * nano
                // But "1ns" (nanosecond) should be parsed as number - 's' is for 'seconds' unit
                if after.is_ascii_alphanumeric() {
                    // Check if it's a valid suffix pattern
                    let could_be_suffix = match next_char {
                        // Scientific notation, with `D` as the Fortran marker.
                        'E' | 'D' => after == '+' || after == '-' || after.is_ascii_digit(),
                        'M' => {
                            // MEG suffix, MS (milliseconds), MHZ (megahertz)
                            if chars.len() > i + 2 {
                                let m2 = chars[i + 1].to_ascii_uppercase();
                                let m3 = chars[i + 2].to_ascii_uppercase();
                                (m2 == 'E' && m3 == 'G')
                                    || m2 == 'S'
                                    || m2 == 'A'
                                    || m2 == 'V'
                                    || (m2 == 'H' && m3 == 'Z')
                            } else {
                                matches!(after, 'S' | 'H' | 'A' | 'V') // MS, MH, mA, mV
                            }
                        }
                        // Unit suffixes followed by seconds/farad/henry and common
                        // source units (A/V).
                        'N' => {
                            // ns, nF, nH, nA, nV - but NOT when followed by digit (like 1N4148)
                            matches!(after, 'S' | 'F' | 'H' | 'A' | 'V')
                        }
                        'P' => {
                            // ps, pF, pH, pA, pV - but NOT when followed by digit
                            matches!(after, 'S' | 'F' | 'H' | 'A' | 'V')
                        }
                        'U' => {
                            // us, uF, uH, uA, uV - but NOT when followed by digit
                            matches!(after, 'S' | 'F' | 'H' | 'A' | 'V')
                        }
                        'F' => {
                            // fs, fA, fV - but NOT when followed by digit
                            matches!(after, 'S' | 'A' | 'V')
                        }
                        'K' => {
                            // kHz
                            if chars.len() > i + 2 {
                                let k2 = chars[i + 1].to_ascii_uppercase();
                                let k3 = chars[i + 2].to_ascii_uppercase();
                                k2 == 'H' && k3 == 'Z'
                            } else {
                                !after.is_ascii_alphabetic() || matches!(after, 'A' | 'V')
                            }
                        }
                        'G' => {
                            // GHz
                            if chars.len() > i + 2 {
                                let g2 = chars[i + 1].to_ascii_uppercase();
                                let g3 = chars[i + 2].to_ascii_uppercase();
                                g2 == 'H' && g3 == 'Z'
                            } else {
                                !after.is_ascii_alphabetic() || matches!(after, 'A' | 'V')
                            }
                        }
                        'T' => {
                            // THz (terahertz)
                            if chars.len() > i + 2 {
                                let t2 = chars[i + 1].to_ascii_uppercase();
                                let t3 = chars[i + 2].to_ascii_uppercase();
                                t2 == 'H' && t3 == 'Z'
                            } else {
                                !after.is_ascii_alphabetic() || matches!(after, 'A' | 'V')
                            }
                        }
                        _ => false,
                    };

                    if !could_be_suffix {
                        // It's a model name - parse as identifier.
                        // A leading sign is never part of that name: `-1N4148`
                        // is the operator applied to the identifier `1N4148`,
                        // matching how the unsigned form lexes. `parse_ident`
                        // starts at the first character, so handing it the
                        // signed text would stop on the sign and consume
                        // nothing.
                        if had_sign {
                            return Ok((sign_token(chars[0]), chars[0].len_utf8()));
                        }
                        return self.parse_ident(input);
                    }
                }
            }
        }

        // Not a model name, parse as number
        self.parse_deck_number(input)
    }

    /// Parse a number in deck text, where a unit word after the scale suffix
    /// belongs to the same token. ngspice's INPevaluate gobbles the rest of
    /// the token (`2.2kohm`, `4.7uFarad`, `1.5msec`, `1.5Volt`). Digit-led
    /// spellings such as `2kohm` already reach the value parsers whole, as
    /// names; the decimal ones used to split and leave the unit word behind
    /// as a stray token.
    fn parse_deck_number(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let (kind, consumed) = self.parse_number(input)?;
        let unit_word: usize = input[consumed..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .map(char::len_utf8)
            .sum();
        Ok((kind, consumed + unit_word))
    }

    /// Parse a numeric value with optional SPICE suffix
    fn parse_number(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let mut end = 0;
        let mut _has_dot = false;
        // The mantissa and exponent are ASCII, so they are scanned as bytes,
        // and only the suffix after them is read as characters. Collecting
        // the whole remaining input for every number made lexing quadratic in
        // the length of a long line.
        let bytes = input.as_bytes();

        // Optional leading sign
        if end < bytes.len() && (bytes[end] == b'-' || bytes[end] == b'+') {
            end += 1;
        }

        // Integer part
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }

        // Decimal part
        if end < bytes.len() && bytes[end] == b'.' {
            _has_dot = true;
            end += 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
        }

        // Exponent part. ngspice's INPevaluate (inpeval.c) reads the Fortran
        // double-precision marker `D` exactly like `E`, so `1d3` is 1000. A
        // `D` with no digits after it is no exponent, so it is left to the
        // text after the number (`1d` is 1, as it always read). A digitless
        // `E` is a malformed number everywhere but the ngspice dialect:
        // ngspice reads `1.5e` as 1.5 and `2.0e+{p}` as garbage (3 ohm for
        // p=3), Xyce refuses both by design (its BUG_587 certification
        // deck), and so does Spectre.
        let mut fortran_exponent = false;
        if end < bytes.len() && matches!(bytes[end], b'e' | b'E' | b'd' | b'D') {
            let mut exp_end = end + 1;
            if exp_end < bytes.len() && (bytes[exp_end] == b'-' || bytes[exp_end] == b'+') {
                exp_end += 1;
            }
            let exp_start = exp_end;
            while exp_end < bytes.len() && bytes[exp_end].is_ascii_digit() {
                exp_end += 1;
            }
            if exp_end > exp_start {
                fortran_exponent = matches!(bytes[end], b'd' | b'D');
                end = exp_end;
            } else if matches!(bytes[end], b'e' | b'E')
                && !crate::spice_number::number_reading().ngspice
            {
                return Err(LexError::InvalidNumber(
                    input[..exp_end].to_string(),
                    self.line,
                ));
            }
        }

        let num_end_bytes = end;
        let num_str = &input[..num_end_bytes];
        if crate::spice_number::number_reading().decimals_after_scale
            && let Some((value, tail)) =
                crate::spice_number::decimals_after_scale(num_str, &input[end..])
        {
            return Ok((TokenKind::Number(value), end + tail));
        }

        // Parse the numeric part. A Fortran exponent is spelled with `e` so
        // both the parse and the exact decimal scaling below read it.
        let written: std::borrow::Cow<'_, str> = if fortran_exponent {
            num_str.replace(['d', 'D'], "e").into()
        } else {
            num_str.into()
        };
        let base: Value =
            if num_str.is_empty() || num_str == "." || num_str == "-" || num_str == "+" {
                return Err(LexError::InvalidNumber(num_str.to_string(), self.line));
            } else {
                written
                    .parse()
                    .map_err(|_| LexError::InvalidNumber(num_str.to_string(), self.line))?
            };

        // Check for SPICE suffix. Xyce/ngspice-style decks can append a scale
        // suffix after a valid exponent (`1e3k`, `1e6um`).
        // No suffix is longer than three characters.
        let suffix: Vec<char> = input[end..].chars().take(3).collect();
        let (multiplier, suffix_len) = if end < bytes.len() {
            parse_spice_suffix(&suffix)
        } else {
            (1.0, 0)
        };

        let suffix_bytes: usize = suffix[..suffix_len].iter().map(|c| c.len_utf8()).sum();
        let total_bytes = num_end_bytes + suffix_bytes;

        Ok((
            TokenKind::Number(scaled_spice_value(&written, base, multiplier)),
            total_bytes,
        ))
    }

    /// Parse a braced expression {expr}
    fn parse_expression(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let mut depth = 0;
        let mut end = 0;

        for c in input.chars() {
            end += c.len_utf8();
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }

        if depth != 0 {
            return Err(LexError::UnterminatedExpression(self.line));
        }

        // Extract content without braces
        let content = &input[1..end - 1];
        Ok((TokenKind::Expression(content.to_string()), end))
    }

    /// Parse a single-quoted expression 'expr' (ngspice-style)
    fn parse_quoted_expression(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        let mut end = 1; // Skip opening quote
        let mut terminated = false;

        for c in input[1..].chars() {
            end += c.len_utf8();
            if c == '\'' {
                terminated = true;
                break;
            }
        }

        if !terminated {
            return Err(LexError::UnterminatedExpression(self.line));
        }

        // Extract content without quotes
        let content = &input[1..end - 1];
        Ok((TokenKind::Expression(content.to_string()), end))
    }

    /// Parse a quoted string "...": everything up to the next `"`, as written.
    ///
    /// A backslash has no meaning in a card's string, so a Windows path
    /// keeps its separators: Xyce reads a quoted field to the next quote
    /// (`N_IO_SpiceSeparatedFieldTool.C`), as ngspice's card readers do
    /// (`inpgtok.c`, `inpgstr.c`, XSPICE `mifgetvalue.c`), and LTspice opens
    /// `PWL file="d\e.txt"` as written and ends `file="q\"x.txt"` at `q\`.
    /// Only ngspice's command shell (`cp_lexer`, which also reads its own
    /// `.options` lines) drops a backslash inside quotes; the `.options`
    /// strings read here are RSpice's and Xyce's. A string cannot hold a `"`.
    fn parse_string(&self, input: &str) -> Result<(TokenKind, usize), LexError> {
        // Find the closing quote past the opening one without collecting the
        // rest of the input: that made lexing quadratic in the deck's length.
        match input[1..].find('"') {
            Some(at) => Ok((TokenKind::StringLit(input[1..=at].to_string()), at + 2)),
            None => Err(LexError::UnterminatedString(self.line)),
        }
    }
}

//=============================================================================
// Helper Functions
//=============================================================================

/// Token for a numeric sign that turned out to be a standalone operator.
fn sign_token(sign: char) -> TokenKind {
    if sign == '+' {
        TokenKind::Plus
    } else {
        TokenKind::Minus
    }
}

/// Check if character can start an identifier. Letters outside ASCII count:
/// ngspice reads UTF-8 names (`nΩ`, `Vé`, `.param α=1`).
fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '%'
}

/// Check if character can be part of an identifier. LTspice's own libraries
/// write `§` inside element and node names (`I§G20`).
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '#' | ':' | '%' | '§')
}

/// Check if an otherwise-special character should remain available to parsers.
fn is_other_token_char(c: char) -> bool {
    !c.is_whitespace() && !c.is_control()
}

/// Whether a character separates the fields of one card: any whitespace but
/// the newline that ends it, and the DOS end-of-file marker.
pub fn is_field_separator(c: char) -> bool {
    (c.is_whitespace() && c != '\n') || c == '\u{1a}'
}

/// A character as an error names it: quoted when it shows, by code point and
/// name when it does not (`U+200B zero-width space`), so a reader can find a
/// character pasted from a document that the editor draws as nothing.
pub fn describe_character(c: char) -> String {
    let name = match c {
        '\u{00a0}' => "no-break space",
        '\u{0085}' => "next line",
        '\u{00ad}' => "soft hyphen",
        '\u{061c}' => "Arabic letter mark",
        '\u{180e}' => "Mongolian vowel separator",
        '\u{2000}' => "en quad",
        '\u{2001}' => "em quad",
        '\u{2002}' => "en space",
        '\u{2003}' => "em space",
        '\u{2004}' => "three-per-em space",
        '\u{2005}' => "four-per-em space",
        '\u{2006}' => "six-per-em space",
        '\u{2007}' => "figure space",
        '\u{2008}' => "punctuation space",
        '\u{2009}' => "thin space",
        '\u{200a}' => "hair space",
        '\u{200b}' => "zero-width space",
        '\u{200c}' => "zero-width non-joiner",
        '\u{200d}' => "zero-width joiner",
        '\u{200e}' => "left-to-right mark",
        '\u{200f}' => "right-to-left mark",
        '\u{2028}' => "line separator",
        '\u{2029}' => "paragraph separator",
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => "text direction control",
        '\u{202f}' => "narrow no-break space",
        '\u{205f}' => "medium mathematical space",
        '\u{2060}' => "word joiner",
        '\u{2061}'..='\u{2064}' => "invisible operator",
        '\u{3000}' => "ideographic space",
        '\u{feff}' => "byte order mark",
        '\t' => "tab",
        '\r' => "carriage return",
        '\n' => "line feed",
        ' ' => "space",
        _ if c.is_control() => "control character",
        _ if c.is_whitespace() => "space",
        _ => return format!("'{c}'"),
    };
    format!("U+{:04X} {name}", u32::from(c))
}

/// Return whether a character is legal inside an Xyce DEV token.
///
/// Xyce permits punctuation-rich element names while reserving commas,
/// grouping delimiters, and assignment markers for the surrounding grammar.
/// The element-head parser and noise contribution probes share this exact
/// whitelist so a device identity remains stable across parsing and analysis.
/// LTspice's libraries add `§`.
pub fn is_xyce_device_name_char(character: char) -> bool {
    character.is_alphanumeric()
        || matches!(
            character,
            '_' | ':'
                | '§'
                | '$'
                | '-'
                | '`'
                | '~'
                | '!'
                | '@'
                | '#'
                | '%'
                | '&'
                | '+'
                | '|'
                | '<'
                | '>'
                | '?'
                | '.'
                | '\\'
                | '/'
                | '^'
                | '*'
                | '['
                | ']'
        )
}

/// Return whether a whole name can head an element card.
///
/// The leading ASCII letter is what selects the device; every character after
/// it must be one [`is_xyce_device_name_char`] admits. The element-head parser
/// applies exactly this rule, and a design check that predicts whether a
/// written card will parse asks it here rather than keeping its own copy.
pub fn is_xyce_device_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic())
        && name.chars().all(is_xyce_device_name_char)
}

// Preserve the public lexer API while keeping the suffix policy below both
// expression parsers and the deck lexer in the architectural layer graph.
pub use crate::spice_number::spice_suffix_scale;

//=============================================================================
// Lexer Errors
//=============================================================================

/// Errors that can occur during lexing
#[derive(Debug, Clone, PartialEq)]
pub enum LexError {
    UnexpectedChar(char, usize),
    InvalidNumber(String, usize),
    UnterminatedExpression(usize),
    UnterminatedString(usize),
}

impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LexError::UnexpectedChar(c, line) => {
                write!(
                    f,
                    "Unexpected character {} at line {}",
                    describe_character(*c),
                    line
                )
            }
            LexError::InvalidNumber(s, line) => {
                write!(f, "Invalid number '{}' at line {}", s, line)
            }
            LexError::UnterminatedExpression(line) => {
                write!(f, "Unterminated expression at line {}", line)
            }
            LexError::UnterminatedString(line) => {
                write!(f, "Unterminated string at line {}", line)
            }
        }
    }
}

impl std::error::Error for LexError {}

impl LexError {
    /// The error without its line. A card is lexed on its own, so the
    /// lexer's line counts from the start of that card's text; a caller that
    /// reports the card's source line says where it is instead.
    pub(crate) fn message(&self) -> String {
        match self {
            LexError::UnexpectedChar(c, _) => {
                format!("Unexpected character {}", describe_character(*c))
            }
            LexError::InvalidNumber(s, _) => format!("Invalid number '{s}'"),
            LexError::UnterminatedExpression(_) => "Unterminated expression".to_string(),
            LexError::UnterminatedString(_) => "Unterminated string".to_string(),
        }
    }
}

//=============================================================================
// Convenience Functions
//=============================================================================

/// Tokenize a SPICE netlist string
/// The one token `field` spells, read as [`tokenize`] would read it, or
/// `None` when the field is empty or more than one token.
pub(crate) fn single_token(field: &str) -> Option<TokenKind> {
    if field.is_empty() {
        return None;
    }
    let (kind, consumed) = Lexer::new(field).next_token(field).ok()?;
    (consumed == field.len()).then_some(kind)
}

pub fn tokenize(input: &str) -> Result<Vec<Token>, LexError> {
    let mut lexer = Lexer::new(input);
    lexer.tokenize()
}

/// `text` written as a deck string, which [`tokenize`] reads back as `text`:
/// in double quotes, as written. A string runs to the next `"` with nothing
/// escaped, so text holding a `"` or a line break has no such spelling.
pub fn quote_deck_string(text: &str) -> Option<String> {
    (!text.contains(['"', '\n', '\r'])).then(|| format!("\"{text}\""))
}

/// `path` written as the quoted operand of a directive that takes either
/// quote (`.include`, `.lib`, `.va`, `PWL FILE=`): in double quotes, or in
/// single quotes when it holds a `"`. Nothing inside is escaped, so a
/// Windows path keeps its backslashes; a path holding both quotes or a line
/// break has no quoted spelling.
pub fn quote_deck_path(path: &str) -> Option<String> {
    if path.contains(['\n', '\r']) {
        None
    } else if !path.contains('"') {
        Some(format!("\"{path}\""))
    } else if !path.contains('\'') {
        Some(format!("'{path}'"))
    } else {
        None
    }
}

/// Parse a single SPICE value with engineering suffix
pub fn parse_spice_value(s: &str) -> Result<Value, LexError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(LexError::InvalidNumber("empty".to_string(), 0));
    }

    let lexer = Lexer::new(s);
    match lexer.parse_number(s) {
        Ok((TokenKind::Number(v), _)) => Ok(v),
        Ok(_) => Err(LexError::InvalidNumber(s.to_string(), 0)),
        Err(e) => Err(e),
    }
}

/// Parse one complete SPICE numeric token with an optional engineering suffix.
///
/// Unlike [`parse_spice_value`], this rejects unconsumed trailing text. It is
/// intended for security- and correctness-sensitive boundaries where a token
/// such as `1bogus` must not silently resolve to the numeric prefix `1`.
pub fn parse_spice_value_complete(s: &str) -> Result<Value, LexError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(LexError::InvalidNumber("empty".to_string(), 0));
    }
    let lexer = Lexer::new(s);
    match lexer.parse_number(s) {
        Ok((TokenKind::Number(value), consumed)) if consumed == s.len() => Ok(value),
        Ok(_) => Err(LexError::InvalidNumber(s.to_string(), 0)),
        Err(error) => Err(error),
    }
}

//=============================================================================
// Token Stream for Parser
//=============================================================================

/// Token stream for parsing - provides lookahead and consumption
#[derive(Debug, Clone)]
pub struct TokenStream {
    tokens: Vec<Token>,
    pos: usize,
}

impl TokenStream {
    /// Create a new token stream from tokens
    pub fn new(mut tokens: Vec<Token>) -> Self {
        if !matches!(tokens.last().map(|token| &token.kind), Some(TokenKind::Eof)) {
            let span = tokens.last().map_or(
                Span {
                    start: 0,
                    end: 0,
                    line: 1,
                },
                |token| Span {
                    start: token.span.end,
                    end: token.span.end,
                    line: token.span.line,
                },
            );
            tokens.push(Token {
                kind: TokenKind::Eof,
                span,
                lexeme: String::new(),
            });
        }
        Self { tokens, pos: 0 }
    }

    /// Read PSpice's `alias(*)`, every name outside a subcircuit, as the `*`
    /// of a save, which stays within one level already.
    pub(super) fn read_aliases_as_top_level(&mut self) {
        let mut at = self.pos;
        while let Some([name, open, star, close]) = self.tokens.get(at..at + 4) {
            if matches!(&name.kind, TokenKind::Ident(name) if name.eq_ignore_ascii_case("alias"))
                && matches!(open.kind, TokenKind::LParen)
                && matches!(star.kind, TokenKind::Star)
                && matches!(close.kind, TokenKind::RParen)
            {
                self.tokens.remove(at + 3);
                self.tokens.drain(at..at + 2);
            }
            at += 1;
        }
    }

    /// Peek at the current token without consuming
    #[inline]
    pub fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    /// Peek at token N positions ahead
    #[inline]
    pub fn peek_n(&self, n: usize) -> &Token {
        let idx = (self.pos + n).min(self.tokens.len() - 1);
        &self.tokens[idx]
    }

    /// Check if current token matches a kind
    #[inline]
    pub fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    /// Consume and return the current token
    pub fn advance(&mut self) -> &Token {
        let current = self.pos.min(self.tokens.len() - 1);
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        &self.tokens[current]
    }

    /// Consume if current token matches, return true if consumed
    pub fn consume(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Expect a specific token kind, error if not found
    pub fn expect(&mut self, kind: &TokenKind) -> Result<&Token, String> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(format!(
                "Expected {:?}, found {:?} at line {}",
                kind,
                self.peek().kind,
                self.peek().span.line
            ))
        }
    }

    /// Get current line number
    #[inline]
    pub fn line(&self) -> usize {
        self.peek().span.line
    }

    /// Check if at end of input
    #[inline]
    pub fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    /// Skip newlines, return count skipped
    pub fn skip_newlines(&mut self) -> usize {
        let mut count = 0;
        while matches!(self.peek().kind, TokenKind::Newline) {
            self.advance();
            count += 1;
        }
        count
    }

    /// Skip to end of line (for error recovery)
    pub fn skip_to_eol(&mut self) {
        while !matches!(self.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            self.advance();
        }
    }

    /// Save a cursor within this immutable token sequence for grammar recovery.
    #[inline]
    pub(crate) fn checkpoint(&self) -> usize {
        self.pos
    }

    /// Restore a cursor produced by this stream's `checkpoint`.
    #[inline]
    pub(crate) fn restore_checkpoint(&mut self, position: usize) {
        assert!(
            position < self.tokens.len(),
            "token checkpoint belongs to this stream"
        );
        self.pos = position;
    }

    /// Drop unconsumed tokens `range` (absolute positions) from the line.
    ///
    /// Checkpoints taken past `range.start` no longer name the same token.
    pub(crate) fn remove_tokens(&mut self, range: std::ops::Range<usize>) {
        assert!(
            self.pos <= range.start && range.end < self.tokens.len(),
            "only unconsumed tokens before end of input are removed"
        );
        self.tokens.drain(range);
    }

    /// Replace the unconsumed token at `position` (an absolute position).
    pub(crate) fn replace_token(&mut self, position: usize, token: Token) {
        assert!(
            self.pos <= position && position < self.tokens.len() - 1,
            "only unconsumed tokens before end of input are replaced"
        );
        self.tokens[position] = token;
    }

    /// Borrow the unconsumed tokens on the current logical line.
    ///
    /// Parsers that only need to inspect the remainder of a command can use
    /// this view without cloning the entire token stream or advancing it.
    pub(crate) fn remaining_line_tokens(&self) -> &[Token] {
        let start = self.pos.min(self.tokens.len() - 1);
        let remaining = &self.tokens[start..];
        let end = remaining
            .iter()
            .position(|token| matches!(token.kind, TokenKind::Newline | TokenKind::Eof))
            .unwrap_or(remaining.len());
        &remaining[..end]
    }

    /// Collect tokens until end of line as a vec
    pub(crate) fn collect_line(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            tokens.push(self.peek().clone());
            self.advance();
        }
        tokens
    }
}

/// Collect a single expression made from source-contiguous value tokens.
///
/// SPICE vector lists use whitespace to separate entries outside calls/groups.
pub(crate) fn collect_contiguous_expression(stream: &mut TokenStream) -> Option<String> {
    collect_delimited_expression(stream, None)
}

/// Optionally stop at a closing delimiter outside parentheses, as required by
/// XSPICE complex pairs. Whitespace inside a group remains part of the expression.
pub(crate) fn collect_delimited_expression(
    stream: &mut TokenStream,
    terminator: Option<char>,
) -> Option<String> {
    let mut pieces = Vec::new();
    let mut previous_end = None;
    let mut paren_depth = 0usize;
    let mut offset = 0usize;

    loop {
        let token = stream.peek_n(offset);
        if let Some(end) = previous_end
            && token.span.start != end
        {
            if paren_depth == 0 {
                break;
            }
            // Preserve gaps so malformed operands such as `(1 2)` do not
            // silently turn into a different valid number.
            pieces.push(" ".to_owned());
        }

        let piece = match &token.kind {
            TokenKind::Other(value) if paren_depth == 0 && Some(*value) == terminator => break,
            TokenKind::Comma if paren_depth > 0 => token.lexeme.clone(),
            TokenKind::Ident(_)
            | TokenKind::Number(_)
            | TokenKind::Expression(_)
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Other(_) => contiguous_expression_piece(token),
            TokenKind::LParen => {
                paren_depth += 1;
                contiguous_expression_piece(token)
            }
            TokenKind::RParen if paren_depth > 0 => {
                paren_depth -= 1;
                contiguous_expression_piece(token)
            }
            _ => break,
        };

        if piece.is_empty() {
            break;
        }
        previous_end = Some(token.span.end);
        pieces.push(piece);
        offset += 1;
    }

    if pieces.is_empty() || paren_depth != 0 {
        return None;
    }

    for _ in 0..offset {
        stream.advance();
    }
    Some(pieces.join(""))
}

pub(crate) fn contiguous_expression_piece(token: &Token) -> String {
    match &token.kind {
        TokenKind::Expression(expr) => format!("({expr})"),
        TokenKind::Number(value) if token.lexeme.is_empty() => value.to_string(),
        _ if !token.lexeme.is_empty() => token.lexeme.clone(),
        _ => token.kind.to_string(),
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expression_entries_allow_group_whitespace_without_merging_adjacent_values() {
        let mut stream = TokenStream::new(tokenize("min(1, max(2, 3)) 4").unwrap());
        let expression = collect_contiguous_expression(&mut stream).unwrap();
        assert_eq!(
            crate::netlist::expr::eval_expression(
                &expression,
                &crate::netlist::ParamContext::new()
            )
            .unwrap(),
            1.0
        );
        assert_eq!(
            collect_contiguous_expression(&mut stream).as_deref(),
            Some("4")
        );

        let mut stream = TokenStream::new(tokenize("max(1 2) 3").unwrap());
        let expression = collect_contiguous_expression(&mut stream).unwrap();
        assert!(crate::netlist::expr::parse_expression(&expression).is_err());
        assert_eq!(
            collect_contiguous_expression(&mut stream).as_deref(),
            Some("3")
        );
    }

    #[test]
    fn expression_delimiters_do_not_end_nested_comparisons() {
        let mut stream = TokenStream::new(tokenize("(min(1, 2) > 0)> 5").unwrap());
        let expression = collect_delimited_expression(&mut stream, Some('>')).unwrap();
        assert_eq!(
            crate::netlist::expr::eval_expression(
                &expression,
                &crate::netlist::ParamContext::new()
            )
            .unwrap(),
            1.0
        );
        assert!(matches!(stream.peek().kind, TokenKind::Other('>')));
        stream.advance();
        assert_eq!(
            collect_contiguous_expression(&mut stream).as_deref(),
            Some("5")
        );
    }

    #[test]
    fn unclosed_expression_groups_leave_the_stream_unconsumed() {
        let mut stream = TokenStream::new(tokenize("min(1, 2").unwrap());
        let position = stream.checkpoint();
        assert!(collect_contiguous_expression(&mut stream).is_none());
        assert_eq!(stream.checkpoint(), position);
    }

    fn expression_tokens(input: &str) -> Vec<String> {
        tokenize(input)
            .expect("tokenize failed")
            .into_iter()
            .filter_map(|t| match t.kind {
                TokenKind::Expression(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn quoted_expressions_keep_multibyte_content() {
        // The byte/char index mix-up used to reject any quoted expression
        // containing a multibyte character as unterminated.
        assert_eq!(expression_tokens("R1 a b 'µ0*2'"), ["µ0*2"]);
        assert_eq!(expression_tokens("R1 a b '2*3'"), ["2*3"]);
    }

    #[test]
    fn braced_expressions_keep_multibyte_content() {
        assert_eq!(expression_tokens("R1 a b {µ0*2}"), ["µ0*2"]);
    }

    #[test]
    fn a_long_line_lexes_in_time_linear_in_its_length() {
        // Xyce's ISSUE_740 deck lists 100000 OUTPUTTIMEPOINTS on one line.
        // Every number and string used to collect the rest of the input, so
        // a list of 20000 took most of a minute to lex.
        let entries = 20_000;
        let line = (0..entries)
            .map(|index| match index % 4 {
                0 => format!("{:.6e}", 2e-7 * index as f64),
                1 => format!("-{index}"),
                2 => format!("{index}.5ns"),
                _ => format!("\"s\\{index}\""),
            })
            .collect::<Vec<_>>()
            .join(",");

        let started = std::time::Instant::now();
        let tokens = tokenize(&format!(".options output outputtimepoints={line}\n")).unwrap();
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(3),
            "lexing {entries} entries took {elapsed:?}"
        );
        let numbers: Vec<Value> = tokens
            .iter()
            .filter_map(|token| match token.kind {
                TokenKind::Number(value) => Some(value),
                _ => None,
            })
            .collect();
        let strings: Vec<&str> = tokens
            .iter()
            .filter_map(|token| match &token.kind {
                TokenKind::StringLit(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(numbers.len(), entries * 3 / 4);
        assert_eq!(&numbers[..3], &[0.0, -1.0, 2.5e-9]);
        assert_eq!(strings.len(), entries / 4);
        assert_eq!(strings[0], r"s\3");
    }

    #[test]
    fn digit_leading_node_names_remain_identifiers() {
        let tokens = tokenize("VMON 1 1a 0v\n").expect("tokenize");

        assert_eq!(tokens[1].kind, TokenKind::Number(1.0));
        assert_eq!(tokens[2].kind, TokenKind::Ident("1A".to_string()));
        assert_eq!(tokens[3].kind, TokenKind::Ident("0V".to_string()));
        assert_eq!(parse_spice_value("0V").expect("0V parses"), 0.0);
    }

    #[test]
    fn signed_digit_leading_model_names_emit_the_sign_separately() {
        // `4BE5A2` is a digit-leading name, not a number with a scale suffix.
        // Handing the signed text to the identifier scanner consumed nothing,
        // so the tokenizer looped forever appending zero-width tokens until
        // it exhausted memory. The sign is its own operator token.
        let tokens = tokenize("R1 a-4be5a2 b -1N4148\n").expect("tokenize signed model names");
        let kinds: Vec<_> = tokens.iter().map(|token| token.kind.clone()).collect();

        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident("R1".to_string()),
                TokenKind::Ident("A".to_string()),
                TokenKind::Minus,
                TokenKind::Ident("4BE5A2".to_string()),
                TokenKind::Ident("B".to_string()),
                TokenKind::Minus,
                TokenKind::Ident("1N4148".to_string()),
                TokenKind::Newline,
                TokenKind::Eof,
            ]
        );
        // Adjacent spans let value parsers rejoin the pieces verbatim, which
        // is how a path like `C:\models\a-4be5a2\table.csv` survives lexing.
        assert_eq!(tokens[2].lexeme, "-");
        assert_eq!(tokens[2].span.end, tokens[3].span.start);
    }

    #[test]
    fn bare_seconds_suffix_is_consumed_after_decimal_values() {
        let tokens = tokenize(".tran .1s 10s\n").expect("tokenize");

        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::Number(0.1) && token.lexeme == ".1s")
        );
        assert!(
            !tokens
                .iter()
                .any(|token| token.kind == TokenKind::Ident("S".to_string())),
            "bare seconds unit must not remain as a stray identifier: {tokens:?}"
        );
        assert_eq!(parse_spice_value(".1s").expect(".1s parses"), 0.1);
        assert_eq!(parse_spice_value("10s").expect("10s parses"), 10.0);
    }

    #[test]
    fn prefixed_meter_suffixes_are_consumed_after_decimal_and_exponent_values() {
        let tokens = tokenize("M1 d g s b nmos L=0.35um W=.6uM TOX=50.0nm\n").expect("tokenize");
        let has_number = |lexeme: &str, expected: Value| {
            tokens.iter().any(|token| match token.kind {
                TokenKind::Number(value) if token.lexeme == lexeme => {
                    (value - expected).abs() <= expected.abs().max(1.0) * 1.0e-15
                }
                _ => false,
            })
        };

        assert!(has_number("0.35um", 0.35e-6));
        assert!(has_number(".6uM", 0.6e-6));
        assert!(has_number("50.0nm", 50.0e-9));
        assert!(
            !tokens
                .iter()
                .any(|token| token.kind == TokenKind::Ident("M".to_string())),
            "prefixed meter unit must not leave a stray M token: {tokens:?}"
        );
        assert!((parse_spice_value("1.0e6um").expect("1e6um parses") - 1.0).abs() <= 1.0e-15);
        assert!((parse_spice_value("1.0e3mm").expect("1e3mm parses") - 1.0).abs() <= 1.0e-15);
        assert!((parse_spice_value("50nm").expect("50nm parses") - 50.0e-9).abs() <= 1.0e-21);
        assert!((parse_spice_value("1.0e3m").expect("bare m is milli") - 1.0).abs() <= 1.0e-15);
        assert!((parse_spice_value("1.0e3M").expect("bare M is milli") - 1.0).abs() <= 1.0e-15);
    }

    /// ngspice's INPevaluate reads `D` as an exponent marker exactly like `E`
    /// (inpeval.c), so `1d3` is 1000, and a `D` with no digits after it is no
    /// exponent at all: `1d` keeps its mantissa. `1d3` used to resolve to 1
    /// because the `D` was an unknown suffix.
    #[test]
    fn fortran_d_exponents_read_like_e_exponents() {
        for (literal, expected) in [
            ("1d3", 1.0e3),
            ("1D3", 1.0e3),
            ("2d1", 20.0),
            ("2.2D+3", 2.2e3),
            ("1d-6", 1.0e-6),
            ("1.5d0", 1.5),
            ("1.5d2k", 1.5e5),
            ("1d", 1.0),
        ] {
            let parsed = parse_spice_value(literal)
                .unwrap_or_else(|error| panic!("{literal} must parse: {error}"));
            assert!(
                (parsed - expected).abs() <= expected.abs() * 1.0e-15,
                "{literal} parsed as {parsed:e}, expected {expected:e}"
            );
        }
        assert_eq!(parse_spice_value_complete("1d3"), Ok(1.0e3));
        // A scaled Fortran value is the double nearest its decimal, as the
        // same number written with `e` is.
        for (fortran, decimal) in [
            ("1.5d2k", "1.5e2k"),
            ("2.2d-3u", "2.2e-3u"),
            ("7.1d1n", "7.1e1n"),
        ] {
            assert_eq!(
                parse_spice_value(fortran).map(f64::to_bits),
                parse_spice_value(decimal).map(f64::to_bits),
                "{fortran}"
            );
        }

        let tokens = tokenize("R1 1 0 1d-3\nV3 3 0 DC 2.5D+1\n").expect("tokenize");
        let kinds: Vec<_> = tokens.iter().map(|token| token.kind.clone()).collect();
        assert!(kinds.contains(&TokenKind::Number(1.0e-3)), "{kinds:?}");
        assert!(kinds.contains(&TokenKind::Number(25.0)), "{kinds:?}");
        assert!(!kinds.contains(&TokenKind::Minus), "{kinds:?}");
        assert!(!kinds.contains(&TokenKind::Plus), "{kinds:?}");
    }

    /// An `E` with no exponent digits is a malformed number, as Xyce's BUG_587
    /// certification deck requires of `R1 1 2 2.0e+{primary}` and as Spectre
    /// reads it. Only the ngspice dialect follows INPevaluate, which reads
    /// `1.5e` and `1.5e+` as 1.5.
    #[test]
    fn a_digitless_e_exponent_is_malformed_outside_the_ngspice_dialect() {
        for literal in ["1.5e", "1.5E+", "2.0e-"] {
            assert!(
                matches!(parse_spice_value(literal), Err(LexError::InvalidNumber(..))),
                "{literal}"
            );
        }
        let error = tokenize("R1 1 2 2.0e+{primary}\n").expect_err("malformed exponent");
        assert_eq!(error.to_string(), "Invalid number '2.0e+' at line 1");

        let _ngspice = crate::spice_number::read_numbers_as(crate::spice_number::NumberReading {
            ngspice: true,
            ..Default::default()
        });
        for literal in ["1.5e", "1.5E+", "2.0e-"] {
            let parsed = parse_spice_value(literal)
                .unwrap_or_else(|error| panic!("{literal} must parse: {error}"));
            assert!((parsed - literal[..3].parse::<Value>().unwrap()).abs() <= 1.0e-15);
        }
    }

    /// A unit word after a decimal value's scale suffix is part of the value
    /// token, as ngspice's INPevaluate gobbles it. It used to be left behind
    /// as a stray identifier after the number.
    #[test]
    fn decimal_values_swallow_their_unit_words() {
        for (literal, expected) in [
            ("2.2kohm", 2.2e3),
            ("1.5MEGohm", 1.5e6),
            ("2.5mVolts", 2.5e-3),
            ("3.3uAmp", 3.3e-6),
            ("1.5Volt", 1.5),
            ("0.1us", 0.1e-6),
            ("1.5msec", 1.5e-3),
            ("4.7uFarad", 4.7e-6),
            (".5nHenry", 0.5e-9),
            ("-2.5mA", -2.5e-3),
        ] {
            let tokens = tokenize(&format!("{literal} next"))
                .unwrap_or_else(|error| panic!("{literal} must tokenize: {error}"));
            assert_eq!(tokens.len(), 3, "{literal} left a stray token: {tokens:?}");
            assert_eq!(tokens[0].lexeme, literal);
            let TokenKind::Number(value) = tokens[0].kind else {
                panic!("{literal} is not a number: {tokens:?}");
            };
            assert!(
                (value - expected).abs() <= expected.abs() * 1.0e-15,
                "{literal} lexed as {value:e}, expected {expected:e}"
            );
            assert_eq!(tokens[1].kind, TokenKind::Ident("NEXT".to_string()));
        }
        // Delimiters still end the value.
        let tokens = tokenize("PULSE(0 1.5V,2.5ms)").expect("tokenize");
        assert!(tokens.iter().any(|token| token.lexeme == "1.5V"));
        assert!(tokens.iter().any(|token| token.kind == TokenKind::RParen));
    }

    /// ngspice rewrites the micro sign to `u` (utf8_check in inpcom.c) and
    /// reads UTF-8 names. `10µ` used to stop at the `µ`, and `nΩ`, `α` and
    /// `Vé` were not names at all.
    #[test]
    fn micro_signs_and_non_ascii_letters_read_as_ngspice_reads_them() {
        for (literal, expected) in [
            ("10µ", 10.0e-6),
            ("4.7µF", 4.7e-6),
            ("2μ", 2.0e-6),
            ("1.5kΩ", 1.5e3),
            ("1Ω", 1.0),
        ] {
            let tokens = tokenize(literal).unwrap_or_else(|error| panic!("{literal}: {error}"));
            assert_eq!(tokens.len(), 2, "{literal} left a stray token: {tokens:?}");
            let TokenKind::Number(value) = tokens[0].kind else {
                panic!("{literal} is not a number: {tokens:?}");
            };
            assert!(
                (value - expected).abs() <= expected * 1.0e-15,
                "{literal} lexed as {value:e}, expected {expected:e}"
            );
        }
        assert_eq!(parse_spice_value("1kΩ").expect("1kΩ parses"), 1.0e3);
        let micro = parse_spice_value_complete("10µ").expect("10µ is one complete value");
        assert!(
            (micro - 10.0e-6).abs() <= 10.0e-6 * 1.0e-15,
            "10µ = {micro:e}"
        );

        let tokens = tokenize("Vé nΩ α 1kΩ\n").expect("tokenize names");
        let kinds: Vec<_> = tokens.iter().map(|token| token.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                TokenKind::Ident("Vé".to_string()),
                TokenKind::Ident("NΩ".to_string()),
                TokenKind::Ident("α".to_string()),
                TokenKind::Ident("1KΩ".to_string()),
                TokenKind::Newline,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn xyce_x_scale_suffix_matches_meg() {
        assert_eq!(parse_spice_value("1X").expect("1X parses"), 1.0e6);
        assert_eq!(parse_spice_value("1x").expect("1x parses"), 1.0e6);
        assert_eq!(parse_spice_value("2.5X").expect("2.5X parses"), 2.5e6);
    }

    /// The exposed suffix reader and the lexer's own number path are one
    /// table. A UI field whose text is compiled into a deck resolves its scale
    /// through [`spice_suffix_scale`], so anything the two could disagree on
    /// would be a value that means one thing where it is typed and another
    /// where it is run.
    ///
    /// The consumed count is the other half of the contract: a suffix this
    /// dialect does not know consumes nothing, which is what lets a caller
    /// refuse `1wat` instead of silently reading it as `1`. And there is no
    /// atto — `A` is amperes, and consumes one character at unit scale.
    #[test]
    fn the_exposed_suffix_reader_is_the_table_the_lexer_itself_reads() {
        for (literal, suffix, expected) in [
            ("1ns", "ns", 1.0e-9),
            ("10kHz", "kHz", 1.0e4),
            ("2.2uF", "uF", 2.2e-6),
            ("5V", "V", 5.0),
            ("1A", "A", 1.0),
            ("1MHz", "MHz", 1.0e6),
            ("1mil", "mil", 25.4e-6),
            ("1meg", "meg", 1.0e6),
            ("1m", "m", 1.0e-3),
            ("1X", "X", 1.0e6),
        ] {
            let (multiplier, consumed) = spice_suffix_scale(suffix);
            assert_eq!(
                consumed,
                suffix.chars().count(),
                "{suffix} must be consumed whole"
            );
            let through_suffix = literal[..literal.len() - suffix.len()]
                .parse::<Value>()
                .expect("the mantissa is a plain decimal")
                * multiplier;
            let through_lexer = parse_spice_value_complete(literal)
                .unwrap_or_else(|error| panic!("{literal} must parse completely: {error}"));
            assert!(
                (through_suffix - expected).abs() <= expected.abs() * 1.0e-15
                    && (through_lexer - expected).abs() <= expected.abs() * 1.0e-15,
                "{literal}: suffix reader gives {through_suffix:e}, lexer gives {through_lexer:e}"
            );
        }

        for unknown in ["wat", "ohm", "%", ""] {
            assert_eq!(
                spice_suffix_scale(unknown),
                (1.0, 0),
                "{unknown:?} is not a suffix this dialect knows"
            );
        }

        // `atto` reads as the unit letter `A` and stops; the three letters
        // after it are nothing this dialect knows, which is what keeps
        // `1atto` a rejection at a boundary that demands full consumption.
        assert_eq!(spice_suffix_scale("atto"), (1.0, 1));
    }

    /// Every scale suffix, in every case spelling, reads as the double
    /// nearest the decimal it writes. The double nearest the mantissa times
    /// the double nearest the scale rounds twice: `10u` read as
    /// 9.999999999999999e-6, a unit in the last place below 10e-6, and these
    /// mantissas each missed for at least one suffix.
    #[test]
    fn every_scale_suffix_reads_as_the_double_nearest_its_decimal() {
        let decades = [
            ("f", -15),
            ("F", -15),
            ("fs", -15),
            ("p", -12),
            ("P", -12),
            ("pF", -12),
            ("n", -9),
            ("N", -9),
            ("ns", -9),
            ("u", -6),
            ("U", -6),
            ("uF", -6),
            ("m", -3),
            ("M", -3),
            ("mV", -3),
            ("k", 3),
            ("K", 3),
            ("kHz", 3),
            ("meg", 6),
            ("MEG", 6),
            ("Meg", 6),
            ("MHz", 6),
            ("x", 6),
            ("X", 6),
            ("g", 9),
            ("G", 9),
            ("GHz", 9),
            ("t", 12),
            ("T", 12),
            ("THz", 12),
        ];
        let mut misses = Vec::new();
        for (suffix, decade) in decades {
            for mantissa in [
                "1.1", "1.3", "3.3", "4.1", "8.2", "10", "-6.8", "0.13", "1.5e2", "+2.2E-1",
            ] {
                let (digits, exponent) = mantissa
                    .split_once(['e', 'E'])
                    .map_or((mantissa, 0), |(digits, exponent)| {
                        (digits, exponent.parse::<i32>().expect("an exponent"))
                    });
                let written: Value = format!("{digits}e{}", exponent + decade)
                    .parse()
                    .expect("a decimal");
                let literal = format!("{mantissa}{suffix}");
                let parsed = parse_spice_value_complete(&literal)
                    .unwrap_or_else(|error| panic!("{literal} must parse: {error}"));
                if parsed.to_bits() != written.to_bits() {
                    misses.push(format!("{literal} read as {parsed:e}, not {written:e}"));
                }
            }
        }
        for (literal, written) in [
            ("3mil", 762e-7),
            ("6MIL", 1524e-7),
            ("1.1mil", 279.4e-7),
            ("4.7Mil", 1193.8e-7),
        ] {
            let parsed = parse_spice_value_complete(literal).expect("a mil value");
            if parsed.to_bits() != f64::to_bits(written) {
                misses.push(format!("{literal} read as {parsed:e}, not {written:e}"));
            }
        }
        assert!(misses.is_empty(), "{} misses: {misses:#?}", misses.len());
        assert_eq!(parse_spice_value("10u").expect("10u") - 10e-6, 0.0);
    }

    #[test]
    fn sub_hertz_frequency_suffixes_are_case_insensitive_and_fully_consumed() {
        for (literal, expected) in [
            ("1uHz", 1.0e-6),
            ("1.5UHZ", 1.5e-6),
            ("1nHz", 1.0e-9),
            ("1.5NHZ", 1.5e-9),
            ("1pHz", 1.0e-12),
            ("1.5PHZ", 1.5e-12),
            ("1fHz", 1.0e-15),
            ("1.5FHZ", 1.5e-15),
        ] {
            let parsed = parse_spice_value_complete(literal)
                .unwrap_or_else(|error| panic!("{literal} must parse completely: {error}"));
            assert!(
                (parsed - expected).abs() <= expected * 1.0e-15,
                "{literal} parsed as {parsed:e}, expected {expected:e}"
            );

            let tokens = tokenize(literal)
                .unwrap_or_else(|error| panic!("{literal} must tokenize completely: {error}"));
            assert_eq!(tokens.len(), 2, "{literal} left a stray token: {tokens:?}");
            assert_eq!(tokens[0].lexeme, literal);
            if literal.contains('.') {
                assert!(matches!(tokens[0].kind, TokenKind::Number(_)));
            } else {
                assert_eq!(
                    tokens[0].kind,
                    TokenKind::Ident(literal.to_ascii_uppercase())
                );
            }
            assert!(matches!(tokens[1].kind, TokenKind::Eof));
        }
    }

    #[test]
    fn tokens_keep_original_lexeme_text() {
        let tokens = tokenize(".model co d_cosim (sim_args=[1e3, deck])\n").expect("tokenize");

        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::Number(1.0e3) && token.lexeme == "1e3")
        );
        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::Ident("DECK".to_string())
                    && token.lexeme == "deck")
        );
    }

    fn string_tokens(input: &str) -> Vec<(String, String)> {
        tokenize(input)
            .expect("tokenize")
            .into_iter()
            .filter_map(|token| match token.kind {
                TokenKind::StringLit(value) => Some((value, token.lexeme)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_quoted_windows_path_keeps_every_backslash() {
        for path in [
            r"C:\runs\x",
            r"\\server\share\models\nmos.lib",
            r"runs\",
            r"C:\",
            r"..\stim\new.csv",
            r"\\?\C:\long\path",
        ] {
            let quoted = format!("\"{path}\"");
            assert_eq!(
                string_tokens(&format!(".options hdl_rundir={quoted} x=1\n")),
                [(path.to_owned(), quoted)],
                "{path}"
            );
        }
    }

    #[test]
    fn a_backslash_does_not_hide_the_closing_quote() {
        // LTspice reads `file="q\"x.txt"` as `q\` followed by `x.txt"`.
        let tokens = tokenize(r#"V1 a 0 PWL file="q\"x.txt"#).expect("tokenize");
        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::StringLit(r"q\".to_owned())
                    && token.lexeme == r#""q\""#)
        );
        assert_eq!(
            tokenize(r#"V1 a 0 PWL file="q\"x.txt""#),
            Err(LexError::UnterminatedString(1))
        );
    }

    #[test]
    fn a_string_after_a_trailing_backslash_lexes_on_its_own() {
        assert_eq!(
            string_tokens(r#".options hdl_rundir="out\" hdl_libmap="lib\map""#),
            [
                (r"out\".to_owned(), r#""out\""#.to_owned()),
                (r"lib\map".to_owned(), r#""lib\map""#.to_owned()),
            ]
        );
    }

    #[test]
    fn unterminated_quoted_expression_is_rejected() {
        assert!(tokenize("R1 a b '2*3").is_err());
        assert!(tokenize("R1 a b 'µ0*2").is_err());
    }
    #[test]
    fn non_delimiter_punctuation_tokens_keep_original_lexeme_text() {
        let tokens = tokenize("A1 !bias^1 bus|2 ctrl?0 model\n").expect("tokenize");

        for ch in ['!', '^', '|', '?'] {
            assert!(
                tokens
                    .iter()
                    .any(|token| token.kind == TokenKind::Other(ch)
                        && token.lexeme == ch.to_string()),
                "missing Other({ch:?}) token in {tokens:?}"
            );
        }
    }

    #[test]
    fn trailing_bang_is_part_of_a_node_identifier() {
        let tokens = tokenize("R1 out GND! 1k\n").expect("tokenize GND! node");
        assert!(tokens.iter().any(|token| {
            token.kind == TokenKind::Ident("GND!".to_string()) && token.lexeme == "GND!"
        }));
    }

    #[test]
    fn a_no_break_space_or_next_line_separates_fields_like_a_space() {
        for separator in ['\u{a0}', '\u{85}', '\u{2009}', '\u{3000}'] {
            let card = format!("R1 a{separator}0 1k\n");
            let tokens = tokenize(&card).expect("a pasted space is a separator");
            let lexemes = tokens
                .iter()
                .filter(|token| !matches!(token.kind, TokenKind::Newline | TokenKind::Eof))
                .map(|token| token.lexeme.as_str())
                .collect::<Vec<_>>();
            assert_eq!(lexemes, ["R1", "a", "0", "1k"], "{separator:?}");
        }
    }

    #[test]
    fn a_deck_with_a_no_break_space_in_a_card_parses_like_one_with_a_space() {
        let pasted = crate::netlist::Netlist::parse(
            "title\nV1 in\u{a0}0 1\nR1 in\u{a0}out\u{a0}1k\nR2 out 0\u{85}1k\n.op\n.end\n",
        )
        .expect("a no-break space separates fields");
        let typed = crate::netlist::Netlist::parse(
            "title\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
        )
        .expect("plain deck parses");
        assert_eq!(
            format!("{:?}", pasted.elements),
            format!("{:?}", typed.elements)
        );
    }

    #[test]
    fn an_error_names_an_invisible_character_by_its_code_point() {
        assert_eq!(describe_character('\u{200b}'), "U+200B zero-width space");
        assert_eq!(describe_character('\u{a0}'), "U+00A0 no-break space");
        assert_eq!(describe_character('\u{7}'), "U+0007 control character");
        assert_eq!(describe_character('\u{feff}'), "U+FEFF byte order mark");
        assert_eq!(describe_character('\u{3a9}'), "'\u{3a9}'");
        assert_eq!(
            LexError::UnexpectedChar('\u{200b}', 3).to_string(),
            "Unexpected character U+200B zero-width space at line 3"
        );
        assert_eq!(
            crate::netlist::expr::ExprError::UnexpectedChar('\u{2060}').to_string(),
            "Unexpected character: U+2060 word joiner"
        );
    }

    #[test]
    fn token_stream_empty_input_behaves_as_eof() {
        let mut stream = TokenStream::new(Vec::new());

        assert!(stream.is_eof());
        assert_eq!(stream.line(), 1);
        assert!(matches!(stream.peek().kind, TokenKind::Eof));
        assert!(matches!(stream.peek_n(8).kind, TokenKind::Eof));
        assert!(matches!(stream.advance().kind, TokenKind::Eof));
        assert!(matches!(stream.advance().kind, TokenKind::Eof));
    }
}
