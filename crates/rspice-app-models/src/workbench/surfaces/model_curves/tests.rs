//! The Curves view's behaviour: it draws what the service answers for its
//! request, a cancelled request says so, the bias strip reads back what it
//! was filled with, and a loaded library's parts are measured from the
//! library's own text.

use std::time::{Duration, Instant};

use rspice_core::library::GenericDeviceFamily;
use rspice_simulation::model_curves::{
    BiasValue, Biases, CurveDevice, CurveModel, CurveModelForm, CurveRequest, CurveRunError,
    Fixture, Polarity, Terminal,
};

use super::solving::Solving;
use super::strip::{Drafts, number};
use super::subject::op_amp_pins;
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
        let _ = ctx.run_ui(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show_model_curves(ui, subject, state));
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
    let subject = CurveSubject::new(generic_diode());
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

    let diode = curve_model_of_part(library, "DVENDOR", LibraryPartKind::Model)
        .expect("a diode card has a bench");
    assert_eq!(diode.device, CurveDevice::Diode);
    assert_eq!(diode.form, CurveModelForm::Card);
    assert_eq!(diode.sources.len(), 1);
    assert!(diode.sources[0].text.contains("DVENDOR"));

    // A power MOSFET's card states its channel as a flag.
    for (part, polarity) in [("MPOWER", Polarity::N), ("MPPOWER", Polarity::P)] {
        let mosfet = curve_model_of_part(library, part, LibraryPartKind::Model)
            .expect("a VDMOS card has a bench");
        assert_eq!(mosfet.device, CurveDevice::Mosfet(polarity), "{part}");
    }

    let op_amp = curve_model_of_part(library, "OPV", LibraryPartKind::Subcircuit)
        .expect("an op-amp subcircuit has a bench");
    assert_eq!(op_amp.device, CurveDevice::OpAmp);

    let refusal = curve_model_of_part(library, "NOPART", LibraryPartKind::Model)
        .expect_err("a part the library does not hold has no curves");
    assert!(refusal.0.contains("NOPART"), "{refusal:?}");
}
