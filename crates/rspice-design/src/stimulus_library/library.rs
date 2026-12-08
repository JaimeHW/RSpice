//! The set of stimuli one project owns.
//!
//! The library is a field of `ProjectWorkspace`, not a file beside it: stimuli
//! ride the project document exactly as report and visualization documents
//! do, and a project with no stimulus writes nothing for it.
//!
//! Every record is found by its id. A name finds a record too, the way a
//! reader types it, but names are display text: two records never share a
//! name, and a name a deleted record had means nothing afterwards.

use serde::{Deserialize, Serialize};

use super::definition::{
    StimulusDefinition, StimulusDefinitionError, StimulusFamily, StimulusId, StimulusKind,
};

/// Every stimulus this project owns, in the order they are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StimulusLibrary {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    definitions: Vec<StimulusDefinition>,
}

impl StimulusLibrary {
    /// A library holding no stimulus, for a generator with no project behind
    /// it: a test fixture or a deck read on its own.
    #[must_use]
    pub fn empty() -> &'static Self {
        static EMPTY: StimulusLibrary = StimulusLibrary {
            definitions: Vec::new(),
        };
        &EMPTY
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

    /// Every stimulus, in list order.
    #[must_use]
    pub fn definitions(&self) -> &[StimulusDefinition] {
        &self.definitions
    }

    /// The stimulus with this id, if the library holds it.
    #[must_use]
    pub fn get(&self, id: StimulusId) -> Option<&StimulusDefinition> {
        self.definitions
            .iter()
            .find(|definition| definition.id() == id)
    }

    /// The stimulus with this id, to change in place.
    pub fn get_mut(&mut self, id: StimulusId) -> Option<&mut StimulusDefinition> {
        self.definitions
            .iter_mut()
            .find(|definition| definition.id() == id)
    }

    /// The stimulus of that name, if the library holds one.
    ///
    /// Names are compared case-insensitively, because SPICE reads names that
    /// way and a library that let `VDD` and `vdd` coexist would hold two
    /// stimuli a reader cannot tell apart.
    #[must_use]
    pub fn by_name(&self, name: &str) -> Option<&StimulusDefinition> {
        self.definitions
            .iter()
            .find(|definition| definition.name().eq_ignore_ascii_case(name.trim()))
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
        self.definitions.push(definition);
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
            .get_mut(definition.id())
            .ok_or_else(|| StimulusDefinitionError::Unknown(definition.name().to_owned()))?;
        *held = definition;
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
        Some(self.definitions.remove(index))
    }

    /// Copy a stimulus under a fresh id and a free name.
    pub fn duplicate(
        &mut self,
        id: StimulusId,
        now_unix_ms: impl FnOnce() -> u64,
    ) -> Result<&StimulusDefinition, StimulusDefinitionError> {
        let source = self
            .get(id)
            .ok_or_else(|| StimulusDefinitionError::Unknown(id.to_string()))?;
        let copy = source.copy_as(
            self.unique_name(&format!("{}_copy", source.name())),
            now_unix_ms,
        );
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
        now_unix_ms: impl FnOnce() -> u64,
    ) -> Result<&StimulusDefinition, StimulusDefinitionError> {
        let name = self.unique_name(family.name_stem());
        let definition =
            StimulusDefinition::new(name, family.component_type(kind), now_unix_ms)?
                .with_family(family);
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
                    StimulusDefinition::new(*name, ComponentType::VoltageSource, || 42)
                        .expect("stimulus"),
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
                .insert(
                    StimulusDefinition::new("VDD", ComponentType::VoltageSource, || 42)
                        .expect("ok")
                )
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
                library
                    .new_definition(family, kind, || 42)
                    .expect("new")
                    .name(),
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
                let made = library.new_definition(family, kind, || 42).expect("new");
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
        let copy = library.duplicate(original, || 42).expect("duplicate");
        assert_eq!(copy.name(), "vdd_operate_copy");
        assert_ne!(copy.id(), original);
        assert_eq!(
            library
                .duplicate(original, || 42)
                .expect("duplicate")
                .name(),
            "vdd_operate_copy_2"
        );
        assert!(library.duplicate(StimulusId::new(), || 42).is_err());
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
            .insert(StimulusDefinition::new("a", ComponentType::VoltageSource, || 42).expect("ok"))
            .expect("the name is free");
        assert_ne!(library.by_name("a").map(StimulusDefinition::id), Some(a));
        assert!(library.get(a).is_none());
    }
}
