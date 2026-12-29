//! Sources that follow a stimulus, and the one answer to what a source drives.
//!
//! A placed source either drives what it says itself (a local source) or
//! follows one stimulus by id. A follower's own `value` and `params` hold only
//! what the source owns ([`super::ownership`]); everything it drives is read
//! from the stimulus, every time. Nothing is copied onto the follower, so a
//! stimulus edited once is edited for every source that follows it.
//!
//! [`StimulusLibrary::driven`] is the one function that answers "what does
//! this source drive". The netlister, the canvas label, Component Properties,
//! Simulate's Stimuli page, part sweeps and every preview read a source
//! through it; none of them reads a follower's fields directly.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rspice_design_model::Point;

use super::definition::{StimulusDefinition, StimulusDefinitionError, StimulusId, StoredDataFile};
use super::library::StimulusLibrary;
use super::ownership::{self, Owner};
use crate::schematic::{
    component::Component, component_type::ComponentType, document::SchematicDocument,
    owned::Schematic,
};

/// Where a placed source's drive comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive<'a> {
    /// The source follows nothing: it drives what its own fields say.
    Local,
    /// The source follows this stimulus.
    Follows(&'a StimulusDefinition),
    /// The source follows a stimulus the library does not hold.
    Missing(StimulusId),
}

impl<'a> Drive<'a> {
    /// The stimulus followed, when the library holds it.
    #[must_use]
    pub const fn stimulus(self) -> Option<&'a StimulusDefinition> {
        match self {
            Self::Follows(stimulus) => Some(stimulus),
            Self::Local | Self::Missing(_) => None,
        }
    }

    /// Why a source with this drive cannot be simulated, if it cannot.
    #[must_use]
    pub fn defect(&self, component: &Component) -> Option<String> {
        match self {
            Self::Missing(_) => Some(format!(
                "{} follows a stimulus this project no longer has. Use another stimulus on it, \
                 or choose Make local copy.",
                component.name
            )),
            Self::Local | Self::Follows(_) => None,
        }
    }
}

impl StimulusLibrary {
    /// Where this source's drive comes from.
    #[must_use]
    pub fn drive_of(&self, component: &Component) -> Drive<'_> {
        match component.follows {
            None => Drive::Local,
            Some(id) => self.get(id).map_or(Drive::Missing(id), Drive::Follows),
        }
    }

    /// The source as it drives: the one answer to "what does this source
    /// drive".
    ///
    /// A local source is itself. A follower is its own component with the
    /// stimulus's type, primary value and driven fields in place of its own,
    /// beside the fields the source keeps. A follower of a stimulus the
    /// library does not hold is itself, and [`Drive::defect`] says why it
    /// cannot run.
    #[must_use]
    pub fn driven<'c>(&self, component: &'c Component) -> Cow<'c, Component> {
        match self.drive_of(component) {
            Drive::Follows(stimulus) => Cow::Owned(stimulus.drive_onto(component)),
            Drive::Local | Drive::Missing(_) => Cow::Borrowed(component),
        }
    }

    /// The drawing as a page letters it: each source that follows a stimulus
    /// is lettered as the stimulus drives it, through the same resolver the
    /// canvas and the netlist read. A follower's own fields hold no drive, so
    /// drawn from them it reads as a source with no waveform.
    #[must_use]
    pub fn lettered<'c>(&self, schematic: &'c Schematic) -> Cow<'c, Schematic> {
        let follows = |component: &Component| component.follows.is_some();
        if !schematic.document().components.iter().any(follows) {
            return Cow::Borrowed(schematic);
        }
        let mut document = schematic.clone().into_document();
        for component in &mut document.components {
            if component.follows.is_some() {
                *component = self.driven(component).into_owned();
            }
        }
        Cow::Owned(Schematic::from_document(document))
    }

    /// What each follower on a drawing letters under its values, as the
    /// canvas letters it: the name of the stimulus it follows, or that the
    /// stimulus was deleted, so a page never shows a follower as a bare
    /// source.
    #[must_use]
    pub fn marks(&self, document: &SchematicDocument) -> BTreeMap<u64, String> {
        document
            .components
            .iter()
            .filter_map(|component| {
                let mark = match self.drive_of(component) {
                    Drive::Local => return None,
                    Drive::Follows(stimulus) => stimulus.name().to_owned(),
                    Drive::Missing(_) => "deleted stimulus".to_owned(),
                };
                Some((component.id, mark))
            })
            .collect()
    }

    /// The stored bytes a file source reads when its named file cannot be
    /// reached: its stimulus's, and only while the stimulus's file field
    /// still names the file the bytes were imported under.
    #[must_use]
    pub fn stored_data_file(&self, component: &Component) -> Option<&StoredDataFile> {
        let stimulus = self.drive_of(component).stimulus()?;
        let stored = stimulus.data_file.as_ref()?;
        stored.is_for(&stimulus.file_reference()).then_some(stored)
    }

    /// Every source among `components` that follows the stimulus `id`.
    pub fn followers_of<'a>(
        id: StimulusId,
        components: &'a [Component],
    ) -> impl Iterator<Item = &'a Component> + 'a {
        components
            .iter()
            .filter(move |component| component.follows == Some(id))
    }

    /// Make a follower a local copy: its stimulus's drive written onto the
    /// source, and the link cleared. The line it writes does not change.
    ///
    /// Refused for a source that follows nothing, and for one whose stimulus
    /// the library no longer holds: there is nothing left to copy.
    pub fn make_local_copy(&self, component: &mut Component) -> Result<(), String> {
        match self.drive_of(component) {
            Drive::Local => Err(format!("{} follows no stimulus.", component.name)),
            Drive::Missing(_) => Err(format!(
                "{} follows a stimulus this project no longer has, so there are no values to \
                 copy onto it.",
                component.name
            )),
            Drive::Follows(stimulus) => {
                let mut local = stimulus.drive_onto(component);
                local.follows = None;
                *component = local;
                Ok(())
            }
        }
    }

    /// Settle an edit made to a follower as it drives: `edited` is the
    /// source as [`Self::driven`] showed it, with the editor's changes on it.
    ///
    /// Where the edit left the drive as the stimulus has it — the reader
    /// changed only what the source owns — the source keeps following and
    /// holds only its own fields again. Where it changed the drive (a field
    /// the stimulus owns, or the Function), the source becomes a local copy
    /// holding the edit, in the same step: a follower never carries a drive of
    /// its own, and an edit is never silently dropped. Returns the name of the
    /// stimulus the source stopped following, when it stopped.
    pub fn settle_edit(&self, edited: &mut Component) -> Option<String> {
        let Drive::Follows(stimulus) = self.drive_of(edited) else {
            return None;
        };
        let (driven, own) = ownership::split(&edited.params);
        let (stimulus_driven, _) = ownership::split(&stimulus.params);
        let unchanged = edited.kind == stimulus.component_type()
            && same_drive(
                edited.kind,
                (&edited.value, &driven),
                (&stimulus.value, &stimulus_driven),
            );
        if unchanged {
            edited.value.clear();
            edited.params = own;
            return None;
        }
        edited.follows = None;
        Some(stimulus.name().to_owned())
    }
}

impl StimulusDefinition {
    /// `component` driven by this stimulus: its type, primary value and
    /// driven fields, beside the fields the source keeps.
    #[must_use]
    pub fn drive_onto(&self, component: &Component) -> Component {
        let mut driven = component.clone();
        driven.kind = self.component_type();
        driven.value = self.value.clone();
        let (stimulus_fields, _) = ownership::split(&self.params);
        let (_, own) = ownership::split(&component.params);
        driven.params = [stimulus_fields, own]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        driven
    }

    /// The file reference a file stimulus's line names.
    #[must_use]
    pub fn file_reference(&self) -> String {
        crate::parameters::parse_params_string(&self.params)
            .get("file")
            .cloned()
            .unwrap_or_else(|| self.value.clone())
            .trim()
            .to_owned()
    }

    /// Whether the line reads a file: a PWL File stimulus, a table's or a
    /// recording's.
    #[must_use]
    pub fn reads_a_file(&self) -> bool {
        matches!(
            self.component_type(),
            ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile
        )
    }

    /// Make the line name `reference`, written wherever
    /// [`Self::file_reference`] reads it: the file field when the stimulus
    /// has one, and the value when that named the file too. Stored bytes
    /// held for the file it named are held for `reference` from now on.
    pub fn set_file_reference(&mut self, reference: &str) {
        let reference = reference.trim();
        let before = self.file_reference();
        let mut params = crate::parameters::parse_params_string(&self.params);
        if let Some(field) = params.get_mut("file") {
            reference.clone_into(field);
            self.params = crate::parameters::format_params_string(&params);
            if self.value.trim() == before {
                reference.clone_into(&mut self.value);
            }
        } else {
            reference.clone_into(&mut self.value);
        }
        if let Some(stored) = self.data_file.as_mut()
            && stored.is_for(&before)
        {
            *stored = stored.under(reference);
        }
    }

    /// The stored bytes the line reads when its file is not there: only
    /// those held for the file it names now.
    #[must_use]
    pub fn stored_table(&self) -> Option<&StoredDataFile> {
        self.data_file
            .as_ref()
            .filter(|stored| stored.is_for(&self.file_reference()))
    }

    /// A component driven by this stimulus and nothing else.
    ///
    /// It is never placed and its id means nothing; it exists so that a
    /// stimulus can be asked every question a placed source can be asked
    /// (its line, its engine findings, its waveform) through the code that
    /// already answers those questions for sources.
    #[must_use]
    pub fn transient_component(&self) -> Component {
        let mut component = Component::new(0, self.component_type(), Point::origin());
        component.name = self.name().to_owned();
        self.drive_onto(&component)
    }

    /// Why this stimulus cannot drive `component`, or `None` when it can.
    ///
    /// A source follows only a stimulus of its own quantity: a voltage source
    /// is a branch the solver adds a current unknown for, a current source an
    /// injection, and no stimulus changes which one is drawn.
    #[must_use]
    pub fn refusal_for(&self, component: &Component) -> Option<String> {
        let Some(kind) = super::definition::StimulusKind::of(component.kind) else {
            return Some(format!(
                "{} is not an independent source, so '{}' cannot drive it.",
                component.name,
                self.name()
            ));
        };
        (kind != self.kind()).then(|| {
            format!(
                "'{}' is a {} stimulus and {} is a {} source. A source uses only a stimulus of \
                 its own quantity.",
                self.name(),
                self.kind().word(),
                component.name,
                kind.word()
            )
        })
    }

    /// Make `component` follow this stimulus.
    ///
    /// The source takes the stimulus's type, keeps its own fields (series and
    /// parallel resistance, capacitance, noise switch, model) and drops every
    /// driven field it held: from now on it reads them from the stimulus.
    pub fn use_on(&self, component: &mut Component) -> Result<(), String> {
        if let Some(refusal) = self.refusal_for(component) {
            return Err(refusal);
        }
        let (_, own) = ownership::split(&component.params);
        component.kind = self.component_type();
        component.value.clear();
        component.params = own;
        component.follows = Some(self.id());
        Ok(())
    }

    /// Save a placed source's drive as a new stimulus, and make the source
    /// follow it.
    ///
    /// The stimulus takes only what a stimulus owns: the source's type, its
    /// primary value and its driven fields. The source keeps its own fields,
    /// and the line it writes does not change. A placed AC source is saved as
    /// the DC / AC type: its DC level becomes the primary value and its
    /// magnitude and phase the `ac` and `acphase` fields, which write the same
    /// `DC … AC …` line.
    pub fn extract_from(
        component: &mut Component,
        name: impl Into<String>,
        purpose: impl Into<String>,
        data_file: Option<StoredDataFile>,
    ) -> Result<Self, StimulusDefinitionError> {
        let mut stimulus = Self::new(name, component.kind)?;
        let (driven, _) = ownership::split(&component.params);
        if matches!(
            component.kind,
            ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc
        ) {
            let fields = crate::parameters::parse_params_string(&driven);
            let mut folded = std::collections::HashMap::new();
            let magnitude = component.value.trim();
            folded.insert(
                "ac".to_owned(),
                if magnitude.is_empty() { "1" } else { magnitude }.to_owned(),
            );
            if let Some(phase) = fields.get("acphase").or_else(|| fields.get("phase")) {
                folded.insert("acphase".to_owned(), phase.clone());
            }
            for (key, value) in &fields {
                if ownership::shared_drive_fields().contains(&key.as_str())
                    && !matches!(key.as_str(), "ac" | "acphase")
                {
                    folded.insert(key.clone(), value.clone());
                }
            }
            stimulus.value = fields.get("dc").cloned().unwrap_or_default();
            stimulus.params = crate::parameters::format_params_string(&folded);
        } else {
            stimulus.value = component.value.clone();
            stimulus.params = driven;
        }
        stimulus.purpose = purpose.into();
        stimulus.data_file = data_file.filter(|stored| stored.is_for(&stimulus.file_reference()));
        stimulus
            .use_on(component)
            .map_err(|_| StimulusDefinitionError::NotASource(component.kind))?;
        Ok(stimulus)
    }
}

/// Whether a parameter belongs to the source rather than to what drives it.
#[must_use]
pub fn is_source_field(parameter: &str) -> bool {
    ownership::owner(parameter) == Owner::Source
}

/// Whether two drives of one `kind` of source, each its primary value and
/// its driven fields, drive the same: compared as values, not as spellings.
///
/// Component Properties writes a source back through typed fields, so a
/// number comes back respelled (`3m` as `0.003`) and a field at its sheet's
/// default comes back absent. A field absent or empty on one side therefore
/// counts as its sheet's default, and two numbers are the same when they are
/// equal however they are spelled.
fn same_drive(kind: ComponentType, a: (&str, &str), b: (&str, &str)) -> bool {
    use crate::properties::component::{get_primary_property_name, property_value_to_string};
    use std::collections::HashMap;

    let primary = get_primary_property_name(kind);
    let fields = |(value, params): (&str, &str)| {
        let mut fields = crate::parameters::parse_params_string(params)
            .into_iter()
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            .filter(|(_, value)| !value.is_empty())
            .collect::<HashMap<_, _>>();
        // A field the parameters spell is the one the line reads, as the
        // netlister reads it; the value stands in only where they do not.
        let value = value.trim();
        if !value.is_empty() {
            fields
                .entry(primary.to_owned())
                .or_insert_with(|| value.to_owned());
        }
        fields
    };
    let sheet = crate::properties::PropertyCatalog::shared().get(kind);
    let default = |key: &str| {
        sheet
            .and_then(|sheet| sheet.get(key))
            .map(|definition| property_value_to_string(&definition.default_value))
            .unwrap_or_default()
    };
    let (a, b) = (fields(a), fields(b));
    a.keys().chain(b.keys()).all(|key| {
        let side = |fields: &HashMap<String, String>| {
            fields.get(key).cloned().unwrap_or_else(|| default(key))
        };
        same_value(&side(&a), &side(&b))
    })
}

/// Whether two spellings of a field's value are the same value: the same
/// words, ignoring case, with numbers equal however they are written (`3m`,
/// `0.003`, `3e-3`). A list such as a PWL table compares word by word.
fn same_value(a: &str, b: &str) -> bool {
    let words = |text: &str| {
        text.split(|character: char| character.is_whitespace() || character == ',')
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let number = rspice_vocabulary::quantity::parse_engineering_value;
    let (a, b) = (words(a), words(b));
    a.len() == b.len()
        && a.iter().zip(&b).all(|(a, b)| {
            a.eq_ignore_ascii_case(b)
                || matches!((number(a), number(b)), (Ok(x), Ok(y))
                    if (x - y).abs() <= 1e-12 * x.abs().max(y.abs()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(kind: ComponentType, value: &str, params: &str) -> Component {
        let mut component = Component::new(7, kind, Point::new(0, 0));
        component.name = "V1".to_owned();
        component.value = value.to_owned();
        component.params = params.to_owned();
        component
    }

    fn stimulus(name: &str, kind: ComponentType, value: &str, params: &str) -> StimulusDefinition {
        let mut stimulus = StimulusDefinition::new(name, kind).expect("stimulus");
        stimulus.value = value.to_owned();
        stimulus.params = params.to_owned();
        stimulus
    }

    fn library(stimuli: Vec<StimulusDefinition>) -> StimulusLibrary {
        let mut library = StimulusLibrary::default();
        for stimulus in stimuli {
            library.insert(stimulus).expect("insert");
        }
        library
    }

    #[test]
    fn a_source_that_follows_nothing_drives_its_own_fields() {
        let component = source(ComponentType::VoltageSourceSin, "0", "va=1 freq=1k");
        let library = library(Vec::new());
        assert_eq!(library.drive_of(&component), Drive::Local);
        assert!(matches!(library.driven(&component), Cow::Borrowed(_)));
    }

    /// Using a stimulus keeps what the source is and takes what it drives
    /// from the stimulus.
    #[test]
    fn using_a_stimulus_keeps_the_sources_resistances_capacitance_and_model() {
        let mut component = source(
            ComponentType::VoltageSourcePulse,
            "",
            "v2=5 ac=1 rs=50 rp=1Meg cpar=1p isnoisy=false model_library=lib",
        );
        let step = stimulus(
            "vin_step",
            ComponentType::VoltageSourceSin,
            "0",
            "va=2 freq=1k",
        );
        step.use_on(&mut component).expect("use");

        assert_eq!(component.follows, Some(step.id()));
        assert_eq!(component.kind, ComponentType::VoltageSourceSin);
        assert_eq!(component.value, "");
        assert_eq!(
            component.params,
            "rs=50 rp=1Meg cpar=1p isnoisy=false model_library=lib"
        );

        let library = library(vec![step]);
        let driven = library.driven(&component);
        assert_eq!(driven.kind, ComponentType::VoltageSourceSin);
        assert_eq!(driven.value, "0");
        assert_eq!(
            driven.params,
            "va=2 freq=1k rs=50 rp=1Meg cpar=1p isnoisy=false model_library=lib"
        );
    }

    #[test]
    fn a_stimulus_of_the_other_quantity_is_refused_and_changes_nothing() {
        let mut component = source(ComponentType::VoltageSource, "5", "");
        let bias = stimulus("bias", ComponentType::CurrentSource, "1m", "");
        let refusal = bias.use_on(&mut component).expect_err("other quantity");
        assert!(refusal.contains("own quantity"), "{refusal}");
        assert_eq!(component.value, "5");
        assert_eq!(component.follows, None);

        let mut resistor = source(ComponentType::Resistor, "1k", "");
        assert!(bias.use_on(&mut resistor).is_err());
    }

    #[test]
    fn a_follower_reads_every_edit_of_its_stimulus() {
        let mut component = source(ComponentType::VoltageSourceSin, "", "");
        let sine = stimulus("sine", ComponentType::VoltageSourceSin, "0", "va=1");
        sine.use_on(&mut component).expect("use");
        let mut library = library(vec![sine.clone()]);

        let mut edited = sine;
        edited.params = "va=3".to_owned();
        library.replace(edited.clone()).expect("replace");
        assert_eq!(library.driven(&component).params, "va=3");

        let pulse = edited.with_family(super::super::definition::StimulusFamily::Pulse);
        library.replace(pulse).expect("replace");
        assert_eq!(
            library.driven(&component).kind,
            ComponentType::VoltageSourcePulse,
            "the type is read from the stimulus, whatever the sheet still draws"
        );
    }

    #[test]
    fn a_renamed_stimulus_is_still_followed() {
        let mut component = source(ComponentType::VoltageSourceSin, "", "");
        let sine = stimulus(
            "sensor_dif_1k",
            ComponentType::VoltageSourceSin,
            "0",
            "va=1",
        );
        sine.use_on(&mut component).expect("use");
        let mut library = library(vec![sine.clone()]);
        library.rename(sine.id(), "sensor_diff_1k").expect("rename");

        assert_eq!(
            library
                .drive_of(&component)
                .stimulus()
                .map(StimulusDefinition::name),
            Some("sensor_diff_1k")
        );
        assert_eq!(library.driven(&component).params, "va=1");
    }

    /// A deleted stimulus's name given to a new one does not take over the
    /// sources that followed the deleted one.
    #[test]
    fn a_new_stimulus_under_a_deleted_ones_name_is_not_followed() {
        let mut component = source(ComponentType::VoltageSourceSin, "", "");
        let old = stimulus("drive", ComponentType::VoltageSourceSin, "0", "va=1");
        old.use_on(&mut component).expect("use");
        let mut library = library(vec![old.clone()]);
        library.delete(old.id());
        library
            .insert(stimulus(
                "drive",
                ComponentType::VoltageSourceSin,
                "0",
                "va=9",
            ))
            .expect("the name is free");

        assert_eq!(library.drive_of(&component), Drive::Missing(old.id()));
        let defect = library
            .drive_of(&component)
            .defect(&component)
            .expect("a source following a deleted stimulus is a defect");
        assert!(defect.ends_with("Use another stimulus on it, or choose Make local copy."));
        assert!(library.make_local_copy(&mut component).is_err());
    }

    #[test]
    fn a_duplicate_then_a_deleted_original_leaves_its_followers_following_nothing() {
        let mut component = source(ComponentType::VoltageSourceSin, "", "");
        let original = stimulus("drive", ComponentType::VoltageSourceSin, "0", "va=1");
        original.use_on(&mut component).expect("use");
        let mut library = library(vec![original.clone()]);
        let copy = library.duplicate(original.id()).expect("duplicate").id();
        library.delete(original.id());

        assert_eq!(library.drive_of(&component).stimulus(), None);
        assert_eq!(
            StimulusLibrary::followers_of(copy, std::slice::from_ref(&component)).count(),
            0
        );
    }

    #[test]
    fn a_local_copy_writes_the_same_drive_and_clears_the_link() {
        let mut component = source(ComponentType::VoltageSource, "", "rs=5");
        let sine = stimulus("sine", ComponentType::VoltageSourceSin, "0", "va=1 ac=1");
        sine.use_on(&mut component).expect("use");
        let library = library(vec![sine]);
        let before = library.driven(&component).into_owned();

        library.make_local_copy(&mut component).expect("local copy");
        assert_eq!(component.follows, None);
        assert_eq!(component.kind, before.kind);
        assert_eq!(component.value, before.value);
        assert_eq!(component.params, before.params);
    }

    /// An edit to what the source owns leaves it following, holding only its
    /// own fields.
    #[test]
    fn editing_a_followers_own_field_keeps_it_following() {
        let mut component = source(ComponentType::VoltageSource, "", "rs=5");
        let sine = stimulus("sine", ComponentType::VoltageSourceSin, "0", "va=1 freq=1k");
        sine.use_on(&mut component).expect("use");
        let library = library(vec![sine.clone()]);
        let mut edited = library.driven(&component).into_owned();
        edited.params = edited.params.replace("rs=5", "rs=50");

        assert_eq!(library.settle_edit(&mut edited), None);
        assert_eq!(edited.follows, Some(sine.id()));
        assert_eq!(edited.value, "");
        assert_eq!(edited.params, "rs=50");
    }

    /// An edit to the drive — a field the stimulus owns, or the Function —
    /// makes the source a local copy holding the edit, never a follower with
    /// a drive of its own.
    #[test]
    fn editing_a_followers_drive_or_function_makes_it_a_local_copy() {
        let mut component = source(ComponentType::VoltageSource, "", "rs=5");
        let sine = stimulus("sine", ComponentType::VoltageSourceSin, "0", "va=1 freq=1k");
        sine.use_on(&mut component).expect("use");
        let library = library(vec![sine]);

        let mut retuned = library.driven(&component).into_owned();
        retuned.params = retuned.params.replace("freq=1k", "freq=2k");
        assert_eq!(library.settle_edit(&mut retuned).as_deref(), Some("sine"));
        assert_eq!(retuned.follows, None);
        assert_eq!(retuned.params, "va=1 freq=2k rs=5");

        let mut refunctioned = library.driven(&component).into_owned();
        refunctioned.kind = ComponentType::VoltageSourcePulse;
        refunctioned.value = String::new();
        refunctioned.params = "v2=5 rs=5".to_owned();
        assert_eq!(
            library.settle_edit(&mut refunctioned).as_deref(),
            Some("sine")
        );
        assert_eq!(refunctioned.follows, None);
        assert_eq!(refunctioned.kind, ComponentType::VoltageSourcePulse);
        assert_eq!(refunctioned.params, "v2=5 rs=5");
    }

    #[test]
    fn saving_a_source_takes_only_the_drive_and_leaves_the_source_its_own_fields() {
        let mut component = source(
            ComponentType::CurrentSourceExp,
            "0",
            "i2=1m tau1=1u ac=1 rp=1Meg cpar=1p",
        );
        let stimulus =
            StimulusDefinition::extract_from(&mut component, "ramp_1u", "startup ramp", None)
                .expect("extract");

        assert_eq!(stimulus.component_type(), ComponentType::CurrentSourceExp);
        assert_eq!(stimulus.value, "0");
        assert_eq!(stimulus.params, "i2=1m tau1=1u ac=1");
        assert_eq!(stimulus.purpose, "startup ramp");
        assert_eq!(component.follows, Some(stimulus.id()));
        assert_eq!(component.params, "rp=1Meg cpar=1p");

        let library = library(vec![stimulus]);
        let driven = library.driven(&component);
        assert_eq!(driven.value, "0");
        assert_eq!(driven.params, "i2=1m tau1=1u ac=1 rp=1Meg cpar=1p");
    }

    #[test]
    fn saving_an_ac_source_makes_a_dc_ac_stimulus() {
        let mut component = source(ComponentType::VoltageSourceAc, "2", "dc=0.9 phase=45 rs=50");
        let stimulus =
            StimulusDefinition::extract_from(&mut component, "vin_ac", "", None).expect("extract");
        assert_eq!(stimulus.component_type(), ComponentType::VoltageSource);
        assert_eq!(stimulus.value, "0.9");
        assert_eq!(stimulus.params, "ac=2 acphase=45");
        assert_eq!(component.kind, ComponentType::VoltageSource);
        assert_eq!(component.params, "rs=50");
    }

    #[test]
    fn saving_a_file_source_keeps_bytes_only_for_the_file_it_names() {
        let mut component = source(
            ComponentType::VoltageSourcePwlFile,
            "",
            "file=data/step.csv",
        );
        let stored = StoredDataFile::new("data/step.csv", b"0 0\n1e-9 1\n".to_vec());
        let stimulus = StimulusDefinition::extract_from(
            &mut component,
            "bridge_step",
            "",
            Some(stored.clone()),
        )
        .expect("extract");
        assert_eq!(stimulus.data_file.as_ref(), Some(&stored));

        let mut other = source(
            ComponentType::VoltageSourcePwlFile,
            "",
            "file=data/other.csv",
        );
        let stimulus = StimulusDefinition::extract_from(&mut other, "other", "", Some(stored))
            .expect("extract");
        assert!(stimulus.data_file.is_none());
    }

    /// Retyping a file stimulus's file name never reads the bytes stored under
    /// the old name.
    #[test]
    fn stored_bytes_are_read_only_while_the_file_field_names_their_file() {
        let mut component = source(ComponentType::VoltageSourcePwlFile, "", "");
        let mut file = stimulus(
            "bridge",
            ComponentType::VoltageSourcePwlFile,
            "",
            "file=step_a.csv",
        );
        file.data_file = Some(StoredDataFile::new("step_a.csv", b"0 0\n1e-9 1\n".to_vec()));
        file.use_on(&mut component).expect("use");
        let mut library = library(vec![file.clone()]);
        assert!(library.stored_data_file(&component).is_some());

        file.params = "file=step_b.csv".to_owned();
        library.replace(file).expect("replace");
        assert!(library.stored_data_file(&component).is_none());
    }
}
