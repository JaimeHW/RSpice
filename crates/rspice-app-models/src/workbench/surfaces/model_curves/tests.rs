//! The Curves view's behaviour: it draws what the service answers for its
//! request, a cancelled request says so, the bias strip reads back what it
//! was filled with, and a loaded library's parts are measured from the
//! library's own text.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::time::{Duration, Instant};

use rspice_core::library::GenericDeviceFamily;
use rspice_simulation::model_curves::{
    BiasValue, Biases, CurveDevice, CurveModel, CurveModelForm, CurveRequest, CurveRunError,
    Fixture, Polarity, Terminal,
};

use super::solving::Solving;
use super::strip::{Drafts, number};
use super::subject::{curve_model_of_text, op_amp_pins};
use super::*;
use crate::state::model_library::ModelLibraryManager;

/// Draw `subject` frame after frame until its answer is in.
fn drawn(subject: &CurveSubject, state: &mut ModelCurvesState) -> Arc<Answer> {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..egui::RawInput::default()
        };
        let _ = ctx.run_headless(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_model_curves(ui, subject, state, None);
            });
        });
        if !state.is_solving()
            && let Some(answer) = state.answers.values().next()
        {
            return answer.clone();
        }
        assert!(Instant::now() < deadline, "the curves never came in");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn generic_diode() -> CurveModel {
    let family = GenericDeviceFamily::Diode;
    CurveModel::card(
        family.model_name(),
        CurveDevice::Diode,
        family.card_source(),
    )
}

#[test]
fn the_curves_view_draws_the_curves_its_request_solves() {
    let subject = CurveSubject::new(0, generic_diode());
    let mut state = ModelCurvesState::default();
    let answer = drawn(&subject, &mut state);
    let set = answer.as_ref().as_ref().expect("the diode's curves solve");
    // The first bench of a diode is its forward curve, at the bench's
    // defaults, and the view drew what the service answers for that request.
    assert_eq!(set.fixture, Fixture::DiodeForward);
    let direct = rspice_simulation::model_curves::run(
        &CurveRequest {
            model: generic_diode(),
            fixture: Fixture::DiodeForward,
            biases: None,
            datasheet: None,
        },
        &rspice_core::NoAbort,
    )
    .expect("the service solves the same request");
    assert_eq!(set, &direct);
    assert!(
        set.panes[0].curves[0]
            .outcome
            .as_ref()
            .is_ok_and(|data| data.x.len() > 10)
    );
}

#[test]
fn cancelling_curves_answers_that_they_were_cancelled() {
    let ctx = egui::Context::default();
    let solving = Solving::start(
        CurveRequest {
            model: generic_diode(),
            fixture: Fixture::DiodeRecovery,
            biases: None,
            datasheet: None,
        },
        &ctx,
    );
    solving.cancel();
    let deadline = Instant::now() + Duration::from_secs(120);
    let answer = loop {
        if let Some(answer) = solving.take() {
            break answer;
        }
        assert!(
            Instant::now() < deadline,
            "the cancelled curves never answered"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(answer, Err(CurveRunError::Cancelled)),
        "{answer:?}"
    );
}

#[test]
fn bias_wells_read_back_the_curves_biases_they_were_filled_from() {
    let biases = Biases {
        temperatures: vec![-40.0, 25.0, 125.0],
        values: vec![
            BiasValue::Range {
                from: 0.0,
                to: 10.0,
            },
            BiasValue::Steps(vec![4.0, 6.0, 8.0, 10.0]),
        ],
    };
    let mut drafts = Drafts::default();
    let bench = ([7; 32], Fixture::MosOutput);
    drafts_filled(&mut drafts, bench, &biases);
    assert_eq!(drafts.read(Fixture::MosOutput), Ok(biases));
}

#[test]
fn a_curves_bias_well_that_is_not_a_number_is_refused_by_what_it_says() {
    let biases = Biases {
        temperatures: vec![25.0],
        values: vec![
            BiasValue::Range {
                from: 0.0,
                to: 10.0,
            },
            BiasValue::Steps(vec![4.0]),
        ],
    };
    let mut drafts = Drafts::default();
    drafts_filled(&mut drafts, ([1; 32], Fixture::MosOutput), &biases);
    drafts.set_well(1, "ten");
    assert_eq!(
        drafts.read(Fixture::MosOutput),
        Err("\u{201c}ten\u{201d} is not a number.".to_owned())
    );
}

fn drafts_filled(drafts: &mut Drafts, bench: BenchOf, biases: &Biases) {
    drafts.fill(bench, bench.1, Some(biases));
}

#[test]
fn curves_biases_are_written_with_spice_scale_letters() {
    assert_eq!(number(1.0e-3), "1m");
    assert_eq!(number(4.7e-6), "4.7u");
    assert_eq!(number(2.0e6), "2meg");
    assert_eq!(number(-2.5), "-2.5");
    assert_eq!(number(0.0), "0");
    assert_eq!(number(150.0), "150");
}

#[test]
fn an_op_amp_subcircuits_pins_name_its_curves_bench_terminals() {
    let ports = ["INP", "INM", "VCC", "VEE", "OUT"].map(str::to_owned);
    assert_eq!(
        op_amp_pins(&ports, None),
        Some(vec![
            Some(Terminal::NonInverting),
            Some(Terminal::Inverting),
            Some(Terminal::PositiveSupply),
            Some(Terminal::NegativeSupply),
            Some(Terminal::Output),
        ])
    );
    // A subcircuit whose pins name no op-amp has no curves bench.
    let ports = ["A", "B", "C"].map(str::to_owned);
    assert_eq!(op_amp_pins(&ports, None), None);
}

#[test]
fn a_loaded_librarys_part_is_measured_from_the_librarys_own_text() {
    let text = "* vendor diodes\n.model DVENDOR D(IS=2.5n N=1.75 RS=0.6 CJO=4p)\n\
                .model MPOWER VDMOS(VTO=3 KP=5)\n.model MPPOWER VDMOS(VTO=-3 KP=5 PCHAN=1)\n\
                .subckt OPV inp inm vcc vee out\nE1 out 0 inp inm 1e5\n.ends OPV\n";
    let mut manager = ModelLibraryManager::new();
    let name = manager
        .load_library_bytes("vendor.lib", text.as_bytes().to_vec(), None)
        .expect("the vendor file loads");
    let library = manager.get_library(&name).expect("the library is held");

    let reads = RunReads::default();
    let diode = curve_model_of_part(&reads, library, "DVENDOR", LibraryPartKind::Model)
        .expect("a diode card has a bench");
    assert_eq!(diode.device, CurveDevice::Diode);
    assert_eq!(diode.form, CurveModelForm::Card);
    let own = diode.own_library().expect("the diode's own library");
    assert_eq!(own.sources.len(), 1);
    assert!(own.sources[0].source.text().contains("DVENDOR"));

    // A power MOSFET's card states its channel as a flag.
    for (part, polarity) in [("MPOWER", Polarity::N), ("MPPOWER", Polarity::P)] {
        let mosfet = curve_model_of_part(&reads, library, part, LibraryPartKind::Model)
            .expect("a VDMOS card has a bench");
        assert_eq!(mosfet.device, CurveDevice::Mosfet(polarity), "{part}");
    }

    let op_amp = curve_model_of_part(&reads, library, "OPV", LibraryPartKind::Subcircuit)
        .expect("an op-amp subcircuit has a bench");
    assert_eq!(op_amp.device, CurveDevice::OpAmp);

    let refusal = curve_model_of_part(&reads, library, "NOPART", LibraryPartKind::Model)
        .expect_err("a part the library does not hold has no curves");
    assert!(refusal.why.contains("NOPART"), "{refusal:?}");
}

/// A vendor's power MOSFET written as a subcircuit, its pins numbered with
/// nothing saying which is which, is measured as a MOSFET on the pins its
/// MOSFET's leads reach through the package's resistances and inductances.
#[test]
fn a_power_mosfet_subcircuit_is_measured_as_a_mosfet() {
    let text = ".subckt FET 2 1 3\nLdrain 2 5 1n\nRdrain 5 16 4m\nRgate 1 6 1\n\
                Rsource 7 3 1m\nM1 16 6 7 7 inner W=1 L=1u\n.model inner NMOS(VTO=2 KP=5)\n\
                .ends FET\n";
    let mut manager = ModelLibraryManager::new();
    let name = manager
        .load_library_bytes("fet.lib", text.as_bytes().to_vec(), None)
        .expect("the vendor file loads");
    let library = manager.get_library(&name).expect("the library is held");

    let fet = curve_model_of_part(
        &RunReads::default(),
        library,
        "FET",
        LibraryPartKind::Subcircuit,
    )
    .expect("a power MOSFET subcircuit has a bench");
    assert_eq!(fet.device, CurveDevice::Mosfet(Polarity::N));
    assert_eq!(
        fet.form,
        CurveModelForm::Subcircuit {
            pins: vec![
                Some(Terminal::Drain),
                Some(Terminal::Gate),
                Some(Terminal::Source)
            ]
        }
    );
}

/// A fit measures a transistor at the size its curves are drawn at, so the
/// two agree about it.
#[test]
fn a_fit_measures_a_transistor_at_the_size_its_curves_have() {
    let ctx = egui::Context::default();
    let reads = RunReads::default();
    let mut state = ModelCurvesState::default();
    for (card, micrometres) in [
        (
            ".model M NMOS(LEVEL=1 LMIN=2u LMAX=4u WMIN=3u WMAX=9u)",
            Some((3.0, 2.0)),
        ),
        (".model M NMOS(LEVEL=1 W=20u L=5u)", Some((20.0, 5.0))),
        (".model M NMOS(LEVEL=14)", Some((5.0, 5.0))),
        (".model M VDMOS(VTO=3 KP=5)", None),
        (".model M D(IS=1n)", None),
    ] {
        let part = TextPart {
            edited: EditedText {
                library: None,
                part_id: "M",
                kind: LibraryPartKind::Model,
                site: None,
                saved: "",
                text: card,
            },
            fitting: false,
            datasheet: &[],
        };
        let drawn = part.subject(&ctx, &reads, &mut state);
        let drawn = drawn.expect("it is read").expect("it has a bench");
        let fitted = part.curve_model(&reads, &state).expect("it has a bench");
        let rounded = |metres: f64| (metres * 1e12).round() / 1e6;
        let size = drawn.size;
        let size = size.map(|size| (rounded(size.width), rounded(size.length)));
        assert_eq!(size, micrometres, "{card}");
        let placed = &drawn.model.instance_parameters;
        assert_eq!(placed.is_empty(), size.is_none(), "{card}");
        assert_eq!(&fitted.instance_parameters, placed, "{card}");
        state = ModelCurvesState::default();
    }
}

/// A foundry's diode: each corner reads the section of the same file that
/// holds the card, and the card reads a switch it does not set.
const KIT: &str = ".lib typical\n.lib 'kit.lib' diode_t\n.param dscale=1\n.endl typical\n\
                   .lib ss\n.lib 'kit.lib' diode_t\n.param dscale=0.5\n.endl ss\n\
                   .lib diode_t\n.model DKIT D(IS={is_kit*dscale} N=1.9)\n.endl diode_t\n";

/// A part's curves read what a run of the open test reads: the part's own
/// file under the section the test chooses, which reads the section holding
/// the card, then every other file the test reads, for the switches the
/// card names.
#[test]
fn a_parts_curves_read_what_a_run_of_the_open_test_reads() {
    let mut model = crate::workbench::app_state::Model::session_start();
    let manager = &mut model.model_library_manager;
    manager.clear();
    let kit = manager
        .load_library_bytes("kit.lib", KIT.as_bytes().to_vec(), None)
        .expect("the kit loads");
    let switches = manager
        .load_library_bytes("switches.lib", b".param is_kit=4.352n\n".to_vec(), None)
        .expect("a file of switches loads");
    model.sim_setup.model_file_choices = vec![crate::state::model_library::ModelFileChoice {
        file: kit.clone(),
        enabled: true,
        sections: vec!["ss".to_owned()],
    }];
    let reads = RunReads::of(&model);
    let library = model
        .model_library_manager
        .get_library(&kit)
        .expect("the kit is held");
    let diode = curve_model_of_part(&reads, library, "DKIT", LibraryPartKind::Model)
        .expect("the kit's diode has a bench");
    let read = diode
        .libraries
        .iter()
        .map(|library| (library.name.as_str(), library.sections.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        read,
        [
            (kit.as_str(), vec!["ss".to_owned()]),
            (switches.as_str(), Vec::new())
        ],
        "the kit under the section the test chooses, then the switches"
    );
    assert_eq!(diode.own, 0);
    let text = rspice_simulation::model_curves::model_text(&diode, &rspice_core::NoAbort)
        .expect("the files read together");
    assert!(text.contains(".param dscale=0.5"), "{text}");
    assert!(!text.contains(".param dscale=1"), "{text}");
    assert!(text.contains("is_kit=4.352n"), "{text}");

    // A test that leaves the switches out reads the kit alone.
    model
        .sim_setup
        .model_file_choices
        .push(crate::state::model_library::ModelFileChoice {
            file: switches.clone(),
            enabled: false,
            sections: Vec::new(),
        });
    let reads = RunReads::of(&model);
    let library = model
        .model_library_manager
        .get_library(&kit)
        .expect("the kit is held");
    let alone = curve_model_of_part(&reads, library, "DKIT", LibraryPartKind::Model)
        .expect("the kit's diode has a bench");
    assert_eq!(alone.libraries.len(), 1);
}

/// One transistor in two corners of a file, each corner setting the
/// parameter its card reads.
const CORNERS: &str = ".lib tt\n.param k=1\n.model N1 NMOS(VTO={0.7*k})\n.endl tt\n\
                       .lib ff\n.param k=2\n.model N1 NMOS(VTO={0.7*k})\n.endl ff\n";

/// A manager holding `text` as the model file `name`, and what it lists it by.
fn holding(name: &str, text: &str) -> (ModelLibraryManager, String) {
    let mut manager = ModelLibraryManager::new();
    let library = manager
        .load_library_bytes(name, text.as_bytes().to_vec(), None)
        .expect("the file loads");
    (manager, library)
}

#[test]
fn text_being_edited_is_drawn_in_the_section_it_was_opened_from() {
    let (manager, name) = holding("corners.lib", CORNERS);
    let library = manager.get_library(&name).expect("the library is held");
    let drawn = |section: &str, first_line: usize| {
        let site = rspice_model_library::ModelEditSite {
            member: library.source_closure[0].clone(),
            section: Some(section.to_owned()),
            first_line,
        };
        curve_model_of_text(
            &RunReads::default(),
            EditedText {
                library: Some(library),
                part_id: "N1",
                kind: LibraryPartKind::Model,
                site: Some(&site),
                saved: ".model N1 NMOS(VTO={0.7*k})",
                text: "* faster\n.model N1 NMOS(VTO={0.5*k})",
            },
        )
        .expect("the card has a bench")
    };
    for (section, first_line, other) in [("tt", 2, "ff"), ("ff", 6, "tt")] {
        let model = drawn(section, first_line);
        let own = model.own_library().expect("its own library");
        assert_eq!(own.sections, [section]);
        let text = own.sources[0].source.text();
        let corner = |name: &str| {
            let from = text.find(&format!(".lib {name}\n")).expect("the corner");
            &text[from..text.find(&format!(".endl {name}")).expect("its end")]
        };
        assert!(corner(section).contains("0.5*k"), "{text}");
        assert!(corner(other).contains("0.7*k"), "{text}");
    }
}

#[test]
fn the_text_being_edited_names_the_device_its_curves_measure() {
    let (manager, name) = holding("vendor.lib", ".param b=20\n.model OLD NPN(BF={b})\n");
    let library = manager.get_library(&name).expect("the library is held");
    let edited = EditedText {
        library: Some(library),
        part_id: "OLD",
        kind: LibraryPartKind::Model,
        site: None,
        saved: ".model OLD NPN(BF={b})",
        text: ".model NEW PNP(BF={b})",
    };
    let reads = RunReads::default();
    let model = curve_model_of_text(&reads, edited).expect("the card has a bench");
    assert_eq!(model.name, "NEW");
    assert_eq!(model.device, CurveDevice::Bipolar(Polarity::P));
    let own = model.own_library().expect("its own library");
    assert_eq!(
        **own.sources[0].source.text(),
        *".param b=20\n.model NEW PNP(BF={b})"
    );

    // The file was read again and no longer holds the text it was opened
    // with: what is drawn is neither, and the page says so.
    let lost = curve_model_of_text(
        &reads,
        EditedText {
            saved: ".model OLD NPN(BF=1)",
            ..edited
        },
    )
    .expect_err("the text has no place");
    assert!(lost.lost, "{lost:?}");
}
