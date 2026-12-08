//! What drives a source in one test: the drawing, or the test's own choice.
//!
//! A test may choose a stimulus for a source drawn on its testbench, the
//! root of the design the test runs. The drawing is not changed: the test's
//! runs drive the source with the chosen stimulus, and every other test, and
//! the drawing itself, still reads what is drawn. A source inside a child
//! cell is shared by every instance of that cell, so no test chooses for it.
//!
//! [`TestStimuli::driven`] is the one answer to "what does this source drive
//! in this test". The netlister, the pre-run check, part sweeps, the run's
//! record of what it read and Simulate's Stimuli page all read a source
//! through it.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::stimulus::StimulusChoice;
use rspice_vocabulary::canonical::CanonicalWriter;
use rspice_vocabulary::product::ContentDigest;

use super::definition::{StimulusDefinition, StimulusKind};
use super::follow::Drive;
use super::library::StimulusLibrary;
use crate::projection::DesignProjection;
use crate::schematic::component::Component;

/// The stimuli one test's sources read: the project's library, and the
/// test's own choices for the sources on its testbench.
#[derive(Debug, Clone)]
pub struct TestStimuli<'a> {
    library: &'a StimulusLibrary,
    /// The test's testbench and its choices there; `None` reads the drawing
    /// alone.
    test: Option<(Cow<'a, CellViewRef>, &'a [StimulusChoice])>,
}

/// Where a source's drive comes from in one test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceDrive<'a> {
    /// The test drives the source as it is drawn.
    Drawn(Drive<'a>),
    /// The test drives the source with a stimulus of its own choosing.
    Chosen(&'a StimulusDefinition),
    /// The test chose a stimulus the project no longer has.
    ChosenMissing(&'a StimulusChoice),
    /// The test chose a stimulus of the other quantity: a current stimulus
    /// for a voltage source, or the reverse.
    ChosenOtherQuantity(&'a StimulusDefinition),
}

impl<'a> SourceDrive<'a> {
    /// The stimulus the source reads, when it reads one the project has.
    #[must_use]
    pub const fn stimulus(self) -> Option<&'a StimulusDefinition> {
        match self {
            Self::Drawn(drive) => drive.stimulus(),
            Self::Chosen(stimulus) => Some(stimulus),
            Self::ChosenMissing(_) | Self::ChosenOtherQuantity(_) => None,
        }
    }

    /// Whether the test, not the drawing, says what drives the source.
    #[must_use]
    pub const fn is_chosen(self) -> bool {
        !matches!(self, Self::Drawn(_))
    }

    /// Why a source with this drive cannot be simulated, if it cannot.
    #[must_use]
    pub fn defect(&self, component: &Component) -> Option<String> {
        match self {
            Self::Drawn(drive) => drive.defect(component),
            Self::Chosen(_) => None,
            Self::ChosenMissing(choice) => Some(format!(
                "This test drives {} with stimulus '{}', which the project no longer has. \
                 Choose another stimulus for {}, or drive it as drawn.",
                component.name, choice.stimulus_name, component.name
            )),
            Self::ChosenOtherQuantity(stimulus) => {
                let source = StimulusKind::of(component.kind).unwrap_or(StimulusKind::Voltage);
                Some(format!(
                    "This test drives {}, a {} source, with '{}', a {} stimulus. Choose a {} \
                     stimulus for {}.",
                    component.name,
                    source.word(),
                    stimulus.name(),
                    stimulus.kind().word(),
                    source.word(),
                    component.name
                ))
            }
        }
    }
}

impl<'a> TestStimuli<'a> {
    /// The drawing alone: every source drives what it is drawn to drive.
    #[must_use]
    pub const fn drawn(library: &'a StimulusLibrary) -> Self {
        Self {
            library,
            test: None,
        }
    }

    /// One test's stimuli: the drawing, with `choices` in force for the
    /// sources drawn on `testbench`.
    #[must_use]
    pub fn of_test(
        library: &'a StimulusLibrary,
        testbench: Cow<'a, CellViewRef>,
        choices: &'a [StimulusChoice],
    ) -> Self {
        Self {
            library,
            test: Some((testbench, choices)),
        }
    }

    /// The project's stimuli.
    #[must_use]
    pub const fn library(&self) -> &'a StimulusLibrary {
        self.library
    }

    /// The test's testbench, when a test is in force.
    #[must_use]
    pub fn testbench(&self) -> Option<&CellViewRef> {
        self.test.as_ref().map(|(testbench, _)| testbench.as_ref())
    }

    /// Every choice the test makes, on its testbench or not.
    #[must_use]
    pub fn choices(&self) -> &'a [StimulusChoice] {
        self.test.as_ref().map_or(&[], |(_, choices)| *choices)
    }

    /// The test's choice for `component` drawn on `cell_view`, if it makes
    /// one: only a source drawn on the testbench itself can be chosen for.
    #[must_use]
    pub fn choice(
        &self,
        cell_view: Option<&CellViewRef>,
        component: &Component,
    ) -> Option<&'a StimulusChoice> {
        let (testbench, _) = self.test.as_ref()?;
        let choices = self.choices();
        let cell_view = cell_view?;
        if !same_cell_view(cell_view, testbench) || StimulusKind::of(component.kind).is_none() {
            return None;
        }
        choices.iter().find(|choice| {
            choice.source.component == component.id
                && same_cell_view(&choice.source.cell_view, testbench)
        })
    }

    /// Where the drive of `component`, drawn on `cell_view`, comes from in
    /// this test.
    #[must_use]
    pub fn drive_of(
        &self,
        cell_view: Option<&CellViewRef>,
        component: &Component,
    ) -> SourceDrive<'a> {
        let Some(choice) = self.choice(cell_view, component) else {
            return SourceDrive::Drawn(self.library.drive_of(component));
        };
        match self.library.get(choice.stimulus) {
            None => SourceDrive::ChosenMissing(choice),
            Some(stimulus) if StimulusKind::of(component.kind) == Some(stimulus.kind()) => {
                SourceDrive::Chosen(stimulus)
            }
            Some(stimulus) => SourceDrive::ChosenOtherQuantity(stimulus),
        }
    }

    /// `component`, drawn on `cell_view`, as it drives in this test: the one
    /// answer to "what does this source drive in this test".
    ///
    /// A source the test chooses for is its own component with the chosen
    /// stimulus's type, primary value and driven fields, beside the fields
    /// the source keeps, and reads as a follower of that stimulus. Every
    /// other source drives as drawn ([`StimulusLibrary::driven`]). A choice
    /// that cannot be in force leaves the source as drawn, and
    /// [`SourceDrive::defect`] says why it cannot run.
    #[must_use]
    pub fn driven<'c>(
        &self,
        cell_view: Option<&CellViewRef>,
        component: &'c Component,
    ) -> Cow<'c, Component> {
        match self.drive_of(cell_view, component) {
            SourceDrive::Chosen(stimulus) => {
                let mut driven = stimulus.drive_onto(component);
                driven.follows = Some(stimulus.id());
                Cow::Owned(driven)
            }
            SourceDrive::Drawn(_)
            | SourceDrive::ChosenMissing(_)
            | SourceDrive::ChosenOtherQuantity(_) => self.library.driven(component),
        }
    }

    /// Every source of `projection`'s design that reads a stimulus, each at
    /// each of its occurrences, testbench first, with the stimulus it reads
    /// and whether the test or the drawing says so.
    #[must_use]
    pub fn stimuli_read(&self, projection: &DesignProjection) -> Vec<StimulusRead<'a>> {
        let mut read = Vec::new();
        // A project with no stimuli has none for a source to read.
        if self.library.is_empty() {
            return read;
        }
        let root = projection.root();
        if let Some(testbench) = projection.root_schematic() {
            for component in &testbench.document().components {
                let drive = self.drive_of(Some(root), component);
                if let Some(stimulus) = drive.stimulus() {
                    read.push(StimulusRead {
                        source: format!("/{}", component.name),
                        stimulus,
                        chosen: drive.is_chosen(),
                    });
                }
            }
        }
        let mut masters = BTreeMap::new();
        for binding in projection.plan().distinct_bindings() {
            let reference = binding.resolved_reference();
            // The testbench's own sources are read above, with the test's
            // choices.
            if same_cell_view(reference, root) {
                continue;
            }
            masters
                .entry(reference.key().to_ascii_lowercase())
                .or_insert_with(|| reference.clone());
        }
        for (key, master) in masters {
            let Some((_, schematic)) = projection
                .schematic_buffers()
                .iter()
                .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))
            else {
                continue;
            };
            let occurrences = projection.occurrences_of(&master);
            for component in &schematic.document().components {
                let Some(stimulus) = self.library.drive_of(component).stimulus() else {
                    continue;
                };
                for occurrence in occurrences.iter() {
                    read.push(StimulusRead {
                        source: format!("{occurrence}/{}", component.name),
                        stimulus,
                        chosen: false,
                    });
                }
            }
        }
        read
    }

    /// Every source in `projection`'s design that reads a table from a
    /// file, as this test drives it: the testbench's with the test's
    /// choices, each cell's once as drawn.
    pub fn file_sources<'p>(&self, projection: &'p DesignProjection) -> Vec<Cow<'p, Component>> {
        let mut sources = Vec::new();
        let root = projection.root();
        if let Some(testbench) = projection.root_schematic() {
            sources.extend(
                testbench
                    .document()
                    .components
                    .iter()
                    .map(|component| self.driven(Some(root), component)),
            );
        }
        let masters = projection
            .plan()
            .distinct_bindings()
            .map(|binding| binding.resolved_reference().key().to_ascii_lowercase())
            .collect::<std::collections::BTreeSet<_>>();
        for (buffer, schematic) in projection.schematic_buffers() {
            if !masters.contains(&buffer.to_ascii_lowercase())
                || buffer.eq_ignore_ascii_case(&root.key())
            {
                continue;
            }
            sources.extend(
                schematic
                    .document()
                    .components
                    .iter()
                    .map(|component| self.library.driven(component)),
            );
        }
        sources.retain(|source| source.kind.is_pwl_file_source());
        sources
    }
}

/// One source a design reads a stimulus for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StimulusRead<'a> {
    /// The source's path in the design: `/VIN` on the testbench, `/XDUT/V1`
    /// inside an instance.
    pub source: String,
    pub stimulus: &'a StimulusDefinition,
    /// Whether the test chose the stimulus, rather than the drawing.
    pub chosen: bool,
}

/// The digest of `design` together with every stimulus `read` and every
/// table file in `tables` (the file a source reads, with the digest of the
/// bytes it reads there): what a run computes from beside the drawing. Two
/// runs that read the same design, stimuli and tables fold to the same
/// digest, in whatever order they read them; a stimulus edited since, or a
/// table file rewritten since, folds to another.
#[must_use]
pub fn design_with_stimuli(
    design: ContentDigest,
    read: &[StimulusRead<'_>],
    tables: &[(String, ContentDigest)],
) -> ContentDigest {
    let stimuli = read
        .iter()
        .map(|read| (read.stimulus.id(), read.stimulus.fingerprint()))
        .collect::<BTreeMap<_, _>>();
    let tables = tables.iter().cloned().collect::<BTreeMap<_, _>>();
    if stimuli.is_empty() && tables.is_empty() {
        return design;
    }
    let mut writer = CanonicalWriter::new("rspice.design-with-stimuli/v2");
    writer.digest(design);
    writer.sequence(stimuli.len());
    for (id, fingerprint) in stimuli {
        writer.uuid(id.as_uuid());
        writer.digest(fingerprint);
    }
    writer.sequence(tables.len());
    for (file, fingerprint) in tables {
        writer.string(&file);
        writer.digest(fingerprint);
    }
    writer.finish()
}

impl StimulusDefinition {
    /// The fingerprint of what this stimulus drives: its type, its fields
    /// and the bytes of the file it stores. Its name, purpose and when it
    /// last changed are not what a source drives, and are left out. An
    /// internal key: never product text.
    #[must_use]
    pub fn fingerprint(&self) -> ContentDigest {
        let mut writer = CanonicalWriter::new("rspice.stimulus-drive/v1");
        writer.string(&serde_json::to_string(&self.component_type()).unwrap_or_default());
        writer.string(&self.value);
        writer.string(&self.params);
        writer.option(self.data_file.as_ref(), |writer, stored| {
            writer.string(stored.reference());
            writer.digest(stored.fingerprint());
        });
        writer.finish()
    }
}

/// Whether two references name one cell view, compared as the project's
/// keys are: without regard to case.
fn same_cell_view(first: &CellViewRef, second: &CellViewRef) -> bool {
    first.key().eq_ignore_ascii_case(&second.key())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use rspice_design_model::stimulus::TestbenchSource;

    fn library_with(names: &[(&str, ComponentType, &str)]) -> StimulusLibrary {
        let mut library = StimulusLibrary::default();
        for (name, kind, params) in names {
            let mut stimulus = StimulusDefinition::new(*name, *kind, || 0).expect("a stimulus");
            stimulus.params = (*params).to_owned();
            library.insert(stimulus).expect("a fresh name");
        }
        library
    }

    fn source(id: u64, name: &str, kind: ComponentType, params: &str) -> Component {
        let mut component = Component::new(id, kind, rspice_design_model::Point::new(0, 0));
        component.name = name.to_owned();
        component.params = params.to_owned();
        component
    }

    fn choice(
        testbench: &CellViewRef,
        component: u64,
        stimulus: &StimulusDefinition,
    ) -> StimulusChoice {
        StimulusChoice {
            source: TestbenchSource {
                cell_view: testbench.clone(),
                component,
            },
            stimulus: stimulus.id(),
            source_name: "VIN".to_owned(),
            stimulus_name: stimulus.name().to_owned(),
        }
    }

    /// A test's choice drives the source on its testbench with the chosen
    /// stimulus and keeps what the source owns; the drawing, another cell
    /// view and the drawing alone are untouched.
    #[test]
    fn a_choice_drives_the_testbench_source_only() {
        let library = library_with(&[(
            "chirp",
            ComponentType::VoltageSourceSin,
            "vo=0 va=1 freq=1k",
        )]);
        let chirp = library.by_name("chirp").expect("chirp");
        let testbench = CellViewRef::new("user", "tb", "schematic");
        let elsewhere = CellViewRef::new("user", "dut", "schematic");
        let vin = source(
            7,
            "VIN",
            ComponentType::VoltageSourcePulse,
            "v1=0 v2=1 rs=50",
        );
        let choices = [choice(&testbench, 7, chirp)];
        let test = TestStimuli::of_test(&library, Cow::Borrowed(&testbench), &choices);

        let driven = test.driven(Some(&testbench), &vin);
        assert_eq!(driven.kind, ComponentType::VoltageSourceSin);
        assert_eq!(driven.follows, Some(chirp.id()));
        assert!(driven.params.contains("freq=1k"), "{}", driven.params);
        assert!(driven.params.contains("rs=50"), "{}", driven.params);
        assert!(!driven.params.contains("v2=1"), "{}", driven.params);
        assert!(test.drive_of(Some(&testbench), &vin).is_chosen());

        assert_eq!(*test.driven(Some(&elsewhere), &vin), vin);
        assert_eq!(
            *TestStimuli::drawn(&library).driven(Some(&testbench), &vin),
            vin
        );
    }

    /// A choice whose stimulus is gone, or drives the other quantity, is not
    /// in force and says why the source cannot run.
    #[test]
    fn a_choice_that_cannot_be_in_force_says_why() {
        let library = library_with(&[("bias", ComponentType::CurrentSource, "")]);
        let bias = library.by_name("bias").expect("bias");
        let testbench = CellViewRef::default_top();
        let vin = source(3, "VIN", ComponentType::VoltageSource, "");
        let mut gone = choice(&testbench, 3, bias);
        gone.stimulus = rspice_design_model::stimulus::StimulusId::new();
        gone.stimulus_name = "vin_old".to_owned();
        let choices = [gone];
        let test = TestStimuli::of_test(&library, Cow::Borrowed(&testbench), &choices);
        let defect = test
            .drive_of(Some(&testbench), &vin)
            .defect(&vin)
            .expect("a missing stimulus is a defect");
        assert!(
            defect.contains("VIN") && defect.contains("vin_old"),
            "{defect}"
        );
        assert_eq!(*test.driven(Some(&testbench), &vin), vin);

        let choices = [choice(&testbench, 3, bias)];
        let test = TestStimuli::of_test(&library, Cow::Borrowed(&testbench), &choices);
        let defect = test
            .drive_of(Some(&testbench), &vin)
            .defect(&vin)
            .expect("the other quantity is a defect");
        assert!(defect.contains("current stimulus"), "{defect}");
    }

    /// The fingerprint changes with what the stimulus drives and not with
    /// its name.
    #[test]
    fn a_fingerprint_follows_the_drive_not_the_name() {
        let library = library_with(&[("step", ComponentType::VoltageSourcePulse, "v2=1")]);
        let step = library.by_name("step").expect("step").clone();
        let mut renamed = step.clone();
        renamed.rename("step2").expect("a valid name");
        assert_eq!(step.fingerprint(), renamed.fingerprint());
        let mut edited = step.clone();
        edited.params = "v2=2".to_owned();
        assert_ne!(step.fingerprint(), edited.fingerprint());
    }
}
