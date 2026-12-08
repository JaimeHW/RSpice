//! Stimuli carried from one project into another.
//!
//! A stimulus file holds one or more stimuli exactly as a project document
//! holds them, stored data included, under a format name and a version so a
//! reader knows what it was given. Bringing stimuli in, from a file, from
//! another project or with a pasted source, always makes new records: each
//! gets an id of its own, because an id names one stimulus in one project and
//! a copy that kept it would answer for a stimulus it is not.
//!
//! A stimulus whose name the project already uses is renamed, replaces the
//! held one, or is skipped, as the reader chooses for each. A replacement
//! keeps the held stimulus's id, so every source that followed it follows
//! what replaced it.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::definition::{StimulusDefinition, StimulusId, StimulusKind};
use super::library::StimulusLibrary;

/// What a stimulus file says it is, so another JSON file is told apart.
pub const EXCHANGE_FORMAT: &str = "rspice-stimuli";

/// The stimulus file version this build writes and reads.
pub const EXCHANGE_VERSION: u32 = 1;

/// The extension a stimulus file is saved under.
pub const EXCHANGE_EXTENSION: &str = "rspicestim";

/// One or more stimuli as a file holds them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StimulusExchange {
    format: String,
    version: u32,
    stimuli: Vec<StimulusDefinition>,
}

/// The two fields read before the rest, so a file of another kind or a
/// later version is named as such rather than as a parse error.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    version: Option<u32>,
}

impl StimulusExchange {
    /// The stimuli of `library` that `chosen` names, in the library's order.
    #[must_use]
    pub fn of(library: &StimulusLibrary, chosen: &[StimulusId]) -> Self {
        Self::holding(
            library
                .definitions()
                .iter()
                .filter(|stimulus| chosen.contains(&stimulus.id()))
                .cloned()
                .collect(),
        )
    }

    /// A file holding exactly `stimuli`.
    #[must_use]
    pub fn holding(stimuli: Vec<StimulusDefinition>) -> Self {
        Self {
            format: EXCHANGE_FORMAT.to_owned(),
            version: EXCHANGE_VERSION,
            stimuli,
        }
    }

    /// The stimuli the file holds, in its order.
    #[must_use]
    pub fn stimuli(&self) -> &[StimulusDefinition] {
        &self.stimuli
    }

    /// The file's text.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Read a stimulus file, or say in the reader's terms why it is not one
    /// this build reads.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let header: Header = serde_json::from_str(text)
            .map_err(|_| "The file is not a stimulus file: it is not JSON.".to_owned())?;
        if header.format.as_deref() != Some(EXCHANGE_FORMAT) {
            return Err("The file is not a stimulus file.".to_owned());
        }
        match header.version {
            Some(EXCHANGE_VERSION) => {}
            Some(version) if version > EXCHANGE_VERSION => {
                return Err(format!(
                    "The file was written by a newer RSpice (stimulus file version {version}); \
                     this one reads version {EXCHANGE_VERSION}."
                ));
            }
            _ => return Err("The file's stimulus file version is not one RSpice wrote.".to_owned()),
        }
        let exchange: Self = serde_json::from_str(text)
            .map_err(|error| format!("The stimulus file is damaged: {error}."))?;
        exchange.check()?;
        Ok(exchange)
    }

    /// Every record names an independent source under a name the netlist
    /// reader accepts, and no two share a name.
    fn check(&self) -> Result<(), String> {
        let mut names = HashSet::new();
        for stimulus in &self.stimuli {
            let checked = StimulusDefinition::new(stimulus.name(), stimulus.component_type(), || 0);
            if let Err(error) = checked {
                return Err(format!(
                    "The stimulus file holds a stimulus RSpice cannot use: {error}"
                ));
            }
            if !names.insert(stimulus.name().to_ascii_lowercase()) {
                return Err(format!(
                    "The stimulus file holds two stimuli named '{}'.",
                    stimulus.name()
                ));
            }
        }
        Ok(())
    }
}

/// What to do with one incoming stimulus.
///
/// A stimulus whose name the project does not use is added under its own
/// name by either of the first two; only a clash tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClashChoice {
    /// Add it, under the first free name after its own when that is taken.
    Rename,
    /// Put what it says in place of the held stimulus of that name.
    Replace,
    /// Leave it out.
    Skip,
}

impl ClashChoice {
    /// Every choice, in the order a clash offers them.
    pub const ALL: [Self; 3] = [Self::Rename, Self::Replace, Self::Skip];
}

/// One incoming stimulus as the library it is coming into sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    /// The stimulus as it was brought.
    pub stimulus: StimulusDefinition,
    /// The held stimulus whose name it has, if any.
    pub clashes_with: Option<StimulusId>,
    /// A held stimulus that says exactly what this one says, if any: the
    /// one of its name, the one of its id, or a copy an earlier exchange
    /// brought in under a renamed name. Then it is already here, and it is
    /// what sources that followed this one follow.
    pub already_here: Option<StimulusId>,
    /// The name it is added under if renamed: its own when that is free.
    pub renamed: String,
}

impl Arrival {
    /// Whether the reader has to choose what happens to it: its name is
    /// taken by a stimulus that says something else.
    #[must_use]
    pub fn asks(&self) -> bool {
        self.clashes_with.is_some() && self.already_here != self.clashes_with
    }

    /// Whether `choice` brings it into the library, added or in place of
    /// the held one, rather than leaving it out or following the one already
    /// here, as [`admit`] does.
    #[must_use]
    pub fn comes_in(&self, choice: ClashChoice) -> bool {
        choice != ClashChoice::Skip && (self.asks() || self.already_here.is_none())
    }

    /// Whether replacing the held stimulus would change what it drives: its
    /// quantity, which a source following it cannot take.
    #[must_use]
    pub fn replacement_changes_quantity(&self, library: &StimulusLibrary) -> bool {
        self.clashes_with
            .and_then(|held| library.get(held))
            .is_some_and(|held| held.kind() != self.stimulus.kind())
    }
}

/// How each of `incoming` meets `library`: which held stimulus it clashes
/// with, and the free name a rename gives it.
///
/// A renamed stimulus never takes a name another incoming stimulus keeps,
/// so choosing Rename for one clash never makes a new one.
#[must_use]
pub fn arrivals(library: &StimulusLibrary, incoming: &[StimulusDefinition]) -> Vec<Arrival> {
    let mut taken: HashSet<String> = library
        .definitions()
        .iter()
        .chain(incoming)
        .map(|stimulus| stimulus.name().to_ascii_lowercase())
        .collect();
    incoming
        .iter()
        .map(|stimulus| {
            let held = library.by_name(stimulus.name());
            let renamed = if held.is_some() {
                let free = free_name(stimulus.name(), &taken);
                taken.insert(free.to_ascii_lowercase());
                free
            } else {
                stimulus.name().to_owned()
            };
            Arrival {
                stimulus: stimulus.clone(),
                clashes_with: held.map(StimulusDefinition::id),
                already_here: already_here(library, stimulus),
                renamed,
            }
        })
        .collect()
}

/// The held stimulus that says what `stimulus` says: the one of its name,
/// the one of its id, or a copy renamed `name_2`, `name_3`, … as an earlier
/// exchange renames one.
fn already_here(library: &StimulusLibrary, stimulus: &StimulusDefinition) -> Option<StimulusId> {
    let same = |held: &&StimulusDefinition| says_the_same(stimulus, held);
    library
        .by_name(stimulus.name())
        .filter(same)
        .or_else(|| library.get(stimulus.id()).filter(same))
        .or_else(|| {
            library
                .definitions()
                .iter()
                .filter(|held| is_renamed_copy(stimulus.name(), held.name()))
                .find(same)
        })
        .map(StimulusDefinition::id)
}

/// Whether `name` is `stem` as a rename makes it: `stem_2`, `stem_3`, …
fn is_renamed_copy(stem: &str, name: &str) -> bool {
    name.len() > stem.len()
        && name.is_char_boundary(stem.len())
        && name[..stem.len()].eq_ignore_ascii_case(stem)
        && name[stem.len()..]
            .strip_prefix('_')
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether two stimuli drive the same thing and say the same about it,
/// whatever their ids, the case of their names and when they were written.
/// A table is compared by its bytes, not by the name of the file it was
/// kept under, which a project chooses for itself.
fn says_the_same(one: &StimulusDefinition, other: &StimulusDefinition) -> bool {
    if one.component_type() != other.component_type() || one.purpose != other.purpose {
        return false;
    }
    if !one.reads_a_file() {
        return one.value.trim() == other.value.trim()
            && super::definition::normalize_params(&one.params)
                == super::definition::normalize_params(&other.params);
    }
    let fields = |stimulus: &StimulusDefinition| {
        let mut params = crate::parameters::parse_params_string(&stimulus.params);
        params.remove("file");
        super::definition::normalize_params(&crate::parameters::format_params_string(&params))
    };
    let same_table = match (one.stored_table(), other.stored_table()) {
        (Some(one), Some(other)) => one.fingerprint() == other.fingerprint(),
        (None, None) => {
            one.file_reference().replace('\\', "/") == other.file_reference().replace('\\', "/")
        }
        _ => false,
    };
    fields(one) == fields(other) && same_table
}

/// `stem_2`, `stem_3`, … whichever is first not in `taken`.
fn free_name(stem: &str, taken: &HashSet<String>) -> String {
    (2_u32..)
        .map(|suffix| format!("{stem}_{suffix}"))
        .find(|candidate| !taken.contains(&candidate.to_ascii_lowercase()))
        .unwrap_or_else(|| stem.to_owned())
}

/// The library after `arrivals` came in as `choices` says, one choice per
/// arrival, and the id each incoming stimulus now answers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// The library with every admitted stimulus in it.
    pub library: StimulusLibrary,
    /// The id in the library of each incoming stimulus that was not
    /// skipped, or is already here, keyed by the id it came with.
    pub ids: HashMap<StimulusId, StimulusId>,
    /// How many were added as new stimuli.
    pub added: usize,
    /// How many replaced a held stimulus.
    pub replaced: usize,
}

/// Bring `arrivals` into `library`, each as its choice says.
///
/// Every added stimulus gets a new id; a replacement takes the held one's,
/// so every source that follows the held one, and every test that chooses
/// it, has the replacement. One already here is not added: unasked, or
/// skipped, it answers to the held one. Refused, naming the stimulus, when a
/// replacement would change the quantity of a held stimulus that `in_use`
/// counts sources using: those that follow it and those a test drives with
/// it.
pub fn admit(
    library: &StimulusLibrary,
    arrivals: &[(Arrival, ClashChoice)],
    in_use: impl Fn(StimulusId) -> usize,
    now_unix_ms: impl Fn() -> u64,
) -> Result<Admitted, String> {
    let mut admitted = Admitted {
        library: library.clone(),
        ids: HashMap::new(),
        added: 0,
        replaced: 0,
    };
    for (arrival, choice) in arrivals {
        let held = arrival.clashes_with.and_then(|held| library.get(held));
        let here = arrival
            .already_here
            .filter(|_| !arrival.asks() || *choice == ClashChoice::Skip)
            .and_then(|here| library.get(here));
        let id = match (choice, held, here) {
            (_, _, Some(here)) => here.id(),
            (ClashChoice::Skip, ..) => continue,
            (ClashChoice::Replace, Some(held), _) => {
                let uses = in_use(held.id());
                if uses > 0 && held.kind() != arrival.stimulus.kind() {
                    return Err(format!(
                        "'{}' cannot be replaced: {uses} {} it, and the stimulus brought in \
                         drives a {}. Rename it instead.",
                        held.name(),
                        if uses == 1 {
                            "source uses"
                        } else {
                            "sources use"
                        },
                        quantity_word(arrival.stimulus.kind()),
                    ));
                }
                let replacement = arrival.stimulus.in_place_of(held, &now_unix_ms);
                admitted
                    .library
                    .replace(replacement)
                    .map_err(|error| error.to_string())?;
                admitted.replaced += 1;
                held.id()
            }
            (ClashChoice::Rename | ClashChoice::Replace, ..) => {
                let copy = arrival
                    .stimulus
                    .copy_as(arrival.renamed.clone(), &now_unix_ms);
                let id = copy.id();
                admitted
                    .library
                    .insert(copy)
                    .map_err(|error| error.to_string())?;
                admitted.added += 1;
                id
            }
        };
        admitted.ids.insert(arrival.stimulus.id(), id);
    }
    Ok(admitted)
}

/// The quantity a stimulus drives, as a sentence names it.
fn quantity_word(kind: StimulusKind) -> &'static str {
    match kind {
        StimulusKind::Voltage => "voltage",
        StimulusKind::Current => "current",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;

    fn stimulus(name: &str, kind: ComponentType, params: &str) -> StimulusDefinition {
        let mut stimulus = StimulusDefinition::new(name, kind, || 42).expect("stimulus");
        stimulus.params = params.to_owned();
        stimulus
    }

    fn library(stimuli: &[StimulusDefinition]) -> StimulusLibrary {
        let mut library = StimulusLibrary::default();
        for stimulus in stimuli {
            library.insert(stimulus.clone()).expect("insert");
        }
        library
    }

    fn unused(_: StimulusId) -> usize {
        0
    }

    /// What a record says, without the id and the time it was written.
    fn said(stimulus: &StimulusDefinition) -> (String, ComponentType, String, String) {
        (
            stimulus.name().to_owned(),
            stimulus.component_type(),
            stimulus.value.clone(),
            stimulus.params.clone(),
        )
    }

    #[test]
    fn a_file_brings_every_stimulus_and_its_stored_data_with_new_ids() {
        let mut table = stimulus(
            "ramp",
            ComponentType::VoltageSourcePwlFile,
            "file=data/r.csv",
        );
        table.data_file = Some(super::super::definition::StoredDataFile::new(
            "data/r.csv",
            b"0 0\n1u 1\n".to_vec(),
        ));
        let source = library(&[
            stimulus(
                "clk",
                ComponentType::VoltageSourcePulse,
                "v1=0 v2=1.8 per=10n",
            ),
            table,
        ]);
        let ids: Vec<_> = source
            .definitions()
            .iter()
            .map(StimulusDefinition::id)
            .collect();
        let text = StimulusExchange::of(&source, &ids).to_json();
        let read = StimulusExchange::from_json(&text).expect("a stimulus file");
        assert_eq!(read.stimuli(), source.definitions());

        let empty = StimulusLibrary::default();
        let arrivals = arrivals(&empty, read.stimuli());
        let choices: Vec<_> = arrivals
            .into_iter()
            .map(|arrival| (arrival, ClashChoice::Rename))
            .collect();
        let admitted = admit(&empty, &choices, unused, || 7).expect("admitted");
        assert_eq!(admitted.added, 2);
        for (held, brought) in source
            .definitions()
            .iter()
            .zip(admitted.library.definitions())
        {
            assert_eq!(said(held), said(brought));
            assert_eq!(held.data_file, brought.data_file);
            assert_ne!(held.id(), brought.id(), "an import never keeps an id");
            assert_eq!(admitted.ids.get(&held.id()), Some(&brought.id()));
        }
    }

    #[test]
    fn a_clash_renames_replaces_or_skips_as_chosen() {
        let held_vdd = stimulus("vdd", ComponentType::VoltageSource, "");
        let held_clk = stimulus("clk", ComponentType::VoltageSourcePulse, "per=10n");
        let held_en = stimulus("en", ComponentType::VoltageSourcePulse, "per=1u");
        let here = library(&[held_vdd.clone(), held_clk.clone(), held_en.clone()]);
        let mut brought_vdd = stimulus("VDD", ComponentType::VoltageSource, "");
        brought_vdd.value = "3.3".to_owned();
        let brought_clk = stimulus("clk", ComponentType::VoltageSourcePulse, "per=5n");
        let brought_en = stimulus("en", ComponentType::VoltageSourcePulse, "per=2u");
        let arrivals = arrivals(&here, &[brought_vdd, brought_clk.clone(), brought_en]);
        assert_eq!(arrivals[0].renamed, "VDD_2");
        assert!(
            arrivals
                .iter()
                .all(|arrival| arrival.clashes_with.is_some())
        );

        let choices = vec![
            (arrivals[0].clone(), ClashChoice::Rename),
            (arrivals[1].clone(), ClashChoice::Replace),
            (arrivals[2].clone(), ClashChoice::Skip),
        ];
        let admitted = admit(&here, &choices, unused, || 7).expect("admitted");
        let library = &admitted.library;
        assert_eq!((admitted.added, admitted.replaced), (1, 1));
        // Rename: a new stimulus beside the held one.
        let renamed = library.by_name("VDD_2").expect("renamed");
        assert_eq!(renamed.value, "3.3");
        assert_ne!(renamed.id(), held_vdd.id());
        assert_eq!(library.get(held_vdd.id()), Some(&held_vdd));
        // Replace: the held id, saying what was brought.
        let replaced = library.get(held_clk.id()).expect("kept its id");
        assert_eq!(replaced.params, brought_clk.params);
        assert_eq!(admitted.ids.get(&brought_clk.id()), Some(&held_clk.id()));
        // Skip: the held stimulus as it was.
        assert_eq!(library.get(held_en.id()), Some(&held_en));
        assert_eq!(library.len(), 4);
    }

    /// A stimulus the project already holds under that name, saying the same
    /// thing, is not a clash: nothing is asked or added, and what came in
    /// answers to the held one.
    #[test]
    fn a_stimulus_already_held_is_neither_asked_about_nor_added() {
        let held = stimulus("clk", ComponentType::VoltageSourcePulse, "v2=1.8 per=10n");
        let here = library(std::slice::from_ref(&held));
        let brought = stimulus("CLK", ComponentType::VoltageSourcePulse, "per=10n  v2=1.8");
        let arrivals = arrivals(&here, std::slice::from_ref(&brought));
        assert_eq!(arrivals[0].already_here, Some(held.id()));
        assert!(!arrivals[0].asks());
        let choices = vec![(arrivals[0].clone(), ClashChoice::Skip)];
        let admitted = admit(&here, &choices, unused, || 7).expect("admitted");
        assert_eq!(admitted.library, here);
        assert_eq!(admitted.ids.get(&brought.id()), Some(&held.id()));
    }

    /// A table is compared by its bytes: one kept here under another file
    /// name, as a project keeps a table whose name its folder already uses,
    /// is the table that came, and other bytes under the same name are not.
    #[test]
    fn a_table_kept_under_another_file_name_is_already_here() {
        let table = |at: &str, bytes: &[u8]| {
            let mut table = stimulus("ramp", ComponentType::VoltageSourcePwlFile, "");
            table.set_file_reference(at);
            table.data_file = Some(super::super::definition::StoredDataFile::new(
                at,
                bytes.to_vec(),
            ));
            table
        };
        let held = table("data/r-2.csv", b"0 1\n");
        let here = library(std::slice::from_ref(&held));
        let same = arrivals(&here, &[table("data/r.csv", b"0 1\n")]);
        assert_eq!(same[0].already_here, Some(held.id()));
        assert!(!same[0].asks());
        let other = arrivals(&here, &[table("data/r-2.csv", b"0 2\n")]);
        assert_eq!(other[0].already_here, None);
        assert!(other[0].asks());
    }

    /// A copy an earlier exchange renamed is already here: the clash with
    /// the stimulus of its name is still asked, and Skip answers to the
    /// copy rather than leaving the stimulus out; Rename still adds one.
    #[test]
    fn a_copy_an_earlier_rename_made_is_already_here() {
        let own = stimulus("clk", ComponentType::VoltageSourcePulse, "per=10n");
        let brought = stimulus("clk", ComponentType::VoltageSourcePulse, "per=5n");
        let copy = brought.copy_as("clk_2".to_owned(), || 7);
        let here = library(&[own.clone(), copy.clone()]);
        let arrivals = arrivals(&here, std::slice::from_ref(&brought));
        assert_eq!(arrivals[0].clashes_with, Some(own.id()));
        assert_eq!(arrivals[0].already_here, Some(copy.id()));
        assert!(arrivals[0].asks());

        let skipped = vec![(arrivals[0].clone(), ClashChoice::Skip)];
        let admitted = admit(&here, &skipped, unused, || 7).expect("admitted");
        assert_eq!(admitted.library, here, "nothing is added");
        assert_eq!(admitted.ids.get(&brought.id()), Some(&copy.id()));

        let renamed = vec![(arrivals[0].clone(), ClashChoice::Rename)];
        let admitted = admit(&here, &renamed, unused, || 7).expect("admitted");
        assert_eq!(admitted.added, 1);
        assert!(admitted.library.by_name("clk_3").is_some());
    }

    #[test]
    fn a_rename_never_takes_a_name_another_arrival_keeps() {
        let here = library(&[stimulus("a", ComponentType::VoltageSource, "")]);
        let brought = [
            stimulus("a", ComponentType::VoltageSource, "ac=1"),
            stimulus("a_2", ComponentType::VoltageSource, ""),
        ];
        let arrivals = arrivals(&here, &brought);
        assert_eq!(arrivals[0].renamed, "a_3");
        assert_eq!(arrivals[1].renamed, "a_2");
        let choices: Vec<_> = arrivals
            .into_iter()
            .map(|arrival| (arrival, ClashChoice::Rename))
            .collect();
        let admitted = admit(&here, &choices, unused, || 7).expect("admitted");
        assert_eq!(admitted.library.len(), 3);
    }

    #[test]
    fn a_replacement_that_changes_the_quantity_of_a_stimulus_in_use_is_refused() {
        let held = stimulus("bias", ComponentType::VoltageSource, "");
        let here = library(std::slice::from_ref(&held));
        let brought = stimulus("bias", ComponentType::CurrentSource, "");
        let arrivals = arrivals(&here, &[brought]);
        assert!(arrivals[0].replacement_changes_quantity(&here));
        let choices = vec![(arrivals[0].clone(), ClashChoice::Replace)];
        let refusal = admit(&here, &choices, |_| 2, || 7).expect_err("in use");
        assert!(refusal.contains("2 sources use it"), "{refusal}");
        // Nothing uses it: the quantity may change with the rest.
        let admitted = admit(&here, &choices, unused, || 7).expect("unused");
        assert_eq!(
            admitted
                .library
                .get(held.id())
                .map(StimulusDefinition::kind),
            Some(StimulusKind::Current)
        );
    }

    #[test]
    fn a_file_of_another_kind_or_version_is_named_as_such() {
        assert!(StimulusExchange::from_json("not json").is_err());
        assert_eq!(
            StimulusExchange::from_json(r#"{"version": 1, "stimuli": []}"#),
            Err("The file is not a stimulus file.".to_owned())
        );
        let later = StimulusExchange::from_json(
            r#"{"format": "rspice-stimuli", "version": 9, "stimuli": []}"#,
        )
        .expect_err("a later version");
        assert!(later.contains("newer RSpice"), "{later}");
        let mut twice = StimulusExchange::holding(vec![
            stimulus("x", ComponentType::VoltageSource, ""),
            stimulus("X", ComponentType::VoltageSource, ""),
        ])
        .to_json();
        assert!(StimulusExchange::from_json(&twice).is_err());
        twice = twice.replace("\"x\"", "\"two words\"");
        assert!(StimulusExchange::from_json(&twice).is_err());
    }
}
