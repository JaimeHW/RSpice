//! What a transient asks of its run beyond its window: LTspice's stop at
//! steady state, with the settings `.OPTIONS` gives it, and the `.WAVE` files
//! its signals are sampled into. Each is written as the cards LTspice reads,
//! and each is checked by the engine's own parser, so a setting the run would
//! refuse is refused here: a steady-state setting in the engine's words, a
//! WAV file in plain ones that name the setting at fault and how to mend it.

use rspice_core::io::deck_file::{DeckFile, DeckFileRefusal};
use rspice_core::netlist::wave_file::{WAVE_BITS, WAVE_MAX_CHANNELS};
use rspice_core::netlist::{Netlist, ParseError, SteadyStateOptions};

/// A transient's stop at steady state: off, or `STEADY` on its `.TRAN` card,
/// `NODISCARD` beside it while the start-up is kept, and the settings an
/// `.OPTIONS` card gives it. An empty setting is the engine's default.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranSteadyState {
    pub enabled: bool,
    /// The run keeps the points before steady state, as `NODISCARD` asks.
    pub keep_startup: bool,
    /// `SSTOL`: the fraction of each element's swing over a cycle that its
    /// change must fall under.
    pub tolerance: String,
    /// `STSTDELAY`: no cycle ending before this time is tested.
    pub delay: String,
    /// `STSTCLOCKS`: the whole cycles run after steady state is found.
    pub cycles: String,
    /// `STSTNODE`: the switching node whose rising crossings clock a circuit
    /// that oscillates on its own.
    pub node: String,
}

impl Default for TranSteadyState {
    /// Off, and keeping the start-up once on: a reader expects to see it.
    fn default() -> Self {
        Self {
            enabled: false,
            keep_startup: true,
            tolerance: String::new(),
            delay: String::new(),
            cycles: String::new(),
            node: String::new(),
        }
    }
}

impl TranSteadyState {
    /// The engine's tolerance where none is stated.
    pub const DEFAULT_TOLERANCE: f64 = SteadyStateOptions::DEFAULT_TOLERANCE;
    /// The engine's cycles after detection where none are stated.
    pub const DEFAULT_CYCLES: usize = SteadyStateOptions::DEFAULT_CYCLES;

    /// The words the `.TRAN` card ends with: none while off.
    pub fn card_words(&self) -> &'static str {
        match (self.enabled, self.keep_startup) {
            (false, _) => "",
            (true, true) => " steady nodiscard",
            (true, false) => " steady",
        }
    }

    /// The `.OPTIONS` card stating the settings set here, while on.
    pub fn options_card(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let stated = [
            ("sstol", &self.tolerance),
            ("ststdelay", &self.delay),
            ("ststclocks", &self.cycles),
            ("ststnode", &self.node),
        ]
        .into_iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(key, value)| format!("{key}={}", value.trim()))
        .collect::<Vec<_>>();
        (!stated.is_empty()).then(|| format!(".options {}", stated.join(" ")))
    }

    /// The row whose setting the engine refuses when it stands alone in the
    /// options card, so the refusal stands under it: `None` when no one
    /// setting alone is refused.
    fn refused_setting(&self) -> Option<&'static str> {
        [
            ("Tolerance", "sstol", &self.tolerance),
            ("Delay", "ststdelay", &self.delay),
            ("Cycles", "ststclocks", &self.cycles),
            ("Switching node", "ststnode", &self.node),
        ]
        .into_iter()
        .filter(|(_, _, value)| !value.trim().is_empty())
        .find(|(_, key, value)| {
            engine_refusal(&format!(".options {key}={}", value.trim())).is_some()
        })
        .map(|(field, _, _)| field)
    }
}

/// One `.WAVE` file a transient writes: its name under the design's folder,
/// its bits a sample and sample rate, and one channel per signal.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranWaveFile {
    pub file: String,
    /// Bits a sample, 1 to 32.
    pub bits: String,
    /// Samples a second, with an SI prefix allowed.
    pub rate: String,
    /// Each channel's transient output expression: `V(out)`, `I(L1)` or a
    /// formula over them.
    pub signals: Vec<String>,
}

impl TranWaveFile {
    /// A new row writing `file`, 16 bits at 44.1 kHz, with no signal yet.
    pub fn named(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            bits: "16".to_owned(),
            rate: "44.1k".to_owned(),
            signals: Vec::new(),
        }
    }

    /// The `.WAVE` card: a name with a blank in it quoted, and a formula in
    /// braces, so each signal stays one channel.
    pub fn card(&self) -> String {
        let file = self.file.trim();
        let file = if file.is_empty() || file.contains(char::is_whitespace) {
            format!("\"{file}\"")
        } else {
            file.to_owned()
        };
        let mut card = format!(".wave {file} {} {}", self.bits.trim(), self.rate.trim());
        for signal in self.signals.iter().map(|signal| signal.trim()) {
            if signal.is_empty() {
                continue;
            }
            card.push(' ');
            if is_formula(signal) {
                card.push_str(&format!("{{{signal}}}"));
            } else {
                card.push_str(signal);
            }
        }
        card
    }

    /// Why the run cannot write this file: a path outside the design's
    /// folder, a depth or rate out of range, or no signal.
    pub fn refusal(&self) -> Option<String> {
        self.refusal_at().map(|(_, reason)| reason)
    }

    /// Why the run cannot write this file, and the setting at fault. The
    /// engine's parser decides; the words say what is wrong with the setting
    /// and what to type instead. A card the engine refuses for a reason none
    /// of its settings alone explains is refused on its file, in the engine's
    /// words.
    pub fn refusal_at(&self) -> Option<(WaveFileSetting, String)> {
        let refused = engine_refusal(&self.card())?;
        let file = self.file.trim();
        if let Err(refusal) = DeckFile::new(file) {
            return Some((WaveFileSetting::File, file_refusal(file, refusal)));
        }
        let bits = self.bits.trim();
        if bits.is_empty() || engine_refusal(&format!(".wave check.wav {bits} 1 V(0)")).is_some() {
            return Some((WaveFileSetting::Bits, bits_refusal(bits)));
        }
        let rate = self.rate.trim();
        if rate.is_empty() || engine_refusal(&format!(".wave check.wav 16 {rate} V(0)")).is_some() {
            return Some((WaveFileSetting::Rate, rate_refusal(rate)));
        }
        let signals = self
            .signals
            .iter()
            .filter(|signal| !signal.trim().is_empty())
            .count();
        if signals == 0 {
            return Some((
                WaveFileSetting::Signals,
                "The row names no signal. Type at least one to write, such as V(out).".to_owned(),
            ));
        }
        if signals > WAVE_MAX_CHANNELS {
            return Some((
                WaveFileSetting::Signals,
                format!(
                    "A WAV file holds at most {WAVE_MAX_CHANNELS} channels, and the row names \
                     {signals} signals. Remove some, or write the rest to another file."
                ),
            ));
        }
        Some((WaveFileSetting::File, refused))
    }
}

/// The setting of a WAV file a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveFileSetting {
    File,
    Bits,
    Rate,
    Signals,
}

/// Why the run cannot write `file`, a name the deck-file rule refuses, and
/// the name to give instead: the file's own, under the design's folder.
fn file_refusal(file: &str, refusal: DeckFileRefusal) -> String {
    let such_as = file
        .rsplit(['/', '\\', ':'])
        .next()
        .filter(|name| !matches!(*name, "" | "." | ".."))
        .map_or_else(String::new, |name| format!(", such as {name}"));
    match refusal {
        DeckFileRefusal::NoFile => {
            "The row names no WAV file. Type a file name, such as out.wav.".to_owned()
        }
        DeckFileRefusal::Absolute => format!(
            "The WAV file {file} is an absolute path, and a run writes files only inside the \
             design's folder. Name it relative to that folder instead{such_as}."
        ),
        DeckFileRefusal::LeavesFolder => format!(
            "The WAV file {file} is outside the design's folder, and a run writes files only \
             inside that folder. Name it relative to the folder instead{such_as}."
        ),
    }
}

/// Why the run cannot write samples of `bits` bits, and the depths it can.
fn bits_refusal(bits: &str) -> String {
    let mend = format!(
        "Type a whole number of bits from {} to {}, such as 16.",
        WAVE_BITS.start(),
        WAVE_BITS.end()
    );
    if bits.is_empty() {
        format!("The row gives no sample depth. {mend}")
    } else {
        format!("{bits} is not a sample depth a WAV file holds. {mend}")
    }
}

/// Why the run cannot write samples at `rate`, and the rates it can.
fn rate_refusal(rate: &str) -> String {
    let mend = format!("Type a rate from 1 Hz to {} Hz, such as 44.1k.", u32::MAX);
    if rate.is_empty() {
        format!("The row gives no sample rate. {mend}")
    } else {
        format!("{rate} is not a sample rate a WAV file holds. {mend}")
    }
}

/// Whether `signal` needs braces to stay one channel: a blank or an operator
/// outside its brackets.
fn is_formula(signal: &str) -> bool {
    let mut depth = 0usize;
    signal.chars().any(|character| {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0
            && (character.is_whitespace()
                || matches!(
                    character,
                    '+' | '-' | '*' | '/' | '^' | '<' | '>' | '=' | '!' | '&' | '|' | '?' | '%'
                ))
    })
}

/// What the engine's parser says of `cards`, in a deck of their own.
fn engine_refusal(cards: &str) -> Option<String> {
    match Netlist::parse(&format!("* check\n{cards}\n.end\n")) {
        Ok(_) => None,
        Err(ParseError::Syntax { message, .. }) => Some(message),
        Err(other) => Some(other.to_string()),
    }
}

impl super::TranSetup {
    /// The cards that follow this transient's `.TRAN` card: the steady-state
    /// settings' `.OPTIONS` card, then one `.WAVE` card per file.
    pub fn following_cards(&self) -> Vec<String> {
        self.steady
            .options_card()
            .into_iter()
            .chain(self.wave_files.iter().map(TranWaveFile::card))
            .collect()
    }

    /// `card`, this transient's `.TRAN` card, with its start-up and
    /// steady-state words on its first line and the cards that follow it
    /// under it.
    pub fn with_following_cards(&self, card: &str) -> String {
        let (first, rest) = card
            .split_once('\n')
            .map_or((card, None), |(first, rest)| (first, Some(rest)));
        let startup = if self.ramp_supplies { " startup" } else { "" };
        let mut text = format!("{first}{startup}{}", self.steady.card_words());
        for line in rest
            .into_iter()
            .map(str::to_owned)
            .chain(self.following_cards())
        {
            text.push('\n');
            text.push_str(&line);
        }
        text
    }

    /// Why the steady-state settings or a WAV file cannot run: the settings
    /// in the engine's words, a WAV file as [`TranWaveFile::refusal`] says
    /// it.
    pub fn cards_configuration_error(&self) -> Option<String> {
        self.cards_refusals()
            .into_iter()
            .next()
            .map(|refusal| refusal.reason)
    }

    /// [`Self::cards_configuration_error`], each refusal at the row of the
    /// form that holds it: a steady-state setting the engine refuses on its
    /// own, and the WAV files under their table, whose cells mark the
    /// setting at fault.
    pub fn cards_refusals(&self) -> Vec<crate::field_refusal::FieldRefusal> {
        use crate::field_refusal::FieldRefusal;
        let steady = self
            .steady
            .options_card()
            .and_then(|card| engine_refusal(&card))
            .map(|reason| match self.steady.refused_setting() {
                Some(field) => FieldRefusal::at(field, reason),
                None => FieldRefusal::whole(reason),
            });
        steady
            .into_iter()
            .chain(
                self.wave_files
                    .iter()
                    .filter_map(TranWaveFile::refusal)
                    .map(|reason| FieldRefusal::at("WAV files", reason))
                    .take(1),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drafts::TranSetup;

    fn steady() -> TranSetup {
        let mut setup = TranSetup::default();
        setup.steady.enabled = true;
        setup
    }

    #[test]
    fn a_new_transient_keeps_its_start_up_once_it_stops_at_steady_state() {
        let mut setup = steady();
        assert_eq!(
            setup.with_following_cards(".tran 10n 1m"),
            ".tran 10n 1m steady nodiscard"
        );
        setup.steady.keep_startup = false;
        setup.steady.tolerance = "1m".to_owned();
        setup.steady.node = "sw".to_owned();
        assert_eq!(
            setup.with_following_cards(".tran 10n 1m"),
            ".tran 10n 1m steady\n.options sstol=1m ststnode=sw"
        );
        setup.steady.enabled = false;
        assert_eq!(setup.with_following_cards(".tran 10n 1m"), ".tran 10n 1m");
        setup.ramp_supplies = true;
        assert_eq!(
            setup.with_following_cards(".tran 10n 1m 0 1n uic"),
            ".tran 10n 1m 0 1n uic startup"
        );
    }

    #[test]
    fn a_wave_file_is_written_as_ltspice_reads_it() {
        let mut file = TranWaveFile::named("out put.wav");
        file.signals = vec!["V(out)".into(), "V(a, b)".into(), "V(out)/2".into()];
        assert_eq!(
            file.card(),
            ".wave \"out put.wav\" 16 44.1k V(out) V(a, b) {V(out)/2}"
        );
        assert_eq!(file.refusal(), None);
    }

    #[test]
    fn a_setting_the_engine_refuses_is_refused_in_its_words_and_a_wave_file_in_plain_ones() {
        let mut setup = steady();
        setup.steady.tolerance = "2".to_owned();
        let error = setup.cards_configuration_error().expect("SSTOL above 1");
        assert!(
            error.starts_with("SSTOL must lie between 0 and 1"),
            "{error}"
        );

        let mut setup = TranSetup::default();
        let mut file = TranWaveFile::named(r"C:\output.wav");
        file.signals.push("V(out)".to_owned());
        setup.wave_files.push(file);
        assert_eq!(
            setup.cards_configuration_error().as_deref(),
            Some(
                "The WAV file C:\\output.wav is an absolute path, and a run writes files only \
                 inside the design's folder. Name it relative to that folder instead, such as \
                 output.wav."
            )
        );
        let refused = |file: &TranWaveFile| file.refusal_at();
        let mut file = TranWaveFile::named("../up.wav");
        file.signals.push("V(out)".to_owned());
        assert_eq!(
            refused(&file),
            Some((
                WaveFileSetting::File,
                "The WAV file ../up.wav is outside the design's folder, and a run writes files \
                 only inside that folder. Name it relative to the folder instead, such as up.wav."
                    .to_owned()
            ))
        );
        file.file = "out.wav".to_owned();
        file.bits = "40".to_owned();
        assert_eq!(
            refused(&file),
            Some((
                WaveFileSetting::Bits,
                "40 is not a sample depth a WAV file holds. Type a whole number of bits from 1 \
                 to 32, such as 16."
                    .to_owned()
            ))
        );
        file.bits = "16".to_owned();
        file.rate = "0".to_owned();
        assert_eq!(
            refused(&file),
            Some((
                WaveFileSetting::Rate,
                "0 is not a sample rate a WAV file holds. Type a rate from 1 Hz to 4294967295 \
                 Hz, such as 44.1k."
                    .to_owned()
            ))
        );
        file.rate = "44.1k".to_owned();
        file.signals.clear();
        assert_eq!(
            refused(&file),
            Some((
                WaveFileSetting::Signals,
                "The row names no signal. Type at least one to write, such as V(out).".to_owned()
            ))
        );
        file.signals.push("V(out)".to_owned());
        assert_eq!(refused(&file), None);
        // No refusal starts with the card's keyword.
        for file in ["", "/out.wav", "../up.wav"] {
            let mut row = TranWaveFile::named(file);
            row.signals.push("V(out)".to_owned());
            let reason = row.refusal().expect("refused");
            assert!(!reason.starts_with(".WAVE"), "{reason}");
        }
    }
}
