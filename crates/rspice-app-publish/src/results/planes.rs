//! Curves that each have their own x and y.

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{
    Axis, BoxPlot, Content, Grid, Mark, Plane, PlaneCurve, TraceStyle,
};
use rspice_results::nyquist::NyquistData;
use rspice_results::plot_axis::XScale;
use rspice_results::population::{PopulationData, TrialStatus, least_squares};
use rspice_results::result_presentation::ResultViewer;
use rspice_results_ui::box_violin::drawn_boxes;
use rspice_results_ui::eye_diagram::EyeDiagramState;
use rspice_results_ui::eye_diagram::view::{DrawnBathtub, metric_rows, opening_levels};
use rspice_results_ui::nyquist::view::{NyquistStability, critical_frame, margin_tags};
use rspice_results_ui::scatter::cloud as drawn_cloud;
use rspice_results_ui::sheet_view::{Locus, SheetView};
use rspice_ui_kit::tokens::Tokens;

use super::curves::{Column, Picture, axis, colour};
use super::strips::network;
use super::{Drawn, Spelling, Writer, ink, list, row};
use crate::BuildError;

/// How strongly one pass of an eye is drawn, so that many of them add up to
/// the density the window shows.
fn opacity(passes: usize) -> f32 {
    (4.0 / (passes.max(1) as f32).sqrt()).clamp(0.06, 1.0)
}

pub(super) async fn eye(
    view: &SheetView,
    eye: &EyeDiagramState,
    unit: &str,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    let shown = view.session.plot_view(ResultViewer::Eye, 0);
    let (data, settings) = (&eye.data, eye.settings());
    let mut picture = Picture::default();
    // The passes follow each other in one curve, with a gap between them.
    let (mut time, mut level) = (Vec::new(), Vec::new());
    for pass in &data.traces {
        if !time.is_empty() {
            time.push(f64::NAN);
            level.push(f64::NAN);
        }
        time.extend_from_slice(&pass.time);
        level.extend_from_slice(&pass.amplitude);
        picture.line(
            ink(0),
            &pass.time.to_vec().into(),
            &pass.amplitude.clone().into(),
            XScale::Linear,
        );
    }
    let time = Column::from(time);
    let data_of_passes = out.columns(&time, &[time.clone(), level.into()]).await?;
    let mut lists = vec![list(
        "",
        metric_rows(
            &eye.measurements,
            unit,
            settings.opening_ber,
            spelling.digits,
        )
        .into_iter()
        .map(|(name, value)| row(name, value))
        .collect(),
    )];
    let mut masks = Vec::new();
    if settings.show_mask {
        let outline = settings.mask.polygon(eye.mask_frame()).points;
        masks.push(outline.into_iter().map(|(x, y)| [x, y]).collect());
        let (inside, tested) = (settings.mask.violation_count, settings.mask.total_samples);
        lists.push(list(
            "Mask",
            vec![row("Samples inside", format!("{inside} of {tested}"))],
        ));
    }
    let passes = data.traces.len();
    let plane = Plane {
        x: axis(
            "",
            "UI",
            XScale::Linear,
            shown.x.or(Some((0.0, f64::from(data.ui_count.max(1))))),
        ),
        y: axis(
            "",
            unit,
            XScale::Linear,
            shown.y.or(Some(opening_levels(data))),
        ),
        data: vec![data_of_passes],
        curves: vec![PlaneCurve {
            opacity: opacity(passes),
            ..curve("", ink(0), TraceStyle::Line, (0, 0, 1))
        }],
        masks,
        about: match passes {
            1 => "1 pass".to_owned(),
            _ => format!("{passes} passes"),
        },
        ..empty_plane()
    };
    let mut figures = vec![Drawn {
        picture: picture.draw(),
        lists,
        ..Drawn::new(Content::Plane(plane))
    }];
    if !eye.measurements.bathtub.measured.is_empty() {
        let drawn = DrawnBathtub::of(eye);
        figures.push(super::spectra::bathtub(drawn, settings.opening_ber, out).await?);
    }
    Ok(figures)
}

pub(super) async fn nyquist(
    view: &SheetView,
    data: &NyquistData,
    stability: NyquistStability,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let shown = view.session.plot_view(ResultViewer::Nyquist, 0);
    let of = |value: fn(&rspice_results::nyquist::NyquistPoint) -> f64| -> Column {
        data.points.iter().map(value).collect::<Vec<_>>().into()
    };
    let frequency = of(|point| point.frequency);
    let (real, imaginary) = (of(|point| point.real), of(|point| point.imag));
    let mirrored = of(|point| -point.imag);
    let mut picture = Picture::default();
    picture.line(ink(0), &real, &imaginary, XScale::Linear);
    picture.line(ink(0), &real, &mirrored, XScale::Linear);
    let samples = out
        .columns(&frequency, &[real, imaginary, mirrored])
        .await?;
    let (fitted_x, fitted_y) = critical_frame(Some(stability));
    let mut marks = vec![Mark {
        at: [-1.0, 0.0],
        text: "\u{2212}1 + j0".to_owned(),
        value: None,
    }];
    marks.extend(
        margin_tags(stability, &spelling.quantities, spelling.digits)
            .into_iter()
            .map(|(x, y, text)| Mark {
                at: [x, y],
                text,
                value: None,
            }),
    );
    let point = Some(axis("Frequency", "Hz", XScale::Log10, None));
    let plane = Plane {
        x: axis("Real part", "", XScale::Linear, shown.x.or(Some(fitted_x))),
        y: axis(
            "Imaginary part",
            "",
            XScale::Linear,
            shown.y.or(Some(fitted_y)),
        ),
        grid: Grid::UnitCircle,
        equal: true,
        data: vec![samples],
        curves: vec![
            PlaneCurve {
                point: point.clone(),
                ..curve(&data.name, ink(0), TraceStyle::Line, (0, 0, 1))
            },
            PlaneCurve {
                point,
                opacity: 0.4,
                ..curve("L(\u{2212}j\u{3c9})", ink(0), TraceStyle::Line, (0, 0, 2))
            },
        ],
        marks,
        ..empty_plane()
    };
    Ok(Drawn {
        picture: picture.draw(),
        ..Drawn::new(Content::Plane(plane))
    })
}

/// A Smith chart or a polar plot.
pub(super) async fn loci(
    view: &SheetView,
    loci: &[Locus],
    analysis: &AnalysisResult,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let smith = view.viewer == ResultViewer::Smith;
    let shown = view.session.plot_view(view.viewer, 0);
    let mut picture = Picture::default();
    let (mut samples, mut curves, mut marks) = (Vec::new(), Vec::new(), Vec::new());
    for locus in loci {
        let column = |samples: &[f64]| Column::from(samples.to_vec());
        let (real, imaginary) = (column(&locus.real), column(&locus.imaginary));
        if real.is_empty() {
            continue;
        }
        picture.line(ink(locus.ink), &real, &imaginary, XScale::Linear);
        samples.push((column(&locus.frequencies), [real, imaginary]));
        curves.push(PlaneCurve {
            net: out.net_of(&locus.name),
            point: Some(axis("Frequency", "Hz", XScale::Log10, None)),
            ..curve(
                &locus.name,
                ink(locus.ink),
                TraceStyle::Line,
                (curves.len() as u32, 0, 1),
            )
        });
        marks.extend(locus.marked.iter().filter_map(|index| {
            let hertz = *locus.frequencies.get(*index)?;
            Some(Mark {
                at: [*locus.real.get(*index)?, *locus.imaginary.get(*index)?],
                text: rspice_results::number_format::fmt_si_significant(hertz, "Hz", 4),
                value: None,
            })
        }));
    }
    if curves.is_empty() {
        return Err(BuildError::nothing("No curve is shown."));
    }
    let samples = samples.iter().map(|(x, columns)| (x, columns.as_slice()));
    let mut data = out.curves(samples).await?;
    let drawn: Vec<_> = (curves.iter())
        .map(|curve| (curve.name.clone(), curve.colour))
        .collect();
    let network = network(analysis, &drawn, &mut data, out).await?;
    // The chart has one impedance in its middle, so ports of different ones
    // leave it unsaid.
    let mut references = loci.iter().filter_map(|locus| locus.reference_ohm);
    let reference = references
        .next()
        .filter(|first| smith && references.all(|other| other == *first));
    let unit = loci.first().map_or("", |locus| locus.unit.as_str());
    let plane = Plane {
        x: axis("Real part", unit, XScale::Linear, shown.x),
        y: axis("Imaginary part", unit, XScale::Linear, shown.y),
        grid: if smith { Grid::Smith } else { Grid::Polar },
        equal: true,
        reference,
        data,
        curves,
        marks,
        network,
        ..empty_plane()
    };
    Ok(Drawn {
        picture: picture.draw(),
        ..Drawn::new(Content::Plane(plane))
    })
}

/// One measured value of each run against another.
pub(super) async fn cloud(
    view: &SheetView,
    plan: &PopulationData,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let sheet = &view.session.scatter;
    let shown = view.session.plot_view(ResultViewer::Scatter, 0);
    let cloud = drawn_cloud(plan, sheet).map_err(BuildError::nothing)?;
    let failing = |row: usize| {
        sheet.color_by_status && plan.status.get(row).copied() == Some(TrialStatus::Failing)
    };
    let mut plane = Plane {
        x: axis(
            &cloud.x.name,
            &cloud.x.unit,
            XScale::Linear,
            shown.x.or(Some(cloud.x_range)),
        ),
        y: axis(
            &cloud.y.name,
            &cloud.y.unit,
            XScale::Linear,
            shown.y.or(Some(cloud.y_range)),
        ),
        about: format!("{} runs", cloud.points.len()),
        ..empty_plane()
    };
    let failed = colour(Tokens::default().color.err);
    let any_fails = cloud.points.iter().any(|(row, ..)| failing(*row));
    for (fails, name, ink) in [(false, "Passes", ink(0)), (true, "Fails", failed)] {
        let points = cloud
            .points
            .iter()
            .filter(|(row, ..)| failing(*row) == fails);
        let (mut trials, mut x, mut y) = (Vec::new(), Vec::new(), Vec::new());
        for (row, at_x, at_y) in points {
            trials.push(*row as f64 + 1.0);
            x.push(*at_x);
            y.push(*at_y);
        }
        if trials.is_empty() {
            continue;
        }
        let samples = out.columns(&trials.into(), &[x.into(), y.into()]).await?;
        plane.data.push(samples);
        plane.curves.push(PlaneCurve {
            point: Some(axis("Run", "", XScale::Linear, None)),
            ..curve(
                if any_fails { name } else { "" },
                ink,
                TraceStyle::Dots,
                (plane.data.len() as u32 - 1, 0, 1),
            )
        });
    }
    let xs: Vec<f64> = cloud.points.iter().map(|(_, x, _)| *x).collect();
    let ys: Vec<f64> = cloud.points.iter().map(|(_, _, y)| *y).collect();
    if let Some((slope, offset)) = least_squares(&xs, &ys).filter(|_| sheet.fit) {
        let ends = [cloud.x_range.0, cloud.x_range.1];
        let line = ends.map(|x| slope * x + offset);
        let x = Column::from(ends.to_vec());
        let line = out.columns(&x, &[x.clone(), line.to_vec().into()]).await?;
        plane.data.push(line);
        plane.curves.push(curve(
            "Least squares",
            colour(Tokens::default().color.text),
            TraceStyle::Line,
            (plane.data.len() as u32 - 1, 0, 1),
        ));
    }
    Ok(Drawn::new(Content::Plane(plane)))
}

pub(super) fn boxes(view: &SheetView, plan: &PopulationData) -> Result<Drawn, BuildError> {
    let drawn = drawn_boxes(plan, &view.session.box_violin).map_err(BuildError::nothing)?;
    let shown = view.session.plot_view(ResultViewer::BoxViolin, 0);
    let unit = drawn.first().map_or("", |drawn| drawn.unit.as_str());
    let samples = drawn.first().map_or(0, |drawn| drawn.statistics.count);
    let plane = Plane {
        y: axis("", unit, XScale::Linear, shown.y),
        about: format!("{samples} runs"),
        boxes: drawn
            .iter()
            .map(|drawn| {
                let at = &drawn.statistics;
                BoxPlot {
                    name: drawn.name.clone(),
                    at: [at.whisker_low, at.q1, at.median, at.q3, at.whisker_high],
                    outside: drawn.outliers.clone(),
                }
            })
            .collect(),
        ..empty_plane()
    };
    Ok(Drawn::new(Content::Plane(plane)))
}

fn empty_plane() -> Plane {
    Plane {
        x: Axis::default(),
        y: Axis::default(),
        grid: Grid::Square,
        equal: false,
        reference: None,
        data: Vec::new(),
        curves: Vec::new(),
        boxes: Vec::new(),
        masks: Vec::new(),
        marks: Vec::new(),
        about: String::new(),
        network: None,
    }
}

/// A curve through the columns `x` and `y` of `data`.
fn curve(
    name: &str,
    colour: rspice_publication::format::Colour,
    style: TraceStyle,
    (data, x, y): (u32, u32, u32),
) -> PlaneCurve {
    PlaneCurve {
        name: name.to_owned(),
        net: String::new(),
        colour,
        style,
        opacity: 1.0,
        data,
        x,
        y,
        point: None,
    }
}
