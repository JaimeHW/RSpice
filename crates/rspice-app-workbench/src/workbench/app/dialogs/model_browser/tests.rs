//! The model browser against a library of discrete parts.
//!
//! Which cards an instance is offered is asked of the binding gate itself, so
//! these pins are written over cards read from card text, as a loaded
//! library's are, rather than over fixtures a type filter would also pass:
//! the bulk/SOI split is where the type filter this replaced offered rows the
//! commit then refused.

use super::*;
use crate::state::model_library::ModelLibrary;

/// Diodes of four kinds, bipolar transistors with and without self-heating,
/// and a bulk and a partially-depleted SOI MOSFET.
const DISCRETES: &str = "* discretes\n\
.model BAT54 D (IS=200n N=1.04 RS=2.1 CJO=10p M=0.33 BV=30 IBV=10u)\n\
.model BZX84C5V1 D (IS=10f N=1.2 RS=5 CJO=100p VJ=0.75 M=0.33 BV=5.1 IBV=1m)\n\
.model D1N4148 D (IS=2.52n N=1.752 RS=0.568 CJO=4p M=0.4 TT=20n BV=100 IBV=100u)\n\
.model LED_RED D (IS=1e-18 N=2 RS=2 CJO=20p BV=5 IBV=10u)\n\
.model Q2N2222 NPN (IS=14.34f BF=255.9 VAF=74.03)\n\
.model Q2N3904 NPN (IS=6.734f BF=416.4 VAF=74.03)\n\
.model Q2N3906 PNP (IS=1.41f BF=180.7 VAF=18.7)\n\
.model QNPN_THERMAL NPN (LEVEL=4 IS=1e-16 RTH=300)\n\
.model QPNP_THERMAL PNP (LEVEL=4 IS=1e-16 RTH=300)\n\
.model CD4007_N NMOS (LEVEL=1 VTO=1.5 KP=110u LAMBDA=0.02)\n\
.model NSOI_PD NMOS (LEVEL=57 RBODY=1)\n";

/// A catalog holding the discrete parts, as the one library `Discretes`.
fn discretes() -> ModelLibraryManager {
    let parsed = rspice_core::library::LibParser::new(".").parse_string(DISCRETES);
    let mut library = ModelLibrary::new("Discretes");
    for model in &parsed.top_level_models {
        let mut card = DeviceModel::from_parsed(model, std::path::Path::new("discretes.lib"), None);
        card.file_path = None;
        library.add_model(card);
    }
    let mut manager = ModelLibraryManager::default();
    manager.add_library(library);
    manager
}

fn target(kind: ComponentType, model: Option<&str>, library: Option<&str>) -> ModelTarget {
    ModelTarget {
        reference: "D1".to_owned(),
        kind,
        current: model.map(|model| (model.to_owned(), library.map(str::to_owned))),
        geometry: InstanceGeometry::default(),
    }
}

fn listed(groups: &[Group<'_>]) -> Vec<String> {
    groups
        .iter()
        .flat_map(|group| &group.rows)
        .map(|row| format!("{}/{}", row.library.name, row.entry.name()))
        .collect()
}

/// `L × W` in metres.
fn sized(length: f64, width: f64) -> InstanceGeometry {
    InstanceGeometry {
        length: Some(length),
        width: Some(width),
    }
}

/// A second library that defines one of the discrete diodes under the same
/// name.
fn vendor_diode() -> ModelLibrary {
    let mut library = ModelLibrary::new("Vendor discretes");
    let mut diode = DeviceModel::new("D1N4148", ModelType::Diode);
    diode.spice_type = Some("D".to_owned());
    diode.add_parameter("is", 2.5e-9);
    library.add_model(diode);
    library
}

fn key(library: &str, model: &str) -> ModelKey {
    ModelKey {
        library: library.to_owned(),
        model: model.to_owned(),
    }
}

/// A diode is offered diode cards and nothing else, through the binding
/// gate's own rule rather than a type filter beside it.
#[test]
fn an_instance_is_offered_only_the_cards_it_can_run() {
    let manager = discretes();
    let diode = catalog(
        &manager,
        TestReads::default(),
        Some(&target(ComponentType::Diode, None, None)),
        "",
    );
    assert_eq!(
        listed(&diode),
        [
            "Discretes/BAT54",
            "Discretes/BZX84C5V1",
            "Discretes/D1N4148",
            "Discretes/LED_RED"
        ]
    );
}

/// The type filter this replaced offered an SOI device every bulk NMOS card,
/// all of which the commit then refused.
#[test]
fn bulk_and_soi_mosfets_are_offered_disjoint_cards() {
    let manager = discretes();
    let bulk = catalog(
        &manager,
        TestReads::default(),
        Some(&target(ComponentType::Nmos, None, None)),
        "",
    );
    let soi = catalog(
        &manager,
        TestReads::default(),
        Some(&target(ComponentType::NmosSoi, None, None)),
        "",
    );
    assert_eq!(listed(&bulk), ["Discretes/CD4007_N"]);
    assert_eq!(listed(&soi), ["Discretes/NSOI_PD"]);
}

#[test]
fn the_browser_without_an_instance_lists_every_loaded_card() {
    let manager = discretes();
    let all = catalog(&manager, TestReads::default(), None, "");
    assert_eq!(listed(&all).len(), manager.total_model_count());
}

/// Every word narrows, across the name, the family and the library.
#[test]
fn each_filter_word_narrows_the_list() {
    let manager = discretes();
    assert_eq!(
        listed(&catalog(&manager, TestReads::default(), None, "bzx")),
        ["Discretes/BZX84C5V1"]
    );
    assert_eq!(
        listed(&catalog(
            &manager,
            TestReads::default(),
            None,
            "discretes npn"
        ))
        .len(),
        3
    );
    assert_eq!(
        listed(&catalog(
            &manager,
            TestReads::default(),
            None,
            "pnp thermal"
        )),
        ["Discretes/QPNP_THERMAL"]
    );
    assert!(
        catalog(
            &manager,
            TestReads::default(),
            None,
            "npn nothing-like-this"
        )
        .is_empty()
    );
}

#[test]
fn names_sort_the_way_a_designer_counts() {
    let mut names = vec!["nch.10", "nch.2", "NCH.1", "Q2N3904", "q2n2222"];
    names.sort_by(|left, right| natural_cmp(left, right));
    assert_eq!(names, ["NCH.1", "nch.2", "nch.10", "q2n2222", "Q2N3904"]);
}

/// A name two libraries define is listed under both, and either copy can be
/// bound: the instance names the library it is bound from. An instance that
/// names only the model runs the copy the lookup order finds first.
#[test]
fn a_name_two_libraries_define_can_be_bound_from_either() {
    let mut manager = discretes();
    manager.add_library(vendor_diode());
    let diode = target(ComponentType::Diode, Some("D1N4148"), None);

    let rows: Vec<(String, bool)> =
        catalog(&manager, TestReads::default(), Some(&diode), "d1n4148")
            .iter()
            .flat_map(|group| &group.rows)
            .map(|row| (row.library.name.clone(), row.current))
            .collect();
    assert_eq!(
        rows,
        [
            ("Discretes".to_owned(), true),
            ("Vendor discretes".to_owned(), false),
        ]
    );
}

/// Each `D1N4148` row: its library, whether the test leaves the library out,
/// whether the instance runs the row and whether it names a copy it does not
/// run.
fn d1n4148_rows(
    manager: &ModelLibraryManager,
    reads: TestReads<'_>,
    diode: &ModelTarget,
) -> Vec<(String, bool, bool, bool)> {
    catalog(manager, reads, Some(diode), "d1n4148")
        .iter()
        .flat_map(|group| {
            group.rows.iter().map(|row| {
                (
                    row.library.name.clone(),
                    group.left_out,
                    row.current,
                    row.named,
                )
            })
        })
        .collect()
}

/// An instance runs the copy of the file it names, though another file comes
/// first. When the test leaves that file out, it serves nothing: the
/// instance runs the first copy the test reads, its own copy says it is
/// named, its library says the test leaves it out, and the footer says
/// which copy runs.
#[test]
fn a_named_copy_runs_unless_the_test_leaves_its_file_out() {
    let mut manager = discretes();
    manager.add_library(vendor_diode());
    let diode = target(
        ComponentType::Diode,
        Some("D1N4148"),
        Some("Vendor discretes"),
    );
    assert_eq!(
        d1n4148_rows(&manager, TestReads::default(), &diode),
        [
            ("Discretes".to_owned(), false, false, false),
            ("Vendor discretes".to_owned(), false, true, false),
        ]
    );

    let choices = [ModelFileChoice {
        file: "Vendor discretes".to_owned(),
        enabled: false,
        sections: Vec::new(),
    }];
    let reads = TestReads {
        choices: &choices,
        named: None,
        rows: None,
    };
    assert_eq!(
        d1n4148_rows(&manager, reads, &diode),
        [
            ("Discretes".to_owned(), false, true, false),
            ("Vendor discretes".to_owned(), true, false, true),
        ]
    );
    let vendor = manager.get_library("Vendor discretes").expect("vendor");
    let card = Entry::Card(vendor.get_model("D1N4148").expect("card"));
    let status = footer(
        &manager,
        reads,
        Some(&diode),
        Some((vendor, &card)),
        &[],
        "",
    );
    assert!(!status.can_select);
    assert_eq!(status.tone, DialogHintTone::Warn);
    assert_eq!(
        status.hint,
        "D1 names D1N4148 from Vendor discretes, which this test leaves out, so it runs \
         D1N4148 from Discretes"
    );
}

/// An instance naming only the model runs the copy of the file another part
/// names for it, as a run does: it reads one definition of each name.
#[test]
fn a_typed_model_runs_the_copy_another_part_names() {
    let mut manager = discretes();
    manager.add_library(vendor_diode());
    let typed = target(ComponentType::Diode, Some("D1N4148"), None);
    let named = NamedModelSources::from([(
        (DefinitionKind::Model, "d1n4148".to_owned()),
        "Vendor discretes".to_owned(),
    )]);
    let reads = TestReads {
        choices: &[],
        named: Some(&named),
        rows: None,
    };
    assert_eq!(
        d1n4148_rows(&manager, reads, &typed),
        [
            ("Discretes".to_owned(), false, false, false),
            ("Vendor discretes".to_owned(), false, true, false),
        ]
    );
}

/// The arrow keys walk every row, a second library's copy of a name included.
#[test]
fn the_arrow_keys_walk_every_row() {
    let mut manager = discretes();
    manager.add_library(vendor_diode());
    let groups = catalog(
        &manager,
        TestReads::default(),
        Some(&target(ComponentType::Diode, None, None)),
        "",
    );
    let first = stepped(&groups, None, 1).expect("a first row");
    assert_eq!(first, key("Discretes", "BAT54"));
    let next = stepped(&groups, Some(&first), 1).expect("a second row");
    assert_eq!(next, key("Discretes", "BZX84C5V1"));
    let last = stepped(&groups, Some(&first), 100).expect("a last row");
    assert_eq!(last, key("Vendor discretes", "D1N4148"));
    assert_eq!(stepped(&groups, Some(&last), 1), Some(last.clone()));
    assert_eq!(stepped(&groups, Some(&last), -100), Some(first));
}

#[test]
fn a_rows_figures_lead_with_what_tells_two_cards_of_its_family_apart() {
    let manager = discretes();
    let library = manager.get_library("Discretes").expect("discretes");
    let zener = library.get_model("BZX84C5V1").expect("zener");
    let row = Entry::Card(zener);
    assert_eq!(meta_line(&row, false), ["IS 10f", "N 1.2", "BV 5.1"]);
    assert_eq!(meta_line(&row, true)[0], "Diode");

    let names: Vec<String> = parameters(zener)
        .into_iter()
        .map(|parameter| parameter.name)
        .collect();
    assert_eq!(&names[..5], ["IS", "N", "BV", "RS", "CJO"]);
    assert_eq!(names.len(), zener.parameters.len());

    let bjt = library.get_model("QNPN_THERMAL").expect("thermal npn");
    assert!(
        parameters(bjt)
            .iter()
            .all(|parameter| parameter.name != "LEVEL"),
        "the identity line states the level, so the grid does not"
    );
    assert_eq!(level_label(bjt).as_deref(), Some("VBIC"));
}

/// A value past the engineering ladder is an exponent, not a pile of digits
/// in front of the top prefix.
#[test]
fn a_value_past_the_ladder_is_spelled_as_an_exponent() {
    assert_eq!(spelled(1.7e17), "1.7e17");
    assert_eq!(spelled(2.29e-18), "2.29e-18");
    assert_eq!(spelled(1.12e5), "112k");
    assert_eq!(spelled(-0.0234), "-23.4m");
}

fn kit_manager() -> ModelLibraryManager {
    let mut manager = discretes();
    manager.add_library(foundry_kit());
    manager
}

fn family_row<'a>(groups: &'a [Group<'a>], name: &str) -> &'a Row<'a> {
    groups
        .iter()
        .flat_map(|group| &group.rows)
        .find(|row| row.entry.name() == name)
        .expect("listed row")
}

/// A kit's bins are one row named for their family, beside the kit's cards
/// that are no bin, and a lone numbered card is a family of one. A bin's own
/// name still finds its family.
#[test]
fn a_binned_family_is_one_row_named_for_the_family() {
    let manager = kit_manager();
    let nmos = target(ComponentType::Nmos, None, None);
    let rows = catalog(&manager, TestReads::default(), Some(&nmos), "");
    assert_eq!(
        listed(&rows),
        ["Discretes/CD4007_N", "gpdk090/nch", "gpdk090/nch_25"]
    );
    assert_eq!(
        family_row(&rows, "nch").meta,
        [
            "BSIM4 4.5",
            "12 bins",
            "L 100nm\u{2013}20µm",
            "W 120nm\u{2013}100µm"
        ]
    );
    assert_eq!(
        listed(&catalog(
            &manager,
            TestReads::default(),
            Some(&nmos),
            "nch.11"
        )),
        ["gpdk090/nch"]
    );
    let pmos = catalog(
        &manager,
        TestReads::default(),
        Some(&target(ComponentType::Pmos, None, None)),
        "gpdk",
    );
    assert_eq!(listed(&pmos), ["gpdk090/pch"]);
    assert_eq!(family_row(&pmos, "pch").meta[1], "1 bin");
}

#[test]
fn a_bin_window_reads_its_unit_once() {
    assert_eq!(window_label(Some(0.1e-6), Some(0.5e-6)), "100\u{2013}500nm");
    assert_eq!(window_label(Some(0.5e-6), Some(2e-6)), "500nm\u{2013}2µm");
    assert_eq!(window_label(Some(1e-6), None), "min 1µm");
    assert_eq!(window_label(None, None), "\u{2014}");
}

/// Opened on an instance pinned to one bin, the browser picks its family and
/// says which bin the instance's size runs; Select binds the family's name.
#[test]
fn a_pinned_bin_is_replaced_by_its_family_and_the_size_names_the_bin() {
    let ctx = Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let manager = kit_manager();
    let mut state = ModelBrowserState::default();
    state.open_for_instance(
        "M3",
        ComponentType::Nmos,
        Some("nch.2".to_owned()),
        Some("gpdk090".to_owned()),
        sized(1e-6, 5e-6),
    );
    let _ = frame(&ctx, &mut state, &manager, Vec::new());
    assert_eq!(state.pick, Some(key("gpdk090", "nch")));

    let target = state.target.clone().expect("target");
    let library = manager.get_library("gpdk090").expect("kit");
    let family = entry(library, "nch").expect("family");
    let status = footer(
        &manager,
        TestReads::default(),
        Some(&target),
        Some((library, &family)),
        &[],
        "",
    );
    assert!(status.can_select);
    assert!(matches!(status.tone, DialogHintTone::Neutral));
    // L 1µm falls in the second L window and W 5µm in the second W window.
    assert_eq!(
        status.hint,
        "Replaces nch.2 on M3 with nch from gpdk090; its L and W run nch.5"
    );
    assert_eq!(family.card(target.geometry).name, "nch.5");

    let mut result = ModelBrowserResult::None;
    for _ in 0..3 {
        result = frame(&ctx, &mut state, &manager, vec![press(Key::Enter)]);
        if result != ModelBrowserResult::None {
            break;
        }
    }
    assert_eq!(
        result,
        ModelBrowserResult::Selected {
            library: "gpdk090".to_owned(),
            model: "nch".to_owned(),
        }
    );
}

/// A size no bin holds is what the simulator refuses, at the run: the footer
/// says so, in the warning tone, and Select still binds the family, since the
/// size is what has to change. The sheet falls back to the first bin.
#[test]
fn a_size_no_bin_holds_is_warned_of_before_the_run_refuses_it() {
    let manager = kit_manager();
    let library = manager.get_library("gpdk090").expect("kit");
    let family = entry(library, "nch").expect("family");
    let mut uncovered = target(ComponentType::Nmos, Some("nch"), Some("gpdk090"));
    uncovered.reference = "M3".to_owned();
    uncovered.geometry = sized(25e-6, 5e-6);
    let status = footer(
        &manager,
        TestReads::default(),
        Some(&uncovered),
        Some((library, &family)),
        &[],
        "",
    );
    assert!(matches!(status.tone, DialogHintTone::Warn));
    assert_eq!(
        status.hint,
        "M3 already uses nch; no nch bin holds L 25µm, W 5µm, so a run refuses M3"
    );
    assert_eq!(family.card(uncovered.geometry).name, "nch.1");

    uncovered.current = None;
    let status = footer(
        &manager,
        TestReads::default(),
        Some(&uncovered),
        Some((library, &family)),
        &[],
        "",
    );
    assert!(status.can_select);
    assert!(
        status
            .hint
            .starts_with("Binds nch from gpdk090 to M3; no nch bin")
    );
}

/// A family is a name as a card is: a second library's card of that name is
/// listed beside it, and an instance naming only `nch` runs the first.
#[test]
fn a_family_another_library_names_as_a_card_is_listed_beside_it() {
    let mut manager = kit_manager();
    let mut vendor = ModelLibrary::new("vendor");
    let mut card = DeviceModel::new("nch", ModelType::Nmos).with_level(ModelLevel::Bsim4);
    card.spice_type = Some("NMOS".to_owned());
    vendor.add_model(card);
    manager.add_library(vendor);
    let nmos = target(ComponentType::Nmos, Some("nch"), None);
    let rows = catalog(&manager, TestReads::default(), Some(&nmos), "nch")
        .iter()
        .flat_map(|group| &group.rows)
        .filter(|row| row.entry.name() == "nch")
        .map(|row| (row.library.name.clone(), row.current))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [("gpdk090".to_owned(), true), ("vendor".to_owned(), false)]
    );
}

fn press(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn frame(
    ctx: &Context,
    state: &mut ModelBrowserState,
    manager: &ModelLibraryManager,
    events: Vec<egui::Event>,
) -> ModelBrowserResult {
    let mut result = ModelBrowserResult::None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            vec2(1_100.0, 850.0),
        )),
        events,
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| {
        result = render_model_browser(ui.ctx(), state, manager, TestReads::default());
    });
    result
}

/// Opening picks the model the instance runs, which Select would not change;
/// moving the pick says what Select will do and binds it.
#[test]
fn the_pick_opens_on_the_model_in_use_and_select_binds_a_different_one() {
    let ctx = Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let manager = discretes();
    let mut state = ModelBrowserState::default();
    state.open_for_instance(
        "D1",
        ComponentType::Diode,
        Some("D1N4148".to_owned()),
        Some("Discretes".to_owned()),
        InstanceGeometry::default(),
    );

    assert_eq!(
        frame(&ctx, &mut state, &manager, Vec::new()),
        ModelBrowserResult::None
    );
    assert_eq!(state.pick, Some(key("Discretes", "D1N4148")));
    let target = state.target.clone().expect("target");
    let library = manager.get_library("Discretes").expect("discretes");
    let card = |name: &str| Entry::Card(library.get_model(name).expect("card"));
    let unchanged = footer(
        &manager,
        TestReads::default(),
        Some(&target),
        Some((library, &card("D1N4148"))),
        &[],
        "",
    );
    assert!(!unchanged.can_select);
    assert_eq!(unchanged.hint, "D1 already uses D1N4148");

    let _ = frame(&ctx, &mut state, &manager, vec![press(Key::ArrowDown)]);
    assert_eq!(state.pick, Some(key("Discretes", "LED_RED")));
    let changed = footer(
        &manager,
        TestReads::default(),
        Some(&target),
        Some((library, &card("LED_RED"))),
        &[],
        "",
    );
    assert!(changed.can_select);
    assert_eq!(
        changed.hint,
        "Replaces D1N4148 on D1 with LED_RED from Discretes"
    );

    let mut result = ModelBrowserResult::None;
    for _ in 0..3 {
        result = frame(&ctx, &mut state, &manager, vec![press(Key::Enter)]);
        if result != ModelBrowserResult::None {
            break;
        }
    }
    assert_eq!(
        result,
        ModelBrowserResult::Selected {
            library: "Discretes".to_owned(),
            model: "LED_RED".to_owned(),
        }
    );
    assert!(!state.open);
}

/// Typing goes to the filter wherever focus is, and Escape cancels the browser
/// as it cancels every dialog, filter or no filter.
#[test]
fn typing_narrows_and_escape_cancels() {
    let ctx = Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let manager = discretes();
    let mut state = ModelBrowserState::default();
    state.open_for_instance(
        "D1",
        ComponentType::Diode,
        None,
        None,
        InstanceGeometry::default(),
    );
    let _ = frame(&ctx, &mut state, &manager, Vec::new());
    let _ = frame(
        &ctx,
        &mut state,
        &manager,
        vec![egui::Event::Text("zen".to_owned())],
    );
    assert_eq!(state.filter, "zen");

    let mut result = ModelBrowserResult::None;
    for events in [vec![press(Key::Escape)], Vec::new(), Vec::new()] {
        result = frame(&ctx, &mut state, &manager, events);
        if result != ModelBrowserResult::None {
            break;
        }
    }
    assert_eq!(result, ModelBrowserResult::Cancelled);
    assert!(!state.open);
}

/// The L and W windows of the foundry kit's twelve `nch` bins, in metres: a
/// four-by-three grid, numbered across W within each L.
const KIT_LENGTHS: [(f64, f64); 4] = [
    (0.1e-6, 0.5e-6),
    (0.5e-6, 2e-6),
    (2e-6, 10e-6),
    (10e-6, 20e-6),
];
const KIT_WIDTHS: [(f64, f64); 3] = [(0.12e-6, 1e-6), (1e-6, 10e-6), (10e-6, 100e-6)];

/// A library shaped like a foundry kit: a twelve-bin BSIM4 family with a full
/// parameter set, an unbinned thick-oxide card, and a PMOS family of one.
fn foundry_kit() -> ModelLibrary {
    let mut library = ModelLibrary::new("gpdk090");
    let windows = KIT_LENGTHS
        .iter()
        .flat_map(|length| KIT_WIDTHS.iter().map(move |width| (*length, *width)));
    for (index, ((l_min, l_max), (w_min, w_max))) in windows.enumerate() {
        let bin = index + 1;
        let mut card = DeviceModel::new(format!("nch.{bin}"), ModelType::Nmos)
            .with_level(ModelLevel::Bsim4)
            .with_geometry(l_min, l_max, w_min, w_max);
        card.spice_type = Some("NMOS".to_owned());
        card.spice_level = Some(54);
        card.model_version = Some(4.5);
        card.description = "1.2 V core NMOS, standard threshold".to_owned();
        card.file_path = Some(std::path::PathBuf::from(
            "C:/pdk/gpdk090/models/spectre/gpdk090.scs",
        ));
        card.source_line = Some(118 + 96 * bin);
        card.add_parameter("vth0", 0.3923 + 0.004 * bin as f64);
        for (name, value) in [
            ("toxe", 2.05e-9),
            ("u0", 0.0352),
            ("k1", 0.4421),
            ("k2", -0.0234),
            ("dvt0", 2.21),
            ("dvt1", 0.53),
            ("vsat", 1.12e5),
            ("ua", -1.31e-9),
            ("ub", 2.29e-18),
            ("uc", 7.4e-11),
            ("rdsw", 150.0),
            ("pclm", 1.23),
            ("pdiblc1", 0.39),
            ("pdiblc2", 8.6e-3),
            ("eta0", 0.08),
            ("nfactor", 1.35),
            ("cgso", 2.1e-10),
            ("cgdo", 2.1e-10),
            ("cj", 1.03e-3),
            ("cjsw", 1.3e-10),
            ("mj", 0.38),
            ("xj", 1.5e-7),
            ("ndep", 1.7e17),
            ("lint", 6.5e-9),
            ("wint", 5e-9),
            ("level", 54.0),
            ("version", 4.5),
        ] {
            card.add_parameter(name, value);
        }
        library.add_model(card);
    }
    let mut thick = DeviceModel::new("nch_25", ModelType::Nmos)
        .with_level(ModelLevel::Bsim4)
        .with_geometry(0.28e-6, 20e-6, 0.4e-6, 100e-6);
    thick.spice_type = Some("NMOS".to_owned());
    thick.description = "2.5 V thick-oxide I/O NMOS".to_owned();
    thick.add_parameter("vth0", 0.52);
    thick.add_parameter("toxe", 5.4e-9);
    library.add_model(thick);
    let mut pmos = DeviceModel::new("pch.1", ModelType::Pmos).with_level(ModelLevel::Bsim4);
    pmos.spice_type = Some("PMOS".to_owned());
    pmos.add_parameter("vth0", -0.37);
    library.add_model(pmos);
    library
}
