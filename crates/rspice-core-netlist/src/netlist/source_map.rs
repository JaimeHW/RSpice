// Lightweight source mapping for editor diagnostics.

use super::deck_index::{DeckText, DeckTextChange};
use super::expr::ParameterResolver;
use super::optional_names_eq;
use super::{NetlistSourceLocation, SourceKind, comment_start};
use crate::abort_signal::NoAbort;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

mod instance_readings;

pub(crate) use instance_readings::{BranchLines, InstanceReading};
pub use instance_readings::{InstanceBranches, LineReading};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Model,
    Subcircuit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistDefinition {
    pub name: String,
    pub span: Range<usize>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistReference {
    pub name: String,
    pub kind: ReferenceKind,
    pub span: Range<usize>,
    pub scope: Option<String>,
}

/// What an evaluatable span of the editor buffer denotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetlistValueKind {
    /// The name a `.PARAM`-family card or a `.SUBCKT ... PARAMS:` list binds.
    ParamDefinition,
    /// A parameter name read inside an expression or a value slot.
    ParamReference,
    /// A braced, quoted, or bare expression that is not a single name.
    Expression,
}

/// One span of the editor buffer whose value can be evaluated in place.
///
/// `span` is always contained in a single physical line, so a hover can be
/// resolved from a byte offset. An expression continued across `+` lines
/// contributes one span per physical line, each carrying the whole joined
/// `expression`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistValueSpan {
    /// What the span denotes.
    pub kind: NetlistValueKind,
    /// Byte range of the span in the editor buffer.
    pub span: Range<usize>,
    /// Bound or referenced parameter name; empty for [`NetlistValueKind::Expression`].
    pub name: String,
    /// Expression text to evaluate, joined across continuation lines and with
    /// the outer braces or quotes removed.
    pub expression: String,
    /// One-based physical line `span` starts on.
    pub line: usize,
    /// Enclosing `.SUBCKT` scope, `None` at the top level.
    pub scope: Option<String>,
    /// Why the parser did not read the line `span` is on, `None` when it did
    /// or when the map was built without a parse
    /// ([`source_map_for_editor`]).
    pub unread: Option<UnreadSourceReason>,
}

/// A `.FUNC` definition the editor's evaluator needs before it can resolve an
/// expression that calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistFunctionDefinition {
    /// Function name as written.
    pub name: String,
    /// Formal argument names, in order.
    pub arguments: Vec<String>,
    /// Body expression, braces or quotes removed.
    pub body: String,
    /// One-based physical line the definition starts on.
    pub line: usize,
    /// Enclosing `.SUBCKT` scope, `None` at the top level.
    pub scope: Option<String>,
}

/// A run of physical source lines the parser skipped without reading them.
///
/// The parser records these as it decides them, so a reader of the source text
/// can tell a line the engine reads from one it never sees without deciding a
/// branch or a section a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadSourceRegion {
    /// The source the lines are in; `None` for a deck parsed from memory.
    pub source: Option<std::path::PathBuf>,
    /// The first and last one-based physical line not read.
    pub lines: std::ops::RangeInclusive<usize>,
    /// Why the parser did not read them.
    pub reason: UnreadSourceReason,
}

impl UnreadSourceRegion {
    /// The lines between the directive that opens a branch and the one that
    /// closes it, when both are in one file and any line stands between them.
    pub(crate) fn between(
        opened_at: &NetlistSourceLocation,
        closed_at: &NetlistSourceLocation,
        reason: UnreadSourceReason,
    ) -> Option<Self> {
        let lines = opened_at.line + 1..=closed_at.line.checked_sub(1)?;
        (opened_at.path == closed_at.path && !lines.is_empty()).then(|| Self {
            source: closed_at.path.clone(),
            lines,
            reason,
        })
    }
}

/// What a deck makes of the lines of its own source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootReading {
    /// The lines nothing in the deck reads: those the parser skipped, and
    /// each `.if` branch in a subcircuit that none of its instances takes.
    pub unused: Vec<UnreadSourceRegion>,
    /// Each such branch in a subcircuit the deck has no instance of, where
    /// nothing says which would be taken.
    pub without_instance: Vec<UnreadSourceRegion>,
    /// The branches the instances of a subcircuit decide.
    pub branches: InstanceBranches,
}

impl RootReading {
    /// Whether every line is read, and by all its readers alike.
    pub fn is_plain(&self) -> bool {
        self.unused.is_empty() && self.branches.is_empty()
    }
}

/// Why the parser did not read a run of source lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnreadSourceReason {
    /// A `.if`/`.elseif`/`.else` branch the parser did not take because
    /// `condition` evaluated to `holds`: false for a branch whose own
    /// condition failed, true for a later branch of a chain that condition
    /// already took. The condition is written without the parentheses
    /// around it.
    ConditionalBranch { condition: String, holds: bool },
    /// A branch of an `.if` block in `subcircuit` that each instance decides,
    /// and none of the deck's instances takes.
    NoInstanceBranch { subcircuit: String },
    /// An inline `.lib name` ... `.endl` section that no `.lib` card selected.
    LibrarySection { name: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetlistSourceMap {
    pub model_defs: Vec<NetlistDefinition>,
    pub subckt_defs: Vec<NetlistDefinition>,
    pub references: Vec<NetlistReference>,
    /// Parameter definitions, references, and expressions, in source order.
    pub value_spans: Vec<NetlistValueSpan>,
    /// `.FUNC` definitions, in source order.
    pub functions: Vec<NetlistFunctionDefinition>,
    /// Whether the text holds a `.if` block or an inline `.lib` section,
    /// whose lines only a parse can say are read. Without one,
    /// [`source_map_for_editor`] already counts what a parse would.
    pub decided_by_parse: bool,
    /// The `.if` branches that the instances of a subcircuit decide, by the
    /// parse of the text; none in a map built without one.
    pub instance_branches: InstanceBranches,
    /// Where an edit is read again from.
    marks: EditorMarks,
}

/// Where the editor map's reading of the text changes, and where lines
/// start, so an edit is read again from the card it falls in rather than
/// from the text's first line.
#[derive(Debug, Clone, Default)]
struct EditorMarks {
    /// After each `.subckt`, `.ends`, `.control` and `.endc` card, from the
    /// byte its code starts at: the scope open and whether the lines are a
    /// `.control` block's.
    scopes: Vec<ScopeMark>,
    /// A line's first byte and its zero-based number, one at least every
    /// [`LINE_MARK_BYTES`] bytes of text.
    lines: Vec<(usize, usize)>,
}

/// Two maps that hold the same definitions, reads and values are the same
/// map, whatever bytes each would read an edit again from.
impl PartialEq for EditorMarks {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for EditorMarks {}

#[derive(Debug, Clone)]
struct ScopeMark {
    at: usize,
    scope: Option<String>,
    in_control: bool,
}

/// How far apart, at most, the lines an edit counts its line from are.
const LINE_MARK_BYTES: usize = 64 * 1024;

impl NetlistSourceMap {
    /// The parameter environment every editor reader inside `scope` sees: the
    /// values the engine binds, wherever in the scope the reader is written.
    ///
    /// Where one scope defines a name more than once, the definition the
    /// engine's default [`ParameterRedefinitionPolicy`] selects
    /// ([`binding_definition`]: the last) binds every reader in that scope,
    /// above, between and below the definitions, and a definition may read a
    /// parameter written further down the deck. Top-level definitions are
    /// visible inside every subcircuit; a subcircuit's own definitions are
    /// visible only in that subcircuit and its descendants, where they shadow
    /// the enclosing ones. A definition that does not evaluate leaves its name
    /// unbound, so a reader is told why rather than shown a value the engine
    /// would refuse.
    ///
    /// Statistical operators evaluate at their nominal value
    /// ([`StatisticalParamMode::Nominal`]): a reader hovering a parameter is
    /// asking what the deck says, not what one seeded draw of a Monte Carlo
    /// family produced.
    ///
    /// [`ParameterRedefinitionPolicy`]: super::ParameterRedefinitionPolicy
    /// [`binding_definition`]: super::ParameterRedefinitionPolicy::binding_definition
    /// [`StatisticalParamMode::Nominal`]: super::StatisticalParamMode::Nominal
    pub fn param_context_in(&self, scope: Option<&str>) -> super::ParamContext {
        self.param_context_of(scope, &|_| true)
    }

    /// [`Self::param_context_in`] for a reader to whom only the definitions
    /// on the lines `reads` picks are there.
    fn param_context_of(
        &self,
        scope: Option<&str>,
        reads: &dyn Fn(usize) -> bool,
    ) -> super::ParamContext {
        let mut context = super::ParamContext::new();
        context.set_statistical_mode(super::StatisticalParamMode::Nominal);
        let mut unresolved = HashSet::new();
        for level in scope_levels(scope) {
            let functions = self
                .functions
                .iter()
                .filter(|function| optional_names_eq(function.scope.as_deref(), level))
                .filter(|function| reads(function.line));
            for function in binding_definitions(functions, |function| &function.name) {
                context.define_function(&function.name, function.arguments.clone(), &function.body);
            }
            let read = self
                .param_definitions_in(level)
                .filter(|definition| reads(definition.line));
            let definitions = binding_definitions(read, |definition| &definition.name);
            for definition in &definitions {
                unresolved.remove(&definition.name.to_ascii_uppercase());
                context.define_parameter_expression(
                    &definition.name,
                    definition.expression.as_str(),
                    None,
                );
            }
            // An enclosing definition that did not evaluate must not resolve
            // here against a name this scope shadows.
            let mut resolver = ParameterResolver::with_blocked_parameters(unresolved.clone());
            for definition in &definitions {
                if resolver
                    .resolve(&definition.name, &definition.expression, &context, &NoAbort)
                    .is_err()
                {
                    unresolved.insert(definition.name.to_ascii_uppercase());
                }
            }
            resolver.materialize_into(&mut context);
        }
        context
    }

    /// The definition a reader of `name` inside `scope` binds: the one the
    /// engine's default policy selects in the innermost scope enclosing the
    /// reader that defines the name, wherever in that scope it is written.
    pub fn param_definition_for(
        &self,
        name: &str,
        scope: Option<&str>,
    ) -> Option<&NetlistValueSpan> {
        scope_levels(scope).into_iter().rev().find_map(|level| {
            let definitions = self
                .param_definitions_in(level)
                .filter(|definition| definition.name.eq_ignore_ascii_case(name));
            binding_definitions(definitions, |definition| &definition.name)
                .into_iter()
                .next()
        })
    }

    /// Where `name` is written for a reader inside `scope` that no definition
    /// the parser read binds: the last definition on an unread line in the
    /// innermost enclosing scope that has one. `None` when a read definition
    /// binds the name, or when no line defines it at all.
    pub fn unread_definition_for(
        &self,
        name: &str,
        scope: Option<&str>,
    ) -> Option<&NetlistValueSpan> {
        if self.param_definition_for(name, scope).is_some() {
            return None;
        }
        scope_levels(scope).into_iter().rev().find_map(|level| {
            self.value_spans.iter().rev().find(|span| {
                span.kind == NetlistValueKind::ParamDefinition
                    && span.unread.is_some()
                    && span.name.eq_ignore_ascii_case(name)
                    && optional_names_eq(span.scope.as_deref(), level)
            })
        })
    }

    /// The parameter definitions the parser reads written directly in
    /// `level`, in source order.
    fn param_definitions_in<'a>(
        &'a self,
        level: Option<&str>,
    ) -> impl Iterator<Item = &'a NetlistValueSpan> {
        self.value_spans.iter().filter(move |span| {
            span.kind == NetlistValueKind::ParamDefinition
                && span.unread.is_none()
                && optional_names_eq(span.scope.as_deref(), level)
        })
    }
}

/// The definitions among `definitions`, all written in one scope, that bind
/// their name under the engine's default redefinition policy, in source order.
fn binding_definitions<'a, T>(
    definitions: impl Iterator<Item = &'a T>,
    name: impl Fn(&T) -> &str,
) -> Vec<&'a T> {
    let definitions = definitions.collect::<Vec<_>>();
    let mut counts = HashMap::<String, usize>::new();
    for definition in &definitions {
        *counts
            .entry(name(definition).to_ascii_uppercase())
            .or_default() += 1;
    }
    let policy = super::ParameterRedefinitionPolicy::default();
    let mut ordinals = HashMap::<String, usize>::new();
    definitions
        .into_iter()
        .filter(|definition| {
            let key = name(definition).to_ascii_uppercase();
            let binding = policy.binding_definition(counts[&key]);
            let ordinal = ordinals.entry(key).or_default();
            *ordinal += 1;
            *ordinal - 1 == binding
        })
        .collect()
}

/// `scope` and every scope enclosing it, the top level (`None`) first.
fn scope_levels(scope: Option<&str>) -> Vec<Option<&str>> {
    let mut levels = vec![None];
    if let Some(scope) = scope {
        levels.extend(scope.match_indices('.').map(|(at, _)| Some(&scope[..at])));
        levels.push(Some(scope));
    }
    levels
}

/// The editor source map of `buffer` as a parse of it read it.
///
/// `unread` is what that parse skipped in `buffer` itself
/// ([`Netlist::unread_root_source`]). A model, subcircuit or `.FUNC` written
/// on an unread line is not a definition, and a model or subcircuit named
/// there is not a reference. A value span there stays in the map, carrying
/// the reason, so a reader pointing at it is told why it binds nothing; no
/// parameter environment counts it.
///
/// [`Netlist::unread_root_source`]: super::Netlist::unread_root_source
pub fn source_map_for_editor_as_read<'a>(
    buffer: &str,
    unread: impl IntoIterator<Item = &'a UnreadSourceRegion>,
) -> NetlistSourceMap {
    let mut map = source_map_for_editor(buffer);
    let unread = unread.into_iter().collect::<Vec<_>>();
    if unread.is_empty() {
        return map;
    }
    let reason_on = |line: usize| {
        unread
            .iter()
            .find(|region| region.lines.contains(&line))
            .map(|region| &region.reason)
    };
    let line_starts = std::iter::once(0)
        .chain(buffer.match_indices('\n').map(|(at, _)| at + 1))
        .collect::<Vec<_>>();
    let line_of = |byte: usize| line_starts.partition_point(|start| *start <= byte);
    for span in &mut map.value_spans {
        span.unread = reason_on(span.line).cloned();
    }
    map.functions
        .retain(|function| reason_on(function.line).is_none());
    map.model_defs
        .retain(|definition| reason_on(line_of(definition.span.start)).is_none());
    map.subckt_defs
        .retain(|definition| reason_on(line_of(definition.span.start)).is_none());
    map.references
        .retain(|reference| reason_on(line_of(reference.span.start)).is_none());
    map
}

/// The editor source map of `buffer` read lexically, every line taken as
/// read. [`source_map_for_editor_as_read`] applies what a parse skipped.
///
/// A `.control` block, through its `.endc`, holds commands for the
/// interpreter, not cards: nothing in it defines or names a model, a
/// subcircuit or a parameter.
pub fn source_map_for_editor(buffer: &str) -> NetlistSourceMap {
    let mut map = NetlistSourceMap::default();
    let mut scopes = Vec::new();
    let mut in_control = false;
    for_each_logical_line(
        buffer,
        1,
        editor_code,
        |_| false,
        |line| {
            if read_editor_card(&line, &mut scopes, &mut in_control, &mut map) {
                map.marks.scopes.push(ScopeMark {
                    at: line.first_byte(),
                    scope: current_scope(&scopes),
                    in_control,
                });
            }
        },
    );
    let (mut line, mut next) = (0, LINE_MARK_BYTES);
    for (at, _) in buffer.match_indices('\n') {
        line += 1;
        if at + 1 >= next {
            map.marks.lines.push((at + 1, line));
            next = at + 1 + LINE_MARK_BYTES;
        }
    }
    map
}

/// The code of a physical line as the editor map reads it: the line before
/// its comment.
fn editor_code(_: usize, raw: &str) -> Option<&str> {
    Some(&raw[..comment_start(raw, SourceKind::DeckRoot).unwrap_or(raw.len())])
}

/// Read one card into the editor map, `scopes` open and `in_control` when
/// it falls in a `.control` block: whether it opened or closed either.
fn read_editor_card(
    line: &MappedLine,
    scopes: &mut Vec<String>,
    in_control: &mut bool,
    map: &mut NetlistSourceMap,
) -> bool {
    let head = line.text.split_whitespace().next().unwrap_or_default();
    if *in_control {
        *in_control = !head.eq_ignore_ascii_case(".endc");
        !*in_control
    } else if head.eq_ignore_ascii_case(".control") {
        *in_control = true;
        true
    } else {
        process_logical_line(line, scopes, map);
        head.eq_ignore_ascii_case(".subckt") || head.eq_ignore_ascii_case(".ends")
    }
}

/// The editor source map of `new`, which is `old` after `change`, from
/// `map`, the map of `old`: the cards the edit touched read again, and every
/// definition, read and value after them moved by the bytes and lines the
/// edit added. `None` when the edit touches the title line, or a card that
/// opens or closes a subcircuit, a `.control` block, a `.if` branch or a
/// library section, or when `map` applies what a parse decided: such an edit
/// takes a new map.
#[must_use]
pub fn source_map_for_editor_edited(
    map: &NetlistSourceMap,
    old: &dyn DeckText,
    new: &dyn DeckText,
    change: DeckTextChange,
) -> Option<NetlistSourceMap> {
    if map.decided_by_parse
        || change.start > change.old_end
        || change.start > change.new_end
        || change.old_end > old.len()
        || change.new_end > new.len()
    {
        return None;
    }
    // The cards the edit touched, whole: from the start of the line it
    // starts on, back over the lines a `+` continues, to the end of the line
    // it ends on, on over the lines that continue it, as either text reads.
    let start = card_start(old, change.start).min(card_start(new, change.start));
    if start == 0 {
        return None;
    }
    let grown = |end: usize| (end + change.new_end).checked_sub(change.old_end);
    let new_end = card_end(new, change.new_end).max(grown(card_end(old, change.old_end))?);
    let old_end = (new_end + change.old_end).checked_sub(change.new_end)?;
    let (old_part, new_part) = (old.slice(start..old_end), new.slice(start..new_end));
    let structural = |part: &str| {
        let part = part.to_ascii_lowercase();
        [
            ".subckt", ".ends", ".control", ".endc", ".if", ".else", ".endif", ".endl",
        ]
        .iter()
        .any(|keyword| part.contains(keyword))
    };
    if structural(&old_part) || structural(&new_part) {
        return None;
    }
    let lines_in = |part: &str| part.bytes().filter(|byte| *byte == b'\n').count();
    let (old_lines, new_lines) = (lines_in(&old_part), lines_in(&new_part));
    let anchor = map
        .marks
        .lines
        .partition_point(|(at, _)| *at <= start)
        .checked_sub(1)
        .map_or((0, 0), |at| map.marks.lines[at]);
    let first_line = anchor.1 + newlines_between(old, anchor.0, start);

    // The cards read again, in the scope open where they start.
    let before = map
        .marks
        .scopes
        .partition_point(|mark| mark.at < start)
        .checked_sub(1)
        .map(|at| &map.marks.scopes[at]);
    let mut scopes = before
        .and_then(|mark| mark.scope.clone())
        .into_iter()
        .collect::<Vec<_>>();
    let mut in_control = before.is_some_and(|mark| mark.in_control);
    let mut read = NetlistSourceMap::default();
    for_each_logical_line(
        &new_part,
        0,
        editor_code,
        |_| false,
        |line| {
            read_editor_card(&line, &mut scopes, &mut in_control, &mut read);
        },
    );

    // What the edit read, put at its place in `new`; what follows it, moved
    // by what the edit added.
    let read_at = |at: usize| at + start;
    let read_line = |line: usize| line + first_line;
    let moved_at = |at: usize| at + new_end - old_end;
    let moved_line = |line: usize| line + new_lines - old_lines;
    let bounds = (start, old_end);
    let last_line = first_line + old_lines + usize::from(!old_part.ends_with('\n'));
    let definitions = |old: &[NetlistDefinition], read: Vec<NetlistDefinition>| {
        spliced(
            old,
            read.into_iter()
                .map(|definition| definition_at(&definition, &read_at))
                .collect(),
            bounds,
            |definition| definition.span.start,
            |definition| definition_at(definition, &moved_at),
        )
    };
    let mut marks = EditorMarks::default();
    let kept = map.marks.scopes.partition_point(|mark| mark.at < start);
    marks.scopes.extend_from_slice(&map.marks.scopes[..kept]);
    marks.scopes.extend(
        map.marks.scopes[kept..]
            .iter()
            .filter(|mark| mark.at >= old_end)
            .map(|mark| ScopeMark {
                at: moved_at(mark.at),
                ..mark.clone()
            }),
    );
    let kept = map.marks.lines.partition_point(|(at, _)| *at <= start);
    marks.lines.extend_from_slice(&map.marks.lines[..kept]);
    marks.lines.extend(
        map.marks.lines[kept..]
            .iter()
            .filter(|(at, _)| *at >= old_end)
            .map(|(at, line)| (moved_at(*at), moved_line(*line))),
    );
    Some(NetlistSourceMap {
        model_defs: definitions(&map.model_defs, read.model_defs),
        subckt_defs: definitions(&map.subckt_defs, read.subckt_defs),
        references: spliced(
            &map.references,
            read.references
                .into_iter()
                .map(|reference| NetlistReference {
                    span: read_at(reference.span.start)..read_at(reference.span.end),
                    ..reference
                })
                .collect(),
            bounds,
            |reference| reference.span.start,
            |reference| NetlistReference {
                span: moved_at(reference.span.start)..moved_at(reference.span.end),
                ..reference.clone()
            },
        ),
        value_spans: spliced(
            &map.value_spans,
            read.value_spans
                .into_iter()
                .map(|value| NetlistValueSpan {
                    span: read_at(value.span.start)..read_at(value.span.end),
                    line: read_line(value.line),
                    ..value
                })
                .collect(),
            bounds,
            |value| value.span.start,
            |value| NetlistValueSpan {
                span: moved_at(value.span.start)..moved_at(value.span.end),
                line: moved_line(value.line),
                ..value.clone()
            },
        ),
        functions: spliced(
            &map.functions,
            read.functions
                .into_iter()
                .map(|function| NetlistFunctionDefinition {
                    line: read_line(function.line),
                    ..function
                })
                .collect(),
            (first_line + 1, last_line + 1),
            |function| function.line,
            |function| NetlistFunctionDefinition {
                line: moved_line(function.line),
                ..function.clone()
            },
        ),
        decided_by_parse: false,
        instance_branches: InstanceBranches::default(),
        marks,
    })
}

/// `definition` with its span's bytes placed by `at`.
fn definition_at(definition: &NetlistDefinition, at: &dyn Fn(usize) -> usize) -> NetlistDefinition {
    NetlistDefinition {
        span: at(definition.span.start)..at(definition.span.end),
        ..definition.clone()
    }
}

/// `old`'s items placed before `bounds.0`, then `read`, then `old`'s items
/// placed from `bounds.1` on, through `moved`: an item's place is what `at`
/// says, and `old` holds them in that order card by card.
fn spliced<T: Clone>(
    old: &[T],
    read: Vec<T>,
    bounds: (usize, usize),
    at: impl Fn(&T) -> usize,
    moved: impl Fn(&T) -> T,
) -> Vec<T> {
    let first = old.partition_point(|item| at(item) < bounds.0);
    let end = first + old[first..].partition_point(|item| at(item) < bounds.1);
    let mut items = Vec::with_capacity(first + read.len() + old.len() - end);
    items.extend_from_slice(&old[..first]);
    items.extend(read);
    items.extend(old[end..].iter().map(moved));
    items
}

/// The first byte of the card holding byte `at` of `text`: the start of
/// its line, or of the line a `+` on it continues.
fn card_start(text: &dyn DeckText, at: usize) -> usize {
    let mut start = line_start(text, at);
    while start > 0
        && text
            .slice(start..line_end(text, start))
            .trim_start()
            .starts_with('+')
    {
        start = line_start(text, start - 1);
    }
    start
}

/// The byte after the card holding byte `at` of `text`: past the end of its
/// line and of every line after it a `+` continues it on.
fn card_end(text: &dyn DeckText, at: usize) -> usize {
    let mut end = line_end(text, at);
    while end < text.len()
        && text
            .slice(end..line_end(text, end))
            .trim_start()
            .starts_with('+')
    {
        end = line_end(text, end);
    }
    end
}

/// The byte the line holding byte `at` starts at.
fn line_start(text: &dyn DeckText, at: usize) -> usize {
    let mut end = at;
    for piece in text.pieces_back(at) {
        if let Some(found) = piece.rfind('\n') {
            return end - piece.len() + found + 1;
        }
        end -= piece.len();
    }
    0
}

/// The byte after the `\n` that ends the line holding byte `at`, or the
/// text's length on its last line.
fn line_end(text: &dyn DeckText, at: usize) -> usize {
    let mut start = at;
    for piece in text.pieces(at) {
        if let Some(found) = piece.find('\n') {
            return start + found + 1;
        }
        start += piece.len();
    }
    text.len()
}

/// How many line breaks `text` holds from byte `from` to byte `to`.
fn newlines_between(text: &dyn DeckText, from: usize, to: usize) -> usize {
    let mut count = 0;
    let mut at = from;
    for piece in text.pieces(from) {
        if at >= to {
            break;
        }
        let piece = &piece.as_bytes()[..piece.len().min(to - at)];
        count += piece.iter().filter(|byte| **byte == b'\n').count();
        at += piece.len();
    }
    count
}

/// Join `buffer` into logical cards and hand each to `each`, in source order.
///
/// The first `skipped_lines` physical lines are not read (a root deck's title).
/// `code_of` gives the part of a physical line, numbered from zero, before its
/// comment, a prefix of it, or `None` for a line that is a comment as a whole; a line whose code is
/// blank or starts with `*` is a comment too. A line whose code starts with `+`
/// continues the card before it, joined by one space. A line `backslash_joins`
/// says is Spectre and whose code ends with `\` is continued by the line
/// after it, the `\` dropped, as Spectre reads it.
pub(super) fn for_each_logical_line<'a>(
    buffer: &'a str,
    skipped_lines: usize,
    code_of: impl Fn(usize, &'a str) -> Option<&'a str>,
    backslash_joins: impl Fn(usize) -> bool,
    mut each: impl FnMut(MappedLine),
) {
    let mut logical: Option<MappedLine> = None;
    let mut offset = 0usize;
    let mut continued_by_backslash = false;

    for (line_index, physical) in buffer.split_inclusive('\n').enumerate() {
        if line_index < skipped_lines {
            offset += physical.len();
            continue;
        }

        let raw = physical.strip_suffix('\n').unwrap_or(physical);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let code = code_of(line_index, raw).unwrap_or_default();
        let trimmed = code.trim_start();
        let lead = code.len() - trimmed.len();
        let continues_card = std::mem::take(&mut continued_by_backslash);

        if trimmed.is_empty() || trimmed.starts_with('*') {
            if let Some(line) = logical.take() {
                each(line);
            }
            offset += physical.len();
            continue;
        }

        let trimmed = match trimmed.trim_end().strip_suffix('\\') {
            Some(body) if backslash_joins(line_index) => {
                continued_by_backslash = true;
                body.trim_end()
            }
            _ => trimmed,
        };
        if continues_card && let Some(line) = logical.as_mut() {
            line.push_join_space();
            line.push_segment(trimmed, offset + lead, line_index + 1);
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            if let Some(line) = logical.as_mut() {
                let continued = rest.trim_start();
                let continued_lead = rest.len() - continued.len();
                line.push_join_space();
                line.push_segment(
                    continued,
                    offset + lead + 1 + continued_lead,
                    line_index + 1,
                );
            }
        } else {
            if let Some(line) = logical.take() {
                each(line);
            }
            let mut line = MappedLine::default();
            line.push_segment(trimmed, offset + lead, line_index + 1);
            logical = Some(line);
        }

        offset += physical.len();
    }

    if let Some(line) = logical.take() {
        each(line);
    }
}

/// One logical card, its continuation lines joined, with the buffer position
/// of every byte of the joined text.
#[derive(Default)]
pub(super) struct MappedLine {
    pub(super) text: String,
    byte_offsets: Vec<usize>,
    /// One-based physical line each byte of `text` came from.
    physical_lines: Vec<usize>,
    /// Whether each byte of `text` was inserted by the joiner rather than
    /// read from the buffer.
    inserted: Vec<bool>,
}

impl MappedLine {
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.byte_offsets.clear();
        self.physical_lines.clear();
        self.inserted.clear();
    }

    pub(super) fn push_join_space(&mut self) {
        if !self.text.is_empty()
            && !self
                .text
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            self.text.push(' ');
            let offset = self.byte_offsets.last().copied().unwrap_or(0);
            self.byte_offsets.push(offset);
            self.physical_lines
                .push(self.physical_lines.last().copied().unwrap_or(1));
            self.inserted.push(true);
        }
    }

    pub(super) fn push_segment(
        &mut self,
        segment: &str,
        original_start: usize,
        physical_line: usize,
    ) {
        self.text.push_str(segment);
        self.byte_offsets
            .extend((0..segment.len()).map(|idx| original_start + idx));
        self.physical_lines
            .extend(std::iter::repeat_n(physical_line, segment.len()));
        self.inserted
            .extend(std::iter::repeat_n(false, segment.len()));
    }

    /// The byte of the buffer the card's code starts at.
    fn first_byte(&self) -> usize {
        self.byte_offsets.first().copied().unwrap_or(0)
    }

    /// The first and last one-based physical line the card is written on.
    pub(super) fn physical_lines(&self) -> (usize, usize) {
        (
            self.physical_lines.first().copied().unwrap_or(1),
            self.physical_lines.last().copied().unwrap_or(1),
        )
    }

    pub(super) fn original_span(&self, span: Range<usize>) -> Option<Range<usize>> {
        if span.is_empty() || span.end > self.byte_offsets.len() {
            return None;
        }
        let start = self.byte_offsets[span.start];
        let end = self.byte_offsets[span.end - 1] + 1;
        Some(start..end)
    }

    /// Split a logical span into the buffer ranges it occupies, one per
    /// contiguous run on one physical line. Bytes the joiner inserted own no
    /// buffer position and end the run they follow.
    pub(super) fn original_runs(&self, span: Range<usize>) -> Vec<(Range<usize>, usize)> {
        let mut runs: Vec<(Range<usize>, usize)> = Vec::new();
        for index in span.start..span.end.min(self.byte_offsets.len()) {
            if self.inserted[index] {
                continue;
            }
            let offset = self.byte_offsets[index];
            let line = self.physical_lines[index];
            match runs.last_mut() {
                Some((range, run_line)) if range.end == offset && *run_line == line => {
                    range.end += 1;
                }
                _ => runs.push((offset..offset + 1, line)),
            }
        }
        runs
    }

    /// The buffer range and physical line of a logical span that lies on one
    /// physical line, or `None` when it crosses a continuation.
    pub(super) fn original_run(&self, span: Range<usize>) -> Option<(Range<usize>, usize)> {
        match self.original_runs(span).as_slice() {
            [run] => Some(run.clone()),
            _ => None,
        }
    }
}

fn process_logical_line(line: &MappedLine, scopes: &mut Vec<String>, map: &mut NetlistSourceMap) {
    let tokens = token_spans(&line.text);
    let Some(first) = tokens.first() else {
        return;
    };
    let head = &line.text[first.clone()];
    let scope = current_scope(scopes);
    map.decided_by_parse |= bounds_lines_a_parse_decides(head);

    if head.eq_ignore_ascii_case(".subckt") {
        if let Some(name) = tokens.get(1)
            && let Some(span) = line.original_span(name.clone())
        {
            let name_text = line.text[name.clone()].to_string();
            map.subckt_defs.push(NetlistDefinition {
                name: name_text.clone(),
                span,
                scope: scope.clone(),
            });
            scopes.push(match scope {
                Some(parent) => format!("{parent}.{name_text}"),
                None => name_text,
            });
        }
        // A `PARAMS:` default belongs to the subcircuit it opens, so it is
        // collected against the scope the header just pushed.
        collect_value_spans(line, &tokens, head, current_scope(scopes), map);
        return;
    }

    if head.eq_ignore_ascii_case(".ends") {
        scopes.pop();
        return;
    }

    collect_value_spans(line, &tokens, head, scope.clone(), map);

    if head.eq_ignore_ascii_case(".model") {
        if let Some(name) = tokens.get(1)
            && let Some(span) = line.original_span(name.clone())
        {
            map.model_defs.push(NetlistDefinition {
                name: line.text[name.clone()].to_string(),
                span,
                scope,
            });
        }
        return;
    }

    if let Some(reference) = reference_from_element_line(line, &card_fields(&line.text), scope) {
        map.references.push(reference);
    }
}

/// Whether a card opens, divides or closes lines that only a parse can say
/// are read: a branch of a `.if` block, or an inline `.lib` section, which
/// every `.endl` closes. Recognizing the card decides nothing about it.
fn bounds_lines_a_parse_decides(head: &str) -> bool {
    let keyword = head.split('(').next().unwrap_or_default();
    [".if", ".elseif", ".else", ".endif", ".endl"]
        .iter()
        .any(|directive| keyword.eq_ignore_ascii_case(directive))
}

/// Whether a directive's assignments bind parameter names the rest of the deck
/// reads, rather than a device, model, or instance property.
fn defines_parameters(head: &str) -> bool {
    head.eq_ignore_ascii_case(".param")
        || head.eq_ignore_ascii_case(".csparam")
        || head.eq_ignore_ascii_case(".global_param")
        || head.eq_ignore_ascii_case(".subckt")
}

/// One value slot found on a logical line.
pub(super) struct LogicalValue {
    /// Name this value is assigned to, when it is the right side of `name=`.
    pub(super) name: Option<Range<usize>>,
    /// The value as written, braces or quotes included.
    pub(super) token: Range<usize>,
    /// The expression body, braces or quotes removed.
    pub(super) body: Range<usize>,
}

fn collect_value_spans(
    line: &MappedLine,
    tokens: &[Range<usize>],
    head: &str,
    scope: Option<String>,
    map: &mut NetlistSourceMap,
) {
    if head.eq_ignore_ascii_case(".func") {
        collect_function_definition(line, tokens, scope, map);
        return;
    }

    let binds_names = defines_parameters(head);
    for value in logical_values(&line.text) {
        if binds_names
            && let Some(name) = value.name.clone()
            && let Some((span, physical)) = line.original_run(name.clone())
        {
            map.value_spans.push(NetlistValueSpan {
                kind: NetlistValueKind::ParamDefinition,
                span,
                name: line.text[name].to_owned(),
                expression: line.text[value.body.clone()].to_owned(),
                line: physical,
                scope: scope.clone(),
                unread: None,
            });
        }
        collect_expression_spans(line, &value, scope.as_deref(), &[], map);
    }

    // A passive's positional value slot is lexically a bare name; the editor
    // offers it as a parameter and stays quiet when it turns out to name a
    // model instead.
    if matches!(
        head.as_bytes().first().map(u8::to_ascii_uppercase),
        Some(b'R' | b'C' | b'L')
    ) && let Some(token) = tokens.get(3)
        && is_bare_identifier(&line.text[token.clone()])
        && let Some((span, physical)) = line.original_run(token.clone())
    {
        map.value_spans.push(NetlistValueSpan {
            kind: NetlistValueKind::ParamReference,
            span,
            name: line.text[token.clone()].to_owned(),
            expression: line.text[token.clone()].to_owned(),
            line: physical,
            scope,
            unread: None,
        });
    }
}

fn collect_function_definition(
    line: &MappedLine,
    tokens: &[Range<usize>],
    scope: Option<String>,
    map: &mut NetlistSourceMap,
) {
    let Some(header) = tokens.get(1) else {
        return;
    };
    let text = &line.text;
    let Some(open) = text[header.clone()].find('(').map(|at| header.start + at) else {
        return;
    };
    let Some(close) = text[open..].find(')').map(|at| open + at) else {
        return;
    };
    let Some(value) = logical_values(text)
        .into_iter()
        .find(|value| value.body.start > close)
    else {
        return;
    };
    let Some((_, physical)) = line.original_run(header.start..open) else {
        return;
    };
    let arguments = text[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|argument| !argument.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    collect_expression_spans(line, &value, scope.as_deref(), &arguments, map);
    map.functions.push(NetlistFunctionDefinition {
        name: text[header.start..open].to_owned(),
        arguments,
        body: text[value.body.clone()].to_owned(),
        line: physical,
        scope,
    });
}

/// Emit the expression span for one value slot plus a reference span for every
/// parameter name it reads. `formals` names the function arguments a `.FUNC`
/// body binds itself, which are not deck parameters.
fn collect_expression_spans(
    line: &MappedLine,
    value: &LogicalValue,
    scope: Option<&str>,
    formals: &[String],
    map: &mut NetlistSourceMap,
) {
    let body = &line.text[value.body.clone()];
    // A bare name is offered as that reference alone; a complete SPICE literal
    // has no value a reader does not already see.
    let braced = value.token != value.body;
    if (braced || !is_bare_identifier(body))
        && super::lexer::parse_spice_value_complete(body).is_err()
    {
        for (span, physical) in line.original_runs(value.token.clone()) {
            map.value_spans.push(NetlistValueSpan {
                kind: NetlistValueKind::Expression,
                span,
                name: String::new(),
                expression: body.to_owned(),
                line: physical,
                scope: scope.map(str::to_owned),
                unread: None,
            });
        }
    }
    for reference in identifier_references(&line.text, value.body.clone()) {
        let name = &line.text[reference.clone()];
        if formals
            .iter()
            .any(|formal| formal.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let Some((span, physical)) = line.original_run(reference.clone()) else {
            continue;
        };
        map.value_spans.push(NetlistValueSpan {
            kind: NetlistValueKind::ParamReference,
            span,
            name: line.text[reference.clone()].to_owned(),
            expression: line.text[reference].to_owned(),
            line: physical,
            scope: scope.map(str::to_owned),
            unread: None,
        });
    }
}

/// Every value slot on a logical line: braced, quoted, and bare right sides of
/// `name=`, plus free-standing brace and quote groups.
pub(super) fn logical_values(text: &str) -> Vec<LogicalValue> {
    let bytes = text.as_bytes();
    let mut values = Vec::new();
    let mut pending_name = None;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'\'' | b'"' => {
                let Some((token, body)) = delimited_group(bytes, index) else {
                    break;
                };
                index = token.end;
                values.push(LogicalValue {
                    name: pending_name.take(),
                    token,
                    body,
                });
            }
            b'=' if !is_comparison(bytes, index) => {
                let name = identifier_before(text, index);
                let mut start = index + 1;
                while bytes.get(start).is_some_and(u8::is_ascii_whitespace) {
                    start += 1;
                }
                if matches!(bytes.get(start), Some(b'{' | b'\'' | b'"')) {
                    pending_name = name;
                    index = start;
                    continue;
                }
                let mut end = start;
                while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b',' {
                    end += 1;
                }
                if start < end {
                    values.push(LogicalValue {
                        name,
                        token: start..end,
                        body: start..end,
                    });
                }
                pending_name = None;
                index = end.max(index + 1);
            }
            _ => index += 1,
        }
    }
    values
}

/// The token and body of a brace or quote group opening at `open`.
fn delimited_group(bytes: &[u8], open: usize) -> Option<(Range<usize>, Range<usize>)> {
    let close = match bytes[open] {
        b'{' => {
            let mut depth = 0usize;
            let mut index = open;
            loop {
                match bytes.get(index)? {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break index;
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
        }
        delimiter => open + 1 + bytes[open + 1..].iter().position(|b| *b == delimiter)?,
    };
    Some((open..close + 1, open + 1..close))
}

/// Whether the `=` at `index` is part of a comparison operator.
fn is_comparison(bytes: &[u8], index: usize) -> bool {
    bytes.get(index + 1) == Some(&b'=')
        || index
            .checked_sub(1)
            .and_then(|before| bytes.get(before))
            .is_some_and(|before| matches!(before, b'=' | b'<' | b'>' | b'!'))
}

/// The identifier immediately to the left of `index`, skipping whitespace.
fn identifier_before(text: &str, index: usize) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let mut end = index;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && is_identifier_byte(bytes[start - 1]) {
        start -= 1;
    }
    (start < end && is_identifier_start(bytes[start])).then_some(start..end)
}

const fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
}

const fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

fn is_bare_identifier(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.first().copied().is_some_and(is_identifier_start)
        && bytes.iter().copied().all(is_identifier_byte)
}

/// Parameter names read inside `range`.
///
/// Numeric literals and their engineering suffixes are consumed whole, a name
/// followed by `(` is a function call rather than a parameter, and the
/// arguments of the `V()`/`I()` probes are node and device names.
fn identifier_references(text: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut references = Vec::new();
    let mut index = range.start;
    while index < range.end {
        let byte = bytes[index];
        if byte.is_ascii_digit()
            || (byte == b'.' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit))
        {
            index += 1;
            while index < range.end
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'.')
            {
                index += 1;
            }
            continue;
        }
        if !is_identifier_start(byte) {
            index += 1;
            continue;
        }
        let start = index;
        while index < range.end && is_identifier_byte(bytes[index]) {
            index += 1;
        }
        let mut after = index;
        while after < range.end && bytes[after].is_ascii_whitespace() {
            after += 1;
        }
        if bytes.get(after) != Some(&b'(') {
            references.push(start..index);
            continue;
        }
        let name = &text[start..index];
        if name.eq_ignore_ascii_case("v") || name.eq_ignore_ascii_case("i") {
            index = delimited_call_end(bytes, after).min(range.end);
        }
    }
    references
}

/// One past the `)` closing the call whose `(` is at `open`.
fn delimited_call_end(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut index = open;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
        index += 1;
    }
    bytes.len()
}

fn current_scope(scopes: &[String]) -> Option<String> {
    scopes.last().cloned()
}

/// The model or subcircuit a device card names, read from its fields as
/// [`card_fields`] splits them, so `w = 18.0u` is one parameter, not a
/// model named `w`.
fn reference_from_element_line(
    line: &MappedLine,
    tokens: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    let first = line.text[tokens.first()?.clone()]
        .chars()
        .next()?
        .to_ascii_uppercase();
    match first {
        'R' | 'C' | 'L' => passive_model_reference(line, tokens, scope),
        'A' => xspice_model_reference(line, tokens, scope),
        'D' => fixed_token_reference(line, tokens, 3, ReferenceKind::Model, scope),
        'J' | 'Z' | 'W' => fixed_token_reference(line, tokens, 4, ReferenceKind::Model, scope),
        'S' => last_field_model_reference(line, tokens, scope),
        'Y' if line.text[tokens[0].clone()].eq_ignore_ascii_case("YLIN") => {
            ylin_model_reference(line, tokens, scope)
        }
        'O' | 'Y' => tline_model_reference(line, tokens, 5, scope),
        'P' => p_line_model_reference(line, tokens, scope),
        'Q' => tail_reference(line, tokens, 4, ReferenceKind::Model, scope),
        'M' => tail_reference(line, tokens, 5, ReferenceKind::Model, scope),
        'X' => tail_reference(line, tokens, 1, ReferenceKind::Subcircuit, scope),
        _ => None,
    }
}

/// The model an `S` card names: the last field before its parameters, after
/// a switch's four nodes and ahead of its `ON` or `OFF`, or after however
/// many nodes an N-port has.
fn last_field_model_reference(
    line: &MappedLine,
    fields: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    let named = fields
        .iter()
        .skip(1)
        .take_while(|span| !line.text[(*span).clone()].contains('='))
        .filter(|span| {
            let field = &line.text[(*span).clone()];
            !field.eq_ignore_ascii_case("on") && !field.eq_ignore_ascii_case("off")
        })
        .last()?;
    (!looks_numeric(&line.text[named.clone()]))
        .then(|| reference_from_span(line, named.clone(), ReferenceKind::Model, scope))
        .flatten()
}

/// The model a `YLIN` card names last before its parameters. One that names
/// its file with `file=` runs without a model.
fn ylin_model_reference(
    line: &MappedLine,
    fields: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    let names_file = fields.iter().any(|span| {
        line.text[span.clone()]
            .split_once('=')
            .is_some_and(|(key, _)| key.trim_end().eq_ignore_ascii_case("file"))
    });
    if names_file {
        return None;
    }
    last_field_model_reference(line, fields.get(1..)?, scope)
}

fn passive_model_reference(
    line: &MappedLine,
    tokens: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    model_assignment_span(line, tokens, 3)
        .and_then(|span| reference_from_span(line, span, ReferenceKind::Model, scope))
}

fn tline_model_reference(
    line: &MappedLine,
    tokens: &[Range<usize>],
    start: usize,
    scope: Option<String>,
) -> Option<NetlistReference> {
    if let Some(span) = model_assignment_span(line, tokens, start) {
        return reference_from_span(line, span, ReferenceKind::Model, scope);
    }

    tokens
        .iter()
        .skip(start)
        .find(|span| {
            let token = &line.text[(*span).clone()];
            !is_tline_key_or_value(token) && !looks_numeric(token)
        })
        .cloned()
        .and_then(|span| reference_from_span(line, span, ReferenceKind::Model, scope))
}

fn p_line_model_reference(
    line: &MappedLine,
    tokens: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    let span = tokens.last()?.clone();
    let token = &line.text[span.clone()];
    if tokens.len() >= 4 && !looks_numeric(token) && !token.contains('=') {
        reference_from_span(line, span, ReferenceKind::Model, scope)
    } else {
        None
    }
}

fn xspice_model_reference(
    line: &MappedLine,
    tokens: &[Range<usize>],
    scope: Option<String>,
) -> Option<NetlistReference> {
    let mut candidate = None;
    for span in tokens.iter().skip(1) {
        if line.text[span.clone()].contains('=') {
            break;
        }
        let token = &line.text[(*span).clone()];
        if !token.eq_ignore_ascii_case("null") && !token.starts_with('[') && !token.starts_with('%')
        {
            candidate = Some(span.clone());
        }
    }
    candidate.and_then(|span| reference_from_span(line, span, ReferenceKind::Model, scope))
}

fn model_assignment_span(
    line: &MappedLine,
    tokens: &[Range<usize>],
    start: usize,
) -> Option<Range<usize>> {
    for (idx, span) in tokens.iter().enumerate().skip(start) {
        let token = &line.text[span.clone()];
        if let Some((key, value)) = token.split_once('=')
            && key.trim_end().eq_ignore_ascii_case("model")
        {
            let value = value.trim_start();
            return (!value.is_empty()).then(|| span.end - value.len()..span.end);
        }
        if token.eq_ignore_ascii_case("model") {
            return tokens.get(idx + 1).cloned();
        }
    }
    None
}

fn fixed_token_reference(
    line: &MappedLine,
    tokens: &[Range<usize>],
    index: usize,
    kind: ReferenceKind,
    scope: Option<String>,
) -> Option<NetlistReference> {
    let span = tokens.get(index)?.clone();
    reference_from_span(line, span, kind, scope)
}

/// The model or subcircuit a card names last before its parameters, at
/// field `start` or after. A number there is a value, as a BJT's positional
/// area is, and names no model.
fn tail_reference(
    line: &MappedLine,
    fields: &[Range<usize>],
    start: usize,
    kind: ReferenceKind,
    scope: Option<String>,
) -> Option<NetlistReference> {
    let boundary = fields
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, span)| is_param_boundary(&line.text[(*span).clone()]))
        .map(|(idx, _)| idx)
        .unwrap_or(fields.len());
    let named = fields.get(start..boundary)?.iter().rposition(|span| {
        kind == ReferenceKind::Subcircuit
            || super::lexer::parse_spice_value_complete(&line.text[span.clone()]).is_err()
    })?;
    reference_from_span(line, fields[start + named].clone(), kind, scope)
}

fn reference_from_span(
    line: &MappedLine,
    span: Range<usize>,
    kind: ReferenceKind,
    scope: Option<String>,
) -> Option<NetlistReference> {
    if line.text[span.clone()].contains('=') {
        return None;
    }
    let original = line.original_span(span.clone())?;
    Some(NetlistReference {
        name: line.text[span].to_string(),
        kind,
        span: original,
        scope,
    })
}

pub(super) fn token_spans(line: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut start = None;
    for (byte, ch) in line.char_indices() {
        if ch.is_whitespace() || ch == ',' {
            if let Some(token_start) = start.take() {
                spans.push(token_start..byte);
            }
        } else if start.is_none() {
            start = Some(byte);
        }
    }
    if let Some(token_start) = start {
        spans.push(token_start..line.len());
    }
    spans
}

/// The whitespace- and comma-separated fields of a logical card, with
/// `name = value` written apart joined back into the one field the parser
/// reads.
pub(super) fn card_fields(text: &str) -> Vec<Range<usize>> {
    let mut fields: Vec<Range<usize>> = Vec::new();
    for span in token_spans(text) {
        let field = &text[span.clone()];
        // `name = value` is one field, and so is an expression written with
        // blanks in it (`{1 * k}`), as the engine reads them.
        let joins = fields.last().is_some_and(|previous| {
            let previous = &text[previous.clone()];
            previous.ends_with('=') || expression_left_open(previous)
        }) || field.starts_with('=');
        match fields.last_mut() {
            Some(previous) if joins => previous.end = span.end,
            _ => fields.push(span),
        }
    }
    fields
}

/// Whether `field` opens a `{...}` or `'...'` expression it does not close.
fn expression_left_open(field: &str) -> bool {
    let mut depth = 0i32;
    let mut quoted = false;
    for character in field.chars() {
        match character {
            '\'' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => depth -= 1,
            _ => {}
        }
    }
    depth > 0 || quoted
}

pub(super) fn is_param_boundary(token: &str) -> bool {
    token.eq_ignore_ascii_case("params")
        || token.eq_ignore_ascii_case("params:")
        || token.eq_ignore_ascii_case("off")
        || token.contains('=')
}

fn is_tline_key_or_value(token: &str) -> bool {
    token.contains('=')
        || matches!(
            token.to_ascii_uppercase().as_str(),
            "Z0" | "ZO" | "TD" | "F" | "FREQ" | "NL" | "MODEL"
        )
}

fn looks_numeric(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_digit() || ch == '+' || ch == '-' || ch == '.')
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use crate::netlist::Netlist;

    /// The editor's map cuts comments where the engine does: a PSpice
    /// `$N_0001` node opens no comment, and a `;` inside quotes is text.
    #[test]
    fn the_editor_map_cuts_comments_by_the_engines_rule() {
        let src = "deck\n.param rval=1k\nR1 $N_0001 0 {rval}\n.param label=\"a;b\" gain={rval*2}\nR2 a 0 1k $ load\n.end\n";

        let map = source_map_for_editor(src);

        let reads = map
            .value_spans
            .iter()
            .filter(|span| span.kind == NetlistValueKind::ParamReference && span.name == "rval")
            .map(|span| span.line)
            .collect::<Vec<_>>();
        assert_eq!(reads, [3, 4]);
        assert!(
            map.value_spans.iter().all(|span| span.line != 5),
            "a $ comment after a field is cut"
        );
    }

    #[test]
    fn source_map_records_mos_model_reference_span() {
        let src = "deck\nM1 d g s b nch W=1u L=1u\n.model nch nmos\n.end\n";

        let map = source_map_for_editor(src);

        let reference = map
            .references
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case("nch"))
            .unwrap();
        assert_eq!(reference.kind, ReferenceKind::Model);
        assert_eq!(&src[reference.span.clone()], "nch");
        assert_eq!(&src[map.model_defs[0].span.clone()], "nch");
        assert_eq!(map.model_defs[0].scope, None);
    }

    #[test]
    fn source_map_records_subckt_reference_span() {
        let src = "deck\nX1 a b inv\n.subckt inv a b\n.ends\n.end\n";

        let map = source_map_for_editor(src);

        let reference = map
            .references
            .iter()
            .find(|r| r.kind == ReferenceKind::Subcircuit)
            .unwrap();
        assert_eq!(&src[reference.span.clone()], "inv");
        assert_eq!(&src[map.subckt_defs[0].span.clone()], "inv");
        assert_eq!(map.subckt_defs[0].scope, None);
    }

    #[test]
    fn source_map_maps_model_reference_on_continuation_line() {
        let src = "deck\nM1 d g s b\n+ nch W=1u L=1u\n.model nch nmos\n.end\n";

        let map = source_map_for_editor(src);

        let reference = map
            .references
            .iter()
            .find(|r| r.kind == ReferenceKind::Model)
            .unwrap();
        assert_eq!(&src[reference.span.clone()], "nch");
        assert!(reference.span.start > src.find("+ ").unwrap());
    }

    #[test]
    fn source_map_scopes_local_model_definitions_and_references() {
        let src = "deck\n.subckt amp in out\nM1 out in 0 0 nch\n.model nch nmos\n.ends\n.subckt buf in out\nM1 out in 0 0 nch\n.ends\n.end\n";

        let map = source_map_for_editor(src);

        let def = map
            .model_defs
            .iter()
            .find(|definition| definition.name == "nch")
            .unwrap();
        assert_eq!(def.scope.as_deref(), Some("amp"));

        let refs = map
            .references
            .iter()
            .filter(|reference| reference.kind == ReferenceKind::Model)
            .collect::<Vec<_>>();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].scope.as_deref(), Some("amp"));
        assert_eq!(refs[1].scope.as_deref(), Some("buf"));
    }

    #[test]
    fn source_map_records_passive_model_assignment_span() {
        let src = "deck\nR1 in out MODEL=rmod L=1u W=2u\nR2 in out model = rapart\n\
                   .model rmod r\n.end\n";

        let map = source_map_for_editor(src);

        let reference = map.references.iter().find(|r| r.name == "rmod").unwrap();
        assert_eq!(reference.kind, ReferenceKind::Model);
        assert_eq!(&src[reference.span.clone()], "rmod");
        let apart = map.references.iter().find(|r| r.name == "rapart").unwrap();
        assert_eq!(&src[apart.span.clone()], "rapart");
    }

    #[test]
    fn source_map_finds_an_n_ports_model_after_any_number_of_nodes() {
        let src = "deck\nS1 a b 0 two\nS2 a b c d e f g h 0 eight fbase=1k\nS3 a 0 c d sw on\n\
                   S4 a b 0 0\nYLIN Y1 a 0 b 0 c 0 d r pairs\nYLIN Y2 a 0 b n file=\"x.s2p\"\n.end\n";

        let map = source_map_for_editor(src);

        let names: Vec<_> = map
            .references
            .iter()
            .filter(|reference| reference.kind == ReferenceKind::Model)
            .map(|reference| &src[reference.span.clone()])
            .collect();
        assert_eq!(names, ["two", "eight", "sw", "pairs"]);
    }

    #[test]
    fn source_map_records_switch_and_legacy_tline_model_spans() {
        let src = "deck\nS1 a b ctl 0 swmod\nO1 a b c d omod z0=50\nP1 a b c d pmod\n.model swmod sw\n.model omod txl\n.model pmod txl\n.end\n";

        let map = source_map_for_editor(src);
        let refs = map
            .references
            .iter()
            .filter(|r| r.kind == ReferenceKind::Model)
            .map(|r| (&r.name, &src[r.span.clone()]))
            .collect::<Vec<_>>();

        assert!(refs.contains(&(&"swmod".to_string(), "swmod")));
        assert!(refs.contains(&(&"omod".to_string(), "omod")));
        assert!(refs.contains(&(&"pmod".to_string(), "pmod")));
    }

    /// The spans of one kind, as `(name, source text, line, expression)`.
    fn spans_of<'a>(
        map: &'a NetlistSourceMap,
        src: &'a str,
        kind: NetlistValueKind,
    ) -> Vec<(&'a str, &'a str, usize, &'a str)> {
        map.value_spans
            .iter()
            .filter(|span| span.kind == kind)
            .map(|span| {
                (
                    span.name.as_str(),
                    &src[span.span.clone()],
                    span.line,
                    span.expression.as_str(),
                )
            })
            .collect()
    }

    #[test]
    fn value_spans_index_definitions_references_and_expressions() {
        let src = "deck\n\
.param w=2u\n\
.param l={w*3}\n\
M1 d g s b nch W={w} L={l*2}\n\
.model nch nmos\n\
.end\n";

        let map = source_map_for_editor(src);

        assert_eq!(
            spans_of(&map, src, NetlistValueKind::ParamDefinition),
            vec![("w", "w", 2, "2u"), ("l", "l", 3, "w*3")]
        );
        assert_eq!(
            spans_of(&map, src, NetlistValueKind::ParamReference),
            vec![("w", "w", 3, "w"), ("w", "w", 4, "w"), ("l", "l", 4, "l")]
        );
        assert_eq!(
            spans_of(&map, src, NetlistValueKind::Expression),
            vec![
                ("", "{w*3}", 3, "w*3"),
                ("", "{w}", 4, "w"),
                ("", "{l*2}", 4, "l*2"),
            ],
            "a literal value slot such as a node or model name carries no expression span"
        );

        let context = map.param_context_in(None);
        assert_eq!(context.get("w"), Some(2e-6));
        assert_eq!(context.get("l"), Some(6e-6));
    }

    #[test]
    fn value_spans_follow_an_expression_across_a_continuation_line() {
        let src = "deck\n.param w=1u\nM1 d g s b nch\n+ W={w\n+ *2}\n.end\n";

        let map = source_map_for_editor(src);

        assert_eq!(
            spans_of(&map, src, NetlistValueKind::Expression),
            vec![("", "{w", 4, "w *2"), ("", "*2}", 5, "w *2")],
            "each physical line of a continued expression carries the joined text"
        );
        assert_eq!(
            spans_of(&map, src, NetlistValueKind::ParamReference),
            vec![("w", "w", 4, "w")]
        );
        assert_eq!(
            rspice_core_eval(&map, "w *2"),
            Some(2e-6),
            "the joined expression evaluates as one"
        );
    }

    fn rspice_core_eval(map: &NetlistSourceMap, expression: &str) -> Option<f64> {
        crate::netlist::expr::eval_expression(expression, &map.param_context_in(None)).ok()
    }

    /// The engine binds a redefined name's last definition at every reader,
    /// as ngspice-46 does (a = 10, b = c = 20, a redefined `.func` reaches a
    /// call above it), so the editor must too.
    #[test]
    fn every_reader_binds_the_last_definition_of_a_redefined_parameter() {
        let src = "deck\n\
.func f(x) {2*x}\n\
.param a=1\n\
.param b={a*2} e={f(a)}\n\
R1 n 0 {a}\n\
.param a=10\n\
.param c={a*2}\n\
.func f(x) {100*x}\n\
.end\n";

        let map = source_map_for_editor(src);
        let context = map.param_context_in(None);

        assert_eq!(context.get("a"), Some(10.0), "the reader above binds a=10");
        assert_eq!(
            context.get("b"),
            Some(20.0),
            "a definition between the two reads the last a"
        );
        assert_eq!(context.get("c"), Some(20.0));
        assert_eq!(context.get("e"), Some(1000.0), "f(a) calls the last f");
        assert_eq!(
            map.param_definition_for("a", None)
                .map(|definition| definition.line),
            Some(6),
            "a reader of a resolves to the definition that binds it"
        );
        let netlist = Netlist::parse(src).expect("deck parses");
        for name in ["a", "b", "c", "e"] {
            assert_eq!(
                context.get(name),
                netlist.params.get(name),
                "the editor and the engine disagree on {name}"
            );
        }
    }

    #[test]
    fn a_definition_further_down_the_deck_reaches_a_reader_above_it() {
        let src = "deck\nM1 d g s b nch L={l}\n.param l={w*3}\n.param w=2u\n.end\n";

        let map = source_map_for_editor(src);
        let context = map.param_context_in(None);

        assert_eq!(context.get("w"), Some(2e-6));
        assert_eq!(context.get("l"), Some(6e-6));
        assert_eq!(
            map.param_definition_for("l", None)
                .map(|definition| definition.line),
            Some(3)
        );
    }

    #[test]
    fn param_context_scopes_subcircuit_parameters() {
        let src = "deck\n\
.param g=1\n\
.subckt cell in out params: g=5\n\
.param k={g*2}\n\
R1 in out {k}\n\
R2 in out {t}\n\
.param k={g*3}\n\
.ends\n\
.param t={g*2}\n\
V1 n 0 1\n\
X1 n 0 cell\n\
.end\n";

        let map = source_map_for_editor(src);

        let inside = map.param_context_in(Some("cell"));
        assert_eq!(inside.get("g"), Some(5.0), "the subcircuit default shadows");
        assert_eq!(
            inside.get("k"),
            Some(15.0),
            "the last local definition binds the reader above it"
        );
        assert_eq!(
            inside.get("t"),
            Some(2.0),
            "a top-level definition below the subcircuit reaches it, evaluated at the top level"
        );

        let outside = map.param_context_in(None);
        assert_eq!(outside.get("g"), Some(1.0));
        assert_eq!(outside.get("t"), Some(2.0));
        assert_eq!(
            outside.get("k"),
            None,
            "a subcircuit-local parameter is invisible at the top level"
        );
        assert_eq!(
            map.param_definition_for("g", Some("cell"))
                .map(|definition| definition.line),
            Some(3)
        );
        assert_eq!(
            map.param_definition_for("k", Some("cell"))
                .map(|definition| definition.line),
            Some(7)
        );
        assert_eq!(
            map.param_definition_for("g", None)
                .map(|definition| definition.line),
            Some(2)
        );
    }

    #[test]
    fn a_local_definition_that_does_not_evaluate_leaves_its_name_unbound() {
        let src = "deck\n\
.param g=1 t={missing*2}\n\
.subckt cell in out\n\
.param g={nope}\n\
.param missing=4 u={t}\n\
.ends\n\
.end\n";

        let map = source_map_for_editor(src);
        let inside = map.param_context_in(Some("cell"));

        assert_eq!(
            inside.get("g"),
            None,
            "the enclosing g=1 is shadowed by a definition that does not evaluate"
        );
        assert_eq!(
            inside.get("u"),
            None,
            "a top-level t the engine cannot resolve does not resolve against a local name"
        );
    }

    #[test]
    fn param_context_resolves_functions_and_nominal_statistics() {
        let src = "deck\n\
.param w=2u\n\
.func dbl(x)={x*2}\n\
.param d={dbl(w)}\n\
.param s={agauss(1,0.5,3)}\n\
.end\n";

        let map = source_map_for_editor(src);
        let context = map.param_context_in(None);

        assert_eq!(context.get("d"), Some(4e-6));
        assert_eq!(
            context.get("s"),
            Some(1.0),
            "a statistical operator reports its nominal, not one seeded draw"
        );
        assert!(
            !map.value_spans.iter().any(|span| span.name == "x"),
            "a function formal is not a deck parameter: {:?}",
            map.value_spans
        );
    }

    /// The source map of `src` as the engine's parse of it read it.
    fn map_as_parsed(src: &str) -> (NetlistSourceMap, Netlist) {
        let netlist = Netlist::parse(src).expect("deck parses");
        (
            source_map_for_editor_as_read(src, netlist.unread_root_source()),
            netlist,
        )
    }

    fn branch(condition: &str, holds: bool) -> Option<UnreadSourceReason> {
        Some(UnreadSourceReason::ConditionalBranch {
            condition: condition.to_owned(),
            holds,
        })
    }

    /// The reason recorded on the definition of `name` written on `line`.
    fn unread_on(map: &NetlistSourceMap, name: &str, line: usize) -> Option<UnreadSourceReason> {
        map.value_spans
            .iter()
            .find(|span| {
                span.kind == NetlistValueKind::ParamDefinition
                    && span.name == name
                    && span.line == line
            })
            .unwrap_or_else(|| panic!("{name} is defined on line {line}"))
            .unread
            .clone()
    }

    /// The parser reads only the branch it takes, so only that branch's
    /// definition binds; the other is not a definition at all, and says why.
    #[test]
    fn only_the_taken_branch_of_an_if_defines_a_parameter() {
        for (mode, binding_line, value, skipped_line, holds) in
            [(1, 4, 0.5, 6, true), (0, 6, 0.4, 4, false)]
        {
            let src = format!(
                "deck\n\
.param mode={mode}\n\
.if (mode==1)\n\
.param vth=0.5\n\
.else\n\
.param vth=0.4\n\
.endif\n\
V1 a 0 {{vth}}\n\
.end\n"
            );
            let (map, netlist) = map_as_parsed(&src);

            assert_eq!(netlist.params.get("vth"), Some(value), "mode={mode}");
            assert_eq!(
                map.param_context_in(None).get("vth"),
                Some(value),
                "mode={mode}: the editor binds what the engine binds"
            );
            assert_eq!(
                map.param_definition_for("vth", None)
                    .map(|definition| definition.line),
                Some(binding_line),
                "mode={mode}"
            );
            assert_eq!(unread_on(&map, "vth", binding_line), None, "mode={mode}");
            assert_eq!(
                unread_on(&map, "vth", skipped_line),
                branch("mode==1", holds),
                "mode={mode}"
            );
        }
    }

    #[test]
    fn a_nested_if_reads_only_the_branch_its_own_chain_takes() {
        let src = "deck\n\
.param mode=1 corner=2\n\
.if (mode==1)\n\
.if (corner==1)\n\
.param vth=0.1\n\
.elseif (corner==2)\n\
.param vth=0.2\n\
.else\n\
.param vth=0.3\n\
.endif\n\
.else\n\
.param vth=0.9\n\
.endif\n\
.end\n";
        let (map, netlist) = map_as_parsed(src);

        assert_eq!(netlist.params.get("vth"), Some(0.2));
        assert_eq!(map.param_context_in(None).get("vth"), Some(0.2));
        assert_eq!(
            map.param_definition_for("vth", None)
                .map(|definition| definition.line),
            Some(7)
        );
        assert_eq!(unread_on(&map, "vth", 5), branch("corner==1", false));
        assert_eq!(unread_on(&map, "vth", 9), branch("corner==2", true));
        assert_eq!(unread_on(&map, "vth", 12), branch("mode==1", true));
    }

    /// A definition outside the block is read wherever it is written, so the
    /// last read definition still binds every reader, the one above the block
    /// included, and the skipped branch stays out of the count.
    #[test]
    fn a_redefinition_after_the_endif_binds_every_reader() {
        let src = "deck\n\
.param mode=1\n\
V2 b 0 {vth}\n\
.if (mode==1)\n\
.param vth=0.5\n\
.else\n\
.param vth=0.4\n\
.endif\n\
.param vth=0.7\n\
V1 a 0 {vth}\n\
.end\n";
        let (map, netlist) = map_as_parsed(src);

        assert_eq!(netlist.params.get("vth"), Some(0.7));
        assert_eq!(map.param_context_in(None).get("vth"), Some(0.7));
        assert_eq!(
            map.param_definition_for("vth", None)
                .map(|definition| definition.line),
            Some(9)
        );
        assert_eq!(unread_on(&map, "vth", 5), None, "read, then superseded");
        assert_eq!(unread_on(&map, "vth", 7), branch("mode==1", true));
    }

    /// A name written only in a skipped branch has no binding, and the map
    /// says where it is written instead.
    #[test]
    fn a_parameter_defined_only_in_a_skipped_branch_binds_nothing() {
        let src = "deck\n\
.param mode=0\n\
.if (mode==1)\n\
.param vth=0.5\n\
.model nonly nmos\n\
.func twice(x) {2*x}\n\
.endif\n\
M1 d g s b nonly\n\
.end\n";
        let (map, _) = map_as_parsed(src);

        assert_eq!(map.param_definition_for("vth", None), None);
        assert_eq!(map.param_context_in(None).get("vth"), None);
        assert_eq!(
            map.unread_definition_for("vth", None)
                .map(|definition| (definition.line, definition.unread.clone())),
            Some((4, branch("mode==1", false)))
        );
        assert!(
            map.model_defs.is_empty(),
            "a skipped .model defines nothing: {:?}",
            map.model_defs
        );
        assert!(map.functions.is_empty(), "{:?}", map.functions);
        assert_eq!(
            map.references
                .iter()
                .map(|reference| reference.name.as_str())
                .collect::<Vec<_>>(),
            vec!["nonly"],
            "the reference on a read line stays"
        );
    }

    #[test]
    fn the_map_says_when_only_a_parse_can_tell_which_lines_are_read() {
        assert!(
            !source_map_for_editor("deck\n.param a=1\n.lib 'x.lib' tt\n.end\n").decided_by_parse
        );
        for block in [
            ".if (a==1)\n.param b=1\n.endif",
            ".IF(a)\n.ELSE\n.ENDIF",
            ".lib tt\n.param b=1\n.endl tt",
        ] {
            assert!(
                source_map_for_editor(&format!("deck\n.param a=1\n{block}\n.end\n"))
                    .decided_by_parse,
                "{block}"
            );
        }
    }

    /// A library file's inline sections read only as the `.lib` card that
    /// brings the file in selects them: the editor reading that file binds the
    /// selected section's value and says the other one was not selected.
    #[test]
    fn only_the_selected_inline_library_section_defines_a_parameter() {
        let root = std::env::temp_dir().join(format!(
            "rspice_source_map_{}_{}",
            std::process::id(),
            "selected_library_section"
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp dir");
        let library = "* corners\n\
.lib tt\n\
.param vth=0.5\n\
.endl tt\n\
.lib ss\n\
.param vth=0.4\n\
.endl ss\n";
        let library_path = root.join("corners.lib");
        std::fs::write(&library_path, library).expect("library file");
        let deck = "deck\n.lib 'corners.lib' tt\nV1 a 0 {vth}\n.end\n";
        let netlist = Netlist::parse_with_path(deck, &root.join("top.cir")).expect("deck parses");
        let library_identity = library_path.canonicalize().expect("library path");
        let unread = netlist
            .unread_source
            .iter()
            .filter(|region| {
                region
                    .source
                    .as_deref()
                    .and_then(|source| source.canonicalize().ok())
                    .is_some_and(|source| source == library_identity)
            })
            .collect::<Vec<_>>();
        let map = source_map_for_editor_as_read(library, unread);

        assert_eq!(netlist.params.get("vth"), Some(0.5));
        assert_eq!(map.param_context_in(None).get("vth"), Some(0.5));
        assert_eq!(
            map.param_definition_for("vth", None)
                .map(|definition| definition.line),
            Some(3)
        );
        assert_eq!(
            unread_on(&map, "vth", 6),
            Some(UnreadSourceReason::LibrarySection {
                name: "ss".to_owned()
            })
        );
        assert_eq!(
            netlist.unread_root_source().count(),
            0,
            "the deck's own text skips nothing"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    /// A deck's own inline sections are definitions no card selects, from a
    /// path and from memory alike, so a value written outside them binds.
    #[test]
    fn a_deck_reads_none_of_its_own_inline_library_sections() {
        let src = "deck\n\
.param vth=0.9\n\
.lib tt\n\
.param vth=0.5\n\
.endl tt\n\
.lib ss\n\
.param vth=0.4\n\
.endl ss\n\
V1 a 0 {vth}\n\
.end\n";
        let (map, netlist) = map_as_parsed(src);

        assert_eq!(netlist.params.get("vth"), Some(0.9));
        assert_eq!(map.param_context_in(None).get("vth"), Some(0.9));
        assert_eq!(
            map.param_definition_for("vth", None)
                .map(|definition| definition.line),
            Some(2)
        );
        for (line, section) in [(4, "tt"), (7, "ss")] {
            assert_eq!(
                unread_on(&map, "vth", line),
                Some(UnreadSourceReason::LibrarySection {
                    name: section.to_owned()
                })
            );
        }
    }

    #[test]
    fn source_map_records_xspice_model_span() {
        let src = "deck\nA1 in out gain gain=2\n.model gain xspice\n.end\n";

        let map = source_map_for_editor(src);

        let reference = map.references.iter().find(|r| r.name == "gain").unwrap();
        assert_eq!(reference.kind, ReferenceKind::Model);
        assert_eq!(&src[reference.span.clone()], "gain");
    }

    /// A map updated through an edit, the cards it touched read again and
    /// the rest moved, holds what a map of the edited text holds, edit after
    /// edit; an edit to what scopes the lines around it takes a new map.
    #[test]
    fn a_map_updated_through_an_edit_holds_what_one_of_the_edited_text_holds() {
        use std::fmt::Write as _;
        let mut deck =
            String::from("edits\n.param w=1 l={w*2}\n.func twice(x) {2*x}\n.model dm d is=1e-14\n");
        for block in 0..1500 {
            let _ = write!(
                deck,
                ".subckt cell{block} a b k=1\nR1 a b {{k*w}}\n.param p{block}=1 q{block}={{twice(p{block})}}\nD1 a vdd dm\nX2 a mid\n+ sub\n.ends cell{block}\nX{block} n{block} n{} cell{block} k={{l}} * é\n",
                block + 1
            );
        }
        deck.push_str(".control\nlet a = 1\n.endc\n.subckt sub p q\nR1 p q 1k\n.ends sub\n.end\n");
        let anchor = deck.find(".subckt cell700 ").expect("block 700");
        // What is edited, the text after block 700 opens it replaces, the
        // replacement, and whether the map is read again only where it fell.
        let cases: &[(&str, &str, &str, bool)] = &[
            ("a value inside a subcircuit", "{k*w}", "{k*w*2}", true),
            ("a device inserted", "R1 a b", "R9 a b {l}\nR1 a b", true),
            ("a device deleted", "D1 a vdd dm\n", "", true),
            ("a continuation joined", "mid\n+ sub", "mid sub", true),
            ("a continuation made", "X700 n700", "X700\n+ n700", true),
            (
                "a parameter's value",
                "q700={twice(p700)}",
                "q700={3*p700}",
                true,
            ),
            ("a parameter renamed", "p700=1 ", "r700=1 ", true),
            ("a character in a comment", "* é", "* è", true),
            (
                "a line in the control block",
                "let a = 1",
                "let a = {w}",
                true,
            ),
            ("a subcircuit renamed", "cell700 a b", "cellx a b", false),
            ("a subcircuit's end deleted", ".ends cell700\n", "", false),
        ];
        let mut text = deck.clone();
        let mut map = source_map_for_editor(&text);
        for (what, replaced, replacement, incremental) in cases {
            let from = if what.contains("control") {
                text.find(".control").expect("the control block")
            } else {
                anchor
            };
            let at = from + text[from..].find(replaced).expect("the text to replace");
            let edited = format!(
                "{}{replacement}{}",
                &text[..at],
                &text[at + replaced.len()..]
            );
            let change = DeckTextChange::between(&text, &edited).expect("the texts differ");
            let updated = source_map_for_editor_edited(&map, &text, &edited, change);
            assert_eq!(updated.is_some(), *incremental, "{what}");
            let built = source_map_for_editor(&edited);
            if let Some(updated) = updated {
                assert_eq!(updated.model_defs, built.model_defs, "{what}");
                assert_eq!(updated.subckt_defs, built.subckt_defs, "{what}");
                assert_eq!(updated.references, built.references, "{what}");
                assert_eq!(updated.functions, built.functions, "{what}");
                let difference = updated
                    .value_spans
                    .iter()
                    .zip(&built.value_spans)
                    .find(|(one, two)| one != two);
                assert_eq!(difference, None, "{what}");
                assert_eq!(updated.value_spans.len(), built.value_spans.len(), "{what}");
                // The next edit is read from the map this one made.
                map = updated;
            } else {
                map = built;
            }
            text = edited;
        }
    }
}
