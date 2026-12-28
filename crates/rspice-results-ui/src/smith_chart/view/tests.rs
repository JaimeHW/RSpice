use super::*;
use crate::smith_chart::circles::TwoPortFigures;
use crate::smith_chart::state::SmithCircleSet;
use rspice_results::network_matrix::two_port::{TwoPortNoiseParameters, TwoPortScattering};
use rspice_results::result_presentation::ResultPart;
use rspice_ui_kit::raster::{self, Canvas};
use std::sync::Arc;

/// An impedance reads at the chosen significant digits, not at two
/// decimals whatever the preference says, both parts under one unit.
#[test]
fn an_impedance_reads_at_the_chosen_significant_digits() {
    assert_eq!(
        impedance_readout(50.123_456, -12.345_678, 4),
        "50.12 \u{2212} 12.35j Ω"
    );
    assert_eq!(
        impedance_readout(50.123_456, 12.345_678, 6),
        "50.1235 + 12.3457j Ω"
    );
}

#[test]
fn an_admittance_is_the_reciprocal_impedance() {
    let (conductance, susceptance) = admittance_from_gamma(0.0, 0.0, 50.0).unwrap();
    assert!((conductance - 0.02).abs() < 1e-15 && susceptance.abs() < 1e-15);
    let gamma = Complex64::new(0.3, -0.4);
    let (resistance, reactance) = impedance_from_gamma(gamma.re, gamma.im, 50.0).unwrap();
    let (conductance, susceptance) = admittance_from_gamma(gamma.re, gamma.im, 50.0).unwrap();
    let admittance = 1.0 / Complex64::new(resistance, reactance);
    assert!((admittance - Complex64::new(conductance, susceptance)).norm() < 1e-15);
    // Γ = −1 is a short: no finite admittance.
    assert!(admittance_from_gamma(-1.0, 0.0, 50.0).is_none());
}

/// The marker readout states what ADS's does: frequency, Γ, Z and/or Y as
/// the grid reads, and VSWR.
#[test]
fn the_marker_reads_frequency_gamma_impedance_admittance_and_vswr() {
    let trace = owned_trace("S11", &[(1.0e9, 0.2, 0.0)], Some(50.0));
    let policy = QuantityPresentationPolicy::default();
    let keys = |grid| {
        sample_rows(&trace.view(0), 0, grid, &policy, 4)
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(SmithGrid::Impedance), ["f", "Γ", "Z₀", "Z", "VSWR"]);
    assert_eq!(keys(SmithGrid::Admittance), ["f", "Γ", "Z₀", "Y", "VSWR"]);
    assert_eq!(
        keys(SmithGrid::ImpedanceAdmittance),
        ["f", "Γ", "Z₀", "Z", "Y", "VSWR"]
    );
    let rows = sample_rows(
        &trace.view(0),
        0,
        SmithGrid::ImpedanceAdmittance,
        &policy,
        4,
    );
    assert_eq!(rows[1].1, "0.2000 \u{2220} 0.00\u{b0}");
    assert_eq!(rows[3].1, "75.00 + 0.00j Ω");
    assert_eq!(rows[4].1, "13.33 + 0.00j mS");
    assert_eq!(rows[5].1, "1.500 : 1");
}

/// A trace's columns, owned for a test.
struct OwnedTrace {
    name: String,
    frequencies: HeldColumn,
    real: HeldColumn,
    imaginary: HeldColumn,
    reference: Option<f64>,
}

impl OwnedTrace {
    fn view(&self, index: usize) -> SmithPlotTrace<'_> {
        SmithPlotTrace {
            index,
            name: &self.name,
            frequencies: self.frequencies.clone(),
            real: self.real.clone(),
            imaginary: self.imaginary.clone(),
            reference_impedance_ohm: self.reference,
            visible: true,
            removable: false,
            cache_key: ResultPart::fixture(index as u64),
        }
    }
}

fn owned_trace(name: &str, points: &[(f64, f64, f64)], reference: Option<f64>) -> OwnedTrace {
    OwnedTrace {
        name: name.to_owned(),
        frequencies: points
            .iter()
            .map(|point| point.0)
            .collect::<Vec<_>>()
            .into(),
        real: points
            .iter()
            .map(|point| point.1)
            .collect::<Vec<_>>()
            .into(),
        imaginary: points
            .iter()
            .map(|point| point.2)
            .collect::<Vec<_>>()
            .into(),
        reference,
    }
}

const SIZE: egui::Vec2 = egui::vec2(560.0, 560.0);

/// Render the chart alone; returns the canvas and the plot rectangle.
fn render_chart(
    traces: &[OwnedTrace],
    visible: bool,
    sheet: &SmithSheetState,
    figures: Option<&TwoPortFigures>,
    pin: Option<(usize, usize)>,
) -> (Canvas, egui::Rect) {
    let mut cache = plot::DecimationCache::default();
    let mut plot_rect = egui::Rect::NOTHING;
    let circles = figures
        .map(|figures| figures.circles(sheet.circles, &sheet.gain_db, &sheet.noise_db))
        .unwrap_or_default();
    let canvas = raster::render(SIZE, |ui, _| {
        let views = traces
            .iter()
            .enumerate()
            .map(|(index, trace)| SmithPlotTrace {
                visible,
                ..trace.view(index)
            })
            .collect::<Vec<_>>();
        let mut view = PlotView::default();
        let mut markers = pin.into_iter().collect::<Vec<_>>();
        let chart = SmithChart {
            traces: &views,
            sheet,
            figures,
            circles: &circles,
            source: SmithSource::Network,
        };
        if let Some(frame) = show(
            ui,
            &chart,
            &mut view,
            &mut markers,
            &mut cache,
            &QuantityPresentationPolicy::default(),
            4,
            "SP",
        ) {
            plot_rect = frame.plot.plot_rect;
        }
    });
    (canvas, plot_rect)
}

/// The device pixel a Γ lands on.
fn pixel_of(rect: egui::Rect, gamma: Complex64) -> (usize, usize) {
    let at = crate::presentation::xy_screen_pos(
        rect,
        (gamma.re, gamma.im),
        (-1.12, 1.12),
        (-1.12, 1.12),
    );
    (at.x.round() as usize, at.y.round() as usize)
}

fn distance(a: egui::Color32, b: egui::Color32) -> i32 {
    (i32::from(a.r()) - i32::from(b.r())).abs()
        + (i32::from(a.g()) - i32::from(b.g())).abs()
        + (i32::from(a.b()) - i32::from(b.b())).abs()
}

/// The pixel in a 5×5 window that stands furthest from the plot well.
fn strongest_ink(canvas: &Canvas, well: egui::Color32, at: (usize, usize)) -> egui::Color32 {
    let mut best = well;
    for dy in 0..5 {
        for dx in 0..5 {
            if let Some(pixel) = canvas.pixel(at.0 + dx - 2, at.1 + dy - 2)
                && distance(pixel, well) > distance(best, well)
            {
                best = pixel;
            }
        }
    }
    best
}

/// Points on one grid family's circles that are far from every circle of
/// the other family, from the chart's rim and from its real axis.
fn probe_points(admittance: bool) -> Vec<Complex64> {
    let (own, other): (Vec<grid::GridCircle>, Vec<grid::GridCircle>) = {
        let impedance = GRID_VALUES
            .iter()
            .map(|value| grid::resistance_circle(*value))
            .chain(
                GRID_VALUES
                    .iter()
                    .flat_map(|value| [*value, -*value])
                    .map(grid::reactance_circle),
            )
            .collect::<Vec<_>>();
        let reflected = impedance
            .iter()
            .map(|circle| grid::GridCircle {
                center: -circle.center,
                radius: circle.radius,
            })
            .collect::<Vec<_>>();
        if admittance {
            (reflected, impedance)
        } else {
            (impedance, reflected)
        }
    };
    let mut points = Vec::new();
    for circle in &own {
        for step in 0..48 {
            let point = circle.center
                + Complex64::from_polar(circle.radius, f64::from(step) * 7.5f64.to_radians());
            let clear_of_other = other
                .iter()
                .all(|grid| ((point - grid.center).norm() - grid.radius).abs() > 0.06);
            // Clear of the Cartesian chrome the plot engine rules at the
            // half-unit ticks as well.
            let clear_of_ticks = [-1.0, -0.5, 0.0, 0.5, 1.0]
                .iter()
                .all(|tick: &f64| (point.re - tick).abs() > 0.05 && (point.im - tick).abs() > 0.05);
            if point.norm() < 0.9 && clear_of_other && clear_of_ticks {
                points.push(point);
            }
        }
    }
    assert!(points.len() >= 4, "too few probe points: {}", points.len());
    points
}

/// The tokens a raster render paints with.
fn raster_tokens() -> Arc<Tokens> {
    let mut tokens = None;
    let _ = raster::render(egui::vec2(8.0, 8.0), |ui, _| {
        tokens = Some(Tokens::get(ui.ctx()));
    });
    tokens.expect("the pass ran")
}

fn hidden_trace() -> OwnedTrace {
    owned_trace("S11", &[(1.0e9, 0.0, 0.0), (2.0e9, 0.1, 0.0)], Some(50.0))
}

/// Each grid mode draws its own family and only its own family, and the
/// Z+Y chart draws the admittance family in its own ink.
#[test]
fn each_grid_mode_draws_exactly_its_circles() {
    let trace = [hidden_trace()];
    let impedance_points = probe_points(false);
    let admittance_points = probe_points(true);
    let mut renders = Vec::new();
    for mode in [
        SmithGrid::Impedance,
        SmithGrid::Admittance,
        SmithGrid::ImpedanceAdmittance,
    ] {
        let sheet = SmithSheetState {
            grid: mode,
            ..SmithSheetState::default()
        };
        renders.push((mode, render_chart(&trace, false, &sheet, None, None)));
    }
    let well = {
        let (canvas, rect) = &renders[0].1;
        // The well colour at the chart centre's upper-left, inside the
        // disc and off every grid line.
        let (x, y) = pixel_of(*rect, Complex64::new(-0.08, 0.92));
        canvas.pixel(x, y).unwrap()
    };
    let inked = |canvas: &Canvas, rect: egui::Rect, gamma: Complex64| {
        distance(strongest_ink(canvas, well, pixel_of(rect, gamma)), well) > 24
    };
    for (mode, (canvas, rect)) in &renders {
        for point in &impedance_points {
            assert_eq!(
                inked(canvas, *rect, *point),
                mode.draws_impedance(),
                "{mode:?}: impedance grid at {point}"
            );
        }
        for point in &admittance_points {
            assert_eq!(
                inked(canvas, *rect, *point),
                mode.draws_admittance(),
                "{mode:?}: admittance grid at {point}"
            );
        }
    }
    // On the Z+Y chart the two families do not share an ink.
    let (canvas, rect) = &renders[2].1;
    let z_ink = strongest_ink(canvas, well, pixel_of(*rect, impedance_points[0]));
    let y_ink = strongest_ink(canvas, well, pixel_of(*rect, admittance_points[0]));
    assert!(distance(z_ink, y_ink) > 30, "{z_ink:?} vs {y_ink:?}");
}

fn amplifier() -> TwoPortFigures {
    let polar = |m: f64, a: f64| Complex64::from_polar(m, a.to_radians());
    TwoPortFigures {
        frequency: 1.4e9,
        index: 0,
        scattering: TwoPortScattering {
            s11: polar(0.533, 176.6),
            s12: polar(0.06, 58.4),
            s21: polar(2.800, 64.5),
            s22: polar(0.604, -58.3),
        },
        reference_impedances_ohm: [50.0, 50.0],
        noise: Some(TwoPortNoiseParameters {
            minimum_noise_factor: 10f64.powf(0.16),
            noise_resistance_ohm: 20.0,
            optimum_source_reflection: polar(0.62, 100.0),
            reference_impedance_ohm: 50.0,
        }),
    }
}

/// A gain circle is drawn where its formula puts it, in the gain ink.
#[test]
fn a_gain_circle_is_drawn_where_its_formula_puts_it() {
    let trace = [hidden_trace()];
    let figures = amplifier();
    let sheet = SmithSheetState {
        circles: SmithCircleSet {
            power_gain: true,
            ..SmithCircleSet::default()
        },
        gain_db: vec![13.0],
        ..SmithSheetState::default()
    };
    let (canvas, rect) = render_chart(&trace, false, &sheet, Some(&figures), None);
    let circle = figures
        .scattering
        .power_gain_circle(10f64.powf(1.3))
        .unwrap();
    let gain_ink = raster_tokens().color.traces[4];
    let mut hits = 0;
    for step in 0..12 {
        let point = circle.center
            + Complex64::from_polar(circle.radius, f64::from(step) * 30f64.to_radians() + 0.1);
        if point.norm() > 0.95 {
            continue;
        }
        let drawn = strongest_ink(&canvas, canvas.background(), pixel_of(rect, point));
        if distance(drawn, gain_ink) < 120 {
            hits += 1;
        }
    }
    assert!(
        hits >= 8,
        "only {hits} of the circle's points carry its ink"
    );
}

/// The legend lists exactly the loci the chart draws, each in the ink its
/// curve is drawn in. The loci it opens with take the first colours, and a
/// term the reader adds takes a later one without recolouring them.
#[test]
fn the_legend_lists_exactly_the_loci_drawn_in_their_inks() {
    let owned = ["Sdd11", "Sdd12", "Sdd21", "Sdd22", "Scc11", "Scc22"]
        .map(|name| owned_trace(name, &[(1.0e9, 0.1, 0.0), (2.0e9, 0.2, 0.0)], None));
    let drawn = [true, false, false, true, true, true];
    let traces = owned
        .iter()
        .enumerate()
        .map(|(index, trace)| SmithPlotTrace {
            visible: drawn[index],
            ..trace.view(index)
        })
        .collect::<Vec<_>>();
    let palette = raster_tokens().color.traces;
    let inks = drawn_inks(&traces, &palette);
    let names = traces
        .iter()
        .map(|trace| trace.name.to_owned())
        .collect::<Vec<_>>();
    let (slots, chips) = legend_chips(&names, &inks);
    assert_eq!(slots, [0, 3, 4, 5]);
    assert_eq!(
        chips.iter().map(|chip| chip.name).collect::<Vec<_>>(),
        ["Sdd11", "Sdd22", "Scc11", "Scc22"]
    );
    assert!(chips.iter().all(|chip| chip.on));
    for (slot, chip) in slots.iter().zip(&chips) {
        assert_eq!(
            Some(chip.color),
            inks[*slot],
            "{} is drawn in its chip's ink",
            chip.name
        );
    }
    assert_eq!(
        chips.iter().map(|chip| chip.color).collect::<Vec<_>>(),
        palette[..4],
        "the four loci take the palette's first four colours"
    );
    assert_eq!(inks[1], None);
    assert_eq!(inks[2], None);

    let added = owned
        .iter()
        .enumerate()
        .map(|(index, trace)| SmithPlotTrace {
            visible: drawn[index] || index == 2,
            ..trace.view(index)
        })
        .collect::<Vec<_>>();
    let added = drawn_inks(&added, &palette);
    assert_eq!(
        added[2],
        Some(palette[4 % palette.len()]),
        "Sdd21 takes a later colour"
    );
    for slot in [0, 3, 4, 5] {
        assert_eq!(added[slot], inks[slot], "adding Sdd21 recolours nothing");
    }
}
