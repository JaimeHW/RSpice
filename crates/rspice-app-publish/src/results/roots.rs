//! Poles, zeros and the multipliers of a periodic orbit.

use rspice_publication::format::{Colour, Content, Grid, RootGroup, RootMark, Roots};
use rspice_results::number_format::{fmt_column_reading, fmt_si_significant};
use rspice_results::pole_zero::data::{PoleZeroData, RootType};
use rspice_results_ui::floquet::{FloquetData, ModeVerdict, verdict_text};
use rspice_ui_kit::tokens::Tokens;

use super::curves::colour;
use super::{Drawn, Spelling, ink, list, row};
use crate::BuildError;

pub(super) fn pole_zero(data: &PoleZeroData, spelling: &Spelling) -> Result<Drawn, BuildError> {
    let of = |kind: RootType| -> Vec<[f64; 2]> {
        data.roots
            .iter()
            .filter(|root| root.root_type == kind)
            .map(|root| [root.real, root.imag])
            .filter(|at| at.iter().all(|value| value.is_finite()))
            .collect()
    };
    let groups = vec![
        group("Poles", "Pole", RootMark::Cross, ink(0), of(RootType::Pole)),
        group(
            "Zeros",
            "Zero",
            RootMark::Circle,
            ink(1),
            of(RootType::Zero),
        ),
    ];
    let mut drawn = roots("rad/s", Grid::Square, groups)?;
    if let Some(gain) = data.gain {
        let gain = fmt_column_reading(gain, "", spelling.digits);
        drawn.lists.push(list("", vec![row("Gain", gain)]));
    }
    Ok(drawn)
}

pub(super) fn floquet(data: &FloquetData, spelling: &Spelling) -> Result<Drawn, BuildError> {
    let colours = Tokens::default().color;
    let of = |verdict: ModeVerdict| -> Vec<[f64; 2]> {
        data.modes
            .iter()
            .filter(|mode| mode.verdict(data.band) == verdict)
            .map(|mode| [mode.multiplier.0, mode.multiplier.1])
            .filter(|at| at.iter().all(|value| value.is_finite()))
            .collect()
    };
    let dot = RootMark::Dot;
    let groups = vec![
        group("Stable", "Stable", dot, ink(0), of(ModeVerdict::Stable)),
        group(
            "Marginal",
            "Marginal",
            dot,
            colour(colours.warn),
            of(ModeVerdict::Marginal),
        ),
        group(
            "Unstable",
            "Unstable",
            dot,
            colour(colours.err),
            of(ModeVerdict::Unstable),
        ),
        group(
            "Phase mode",
            "Phase mode",
            RootMark::Circle,
            ink(1),
            of(ModeVerdict::Phase),
        ),
    ];
    let mut drawn = roots("", Grid::UnitCircle, groups)?;
    drawn.lists.push(list(
        "",
        vec![
            row("Orbit", verdict_text(data)),
            row(
                "Period",
                fmt_si_significant(data.period_s, "s", spelling.digits),
            ),
        ],
    ));
    Ok(drawn)
}

fn group(name: &str, one: &str, mark: RootMark, colour: Colour, at: Vec<[f64; 2]>) -> RootGroup {
    RootGroup {
        name: name.to_owned(),
        one: one.to_owned(),
        mark,
        colour,
        at,
    }
}

fn roots(unit: &str, grid: Grid, mut groups: Vec<RootGroup>) -> Result<Drawn, BuildError> {
    groups.retain(|group| !group.at.is_empty());
    if groups.is_empty() {
        return Err(BuildError::nothing("The analysis found no roots."));
    }
    Ok(Drawn::new(Content::Roots(Roots {
        unit: unit.to_owned(),
        grid,
        groups,
    })))
}
