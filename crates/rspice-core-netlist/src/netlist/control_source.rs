//! Preserve executable control text at the normal source-provider boundary.

use super::control_command::preload::{Preload, PreloadReader};
use super::include::{ExpandedSource, ExpandedSourceItem};
use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Control regions, with expanded line numbers mapped back to their authors.
/// Declarative lines are blank so this source can be passed directly to the
/// shared control interpreter without duplicating the circuit's source text.
#[derive(Debug, Clone)]
pub struct ControlScriptSource {
    text: String,
    origins: BTreeMap<usize, (NetlistSourceLocation, LocalReading)>,
}

/// Include overrides only. Root defaults are resolved after extraction,
/// including an explicit caller override of the root declaration.
#[derive(Debug, Default, Clone, Copy)]
struct LocalReading {
    profile: Option<SpiceInputProfile>,
    source: Option<SourceSimulator>,
}

impl Netlist {
    /// Read a substituted control analysis with the syntax that owns its
    /// physical line. A retained script can span several library profiles.
    #[doc(hidden)]
    pub fn parse_control_card_with_abort(
        host: Option<&Self>,
        line: usize,
        card: std::fmt::Arguments<'_>,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, ParseWithAbortError> {
        let local = host
            .and_then(|deck| deck.control_script.as_deref())
            .and_then(|script| script.origins.get(&line))
            .map(|(_, reading)| *reading)
            .unwrap_or_default();
        let mut options = NetlistParseOptions {
            resource_limits,
            ..Default::default()
        };
        let mut source = local.source;
        if let Some(deck) = host {
            options.expression_dialect = deck.params.expression_dialect();
            options.spice_dialect = local
                .profile
                .map(SpiceInputProfile::dialect)
                .or(deck.options.spice_dialect);
            if local.profile.is_none() {
                source = source.or(deck.options.source_simulator);
            }
        }
        // A legacy source marker can set the LTspice expression operators
        // independently of the numeric suffix and LOG reading.
        let marker = match source {
            Some(SourceSimulator::Ltspice) => ".options RSPICE_SOURCE=LTSPICE\n",
            Some(SourceSimulator::Qspice) => ".options RSPICE_SOURCE=QSPICE\n",
            _ => "",
        };
        let text = format!("control analysis\n{marker}{card}\n.end\n");
        Self::parse_with_options_and_abort(&text, options, abort)
    }
}

impl ControlScriptSource {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn origin(&self, expanded_line: usize) -> Option<&NetlistSourceLocation> {
        self.origins.get(&expanded_line).map(|(origin, _)| origin)
    }
}

struct Extractor {
    script: ControlScriptSource,
    reading: LocalReading,
    opened: Option<NetlistSourceLocation>,
    found: bool,
    line: usize,
    /// The commands that run before the circuit is loaded, which the deck
    /// parsed from the other lines has to hear of.
    preload: PreloadReader,
}

impl Extractor {
    fn new() -> Self {
        Self {
            script: ControlScriptSource {
                text: String::new(),
                origins: BTreeMap::new(),
            },
            reading: LocalReading::default(),
            opened: None,
            found: false,
            line: 0,
            preload: PreloadReader::new(true),
        }
    }

    fn line(
        &mut self,
        text: &mut String,
        origin: &NetlistSourceLocation,
        title: bool,
    ) -> Result<(), ParseWithAbortError> {
        self.line += 1;
        if title {
            self.script.text.push_str("control script\n");
            return Ok(());
        }
        let head = text.split_whitespace().next().unwrap_or_default();
        let boundary = head.eq_ignore_ascii_case(".control") || head.eq_ignore_ascii_case(".endc");
        if head.eq_ignore_ascii_case(".control") {
            if self.opened.is_some() {
                return Err(ParseError::Syntax {
                    line: origin.line,
                    message: "nested .CONTROL region".into(),
                }
                .into());
            }
            self.opened = Some(origin.clone());
            self.found = true;
        } else if head.eq_ignore_ascii_case(".endc") && self.opened.take().is_none() {
            return Err(ParseError::Syntax {
                line: origin.line,
                message: ".ENDC without .CONTROL".into(),
            }
            .into());
        }
        if boundary || self.opened.is_some() {
            self.preload.observe(text, origin.line, Some(origin));
            self.script.text.push_str(text);
            self.script
                .origins
                .insert(self.line, (origin.clone(), self.reading));
            // Preserve mapped physical lines and include-frame events. The
            // declarative parser must never promote anything from this block.
            text.clear();
        }
        self.script.text.push('\n');
        Ok(())
    }

    fn finish(self) -> Result<RetainedScript, ParseWithAbortError> {
        if let Some(origin) = self.opened {
            return Err(ParseError::Syntax {
                line: origin.line,
                message: ".CONTROL without .ENDC".into(),
            }
            .into());
        }
        if !self.found {
            return Ok((None, None));
        }
        let preload = self.preload.finish()?;
        let script = preload.script.then(|| Arc::new(self.script));
        Ok((script, Some(preload)))
    }
}

/// The script a source holds for an interpreter to run, and what its `pre_`
/// commands ask of the circuit. A script of nothing else leaves nothing to
/// run, and the deck's own analyses stand, as in ngspice.
pub(super) type RetainedScript = (Option<Arc<ControlScriptSource>>, Option<Preload>);

pub(super) fn prepare_text<'a>(
    input: &'a str,
    retain: bool,
    abort: &dyn AbortSignal,
) -> Result<(std::borrow::Cow<'a, str>, RetainedScript), ParseWithAbortError> {
    if !retain {
        return Ok((std::borrow::Cow::Borrowed(input), (None, None)));
    }
    let mut extractor = Extractor::new();
    let mut output = String::with_capacity(input.len());
    for (index, line) in input.lines().enumerate() {
        poll_parse_abort(abort, index)?;
        poll_parse_text(abort, line)?;
        let mut text = line.to_string();
        extractor.line(
            &mut text,
            &NetlistSourceLocation::in_memory(index + 1),
            index == 0,
        )?;
        output.push_str(&text);
        output.push('\n');
    }
    Ok((std::borrow::Cow::Owned(output), extractor.finish()?))
}

pub(super) fn prepare_expanded(
    mut expanded: ExpandedSource,
    retain: bool,
    abort: &dyn AbortSignal,
) -> Result<(ExpandedSource, RetainedScript), ParseWithAbortError> {
    if !retain {
        return Ok((expanded, (None, None)));
    }
    let mut extractor = Extractor::new();
    let mut title_pending = expanded.implicit_title().is_none();
    if !title_pending {
        // The expanded parser owns an implicit title; the control interpreter
        // always expects an explicit first line, so supply only its placeholder.
        extractor.script.text.push_str("control script\n");
        extractor.line = 1;
    }
    let mut parents = Vec::new();
    for (index, item) in expanded.items.iter_mut().enumerate() {
        poll_parse_abort(abort, index)?;
        match item {
            ExpandedSourceItem::EnterSource { declaration, .. } => {
                parents.push(extractor.reading);
                if parents.len() > 1
                    && let Some(local) = declaration
                {
                    if let Some(profile) = local.profile {
                        extractor.reading.profile = Some(profile);
                        extractor.reading.source = profile.source();
                    }
                    if local.source.is_some() {
                        extractor.reading.source = local.source;
                    }
                }
            }
            ExpandedSourceItem::ExitSource { .. } => {
                extractor.reading = parents.pop().unwrap_or_default();
            }
            ExpandedSourceItem::Line { text, origin } => {
                poll_parse_text(abort, text)?;
                extractor.line(text, origin, std::mem::take(&mut title_pending))?;
            }
            ExpandedSourceItem::EndCard { .. } => {}
        }
    }
    Ok((expanded, extractor.finish()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_commands_keep_the_root_override_and_each_included_reading() {
        let dir = std::env::temp_dir().join(format!("control-reading-{}", std::process::id()));
        let deck = "host\n.options rspice_dialect=xyce\n.include child.inc\n.control\nac lin 2 0.1 1x\n.endc\n.end\n";
        let children = [
            (dir.join("child.inc"), ".options rspice_dialect=xyce\n.include grandchild.inc\n.control\nac lin 2 0.1 {log(100)}\n.endc\n".into()),
            (dir.join("grandchild.inc"), ".options rspice_dialect=ltspice\n.control\nac lin 2 0.1 {(2^3)+1}\n.endc\n".into()),
        ];
        let parsed = Netlist::parse_with_editor_sources_and_abort(
            deck,
            &dir.join("host.cir"),
            &[],
            &dir,
            &children,
            NetlistParseOptions {
                spice_profile: Some(SpiceInputProfile::Ngspice),
                retain_control_script: true,
                ..Default::default()
            },
            &NoAbort,
        )
        .unwrap();
        let script = parsed.control_script.as_deref().unwrap();
        let mut stops = Vec::new();
        for (index, command) in script.text().lines().enumerate() {
            if !command.starts_with("ac ") {
                continue;
            }
            let card = Netlist::parse_control_card_with_abort(
                Some(&parsed),
                index + 1,
                format_args!(".{command}"),
                Default::default(),
                &NoAbort,
            )
            .unwrap();
            let AnalysisCommand::Ac { stop_freq, .. } = card.analyses[0] else {
                panic!("expected ac analysis");
            };
            stops.push(stop_freq);
        }
        assert_eq!(stops, [1.0, 2.0, 1.0]);
    }
}
