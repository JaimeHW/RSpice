//! The size a transistor's curves are measured at.

use std::time::{Duration, Instant};

use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_simulation::model_curves::CurveModel;

use egui::accesskit::Role;

use crate::feature_tests::replay::Replay;

/// A transistor in two size bins, and one of a single card.
const CARDS: &str = "* A vendor's transistors.\n\
    .model nb.1 NMOS(LEVEL=1 VTO=0.7 KP=100u LMIN=1u LMAX=2u WMIN=1u WMAX=20u)\n\
    .model nb.2 NMOS(LEVEL=1 VTO=0.7 KP=100u LMIN=2u LMAX=4u WMIN=1u WMAX=20u)\n\
    .model nlone NMOS(LEVEL=1 VTO=0.7 KP=100u)\n";

/// The project with the vendor's file, on the Models page, and the file's
/// name.
fn models_page() -> (Replay, String) {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    let manager = &mut state.model.model_library_manager;
    manager.clear();
    let library = manager
        .load_library_bytes("vendor.lib", CARDS.as_bytes().to_vec(), None)
        .expect("the vendor's file loads");
    state.workbench.activate(Workspace::Models);
    (replay, library)
}

/// The model the page measures with `part` of `library` in hand, its curves
/// drawn.
fn measured(replay: &mut Replay, library: &str, part: &str) -> CurveModel {
    let index = replay.app.state.model.parts_index();
    let part = index.part_named(library, part).expect("the file lists it");
    replay.app.state.models.workspace.selected = Some(part.key.clone());
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        replay.frames(Vec::new());
        if !replay.app.state.models.curves_solving() {
            break;
        }
        assert!(Instant::now() < deadline, "the curves never came in");
        std::thread::sleep(Duration::from_millis(10));
    }
    let shown = replay.app.state.models.curve_model_shown();
    shown.expect("a part is shown").expect("it has a bench")
}

/// What the bench of `model` names, and the width and the length it gives
/// it, in micrometres.
fn placed(model: CurveModel) -> (String, f64, f64) {
    let mut sizes = model.instance_parameters.split(' ').map(|given| {
        let (_, metres) = given.split_once('=').expect("a name and a value");
        let metres = metres.parse::<f64>().expect("a number");
        (metres * 1e12).round() / 1e6
    });
    let mut next = || sizes.next().expect("a width and a length");
    (model.name, next(), next())
}

/// A transistor's curves are those of a part of the design that runs it,
/// where that gives a size in numbers that one of its bins is for; of the
/// least size its card is for before one does; and of the size an instance
/// that names none has where the card says none. One written in size bins is
/// measured by its own name, so it runs the bin its size falls in.
#[test]
fn a_transistors_curves_are_those_of_the_size_the_design_gives_it() {
    let (mut replay, library) = models_page();
    let lone = measured(&mut replay, &library, "nlone");
    assert_eq!(placed(lone), ("nlone".to_owned(), 100.0, 100.0));
    let binned = measured(&mut replay, &library, "nb");
    assert_eq!(placed(binned), ("nb".to_owned(), 1.0, 1.0));

    let document = replay.app.state.model.schematic.document_mut_for_test();
    document.components = ["W=5u L=9u", "W={wn} L=3u", "W=5u L=3u", "W=7u L=3u"]
        .into_iter()
        .zip(1..)
        .map(|(size, id)| {
            let mut part = Component::new(id, ComponentType::Nmos, Point::new(80 * id as i32, 0))
                .with_name_value(format!("M{id}"), "nb");
            part.params = format!("model_library={library} {size}");
            part
        })
        .collect();
    let used = measured(&mut replay, &library, "nb");
    assert_eq!(placed(used), ("nb".to_owned(), 5.0, 3.0));

    // Every one of the three is drawn, and a channel of the same width as
    // length carries what the other does, one of 5 to 3 as much more.
    let mut peaks = replay
        .app
        .state
        .models
        .curve_answers()
        .into_iter()
        .map(|answer| {
            let set = answer.expect("the curves solve");
            let data = set.panes[0].curves[0].outcome.as_ref();
            let data = data.expect("the first curve solves");
            data.y.iter().copied().fold(0.0, f64::max)
        })
        .collect::<Vec<_>>();
    peaks.sort_by(f64::total_cmp);
    let [least, same, most] = peaks[..] else {
        panic!("three sizes were drawn: {peaks:?}");
    };
    assert!((same / least - 1.0).abs() < 1e-6, "{peaks:?}");
    assert!((most / least - 5.0 / 3.0).abs() < 1e-6, "{peaks:?}");
}

/// The strip above the curves names the size and takes another, which is
/// kept as the reader moves between parts until they restore the defaults;
/// one no bin is for says so in place of the curves, and can still be
/// changed. Each number is an ordinary one or has a scale letter.
#[test]
fn the_size_is_set_above_the_curves() {
    let (mut replay, library) = models_page();
    measured(&mut replay, &library, "nb");
    let type_size = |replay: &mut Replay, well: &str, size: &str| {
        replay.click(well, Role::TextInput);
        replay.key(egui::Key::A, egui::Modifiers::COMMAND);
        replay.type_text(size);
        replay.key(egui::Key::Enter, egui::Modifiers::NONE);
        replay.frames(Vec::new());
    };
    let size = |replay: &mut Replay, part: &str| {
        let (_, width, length) = placed(measured(replay, &library, part));
        (width, length)
    };
    type_size(&mut replay, "Channel width", "0.01m");
    type_size(&mut replay, "Channel length", "2.5u");
    assert_eq!(size(&mut replay, "nb"), (10.0, 2.5));
    assert_eq!(size(&mut replay, "nlone"), (100.0, 100.0));
    assert_eq!(size(&mut replay, "nb"), (10.0, 2.5));

    type_size(&mut replay, "Channel length", "9u");
    assert_eq!(size(&mut replay, "nb"), (10.0, 9.0));
    let answers = replay.app.state.models.curve_answers();
    let refused = answers.iter().filter(|answer| {
        answer.as_ref().map_or(true, |set| {
            let mut curves = set.panes.iter().flat_map(|pane| &pane.curves);
            curves.any(|curve| curve.outcome.is_err())
        })
    });
    assert_eq!(refused.count(), 1, "no bin of it is 9 \u{b5}m long");
    type_size(&mut replay, "Channel length", "3u");
    assert_eq!(size(&mut replay, "nb"), (10.0, 3.0));

    replay.click("Restore defaults", Role::Button);
    assert_eq!(size(&mut replay, "nb"), (1.0, 1.0));
}
