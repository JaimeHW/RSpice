//! The design scan through a real workspace and its projection: every
//! value, parameter and directive card at every occurrence.

use super::*;
use crate::state::{
    Cell, ComponentType, Library, LibraryCellInstance, Point, ProjectWorkspace, View, ViewType,
};
use rspice_design::schematic::design_note::DesignNote;
use rspice_design_model::stimulus::TestbenchSource;
use std::borrow::Cow;

use crate::state::stimulus_library::definition::StimulusDefinition;

fn part(id: u64, kind: ComponentType, name: &str, value: &str, params: &str) -> Component {
    let mut component = Component::new(id, kind, Point::origin()).with_name_value(name, value);
    component.params = params.to_owned();
    component
}

fn instance(id: u64, name: &str, cell: &str, params: &str) -> Component {
    let mut component = Component::new(id, ComponentType::CellInstance, Point::origin())
        .with_library_cell(LibraryCellInstance::new("work", cell, "schematic"));
    component.name = name.to_owned();
    component.params = params.to_owned();
    component
}

fn drawing(components: Vec<Component>, directives: &str) -> SchematicState {
    let mut schematic = SchematicState::default();
    let document = schematic.document_mut_for_test();
    document.components = components;
    if !directives.is_empty() {
        document.design_notes.push(
            DesignNote::new(
                900,
                Point::origin(),
                DesignNoteKind::SpiceDirective,
                directives,
            )
            .expect("a directive note"),
        );
    }
    schematic
}

/// A workspace whose root drawing is `root` and whose `work` library holds
/// one schematic master per entry of `masters`, each declaring the block
/// parameters listed beside it.
struct Design {
    libraries: LibraryManager,
    workspace: ProjectWorkspace,
    root: SchematicState,
}

impl Design {
    fn new(root: SchematicState, masters: &[(&str, &str, SchematicState)]) -> Self {
        let mut libraries = LibraryManager::new();
        let mut work = Library::new("work");
        let mut workspace = ProjectWorkspace::default();
        for (cell, parameters, schematic) in masters {
            let mut master = Cell::new(*cell);
            if !parameters.is_empty() {
                master
                    .metadata
                    .insert("cdf.parameters".to_owned(), (*parameters).to_owned());
            }
            master.add_view(View::new("schematic", ViewType::Schematic));
            work.add_cell(master);
            workspace.insert_schematic_editor(
                CellViewRef::new("work", *cell, "schematic").key(),
                schematic.clone(),
            );
        }
        libraries.add_library(work);
        let active = workspace.content.active_view.clone();
        let mut top = Library::new(&active.library);
        let mut top_cell = Cell::new(&active.cell);
        top_cell.add_view(View::new(&active.view, ViewType::Schematic));
        top.add_cell(top_cell);
        libraries.add_library(top);
        workspace.insert_schematic_editor(active.key(), root.clone());
        Self {
            libraries,
            workspace,
            root,
        }
    }

    fn uses(&self) -> Arc<DesignParameterUses> {
        self.uses_with(&TestStimuli::drawn(
            &self.workspace.content.stimulus_library,
        ))
    }

    fn uses_with(&self, stimuli: &TestStimuli<'_>) -> Arc<DesignParameterUses> {
        design_parameter_uses(
            &self.libraries,
            &self.workspace,
            PlanDesign::default(),
            &self.root,
            stimuli,
        )
        .expect("the fixture design resolves")
    }
}

fn places(uses: &DesignParameterUses, name: &str) -> Vec<String> {
    uses.places(name)
        .iter()
        .map(|place| place.place.clone())
        .collect()
}

#[test]
fn every_value_parameter_and_directive_that_names_a_parameter_is_a_use_with_its_place() {
    let root = drawing(
        vec![
            part(1, ComponentType::Resistor, "R3", "{RLOAD}", ""),
            part(2, ComponentType::Nmos, "M1", "nch", "W={W1} L=LMIN"),
            part(3, ComponentType::Nmos, "M2", "nch", "W=W1 L=180n"),
            part(4, ComponentType::VoltageSource, "V1", "VDD", ""),
            part(5, ComponentType::Diode, "D1", "D1N4148", ""),
            part(6, ComponentType::Capacitor, "C1", "10p", ""),
        ],
        ".param half={VDD/2}\n.ic v(out)={VINIT}",
    );
    let uses = Design::new(root, &[]).uses();

    assert_eq!(places(&uses, "rload"), ["R3 value"]);
    assert_eq!(places(&uses, "W1"), ["M1 W", "M2 W"]);
    assert_eq!(places(&uses, "LMIN"), ["M1 L"]);
    assert_eq!(places(&uses, "VDD"), ["V1 value", ".param"]);
    assert_eq!(places(&uses, "vinit"), [".ic"]);
    assert_eq!(
        uses.names().collect::<Vec<_>>(),
        ["LMIN", "RLOAD", "VDD", "VINIT", "W1"],
        "a model's name is no parameter, and a name a .param card defines is the design's own"
    );
    assert_eq!(uses.places("RLOAD")[0].component_id, Some(1));
    assert_eq!(uses.places("VINIT")[0].component_id, None);
}

#[test]
fn a_blocks_own_parameters_are_not_uses_inside_it_and_its_places_carry_the_occurrence() {
    let root = drawing(
        vec![
            instance(1, "XA", "amp", "W={WA}"),
            instance(2, "XB", "amp", "W=2u"),
        ],
        "",
    );
    let amp = drawing(
        vec![
            part(10, ComponentType::Nmos, "M1", "nch", "W={W} L={LCH}"),
            part(11, ComponentType::Resistor, "R1", "RBIAS", ""),
        ],
        "",
    );
    let uses = Design::new(root, &[("amp", "W", amp)]).uses();

    assert_eq!(places(&uses, "WA"), ["XA W"]);
    assert!(
        uses.places("W").is_empty(),
        "W is the block's own parameter, which each instance passes"
    );
    assert_eq!(places(&uses, "LCH"), ["/XA/M1 L", "/XB/M1 L"]);
    assert_eq!(places(&uses, "RBIAS"), ["/XA/R1 value", "/XB/R1 value"]);
}

/// A source's data file is a file's name and its pattern's bits are a bit
/// string: neither names a variable, while the source's other fields still
/// do, in the design and in what one source reads.
#[test]
fn a_sources_data_file_and_pattern_bits_name_no_variable() {
    let file = part(
        1,
        ComponentType::VoltageSourcePwlFile,
        "V1",
        "",
        "file=bench.csv vscale=GAIN",
    );
    let bits = part(
        2,
        ComponentType::VoltageSourcePat,
        "V2",
        "",
        "vhi=VHI data=b0101",
    );
    let uses = Design::new(drawing(vec![file.clone(), bits.clone()], ""), &[]).uses();

    assert_eq!(uses.names().collect::<Vec<_>>(), ["GAIN", "VHI"]);
    assert_eq!(names_read_by(&file), ["GAIN"]);
    assert_eq!(names_read_by(&bits), ["VHI"]);
}

/// A word that is a setting names no variable: an interface pin's direction,
/// a chosen model and its file, a random source's distribution and a
/// tolerance's. A bare name in a number's field does, and `s` in a transfer
/// function is its frequency.
#[test]
fn only_a_number_or_an_expression_reads_a_bare_name() {
    use rspice_design::schematic::tolerance::{DISTRIBUTION_KEY, TOLERANCE_KEY};

    let random = part(
        1,
        ComponentType::VoltageSourceRandom,
        "V1",
        "",
        "type=gaussian ts=TSTEP",
    );
    let tolerance = format!("{TOLERANCE_KEY}=5 {DISTRIBUTION_KEY}=gaussian");
    let parts = vec![
        random.clone(),
        part(
            2,
            ComponentType::Port,
            "PIN1",
            "OUT",
            "dir=out signal_type=analog discipline=electrical",
        ),
        part(
            3,
            ComponentType::Nmos,
            "M1",
            "",
            "model=nch model_library=my-models w=W1",
        ),
        part(4, ComponentType::Resistor, "R1", "RLOAD", &tolerance),
        part(5, ComponentType::Vcvs, "E1", "1", "laplace=1/(1+s*TAU)"),
    ];
    let uses = Design::new(drawing(parts, ""), &[]).uses();

    assert_eq!(
        uses.names().collect::<Vec<_>>(),
        ["RLOAD", "TAU", "TSTEP", "W1"]
    );
    assert_eq!(names_read_by(&random), ["TSTEP"]);
}

#[test]
fn the_design_is_walked_once_for_one_projection() {
    let root = drawing(
        vec![part(1, ComponentType::Resistor, "R3", "{RLOAD}", "")],
        "",
    );
    let design = Design::new(root, &[]);
    let before = WALKS.with(std::cell::Cell::get);
    let first = design.uses();
    let second = design.uses();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(WALKS.with(std::cell::Cell::get), before + 1);
}

/// A stimulus whose fields read `{AMP}` and `FTONE`.
fn tone() -> StimulusDefinition {
    let mut tone =
        StimulusDefinition::new("tone", ComponentType::VoltageSourceSin).expect("a stimulus");
    tone.params = "va={AMP} freq=FTONE".to_owned();
    tone
}

/// A name only a stimulus reads is used at every source that follows it, and
/// an edit to the stimulus is read again though no drawing moved.
#[test]
fn a_name_a_followed_stimulus_reads_is_used_at_each_source_that_follows_it() {
    let tone = tone();
    let id = tone.id();
    let followers = [(1, "V1"), (2, "V2")].map(|(id, name)| {
        let mut source = part(id, ComponentType::VoltageSourceSin, name, "", "");
        tone.use_on(&mut source).expect("use");
        source
    });
    let mut design = Design::new(drawing(followers.to_vec(), ""), &[]);
    design
        .workspace
        .content
        .stimulus_library
        .insert(tone)
        .expect("insert");

    let uses = design.uses();
    assert_eq!(places(&uses, "AMP"), ["V1 va", "V2 va"]);
    assert_eq!(places(&uses, "FTONE"), ["V1 freq", "V2 freq"]);

    design
        .workspace
        .content
        .stimulus_library
        .get_mut(id)
        .expect("held")
        .params = "va={AMPLITUDE} freq=FTONE".to_owned();
    let uses = design.uses();
    assert!(
        uses.places("AMP").is_empty(),
        "the stimulus reads AMP no more"
    );
    assert_eq!(places(&uses, "AMPLITUDE"), ["V1 va", "V2 va"]);
}

/// A source the test drives with a stimulus reads the stimulus's fields in
/// that test, and the drawing alone reads it as drawn.
#[test]
fn a_source_the_test_drives_with_a_stimulus_reads_its_fields_in_that_test() {
    let tone = tone();
    let id = tone.id();
    let source = part(1, ComponentType::VoltageSource, "V1", "VBIAS", "");
    let mut design = Design::new(drawing(vec![source], ""), &[]);
    design
        .workspace
        .content
        .stimulus_library
        .insert(tone)
        .expect("insert");
    let testbench = design.workspace.content.active_view.clone();
    let choices = [StimulusChoice {
        source: TestbenchSource {
            cell_view: testbench.clone(),
            component: 1,
        },
        stimulus: id,
        source_name: "V1".to_owned(),
        stimulus_name: "tone".to_owned(),
    }];
    let library = &design.workspace.content.stimulus_library;

    let in_test = design.uses_with(&TestStimuli::of_test(
        library,
        Cow::Borrowed(&testbench),
        &choices,
    ));
    assert_eq!(places(&in_test, "AMP"), ["V1 va"]);

    let drawn = design.uses();
    assert!(
        drawn.places("AMP").is_empty(),
        "the drawing drives V1 as drawn"
    );
    assert_eq!(places(&drawn, "VBIAS"), ["V1 value"]);
}

/// A part takes another name for a variable in what counts as a use of it,
/// and keeps every other letter of its fields.
#[test]
fn a_part_takes_another_name_in_the_fields_that_read_it() {
    let part = |kind, value: &str, params: &str| {
        let mut part = Component::new(1, kind, crate::state::Point::origin());
        part.value = value.to_owned();
        part.params = params.to_owned();
        part
    };
    let fields = |part: &Component| (part.value.clone(), part.params.clone());
    for (held, after) in [
        (
            part(ComponentType::Resistor, "{w*2}", "TC1='w/w2'"),
            Some(("{wn*2}".to_owned(), "TC1='wn/w2'".to_owned())),
        ),
        (
            part(ComponentType::Resistor, "W", ""),
            Some(("wn".to_owned(), String::new())),
        ),
        (part(ComponentType::Resistor, "10k", ""), None),
        (
            part(ComponentType::Nmos, "w", "W=w L={w/10}"),
            Some(("w".to_owned(), "W=wn L={wn/10}".to_owned())),
        ),
    ] {
        assert_eq!(
            renamed_part(&held, "w", "wn").as_ref().map(fields),
            after,
            "{} {}",
            held.value,
            held.params
        );
    }
}
