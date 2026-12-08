//! The set of stimuli one project owns.
//!
//! The library is a field of `ProjectWorkspace`, not a file beside it: stimuli
//! ride the project document exactly as report and visualization documents
//! do, and a project with no stimulus writes nothing for it.
//!
//! Every record is found by its id. A name finds a record too, the way a
//! reader types it, but names are display text: two records never share a
//! name, and a name a deleted record had means nothing afterwards.
//!
//! Each record is held once and shared. A copy of the library — the two
//! sides of an Undo step, a surface's reading of it — holds the same records,
//! so a PWL table or a stored file is never copied because another stimulus
//! changed. A record is written through [`StimulusLibrary::get_mut`] and the
//! other edits here, which copy that one record if anything else still holds
//! it. The library's [stamp](StimulusLibrary::stamp) names its content: every
//! change issues a new one, so a reading keyed on it is never read for content
//! it was not taken from.

use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};

use crate::stamped::Stamped;

use super::definition::{
    StimulusDefinition, StimulusDefinitionError, StimulusFamily, StimulusId, StimulusKind,
};

/// Every stimulus this project owns, in the order they are listed.
#[derive(Debug, Clone, Default, Eq)]
pub struct StimulusLibrary {
    definitions: Stamped<Vec<Arc<StimulusDefinition>>>,
}

/// Equal content, whatever stamps the two carry: one stamp is one content.
impl PartialEq for StimulusLibrary {
    fn eq(&self, other: &Self) -> bool {
        self.definitions.stamp() == other.definitions.stamp()
            || *self.definitions == *other.definitions
    }
}

/// The library as the project document spells it.
#[derive(Serialize)]
#[serde(rename = "StimulusLibrary")]
struct WrittenLibrary<'a> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    definitions: Vec<&'a StimulusDefinition>,
}

/// The library as the project document is read.
#[derive(Deserialize)]
#[serde(rename = "StimulusLibrary", deny_unknown_fields)]
struct ReadLibrary {
    #[serde(default)]
    definitions: Vec<StimulusDefinition>,
}

impl Serialize for StimulusLibrary {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WrittenLibrary {
            definitions: self.definitions.iter().map(|held| &**held).collect(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StimulusLibrary {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let read = ReadLibrary::deserialize(deserializer)?;
        Ok(Self {
            definitions: Stamped::new(read.definitions.into_iter().map(Arc::new).collect()),
        })
    }
}

impl StimulusLibrary {
    /// A library holding no stimulus, for a generator with no project behind
    /// it: a test fixture or a deck read on its own.
    #[must_use]
    pub fn empty() -> &'static Self {
        static EMPTY: LazyLock<StimulusLibrary> = LazyLock::new(StimulusLibrary::default);
        &EMPTY
    }

    /// The stamp of the library's content as it stands: two libraries with
    /// the same stamp hold the same stimuli, and every change issues a stamp
    /// no library carried before. A reading of the library keyed on it is
    /// read again exactly when the library has changed.
    #[must_use]
    pub const fn stamp(&self) -> u64 {
        self.definitions.stamp()
    }

    /// Whether this project has authored any stimulus at all.
    ///
    /// Named rather than derived because it is the `skip_serializing_if` the
    /// project field uses: an untouched library leaves no trace in the
    /// document.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    /// How many stimuli the library holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    /// Every stimulus, in list order, each as the library holds it: a reader
    /// that keeps one keeps the record itself, not a copy of it.
    #[must_use]
    pub fn definitions(&self) -> &[Arc<StimulusDefinition>] {
        &self.definitions
    }

    /// The stimulus with this id, if the library holds it.
    #[must_use]
    pub fn get(&self, id: StimulusId) -> Option<&StimulusDefinition> {
        self.shared(id).map(|held| &**held)
    }

    /// The stimulus with this id as the library holds it, to keep beside a
    /// reading of it: the same record is the same content.
    #[must_use]
    pub fn shared(&self, id: StimulusId) -> Option<&Arc<StimulusDefinition>> {
        self.definitions
            .iter()
            .find(|definition| definition.id() == id)
    }

    /// The stimulus with this id, to change in place. Only this record is
    /// copied, and only while another reading still holds it.
    pub fn get_mut(&mut self, id: StimulusId) -> Option<&mut StimulusDefinition> {
        self.definitions
            .iter_mut()
            .find(|definition| definition.id() == id)
            .map(Arc::make_mut)
    }

    /// The stimulus of that name, if the library holds one.
    ///
    /// Names are compared case-insensitively, because SPICE reads names that
    /// way and a library that let `VDD` and `vdd` coexist would hold two
    /// stimuli a reader cannot tell apart.
    #[must_use]
    pub fn by_name(&self, name: &str) -> Option<&StimulusDefinition> {
        self.shared_by_name(name).map(|held| &**held)
    }

    /// The stimulus of that name as the library holds it.
    #[must_use]
    pub fn shared_by_name(&self, name: &str) -> Option<&Arc<StimulusDefinition>> {
        let name = name.trim();
        self.definitions
            .iter()
            .find(|definition| definition.name().eq_ignore_ascii_case(name))
    }

    /// Add a stimulus, refusing a name or an id the library already holds.
    pub fn insert(
        &mut self,
        definition: StimulusDefinition,
    ) -> Result<(), StimulusDefinitionError> {
        if self.by_name(definition.name()).is_some() {
            return Err(StimulusDefinitionError::DuplicateName(
                definition.name().to_owned(),
            ));
        }
        if self.get(definition.id()).is_some() {
            return Err(StimulusDefinitionError::DuplicateName(
                definition.name().to_owned(),
            ));
        }
        self.definitions.push(Arc::new(definition));
        Ok(())
    }

    /// Replace the record with the same id, keeping its place in the list.
    ///
    /// Refuses a name another record holds. Followers read the record by id,
    /// so every one of them reads the replacement at once.
    pub fn replace(
        &mut self,
        definition: StimulusDefinition,
    ) -> Result<(), StimulusDefinitionError> {
        if self
            .by_name(definition.name())
            .is_some_and(|holder| holder.id() != definition.id())
        {
            return Err(StimulusDefinitionError::DuplicateName(
                definition.name().to_owned(),
            ));
        }
        let held = self
            .definitions
            .iter_mut()
            .find(|held| held.id() == definition.id())
            .ok_or_else(|| StimulusDefinitionError::Unknown(definition.name().to_owned()))?;
        *held = Arc::new(definition);
        Ok(())
    }

    /// Rename a stimulus in place, refusing a name another record holds.
    pub fn rename(&mut self, id: StimulusId, name: &str) -> Result<(), StimulusDefinitionError> {
        if self.by_name(name).is_some_and(|holder| holder.id() != id) {
            return Err(StimulusDefinitionError::DuplicateName(
                name.trim().to_owned(),
            ));
        }
        self.get_mut(id)
            .ok_or_else(|| StimulusDefinitionError::Unknown(name.to_owned()))?
            .rename(name)
    }

    /// Remove a stimulus. Its name is free again at once, and nothing that
    /// followed it follows anything the library holds.
    pub fn delete(&mut self, id: StimulusId) -> Option<StimulusDefinition> {
        let index = self
            .definitions
            .iter()
            .position(|definition| definition.id() == id)?;
        Some(Arc::unwrap_or_clone(self.definitions.remove(index)))
    }

    /// Copy a stimulus under a fresh id and a free name.
    pub fn duplicate(
        &mut self,
        id: StimulusId,
    ) -> Result<&StimulusDefinition, StimulusDefinitionError> {
        let source = self
            .get(id)
            .ok_or_else(|| StimulusDefinitionError::Unknown(id.to_string()))?;
        let copy = source.copy_as(self.unique_name(&format!("{}_copy", source.name())));
        self.push(copy)
    }

    /// A fresh stimulus of one type and quantity, named after its type under
    /// a free name.
    ///
    /// Every type the type menu lists is made here, a wave file included,
    /// whose line is a file source's that names a channel.
    pub fn new_definition(
        &mut self,
        family: StimulusFamily,
        kind: StimulusKind,
    ) -> Result<&StimulusDefinition, StimulusDefinitionError> {
        let name = self.unique_name(family.name_stem());
        let definition =
            StimulusDefinition::new(name, family.component_type(kind))?.with_family(family);
        self.push(definition)
    }

    /// `stem`, or the first `stem_2`, `stem_3`, … no record holds.
    #[must_use]
    pub fn unique_name(&self, stem: &str) -> String {
        if self.by_name(stem).is_none() {
            return stem.to_owned();
        }
        (2_u32..)
            .map(|suffix| format!("{stem}_{suffix}"))
            .find(|candidate| self.by_name(candidate).is_none())
            .unwrap_or_else(|| stem.to_owned())
    }

    fn push(
        &mut self,
        definition: StimulusDefinition,
    ) -> Result<&StimulusDefinition, StimulusDefinitionError> {
        self.insert(definition)?;
        self.definitions
            .last()
            .map(|held| &**held)
            .ok_or_else(|| StimulusDefinitionError::Unknown("the stimulus just added".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;

    fn library(names: &[&str]) -> StimulusLibrary {
        let mut library = StimulusLibrary::default();
        for name in names {
            library
                .insert(
                    StimulusDefinition::new(*name, ComponentType::VoltageSource).expect("stimulus"),
                )
                .expect("insert");
        }
        library
    }

    #[test]
    fn names_are_unique_case_insensitively() {
        let mut library = library(&["vdd"]);
        assert!(
            library
                .insert(StimulusDefinition::new("VDD", ComponentType::VoltageSource).expect("ok"))
                .is_err()
        );
        assert!(library.by_name("VdD").is_some());
    }

    #[test]
    fn a_new_stimulus_is_named_after_its_type_and_never_collides() {
        let mut library = StimulusLibrary::default();
        for (family, kind, expected) in [
            (StimulusFamily::Pulse, StimulusKind::Voltage, "pulse"),
            (StimulusFamily::Pulse, StimulusKind::Current, "pulse_2"),
            (StimulusFamily::PwlFile, StimulusKind::Voltage, "pwl_file"),
            (StimulusFamily::Dc, StimulusKind::Voltage, "dc"),
        ] {
            assert_eq!(
                library.new_definition(family, kind).expect("new").name(),
                expected
            );
        }
    }

    /// Every type the type menu lists is made as the type and quantity asked
    /// for, a wave file as one, not as the file source its line is written
    /// with.
    #[test]
    fn every_type_is_made_as_itself_on_either_quantity() {
        let mut library = StimulusLibrary::default();
        for family in StimulusFamily::ALL {
            for kind in [StimulusKind::Voltage, StimulusKind::Current] {
                let made = library.new_definition(family, kind).expect("new");
                assert_eq!((made.family(), made.kind()), (family, kind));
            }
        }
    }

    /// A duplicate is a new stimulus: its own id under a free name, so
    /// nothing that follows the original ever reads it.
    #[test]
    fn a_duplicate_has_its_own_id_under_a_free_name() {
        let mut library = library(&["vdd_operate"]);
        let original = library.by_name("vdd_operate").expect("held").id();
        let copy = library.duplicate(original).expect("duplicate");
        assert_eq!(copy.name(), "vdd_operate_copy");
        assert_ne!(copy.id(), original);
        assert_eq!(
            library.duplicate(original).expect("duplicate").name(),
            "vdd_operate_copy_2"
        );
        assert!(library.duplicate(StimulusId::new()).is_err());
    }

    #[test]
    fn a_rename_moves_the_record_in_place_and_refuses_a_name_in_use() {
        let mut library = library(&["first", "second"]);
        let first = library.by_name("first").expect("held").id();
        assert!(library.rename(first, "SECOND").is_err());
        assert!(library.rename(StimulusId::new(), "third").is_err());
        library.rename(first, "renamed").expect("rename");
        assert_eq!(
            library.get(first).map(StimulusDefinition::name),
            Some("renamed")
        );
        assert!(library.by_name("first").is_none());
        // Taking one's own name back in another case is a rename like any other.
        library.rename(first, "RENAMED").expect("rename");
        assert_eq!(
            library.get(first).map(StimulusDefinition::name),
            Some("RENAMED")
        );
    }

    #[test]
    fn replace_keeps_the_place_and_refuses_another_records_name() {
        let mut library = library(&["a", "b"]);
        let a = library.by_name("a").expect("held").clone();
        let mut edited = a.clone();
        edited.value = "1.8".to_owned();
        library.replace(edited).expect("replace");
        assert_eq!(library.definitions()[0].value, "1.8");

        let mut clash = a;
        clash.rename("b").expect("identifier");
        assert!(library.replace(clash).is_err());
    }

    #[test]
    fn a_deleted_name_is_free_for_an_unrelated_stimulus() {
        let mut library = library(&["a", "b"]);
        let a = library.by_name("a").expect("held").id();
        assert!(library.delete(a).is_some());
        assert!(library.delete(a).is_none());
        assert_eq!(library.len(), 1);
        library
            .insert(StimulusDefinition::new("a", ComponentType::VoltageSource).expect("ok"))
            .expect("the name is free");
        assert_ne!(library.by_name("a").map(StimulusDefinition::id), Some(a));
        assert!(library.get(a).is_none());
    }

    /// A copy of the library holds the records themselves: an edit of one
    /// stimulus copies that record alone, and a table held by another is the
    /// same table in both.
    #[test]
    fn an_edit_copies_only_the_record_it_changes() {
        let mut library = library(&["edited", "table"]);
        let table = library.by_name("table").expect("held").id();
        library.get_mut(table).expect("held").value = "0 0 1m 5 2m 0".repeat(1000);
        let edited = library.by_name("edited").expect("held").id();
        let before = library.clone();

        library.get_mut(edited).expect("held").value = "1.8".to_owned();

        assert!(Arc::ptr_eq(
            before.shared(table).expect("held"),
            library.shared(table).expect("held"),
        ));
        assert!(!Arc::ptr_eq(
            before.shared(edited).expect("held"),
            library.shared(edited).expect("held"),
        ));
        assert_eq!(before.get(edited).map(|held| held.value.as_str()), Some(""));
    }

    /// The stamp names the content: a copy keeps it, every change issues a
    /// new one, and equal content is equal whatever its stamps.
    #[test]
    fn every_change_issues_a_stamp_and_a_copy_keeps_it() {
        let mut library = library(&["a"]);
        let copy = library.clone();
        assert_eq!(copy.stamp(), library.stamp());

        let a = library.by_name("a").expect("held").id();
        let stamps = [
            library.stamp(),
            {
                library.rename(a, "b").expect("rename");
                library.stamp()
            },
            {
                library.duplicate(a).expect("duplicate");
                library.stamp()
            },
            {
                library.delete(a);
                library.stamp()
            },
        ];
        for (at, stamp) in stamps.iter().enumerate() {
            assert!(
                !stamps[..at].contains(stamp),
                "change {at} issued a new stamp"
            );
        }

        let read: StimulusLibrary =
            serde_json::from_str(&serde_json::to_string(&copy).expect("write")).expect("read");
        assert_ne!(read.stamp(), copy.stamp());
        assert_eq!(read, copy);
    }
}
