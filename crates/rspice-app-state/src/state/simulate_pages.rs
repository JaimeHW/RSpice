//! The Simulate and Verify workspaces' pages: which page a command opens,
//! the order each workspace's navigator lists them in, and the page a
//! session reopens on. The session keeps them by name, so they sit in the
//! shared model with the Models workspace's pages.

use rspice_simulation_contract::run_set::RunMode;
use serde::{Deserialize, Serialize};

/// A view of the Verify workspace. Each has one name, [`Self::label`],
/// wherever the reader meets it: the menu, the navigator, the palette, the
/// view's toolbar and the inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VerificationPage {
    /// Every specification of the plan judged against the run: where Verify
    /// opens.
    #[default]
    Specifications,
    Corners,
    MonteCarlo,
    Checks,
    Reference,
}

impl VerificationPage {
    pub const NAVIGATION: [Self; 5] = [
        Self::Specifications,
        Self::Corners,
        Self::MonteCarlo,
        Self::Checks,
        Self::Reference,
    ];

    /// The view's one name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Specifications => "Specifications",
            Self::Corners => "Corners",
            Self::MonteCarlo => "Monte Carlo",
            Self::Checks => "Checks",
            Self::Reference => "Reference",
        }
    }
}

/// Simulation Studio setup route.
///
/// The analyses page owns the ordered plan and its per-analysis forms; the
/// remaining pages own one plan-scoped concern each. Every route is backed by
/// state the run actually consumes, so a page can never present a control that
/// does not reach the engine.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SimulationPage {
    #[default]
    Analyses,
    Excitations,
    Variables,
    Outputs,
    RunSet,
    /// How the trials of a Monte Carlo run are drawn, and what they vary.
    MonteCarlo,
    /// What an optimization tunes, and the goals it tunes toward.
    Optimization,
    Models,
    ConnectRules,
    Solver,
}

impl SimulationPage {
    /// Navigation order, matching the order a plan is authored in: the
    /// analyses first, then what they are parameterized by, what they produce
    /// and keep, what they are swept over, drawn over or tuned by (one page
    /// for each run mode), what they are bound against, what converts at
    /// their analog/digital boundaries and how they are solved. What judges
    /// them is Verify's.
    pub const NAVIGATION: [Self; 10] = [
        Self::Analyses,
        Self::Excitations,
        Self::Variables,
        Self::Outputs,
        Self::RunSet,
        Self::MonteCarlo,
        Self::Optimization,
        Self::Models,
        Self::ConnectRules,
        Self::Solver,
    ];

    /// The page's one name, wherever the reader meets it: the navigator, the
    /// page's own bar, the menu, the palette and a link.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Analyses => "Analyses",
            Self::Excitations => "Stimuli",
            Self::Variables => "Variables",
            Self::Outputs => "Outputs",
            Self::RunSet => "Corners & sweeps",
            Self::MonteCarlo => "Monte Carlo",
            Self::Optimization => "Optimization",
            Self::Models => "Models",
            Self::ConnectRules => "Connect rules",
            Self::Solver => "Options",
        }
    }

    /// The page that sets `mode` up.
    pub const fn of_run_mode(mode: RunMode) -> Self {
        match mode {
            RunMode::SweepsAndCorners => Self::RunSet,
            RunMode::MonteCarlo => Self::MonteCarlo,
            RunMode::Optimization => Self::Optimization,
        }
    }

    /// The run mode this page sets up, on the three pages that set one up.
    pub const fn run_mode(self) -> Option<RunMode> {
        match self {
            Self::RunSet => Some(RunMode::SweepsAndCorners),
            Self::MonteCarlo => Some(RunMode::MonteCarlo),
            Self::Optimization => Some(RunMode::Optimization),
            _ => None,
        }
    }
}
