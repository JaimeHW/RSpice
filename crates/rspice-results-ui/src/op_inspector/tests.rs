use super::*;
use rspice_results::engine_evidence::{ModuleOpQuantity, ModuleOpReport};
use rspice_ui_kit::raster::HeadlessContext as _;

fn node(name: &str, value: f64) -> OperatingPointValue {
    OperatingPointValue {
        name: name.to_owned(),
        value,
        unit: "V".to_owned(),
    }
}

fn device(
    name: &str,
    family: &'static str,
    region: Option<&'static str>,
    params: Vec<(&'static str, f64)>,
) -> DeviceOpEntry {
    DeviceOpEntry {
        name: name.to_owned(),
        device_kind: family,
        region,
        params,
        module: None,
    }
}

fn module_device(name: &str, module: &str, quantities: Vec<(&str, f64, &str)>) -> DeviceOpEntry {
    DeviceOpEntry {
        name: name.to_owned(),
        device_kind: "VERILOGA",
        region: None,
        params: Vec::new(),
        module: Some(ModuleOpReport {
            module: module.to_owned(),
            quantities: quantities
                .into_iter()
                .map(|(name, value, units)| ModuleOpQuantity {
                    name: name.to_owned(),
                    value,
                    units: units.to_owned(),
                    description: String::new(),
                    port: None,
                })
                .collect(),
        }),
    }
}

fn plan_with<'a>(
    filter: &'a str,
    sort: &'a OpSort,
    collapsed: &'a BTreeSet<String>,
    dc: Option<&DcOpResult>,
    devices: Option<&DeviceOpReport>,
) -> OpPlan {
    OpPlan::new(
        OpControls {
            filter,
            sort,
            collapsed,
            significant_digits: 6,
        },
        dc,
        devices,
        None,
    )
}

fn plan_of(dc: Option<&DcOpResult>, devices: Option<&DeviceOpReport>) -> OpPlan {
    plan_with("", &OpSort::new(), &BTreeSet::new(), dc, devices)
}

/// Render this same report against either version of the unit vocabulary.
#[test]
#[ignore = "writes the converter operating-point sheet to RSPICE_REVIEW_DIR"]
fn capture_converter_operating_point_units() {
    let folder =
        std::path::PathBuf::from(std::env::var_os("RSPICE_REVIEW_DIR").expect("review folder"));
    let report = DeviceOpReport {
        entries: vec![
            device(
                "A1",
                "adc",
                None,
                vec![("code", 128.), ("ovr", 0.), ("in", 1.25)],
            ),
            device(
                "A2",
                "adc",
                None,
                vec![("code", 255.), ("ovr", 1.), ("in", 2.75)],
            ),
            device("A3", "dac", None, vec![("code", 64.), ("out", 0.625)]),
            device("A4", "dac", None, vec![("code", 128.), ("iout", 0.002)]),
        ],
    };
    let plan = plan_of(None, Some(&report));
    let view = OpView {
        evidence: &evidence(),
        dc: None,
        devices: Some(&report),
        selection: None,
        mapping: &Mapped {
            node: false,
            device: None,
        },
        failure_site: None,
    };
    let size = egui::vec2(540., 296.);
    let canvas = rspice_ui_kit::raster::render(size, |ui, _| {
        let _ = show(ui, Some(&plan), &view);
    });
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("converter-units.png"),
        canvas.png(size.y as usize),
    )
    .unwrap();
}

fn titles(plan: &OpPlan) -> Vec<&str> {
    plan.sections
        .iter()
        .map(|section| section.title.as_str())
        .collect()
}

fn section_names(plan: &OpPlan, title: &str, names: impl Fn(usize) -> String) -> Vec<String> {
    let wanted = plan
        .sections
        .iter()
        .position(|section| section.title == title)
        .unwrap_or_else(|| panic!("no section {title}"));
    plan.rows
        .iter()
        .filter_map(|row| match *row {
            PlanRow::Value { section, index } if section == wanted => Some(names(index)),
            _ => None,
        })
        .collect()
}

fn labels(plan: &OpPlan, title: &str) -> Vec<String> {
    plan.sections
        .iter()
        .find(|section| section.title == title)
        .map(|section| {
            section
                .columns
                .iter()
                .map(|column| column.label.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_name_reads_as_its_path_and_leaf_relative_to_the_root() {
    for (name, parent, leaf) in [
        ("V(out)", "", "out"),
        ("0", "", "0"),
        ("V(X1.mid)", "X1.", "mid"),
        ("V(/X1/n)", "X1.", "n"),
        ("XAFE.M1", "XAFE.", "M1"),
        ("XA.XB.M1", "XA.XB.", "M1"),
        ("I(V1)", "", "V1"),
        ("I(x1.v2)", "x1.", "v2"),
        ("v1#branch", "", "v1"),
    ] {
        assert_eq!(
            name_parts(name),
            (parent.to_owned(), leaf.to_owned()),
            "{name}"
        );
    }
}

#[test]
fn names_count_like_a_designer_and_the_top_level_comes_first() {
    let dc = DcOpResult {
        node_voltages: [
            "V(x1.a)",
            "V(M10)",
            "V(M2)",
            "V(x1.b2)",
            "V(x1.b10)",
            "V(a)",
        ]
        .into_iter()
        .map(|name| node(name, 1.0))
        .collect(),
        ..DcOpResult::default()
    };
    let plan = plan_of(Some(&dc), None);
    assert_eq!(
        section_names(&plan, "Node voltages", |index| dc.node_voltages[index]
            .name
            .clone()),
        [
            "V(a)",
            "V(M2)",
            "V(M10)",
            "V(x1.a)",
            "V(x1.b2)",
            "V(x1.b10)"
        ]
    );
}

#[test]
fn the_sheet_lists_nodes_then_branches_then_families_in_their_order() {
    let dc = DcOpResult {
        node_voltages: vec![node("V(a)", 1.0)],
        branch_currents: vec![node("I(V1)", 1.0e-3)],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![
            device("X1", "zeta_amp", None, vec![("iout", 1.0)]),
            device("D1", "DIODE", None, vec![("vd", 0.7)]),
            device("J1", "JFET", None, vec![("id", 1.0)]),
            device("Q1", "BJT", None, vec![("ic", 1.0)]),
            device("M1", "MOSFET", Some("saturation"), vec![("id", 1.0)]),
            device("X2", "alpha_amp", None, vec![("iout", 1.0)]),
        ],
    };
    assert_eq!(
        titles(&plan_of(Some(&dc), Some(&report))),
        [
            "Node voltages",
            "Branch currents",
            "MOSFET",
            "BJT",
            "Diode",
            "alpha_amp",
            "JFET",
            "zeta_amp",
        ]
    );
}

#[test]
fn a_family_shows_only_its_own_quantities() {
    let report = DeviceOpReport {
        entries: vec![
            device(
                "D1",
                "DIODE",
                None,
                vec![("vd", 0.7), ("id", 1.0e-3), ("temp", 27.0)],
            ),
            device(
                "X1",
                "vamp",
                None,
                vec![("iinp", 1.0), ("iinn", 1.0), ("ignd", 1.0), ("iout", 1.0)],
            ),
            device(
                "M1",
                "MOSFET",
                Some("saturation"),
                vec![("gm", 1.0), ("vgs", 1.1)],
            ),
        ],
    };
    let plan = plan_of(None, Some(&report));
    assert_eq!(labels(&plan, "Diode"), ["vd", "id", "temp"]);
    assert_eq!(labels(&plan, "vamp"), ["iinp", "iinn", "ignd", "iout"]);
    assert_eq!(labels(&plan, "MOSFET"), ["vgs", "gm"]);
}

#[test]
fn a_region_column_appears_only_where_a_row_has_one() {
    let report = DeviceOpReport {
        entries: vec![
            device("M1", "MOSFET", Some("saturation"), vec![("gm", 1.0)]),
            device("Q1", "BJT", None, vec![("ic", 1.0)]),
        ],
    };
    let plan = plan_of(None, Some(&report));
    let family = |title: &str| {
        plan.sections
            .iter()
            .find(|section| section.title == title)
            .expect("the family has a section")
    };
    assert!(family("MOSFET").region);
    assert!(!family("BJT").region);
    // One grid for the sheet: the BJT section leaves the region column
    // blank, so its first value stands under the MOSFET's first value.
    assert!(plan.region_slot);
    assert_eq!(plan.slots(family("MOSFET")), 2);
    assert_eq!(plan.slots(family("BJT")), 2);
}

#[test]
fn sorting_one_family_leaves_the_others_and_the_columns_alone() {
    let report = DeviceOpReport {
        entries: vec![
            device(
                "M1",
                "MOSFET",
                Some("cutoff"),
                vec![("gm", 1.0e-3), ("vgs", 0.1)],
            ),
            device("M2", "MOSFET", Some("saturation"), vec![("gm", 3.0e-3)]),
            device("Q2", "BJT", None, vec![("ic", 1.0e-3)]),
            device("Q1", "BJT", None, vec![("ic", 2.0e-3)]),
        ],
    };
    let name = |index: usize| report.entries[index].name.clone();
    let mut sort = OpSort::new();
    sort.insert("MOSFET".to_owned(), ("gm".to_owned(), false));
    let collapsed = BTreeSet::new();
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert_eq!(section_names(&plan, "MOSFET", name), ["M2", "M1"]);
    assert_eq!(
        section_names(&plan, "BJT", name),
        ["Q1", "Q2"],
        "a sort in one section reordered another"
    );
    assert_eq!(
        labels(&plan, "MOSFET"),
        ["vgs", "gm"],
        "the sort rewrote the columns"
    );
}

#[test]
fn a_quantity_sorts_by_magnitude_and_missing_values_stay_last() {
    let report = DeviceOpReport {
        entries: vec![
            device("M_missing", "MOSFET", Some("cutoff"), vec![]),
            device("M_low", "MOSFET", Some("saturation"), vec![("gm", 1.0e-3)]),
            device("M_high", "MOSFET", Some("saturation"), vec![("gm", 3.0e-3)]),
            device(
                "M_negative",
                "MOSFET",
                Some("saturation"),
                vec![("gm", -4.0e-3)],
            ),
            device(
                "M_nan",
                "MOSFET",
                Some("saturation"),
                vec![("gm", f64::NAN)],
            ),
        ],
    };
    let name = |index: usize| report.entries[index].name.clone();
    let collapsed = BTreeSet::new();
    let mut sort = OpSort::new();
    sort.insert("MOSFET".to_owned(), ("gm".to_owned(), false));
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert_eq!(
        section_names(&plan, "MOSFET", name),
        ["M_negative", "M_high", "M_low", "M_missing", "M_nan"]
    );
    sort.insert("MOSFET".to_owned(), ("gm".to_owned(), true));
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert_eq!(
        section_names(&plan, "MOSFET", name),
        ["M_low", "M_high", "M_negative", "M_missing", "M_nan"]
    );
}

#[test]
fn the_name_column_and_the_region_sort_too() {
    let report = DeviceOpReport {
        entries: vec![
            device("M2", "MOSFET", Some("triode"), vec![]),
            device("M10", "MOSFET", Some("cutoff"), vec![]),
            device("M1", "MOSFET", None, vec![]),
        ],
    };
    let name = |index: usize| report.entries[index].name.clone();
    let collapsed = BTreeSet::new();
    let mut sort = OpSort::new();
    sort.insert("MOSFET".to_owned(), ("Instance".to_owned(), false));
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert_eq!(section_names(&plan, "MOSFET", name), ["M10", "M2", "M1"]);
    sort.insert("MOSFET".to_owned(), (REGION_HEADER.to_owned(), true));
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert_eq!(section_names(&plan, "MOSFET", name), ["M10", "M2", "M1"]);
}

#[test]
fn the_filter_reads_names_in_every_section_and_drops_empty_ones() {
    let dc = DcOpResult {
        node_voltages: vec![
            node("V(mid)", 1.0),
            node("V(X1.mid)", 1.0),
            node("V(out)", 1.0),
        ],
        branch_currents: vec![node("I(V1)", 1.0e-3)],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![
            device("M1", "MOSFET", Some("saturation"), vec![("gm", 1.0)]),
            device("X1.Mid", "MOSFET", Some("saturation"), vec![("gm", 1.0)]),
            device("D1", "DIODE", None, vec![("gd", 1.0)]),
        ],
    };
    let sort = OpSort::new();
    let collapsed = BTreeSet::new();
    let plan = plan_with("MID", &sort, &collapsed, Some(&dc), Some(&report));
    assert_eq!(titles(&plan), ["Node voltages", "MOSFET"]);
    assert_eq!(plan.node_shown(), 2);
    assert_eq!(plan.device_shown(), 1);
    let plan = plan_with("zz", &sort, &collapsed, Some(&dc), Some(&report));
    assert!(plan.sections.is_empty());
    assert_eq!(
        plan.no_match.as_deref(),
        Some("Nothing matches \u{201c}zz\u{201d}.")
    );
    assert_eq!(plan.rows.len(), 0);
}

#[test]
fn the_filter_finds_a_device_by_region_and_family_but_not_by_quantity() {
    let dc = DcOpResult {
        node_voltages: vec![node("V(out)", 1.0)],
        branch_currents: vec![node("I(V1)", 1.0e-3)],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![
            device("M1", "MOSFET", Some("linear"), vec![("gm", 1.0)]),
            device("M2", "MOSFET", Some("saturation"), vec![("gm", 1.0)]),
            device("Q1", "BJT", Some("active"), vec![("gm", 1.0)]),
            device("D1", "DIODE", None, vec![("gd", 1.0)]),
            device("B1", "NONLINEAR_CORE", None, vec![("h", 1.0)]),
        ],
    };
    let name = |index: usize| report.entries[index].name.clone();
    let sort = OpSort::new();
    let collapsed = BTreeSet::new();
    let plan_for = |filter| plan_with(filter, &sort, &collapsed, Some(&dc), Some(&report));

    let plan = plan_for("LINEAR");
    assert_eq!(titles(&plan), ["MOSFET"], "and not the nonlinear core");
    assert_eq!(section_names(&plan, "MOSFET", name), ["M1"]);

    assert_eq!(titles(&plan_for("sat")), ["MOSFET"]);
    assert_eq!(titles(&plan_for("bjt")), ["BJT"]);
    assert_eq!(titles(&plan_for("diode")), ["Diode"]);
    assert_eq!(
        titles(&plan_for("nonlinear core")),
        ["Nonlinear core"],
        "the family as the section title spells it"
    );
    assert_eq!(
        titles(&plan_for("nonlinear_core")),
        ["Nonlinear core"],
        "the family as the report spells it"
    );

    let plan = plan_for("gm");
    assert!(plan.sections.is_empty(), "every device reports a gm");
    assert_eq!(
        plan.no_match.as_deref(),
        Some("Nothing matches \u{201c}gm\u{201d}.")
    );
}

#[test]
fn a_section_the_save_did_not_keep_is_a_title_and_one_line() {
    let plan = plan_of(None, None);
    assert_eq!(
        titles(&plan),
        [
            "Node voltages",
            "Branch currents",
            "Device operating points"
        ]
    );
    assert_eq!(
        plan.sections[0].note.as_deref(),
        Some("This analysis kept no node voltages.")
    );
    assert_eq!(
        plan.sections[2].note.as_deref(),
        Some("This analysis kept no per-device operating-point quantities.")
    );
    let notes = plan
        .rows
        .iter()
        .filter(|row| matches!(row, PlanRow::Note(_)))
        .count();
    assert_eq!(notes, 3);

    let (sort, collapsed) = (OpSort::new(), BTreeSet::new());
    let filtered = plan_with("x", &sort, &collapsed, None, None);
    assert!(filtered.sections.is_empty(), "a filter leaves only matches");
}

#[test]
fn folding_a_section_keeps_its_title_and_the_sheet_geometry() {
    let (dc, report) = evidence_fixture(12, 12);
    let (sort, mut collapsed) = (OpSort::new(), BTreeSet::new());
    let open = plan_with("", &sort, &collapsed, Some(&dc), Some(&report));
    collapsed.insert("MOSFET".to_owned());
    let folded = plan_with("", &sort, &collapsed, Some(&dc), Some(&report));
    assert_eq!(titles(&open), titles(&folded));
    assert_eq!(folded.device_indices().count(), 0);
    assert_eq!(
        folded.sections[2].count, 12,
        "the count still says what's inside"
    );
    assert_eq!(
        open.longest_name, folded.longest_name,
        "folding a section moved the name column"
    );
    assert!(folded.pinned_at(folded.sections[2].top + 1.0).is_none());
}

#[test]
fn the_header_pins_at_the_top_and_the_next_section_pushes_it_off() {
    let (dc, report) = evidence_fixture(12, 12);
    let plan = plan_of(Some(&dc), Some(&report));
    let first = &plan.sections[0];
    let second = &plan.sections[1];
    assert_eq!(
        plan.pinned_at(0.0),
        None,
        "in place at the top of the sheet"
    );
    assert_eq!(plan.pinned_at(30.0), Some((0, 30.0)));
    let height = TITLE_H + COLUMN_HEADER_H;
    let late = first.bottom - height + 5.0;
    assert_eq!(
        plan.pinned_at(late),
        Some((0, first.bottom - height)),
        "the section's last row has pushed its header up"
    );
    let later = second.top + 3.0;
    assert_eq!(plan.pinned_at(later).map(|(index, _)| index), Some(1));
}

#[test]
fn values_share_one_mantissa_edge_and_one_unit_edge() {
    for (value, unit, mantissa, suffix) in [
        (5.0, "V", "5.00000", "V"),
        (0.751_626_9, "V", "751.627", "mV"),
        (0.0, "A", "0", "A"),
        (-41.7321e-3, "A", "−41.7321", "mA"),
        (999.9996e-3, "V", "1.00000", "V"),
        (2.0e6, "Hz", "2.00000", "MHz"),
        (123.456, "", "123.456", ""),
        (1234.56, "", "1234.56", ""),
        (27.0, CELSIUS, "27.0000", CELSIUS),
        (0.5, CELSIUS, "0.500000", CELSIUS),
        (-273.15, CELSIUS, "\u{2212}273.150", CELSIUS),
    ] {
        assert_eq!(
            value_parts(value, unit, 6),
            (mantissa.to_owned(), suffix.to_owned()),
            "{value} {unit}"
        );
    }
}

#[test]
fn the_readout_keeps_the_precision_the_table_drops() {
    assert_eq!(quantity_readout(0.751_626_903, "V", 7), "751.626903 mV");
    assert_eq!(quantity_readout(5.0, "V", 7), "5 V");
    assert_eq!(quantity_readout(26.85, CELSIUS, 7), "26.85 \u{b0}C");
    assert_eq!(quantity_readout(27.000000000001, CELSIUS, 7), "27 \u{b0}C");
    assert_eq!(quantity_readout(100.0, CELSIUS, 7), "100 \u{b0}C");
    assert_eq!(quantity_readout(0.0, CELSIUS, 7), "0 \u{b0}C");
    assert_eq!(quantity_readout(f64::NAN, "V", 7), NON_FINITE);
    // A reader who asks for more digits than nine gets them.
    assert_eq!(
        quantity_readout(0.751_626_903_123_4, "V", 12),
        "751.626903123 mV"
    );
}

/// The sheet reads at the reader's digits, not at a count of its own.
#[test]
fn the_digits_preference_sets_the_sheet_values() {
    assert_eq!(
        value_parts(0.751_626_9, "V", 4),
        ("751.6".to_owned(), "mV".to_owned())
    );
    assert_eq!(
        value_parts(0.751_626_9, "V", 7),
        ("751.6269".to_owned(), "mV".to_owned())
    );
}

/// A column is one quantity: its head names the unit, and each cell is a
/// bare SI value at the reader's digits, zeros kept, the prefix after the
/// mantissa; a change keeps its sign.
#[test]
fn a_column_head_names_the_unit_and_its_cells_are_bare_si() {
    let dc = DcOpResult {
        node_voltages: vec![node("out", -0.1)],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![device(
            "M1",
            "MOSFET",
            Some("saturation"),
            vec![("id", 41.7e-6), ("power", 2.5e-3)],
        )],
    };
    let plan = plan_of(Some(&dc), Some(&report));
    let voltage = &plan.sections[0].columns[0];
    assert_eq!(voltage.head(), "Voltage (V)");
    let number = |cell: CellValue| match cell {
        CellValue::Number { mantissa, unit, .. } => (mantissa, unit),
        _ => panic!("a number"),
    };
    assert_eq!(
        number(RowSource::Scalar(&dc.node_voltages[0]).cell(voltage, 4)),
        ("\u{2212}100.0".to_owned(), "m".to_owned())
    );
    let devices = plan
        .sections
        .iter()
        .find(|section| section.kind == OpRowKind::Device)
        .expect("a device section");
    let heads: Vec<String> = devices.columns.iter().map(PlanColumn::head).collect();
    assert_eq!(heads, ["id (A)", "power (W)"]);
    assert_eq!(
        number(RowSource::Device(&report.entries[0]).cell(&devices.columns[0], 4)),
        ("41.70".to_owned(), "\u{b5}".to_owned())
    );

    let baseline = OpBaseline::new(Some(&dc), Some(&report));
    let mut moved = dc.clone();
    moved.node_voltages[0].value = -0.05;
    let compared = plan_of(Some(&moved), Some(&report)).with_baseline(
        baseline,
        true,
        Some(&moved),
        Some(&report),
    );
    assert_eq!(
        number(compared.cell(
            RowSource::Scalar(&moved.node_voltages[0]),
            OpRowKind::Node,
            voltage
        )),
        ("+50.0000".to_owned(), "m".to_owned())
    );
}

#[test]
fn a_non_finite_value_stays_a_row_and_is_refused_in_its_cell() {
    let failed = node("V(failed)", f64::NAN);
    let dc = DcOpResult {
        node_voltages: vec![failed.clone()],
        ..DcOpResult::default()
    };
    let plan = plan_of(Some(&dc), None);
    assert_eq!(plan.node_shown(), 1);
    assert!(matches!(
        RowSource::Scalar(&failed).cell(&plan.sections[0].columns[0], 6),
        CellValue::Refused
    ));
}

#[test]
fn a_family_leads_with_the_quantities_a_designer_reads() {
    let reported = |family: &'static str, names: &[&'static str]| {
        let entry = device(
            "U1",
            family,
            None,
            names.iter().map(|name| (*name, 1.0)).collect(),
        );
        let report = DeviceOpReport {
            entries: vec![entry],
        };
        let plan = plan_of(None, Some(&report));
        let columns = labels(&plan, &family_title(family));
        let selection = OpSelection {
            kind: OpRowKind::Device,
            index: 0,
            name: "U1".to_owned(),
        };
        let mapped = Mapped {
            node: false,
            device: None,
        };
        let detail =
            selection_detail(&selection, None, Some(&report), &mapped, 7).expect("the row exists");
        let inspector: Vec<String> = detail
            .rows
            .iter()
            .map(|(label, _)| label.clone())
            .filter(|label| label != "Family" && label != "Identity")
            .collect();
        assert_eq!(columns, inspector, "the inspector reads like the sheet");
        columns
    };

    assert_eq!(
        reported(
            "MOSFET",
            &[
                "id", "ig", "is", "ib", "vgs", "vds", "vbs", "vth", "vdsat", "gm", "gds", "gmb",
                "temp", "power",
            ],
        ),
        [
            "id", "vgs", "vds", "vbs", "vth", "vdsat", "gm", "gds", "gmb", "ig", "is", "ib",
            "temp", "power",
        ],
    );
    assert_eq!(
        reported("BSIM4", &["id", "ig", "vgs", "output_vdsat", "gm"]),
        ["id", "vgs", "gm", "ig", "output_vdsat"],
        "every MOSFET model reads alike"
    );
    assert_eq!(
        reported("BJT", &["ic", "ib", "ie", "is", "vbe", "vce", "gm", "beta"]),
        ["ic", "ib", "vbe", "vce", "gm", "ie", "is", "beta"],
    );
    let as_reported = ["vd", "id", "gd", "cd"];
    assert_eq!(reported("DIODE", &as_reported), as_reported);
    let module = ["iout", "id", "ig"];
    assert_eq!(
        reported("vamp", &module),
        module,
        "a module keeps its stated order"
    );
}

#[test]
fn a_name_too_long_for_the_column_gives_up_its_middle() {
    assert_eq!(elide_middle("abcdefghij", 5), "ab\u{2026}ij");
    assert_eq!(
        elide_name("Xouter.Xinner.", "M1", 10),
        ("Xout\u{2026}er.".to_owned(), "M1".to_owned()),
    );
    assert_eq!(
        elide_name("X1.", "averyveryverylongleaf", 9),
        ("X1.".to_owned(), "a\u{2026}leaf".to_owned()),
    );
    assert_eq!(
        elide_name("Xouter.Xinner.", "averyveryverylongleaf", 9),
        ("Xout\u{2026}".to_owned(), "leaf".to_owned()),
    );
    assert_eq!(
        elide_name("X1.", "mid", 10),
        ("X1.".to_owned(), "mid".to_owned())
    );
}

#[test]
fn a_selection_follows_its_row_and_goes_when_the_row_does() {
    let dc = DcOpResult {
        node_voltages: vec![node("V(a)", 1.0), node("V(b)", 2.0)],
        ..DcOpResult::default()
    };
    let selection = OpSelection {
        kind: OpRowKind::Node,
        index: 1,
        name: "V(b)".to_owned(),
    };
    assert_eq!(selection.resolved(Some(&dc), None), Some(selection.clone()));
    let moved = DcOpResult {
        node_voltages: vec![node("V(b)", 2.0), node("V(c)", 3.0)],
        ..DcOpResult::default()
    };
    assert_eq!(
        selection
            .resolved(Some(&moved), None)
            .map(|found| found.index),
        Some(0)
    );
    let gone = DcOpResult {
        node_voltages: vec![node("V(c)", 3.0)],
        ..DcOpResult::default()
    };
    assert_eq!(selection.resolved(Some(&gone), None), None);
    assert_eq!(selection.resolved(None, None), None);
}

struct Mapped {
    node: bool,
    device: Option<u64>,
}

impl SchematicMapping for Mapped {
    fn display_node<'a>(&self, name: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(name)
    }
    fn node_available(&self, _: &str) -> bool {
        self.node
    }
    fn device_target(&self, name: &str) -> Option<u64> {
        (name != "V9").then_some(self.device).flatten()
    }
}

/// A printed operating point holds the sheet's own words: the reader's
/// digits, the prefix, the unit in the head, a dash for what a device does
/// not report, and the filter the reader set.
#[test]
fn a_printed_operating_point_reads_as_its_sheet() {
    let dc = DcOpResult {
        node_voltages: vec![node("V(vdd)", 3.3), node("V(bias)", 0.65)],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![
            device("M1", "MOSFET", Some("saturation"), vec![("id", 1.0e-4)]),
            device("M2", "MOSFET", Some("triode"), vec![("vgs", 0.65)]),
        ],
    };
    let mapped = Mapped {
        node: true,
        device: None,
    };
    let owned = |cells: &[&str]| {
        cells
            .iter()
            .map(|cell| (*cell).to_owned())
            .collect::<Vec<_>>()
    };

    let plan = plan_of(Some(&dc), Some(&report));
    let tables = plan.printed(Some(&dc), Some(&report), &mapped);
    let (title, (heads, rows)) = &tables[0];
    assert_eq!(title, "Node voltages");
    assert_eq!(heads, &owned(&["Node", "Voltage (V)"]));
    let expected = [owned(&["bias", "650.000 m"]), owned(&["vdd", "3.30000"])];
    assert_eq!(rows, &expected);
    let (title, (heads, rows)) = tables
        .iter()
        .find(|(title, _)| title == "MOSFET")
        .expect("the transistors print");
    assert_eq!(title, "MOSFET");
    assert_eq!(heads[..2], owned(&["Instance", "Region"]));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][..2], owned(&["M1", "saturation"]));
    let id = heads.iter().position(|head| head == "id (A)").expect("id");
    assert_eq!(rows[0][id], "100.000 \u{b5}");
    assert_eq!(rows[1][id], "\u{2014}");

    let filtered = plan_with("vdd", &OpSort::new(), &BTreeSet::new(), Some(&dc), None);
    let tables = filtered.printed(Some(&dc), None, &mapped);
    assert_eq!(tables[0].1.1, [owned(&["vdd", "3.30000"])]);
}

#[test]
fn a_cross_probe_names_its_target_or_says_why_not() {
    let mapped = Mapped {
        node: true,
        device: Some(7),
    };
    assert_eq!(
        locate_action(OpRowKind::Node, "V(a)", &mapped),
        OpAction::LocateNode("V(a)".to_owned())
    );
    assert_eq!(
        locate_action(OpRowKind::Branch, "I(V1)", &mapped),
        OpAction::LocateDevice(7),
    );
    assert_eq!(
        locate_action(OpRowKind::Branch, "I(V9)", &mapped),
        OpAction::Refused(DEVICE_NOT_ON_SCHEMATIC),
        "the branch's source has to be the device asked about"
    );
    let stale = Mapped {
        node: false,
        device: None,
    };
    assert_eq!(
        locate_action(OpRowKind::Node, "V(a)", &stale),
        OpAction::Refused(NODE_NOT_ON_SCHEMATIC)
    );
    assert_eq!(
        locate_action(OpRowKind::Device, "M1", &stale),
        OpAction::Refused(DEVICE_NOT_ON_SCHEMATIC)
    );
}

#[test]
fn the_inspector_states_every_quantity_to_nine_digits_with_the_deck_name() {
    let report = DeviceOpReport {
        entries: vec![device(
            "X1.M1",
            "MOSFET",
            Some("saturation"),
            vec![("id", 1.234_567_891e-3), ("temp", 27.0)],
        )],
    };
    let selection = OpSelection {
        kind: OpRowKind::Device,
        index: 0,
        name: "X1.M1".to_owned(),
    };
    let mapped = Mapped {
        node: false,
        device: None,
    };
    let detail =
        selection_detail(&selection, None, Some(&report), &mapped, 7).expect("the row exists");
    assert_eq!(detail.title, "X1.M1");
    assert_eq!(
        detail.rows,
        [
            ("Family", "MOSFET"),
            ("Region", "saturation"),
            ("id", "1.23456789 mA"),
            ("temp", "27 \u{b0}C"),
            ("Identity", "X1.M1"),
        ]
        .map(|(label, value)| (label.to_owned(), value.to_owned()))
    );
    assert_eq!(detail.action, OpAction::Refused(DEVICE_NOT_ON_SCHEMATIC));
}

/// A device is titled as the drawing places it, its instance path and all;
/// the Identity row keeps the deck's name.
#[test]
fn a_device_is_titled_as_drawn_and_identified_by_its_deck_name() {
    struct Drawn;
    impl SchematicMapping for Drawn {
        fn display_node<'a>(&self, name: &'a str) -> Cow<'a, str> {
            Cow::Borrowed(name)
        }
        fn display_element<'a>(&self, name: &'a str) -> Cow<'a, str> {
            Cow::Owned(name.replace("X1", "xAmp").replace("M1", "Mn"))
        }
        fn node_available(&self, _: &str) -> bool {
            false
        }
        fn device_target(&self, _: &str) -> Option<u64> {
            None
        }
    }
    let report = DeviceOpReport {
        entries: vec![device(
            "X1.M1",
            "MOSFET",
            Some("saturation"),
            vec![("id", 1e-3)],
        )],
    };
    let selection = OpSelection {
        kind: OpRowKind::Device,
        index: 0,
        name: "X1.M1".to_owned(),
    };
    let detail =
        selection_detail(&selection, None, Some(&report), &Drawn, 7).expect("the row exists");
    assert_eq!(detail.title, "xAmp.Mn");
    assert!(
        detail
            .rows
            .contains(&("Identity".to_owned(), "X1.M1".to_owned())),
        "{:?}",
        detail.rows
    );
}

#[test]
fn only_a_whole_column_is_painted_and_the_last_one_can_always_be_reached() {
    const VALUE_W: f32 = 104.0;
    let visible = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
    let at = |scrolled: f32| Grid {
        origin: egui::pos2(-scrolled, 0.0),
        visible,
        name_w: 200.0,
        advance: 7.0,
        values: ValueGrid {
            width: VALUE_W,
            unit_slot: UNIT_SLOT_W,
        },
    };
    let cell = |grid: &Grid, slot: usize| {
        grid.value_cell(grid.values_left(8, VALUE_W), 0.0, ROW_H, slot, VALUE_W)
    };

    let start = at(0.0);
    assert!(start.shows_whole(cell(&start, 2)), "400 pt holds three");
    assert!(
        !start.shows_whole(cell(&start, 3)),
        "the fourth would be cut"
    );

    let end = at(200.0 + 8.0 * VALUE_W - 600.0);
    assert!(end.shows_whole(cell(&end, 7)));
    assert!(!end.shows_whole(egui::Rect::from_min_size(
        egui::pos2(visible.right() - 10.0, 0.0),
        egui::vec2(VALUE_W, ROW_H),
    )));
}

/// A family's columns are as wide as what they hold, so seven MOSFET
/// quantities stand whole on a sheet as wide as a Results pane: the last of
/// them, gds, is not left blank behind a sideways scroll.
#[test]
fn a_column_is_as_wide_as_what_it_holds_and_the_last_one_stands_whole() {
    let dc = DcOpResult {
        node_voltages: vec![node("V(in)", 0.72), node("V(out)", 0.9125)],
        branch_currents: vec![OperatingPointValue {
            name: "I(VDD)".to_owned(),
            value: -1.25e-4,
            unit: "A".to_owned(),
        }],
        ..DcOpResult::default()
    };
    let report = DeviceOpReport {
        entries: vec![device(
            "M1",
            "MOSFET",
            Some("saturation"),
            vec![
                ("id", 1.25e-4),
                ("vgs", 0.72),
                ("vds", 0.9125),
                ("vth", 0.48),
                ("vdsat", 0.21),
                ("gm", 9.8e-4),
                ("gds", 8.2e-6),
            ],
        )],
    };
    let plan = plan_of(Some(&dc), Some(&report));
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let view = OpView {
        evidence: &evidence(),
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut nodes = Vec::new();
    for _ in 0..2 {
        let input = rspice_ui_kit::raster::display_input(egui::vec2(980.0, 400.0), 1.0);
        let output = ctx.run_headless(input, |ui| {
            let _ = show(ui, Some(&plan), &view);
        });
        nodes = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default();
    }
    let heads: Vec<&str> = nodes
        .iter()
        .map(|(_, node)| node)
        .filter(|node| node.role() == egui::accesskit::Role::ColumnHeader)
        .filter_map(|node| node.label())
        .collect();
    assert!(
        heads
            .iter()
            .any(|head| head.starts_with("MOSFET: gds (S);")),
        "{heads:?}"
    );
}

/// Device power, where a run kept it, has its own section after the branch
/// currents, its rows named for their devices and picked like any other; a
/// run that kept none shows no such section.
#[test]
fn kept_device_power_is_a_section_after_the_branch_currents() {
    let power = |name: &str, value: f64| OperatingPointValue {
        name: name.to_owned(),
        value,
        unit: "W".to_owned(),
    };
    let mut dc = DcOpResult {
        node_voltages: vec![node("V(a)", 1.0)],
        branch_currents: vec![node("I(V1)", 1.0e-3)],
        power_dissipation: vec![power("P(M1)", 1.0e-4), power("P(R1)", 2.0e-4)],
        power: None,
    };
    let plan = plan_of(Some(&dc), None);
    assert_eq!(
        &titles(&plan)[..3],
        [
            "Node voltages",
            "Branch currents",
            "Device power dissipation"
        ]
    );
    assert_eq!(labels(&plan, "Device power dissipation"), ["Power"]);
    assert_eq!(
        section_names(&plan, "Device power dissipation", |index| {
            dc.power_dissipation[index].name.clone()
        }),
        ["P(M1)", "P(R1)"]
    );
    let picked = OpSelection {
        kind: OpRowKind::Power,
        index: 1,
        name: "P(R1)".to_owned(),
    };
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let detail =
        selection_detail(&picked, Some(&dc), None, &mapping, 4).expect("the power row exists");
    assert!(
        detail.rows.iter().any(|(label, _)| label == "Power"),
        "{:?}",
        detail.rows
    );

    dc.power_dissipation.clear();
    assert!(!titles(&plan_of(Some(&dc), None)).contains(&"Device power dissipation"));
}

#[test]
fn a_failed_solve_offers_to_mark_what_it_named_at_the_end_of_its_row() {
    let (dc, report) = evidence_fixture(4, 4);
    let plan = plan_of(Some(&dc), Some(&report));
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let failed = OpEvidence {
        success: false,
        error: Some("did not converge".to_owned()),
        facts: None,
    };
    let view = |failure_site| OpView {
        evidence: &failed,
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site,
    };
    let at = egui::pos2(SIZE.x - NAME_END_PAD - 20.0, PROBLEM_ROW_H * 0.5);
    let offer = FailureSiteControl {
        named: 2,
        elided: 0,
        headline: "Did not converge",
        marked: false,
    };
    let responses = play(&plan, &view(Some(offer)), press_release(at));
    assert!(responses[1].highlight_failure_sites);
    let responses = play(&plan, &view(None), press_release(at));
    assert!(!responses[1].highlight_failure_sites);
}

#[test]
fn each_module_has_a_section_after_the_built_in_families_in_counting_order() {
    let report = DeviceOpReport {
        entries: vec![
            module_device("X3", "stage10", vec![("ia", 1.0, "A")]),
            module_device("X2", "Stage2", vec![("ia", 1.0, "A")]),
            device("R1", "RESISTOR", None, vec![("r", 1.0)]),
            module_device("X1", "alpha", vec![("ia", 1.0, "A")]),
            device("D1", "DIODE", None, vec![("id", 1.0)]),
            module_device("X4", "Stage2", vec![("ia", 1.0, "A")]),
            device("M1", "MOSFET", None, vec![("id", 1.0)]),
        ],
    };
    let plan = plan_of(None, Some(&report));
    assert_eq!(
        titles(&plan)[2..],
        ["MOSFET", "Diode", "Resistor", "alpha", "Stage2", "stage10"],
    );
    let stage = |title: &str| {
        plan.sections
            .iter()
            .find(|section| section.title == title)
            .expect("the section")
            .count
    };
    assert_eq!(stage("Stage2"), 2, "one section however many instances");

    let found = plan_with(
        "stage1",
        &OpSort::new(),
        &BTreeSet::new(),
        None,
        Some(&report),
    );
    assert_eq!(
        titles(&found),
        ["stage10"],
        "the filter finds a module by name"
    );
}

#[test]
fn a_module_named_like_a_family_keeps_its_own_section_and_order() {
    let report = DeviceOpReport {
        entries: vec![
            device("Q1", "BJT", None, vec![("ie", 1.0), ("ic", 2.0)]),
            module_device("X1", "BJT", vec![("ie", 1.0, "A"), ("ic", 2.0, "A")]),
            module_device("X2", "DIODE", vec![("id", 1.0, "A")]),
        ],
    };
    let plan = plan_of(None, Some(&report));
    assert_eq!(titles(&plan)[2..], ["BJT", "BJT", "DIODE"]);
    let order = |section: usize| {
        plan.sections[section + 2]
            .columns
            .iter()
            .map(|column| column.label.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        order(0),
        ["ic", "ie"],
        "the family leads with its collector"
    );
    assert_eq!(order(1), ["ie", "ic"], "the module keeps its own order");

    let mut sort = OpSort::new();
    sort.insert("BJT".to_owned(), ("ic".to_owned(), true));
    let collapsed = BTreeSet::from(["BJT".to_owned()]);
    let plan = plan_with("", &sort, &collapsed, None, Some(&report));
    assert!(plan.sections[2].collapsed && plan.sections[2].sort.is_some());
    assert!(
        !plan.sections[3].collapsed && plan.sections[3].sort.is_none(),
        "the reader's fold and sort of the family are not the module's"
    );
}

#[test]
fn the_inspector_gives_a_module_by_name_in_its_own_order_and_units() {
    let report = DeviceOpReport {
        entries: vec![module_device(
            "X1",
            "BJT",
            vec![("ie", 1.0e-3, "A"), ("ic", 2.0e-3, "A/V^2"), ("n", 1.5, "")],
        )],
    };
    let selection = OpSelection {
        kind: OpRowKind::Device,
        index: 0,
        name: "X1".to_owned(),
    };
    let mapping = Mapped {
        node: false,
        device: None,
    };
    let detail =
        selection_detail(&selection, None, Some(&report), &mapping, 7).expect("the row exists");
    assert_eq!(
        detail.rows,
        [
            ("Family", "BJT"),
            ("ie", "1 mA"),
            ("ic", "2 mA/V^2"),
            ("n", "1.5"),
            ("Identity", "X1"),
        ]
        .map(|(label, value)| (label.to_owned(), value.to_owned()))
    );
}

#[test]
fn a_unit_the_module_states_wins_and_one_it_does_not_state_stays_blank() {
    let report = DeviceOpReport {
        entries: vec![module_device(
            "X1",
            "sqlaw",
            vec![
                ("id", 1.0e-3, "A"),
                ("kp", 2.0e-4, "A/V^2"),
                ("gm", 3.0, ""),
            ],
        )],
    };
    let plan = plan_of(None, Some(&report));
    let columns = &plan
        .sections
        .iter()
        .find(|section| section.title == "sqlaw")
        .expect("the module's section")
        .columns;
    assert_eq!(
        columns
            .iter()
            .map(|column| (column.label.as_str(), column.unit.as_str()))
            .collect::<Vec<_>>(),
        [("id", "A"), ("kp", "A/V^2"), ("gm", "")],
        "gm is a siemens on the family table, but this module's source gives it no unit"
    );
}

#[test]
fn the_save_policy_is_mentioned_only_when_it_kept_a_device_off_the_sheet() {
    use OperatingPointDeviceDetailEvidence as Policy;

    let report = DeviceOpReport {
        entries: vec![
            device("M1", "MOSFET", None, vec![]),
            device("M2", "MOSFET", None, vec![]),
        ],
    };
    let note = |policy, selected: &[&str], violations: &[&str]| {
        let detail = RetainedDetail {
            policy,
            selected: selected.iter().map(|name| (*name).to_owned()).collect(),
            violations: violations.iter().map(|name| (*name).to_owned()).collect(),
        };
        let (sort, collapsed) = (OpSort::new(), BTreeSet::new());
        OpPlan::new(
            OpControls {
                filter: "",
                sort: &sort,
                collapsed: &collapsed,
                significant_digits: 6,
            },
            None,
            Some(&report),
            Some(&detail),
        )
        .scope_note()
    };

    assert_eq!(note(Policy::AllDevices, &[], &[]), None);
    assert_eq!(
        note(Policy::SelectedAndViolations, &[], &[]),
        None,
        "with nothing picked and nothing violating, every device is kept"
    );
    assert_eq!(
        note(Policy::SelectedAndViolations, &["M1"], &["M2"]),
        None,
        "the two lists together name every device"
    );
    assert_eq!(
        note(Policy::SelectedAndViolations, &["M1"], &[]),
        Some("Only selected and violating devices were saved.")
    );
    assert_eq!(
        note(Policy::ViolationsOnly, &[], &[]),
        Some("Only violating devices were saved.")
    );
    assert_eq!(
        note(Policy::None, &[], &[]),
        Some("No per-device detail was saved for this run.")
    );
}

#[test]
fn the_readout_stops_short_of_floating_point_noise() {
    assert_eq!(quantity_readout(768.000000000001e-9, "S", 7), "768 nS");
}

#[test]
fn a_stale_schematic_greys_the_one_cross_probe_button_and_says_why_once() {
    let report = DeviceOpReport {
        entries: vec![device("M1", "MOSFET", None, vec![("id", 1e-3)])],
    };
    let selection = OpSelection {
        kind: OpRowKind::Device,
        index: 0,
        name: "M1".to_owned(),
    };
    let stale = Mapped {
        node: false,
        device: None,
    };
    let detail =
        selection_detail(&selection, None, Some(&report), &stale, 7).expect("the row exists");

    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut nodes = Vec::new();
    for _ in 0..2 {
        let input = rspice_ui_kit::raster::display_input(SIZE, 1.0);
        let output = ctx.run_headless(input, |ui| {
            assert_eq!(
                right_panel(ui, &evidence(), true, None, Some(&detail)),
                None
            );
        });
        nodes = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default();
    }
    let named = |text: &str| {
        nodes
            .iter()
            .map(|(_, node)| node)
            .filter(|node| node.label().or(node.value()) == Some(text))
            .collect::<Vec<_>>()
    };
    let buttons = named("Show in schematic");
    assert_eq!(buttons.len(), 1);
    assert!(buttons[0].is_disabled());
    assert_eq!(named(SCHEMATIC_CHANGED).len(), 1);
}

const SIZE: egui::Vec2 = egui::vec2(900.0, 400.0);

fn frame(
    ctx: &egui::Context,
    plan: &OpPlan,
    view: &OpView<'_, Mapped>,
    events: Vec<egui::Event>,
) -> OpResponse {
    let mut input = rspice_ui_kit::raster::display_input(SIZE, 1.0);
    input.events = events;
    let mut response = None;
    let _ = ctx.run_headless(input, |ui| response = Some(show(ui, Some(plan), view)));
    response.expect("the frame ran")
}

fn press_release(at: egui::Pos2) -> Vec<Vec<egui::Event>> {
    let pointer = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![
        vec![egui::Event::PointerMoved(at), pointer(true)],
        vec![pointer(false)],
    ]
}

/// Plays `gestures` a frame each over the rendered sheet, returning what
/// each frame reported.
fn play(
    plan: &OpPlan,
    view: &OpView<'_, Mapped>,
    gestures: Vec<Vec<egui::Event>>,
) -> Vec<OpResponse> {
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    frame(&ctx, plan, view, Vec::new());
    gestures
        .into_iter()
        .map(|events| frame(&ctx, plan, view, events))
        .collect()
}

fn evidence() -> OpEvidence {
    OpEvidence {
        success: true,
        error: None,
        facts: None,
    }
}

/// Mouse position over the first body row of the first section: title,
/// column header, then the row.
fn first_row() -> egui::Pos2 {
    egui::pos2(60.0, TITLE_H + COLUMN_HEADER_H + ROW_H * 0.5)
}

/// Whether a tooltip is up once the pointer has rested at `at`.
fn tooltip_up(plan: &OpPlan, view: &OpView<'_, Mapped>, at: egui::Pos2) -> bool {
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    frame(&ctx, plan, view, Vec::new());
    frame(&ctx, plan, view, vec![egui::Event::PointerMoved(at)]);
    for _ in 0..90 {
        frame(&ctx, plan, view, Vec::new());
    }
    ctx.memory(|memory| {
        memory
            .areas()
            .visible_layer_ids()
            .iter()
            .any(|layer| layer.order == egui::Order::Tooltip)
    })
}

#[test]
fn a_row_has_a_tooltip_only_over_a_name_the_cell_had_to_cut() {
    let long = format!("V({})", "a".repeat(120));
    let dc = DcOpResult {
        node_voltages: vec![node(&long, 1.0), node("V(short)", 1.0)],
        branch_currents: vec![node("I(V1)", 1.0e-3)],
        ..DcOpResult::default()
    };
    let plan = plan_of(Some(&dc), None);
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let view = OpView {
        evidence: &evidence(),
        dc: Some(&dc),
        devices: None,
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let cut_row = first_row();
    let whole_row = cut_row + egui::vec2(0.0, ROW_H);
    let over_value = egui::vec2(500.0, 0.0);

    assert!(tooltip_up(&plan, &view, cut_row), "the cut name");
    assert!(
        !tooltip_up(&plan, &view, cut_row + over_value),
        "a value on the cut row"
    );
    assert!(!tooltip_up(&plan, &view, whole_row), "a name shown whole");
    assert!(
        !tooltip_up(&plan, &view, whole_row + over_value),
        "a value on a row shown whole"
    );
}

#[test]
fn a_click_picks_the_row_and_a_double_click_cross_probes_it() {
    let (dc, report) = evidence_fixture(4, 4);
    let plan = plan_of(Some(&dc), Some(&report));
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let view = OpView {
        evidence: &evidence(),
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let responses = play(&plan, &view, press_release(first_row()));
    let picked = responses[1]
        .selected
        .clone()
        .flatten()
        .expect("the click picked the row");
    assert_eq!(picked.kind, OpRowKind::Node);
    assert_eq!(picked.name, dc.node_voltages[picked.index].name);
    assert!(responses[1].action.is_none(), "one click only selects");

    let double = press_release(first_row())
        .into_iter()
        .chain(press_release(first_row()))
        .collect();
    let responses = play(&plan, &view, double);
    assert_eq!(
        responses[3].action,
        Some(OpAction::LocateNode(picked.name.clone())),
        "the second click of a pair goes to the schematic"
    );
}

#[test]
fn a_header_click_sorts_and_a_title_click_folds() {
    let (dc, report) = evidence_fixture(4, 4);
    let plan = plan_of(Some(&dc), Some(&report));
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let view = OpView {
        evidence: &evidence(),
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let header = egui::pos2(60.0, TITLE_H + COLUMN_HEADER_H * 0.5);
    let responses = play(&plan, &view, press_release(header));
    assert_eq!(
        responses[1].clicked_sort,
        Some(("Node voltages".to_owned(), "Node".to_owned()))
    );
    assert!(
        responses[1].selected.is_none(),
        "a header click reached the sheet behind it"
    );
    let title = egui::pos2(60.0, TITLE_H * 0.5);
    let responses = play(&plan, &view, press_release(title));
    assert_eq!(
        responses[1].toggled_section.as_deref(),
        Some("Node voltages")
    );
}

#[test]
fn clicking_past_the_last_row_drops_the_selection() {
    let (dc, report) = evidence_fixture(1, 0);
    let plan = plan_of(Some(&dc), None);
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let view = OpView {
        evidence: &evidence(),
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let responses = play(&plan, &view, press_release(egui::pos2(60.0, 380.0)));
    assert_eq!(responses[1].selected, Some(None));
}

#[test]
fn a_failed_solve_says_so_above_the_rows() {
    let (dc, report) = evidence_fixture(2, 2);
    let plan = plan_of(Some(&dc), Some(&report));
    let mapping = Mapped {
        node: true,
        device: None,
    };
    let failed = OpEvidence {
        success: false,
        error: Some("Newton did not converge at node out".to_owned()),
        ..evidence()
    };
    let view = OpView {
        evidence: &failed,
        dc: Some(&dc),
        devices: Some(&report),
        selection: None,
        mapping: &mapping,
        failure_site: None,
    };
    let row = egui::pos2(
        60.0,
        PROBLEM_ROW_H + TITLE_H + COLUMN_HEADER_H + ROW_H * 0.5,
    );
    let responses = play(&plan, &view, press_release(row));
    assert!(
        responses[1].selected.clone().flatten().is_some(),
        "the problem row took more than its one line"
    );
}

/// Two operating points differ in the rows the second one changed and in
/// no other: a moved node, a moved device quantity, and a branch only one
/// of them reports.
#[test]
fn two_operating_points_differ_only_in_the_rows_that_changed() {
    let (dc, report) = evidence_fixture(8, 6);
    let baseline = OpBaseline::new(Some(&dc), Some(&report));
    assert!(changed_rows(Some(&dc), Some(&report), &baseline).is_empty());

    let (mut moved_dc, mut moved_report) = (dc.clone(), report.clone());
    moved_dc.node_voltages[3].value += 0.25;
    // A change below a solver's rounding is no change.
    moved_dc.node_voltages[5].value *= 1.0 + 1e-12;
    moved_report.entries[2].params[1].1 *= 2.0;
    moved_dc.branch_currents.pop();
    let changed = changed_rows(Some(&moved_dc), Some(&moved_report), &baseline);
    assert_eq!(
        changed,
        [
            (OpRowKind::Node, dc.node_voltages[3].name.clone()),
            (OpRowKind::Branch, dc.branch_currents[3].name.clone()),
            (OpRowKind::Device, report.entries[2].name.clone()),
        ]
    );

    // The plan counts them, out of every row either side reports.
    let plan = OpPlan::new(
        OpControls {
            filter: "",
            sort: &OpSort::new(),
            collapsed: &BTreeSet::new(),
            significant_digits: 4,
        },
        Some(&moved_dc),
        Some(&moved_report),
        None,
    )
    .with_baseline(baseline, true, Some(&moved_dc), Some(&moved_report));
    assert_eq!(plan.changed, Some(3));
}

/// A transistor outside its gain region is flagged, one in it is not, and
/// the summary adds up the power the devices report.
#[test]
fn the_summary_flags_bias_and_adds_up_dissipation() {
    assert!(off_bias("MOSFET", "triode"));
    assert!(off_bias("MOSFET", "cutoff"));
    assert!(!off_bias("MOSFET", "saturation"));
    assert!(!off_bias("BJT", "active"));
    assert!(off_bias("BJT", "saturation"));
    assert!(!off_bias("DIODE", "forward"));

    let (_, mut report) = evidence_fixture(0, 3);
    report.entries[1].region = Some("triode");
    for (entry, power) in report.entries.iter_mut().zip([1.0e-3, 4.0e-3, 0.5e-3]) {
        entry.params.push(("power", power));
    }
    let summary = OpSummary::of(None, Some(&report));
    let name = report.entries[1].name.clone();
    let devices = summary.power.expect("the devices state their power");
    assert_eq!(
        devices.rows(4),
        [
            ("Dissipated", "5.500 mW".to_owned(), true),
            ("Largest", format!("{name} \u{b7} 4.000 mW"), false),
        ]
    );
    let note = devices.left_out().expect("the resistors are not in it");
    assert!(note.contains("run the analysis again"), "{note}");

    // A run that states every part's power is read by that alone.
    let every_part = |uncounted| {
        let dc = DcOpResult {
            power: Some(PowerBalance {
                dissipated: 54.6e-3,
                largest: Some(("R1".to_owned(), 35.4e-3)),
                delivered: 54.6e-3,
                uncounted,
            }),
            ..DcOpResult::default()
        };
        OpSummary::of(Some(&dc), Some(&report)).power.unwrap()
    };
    assert_eq!(
        every_part(0).rows(4),
        [
            ("Dissipated", "54.60 mW".to_owned(), true),
            ("Largest", "R1 \u{b7} 35.40 mW".to_owned(), false),
            ("Delivered by sources", "54.60 mW".to_owned(), false),
        ]
    );
    assert_eq!(every_part(0).left_out(), None);
    let note = every_part(3).left_out().expect("three are missing");
    assert!(note.starts_with("3 parts are not counted"), "{note}");
    assert_eq!(
        summary.off_bias,
        [(report.entries[1].name.clone(), "triode")]
    );
    assert_eq!(summary.biased, 3);
    assert_eq!(summary.gain_regions, ["saturation"]);
}

#[test]
fn every_transistor_in_its_gain_region_reads_as_a_sentence() {
    assert_eq!(
        gain_region_words(1, &["saturation"]),
        "1 transistor, saturation"
    );
    assert_eq!(gain_region_words(2, &["saturation"]), "all 2 in saturation");
    assert_eq!(
        gain_region_words(3, &["saturation", "forward"]),
        "all 3 in saturation or forward active"
    );
}
