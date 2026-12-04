//! Harmonic balance solver configuration.

use crate::field_refusal::Refusals;
use serde::{Deserialize, Serialize};

/// Solver type for Harmonic Balance
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HbSolverType {
    /// Standard Newton-Raphson
    #[default]
    Newton,
    /// Krylov subspace (GMRES) for large circuits
    Krylov,
}

/// Configuration for a single tone in multi-tone HB
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HbToneConfig {
    /// Tone frequency (Hz)
    pub frequency: f64,
    /// Number of harmonics for this tone
    pub harmonics: u32,
    /// Tone name/label
    pub name: String,
    /// Optional independent source name this tone should drive.
    pub source: Option<String>,
}

impl HbToneConfig {
    /// Create new tone
    pub fn new(frequency: f64, harmonics: u32) -> Self {
        Self {
            frequency,
            harmonics,
            name: String::new(),
            source: None,
        }
    }

    /// Set tone name
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Set optional source routing for this tone.
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        let source = source.into();
        self.source = if source.trim().is_empty() {
            None
        } else {
            Some(source)
        };
        self
    }
}

impl Default for HbToneConfig {
    fn default() -> Self {
        Self {
            frequency: 1e9,
            harmonics: 9,
            name: String::new(),
            source: None,
        }
    }
}

/// Harmonic Balance analysis configuration
///
/// Commercial-grade configuration matching Cadence Spectre HB parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HbConfig {
    /// Fundamental frequency (Hz) - primary tone
    pub fundamental_freq: f64,
    /// Number of harmonics (DC through Nth)
    pub num_harmonics: u32,
    /// Optional source routing for primary tone
    pub fundamental_source: Option<String>,
    /// Additional tones for multi-tone analysis
    pub additional_tones: Vec<HbToneConfig>,
    /// Oversampling factor for FFT (anti-aliasing)
    pub oversample: u32,
    /// Maximum mixing order for multi-tone
    pub max_mixing_order: u32,
    /// Relative convergence tolerance
    pub reltol: f64,
    /// Absolute convergence tolerance
    pub abstol: f64,
    /// Maximum Newton iterations
    pub maxiter: u32,
    /// Newton damping factor: the scale the line search gives its first trial
    /// step. `[0.1, 1]`, which is the domain `HbConfig::with_damping` bounds
    /// an authored factor to in the engine.
    pub damping: f64,
    /// Smallest step scale the line search takes before it settles for the
    /// best trial it saw. `(0, damping]`.
    pub min_damping: f64,
    /// Exact number of time-domain collocation points, or `None` for the
    /// solver's own oversampled power-of-two grid.
    pub collocation_points: Option<u32>,
    /// Solver type
    pub solver: HbSolverType,
    /// GMRES restart parameter (for Krylov)
    pub gmres_restart: u32,
    /// Enable source stepping for difficult convergence
    pub source_stepping: bool,
    /// Solve Newton steps with the exact real-split Jacobian rather than the
    /// Toeplitz-only complex one. Both converge to the same spectra; the exact
    /// path takes fewer iterations to get there.
    pub use_exact_jacobian: bool,
    /// Verbose logging
    pub verbose: bool,
}

impl Default for HbConfig {
    fn default() -> Self {
        Self {
            fundamental_freq: 1e9, // 1 GHz RF default
            num_harmonics: 9,      // DC through 9th harmonic
            fundamental_source: None,
            additional_tones: Vec::new(),
            oversample: 2,            // 2x oversampling (Spectre default)
            max_mixing_order: 5,      // Typical for 2-tone IMD
            reltol: 1e-6,             // Spectre default
            abstol: 1e-12,            // 1 pA absolute
            maxiter: 100,             // Spectre default
            damping: 1.0,             // Full Newton step
            min_damping: 0.01,        // The floor the HB line search backtracks to
            collocation_points: None, // The solver's own oversampled grid
            solver: HbSolverType::Newton,
            gmres_restart: 30,
            source_stepping: false,
            use_exact_jacobian: true,
            verbose: false,
        }
    }
}

impl HbConfig {
    /// Emit a self-contained RSpice HB card. Named controls belong to this
    /// card, so distinct HB instances do not overwrite each other's options.
    pub fn to_spice(&self) -> String {
        let mut cmd = String::from(".hb");
        for frequency in std::iter::once(self.fundamental_freq)
            .chain(self.additional_tones.iter().map(|tone| tone.frequency))
        {
            cmd.push_str(&format!(" {frequency}"));
        }
        let harmonics = std::iter::once(self.num_harmonics)
            .chain(self.additional_tones.iter().map(|tone| tone.harmonics))
            .map(|count| count.to_string())
            .collect::<Vec<_>>()
            .join(",");
        cmd.push_str(&format!(" HARMS={harmonics}"));
        for (index, source) in std::iter::once(self.fundamental_source.as_deref())
            .chain(
                self.additional_tones
                    .iter()
                    .map(|tone| tone.source.as_deref()),
            )
            .enumerate()
        {
            if let Some(source) = source {
                cmd.push_str(&format!(" SOURCE{}={}", index + 1, source.trim()));
            }
        }
        cmd.push_str(&format!(
            " OVERSAMPLE={} MAXMIXING={} RELTOL={} ABSTOL={} MAXITER={} DAMPING={} MINDAMPING={} SOLVER={} GMRESRESTART={} SOURCESTEPPING={} EXACTJACOBIAN={} VERBOSE={}",
            self.oversample, self.max_mixing_order, self.reltol, self.abstol, self.maxiter,
            self.damping, self.min_damping,
            if self.solver == HbSolverType::Krylov { "KRYLOV" } else { "AUTO" },
            self.gmres_restart, self.source_stepping, self.use_exact_jacobian, self.verbose,
        ));
        if let Some(points) = self.collocation_points {
            cmd.push_str(&format!(" POINTS={points}"));
        } else {
            cmd.push_str(" POINTS=AUTO");
        }
        cmd
    }

    /// Validate configuration
    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`, each at the
    /// row of the form that holds it where one does.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if !self.fundamental_freq.is_finite() || self.fundamental_freq <= 0.0 {
            refused.refuse("Fundamental", "Fundamental frequency must be positive");
        }

        if self.num_harmonics == 0 {
            refused.refuse("Harmonics", "Number of harmonics must be at least 1");
        }
        if self
            .fundamental_source
            .as_deref()
            .map(str::trim)
            .is_some_and(|name| name.is_empty())
        {
            refused.refuse("Source", "Fundamental tone source cannot be empty");
        }

        if self.oversample < 2 {
            refused.refuse("Oversample", "Oversample factor must be at least 2");
        }

        if !self.reltol.is_finite() || self.reltol <= 0.0 || self.reltol >= 1.0 {
            refused.refuse(
                "Relative tolerance",
                "Relative tolerance must be between 0 and 1",
            );
        }

        if !self.abstol.is_finite() || self.abstol <= 0.0 {
            refused.refuse(
                "Absolute tolerance",
                "Absolute tolerance must be finite and positive",
            );
        }
        if self.max_mixing_order == 0 || !(1..=64).contains(&self.gmres_restart) {
            refused.refuse(
                if self.max_mixing_order == 0 {
                    "Mixing order"
                } else {
                    "GMRES restart"
                },
                "Mixing order must be positive and GMRES restart must be between 1 and 64",
            );
        }
        if self.maxiter == 0 {
            refused.refuse("Max iterations", "Maximum iterations must be at least 1");
        }

        // The engine's own authored domain, not a looser one: the core builder
        // bounds a factor to [0.1, 1] and the Python entry points refuse
        // outside it, so a form that accepted 0.05 would show a number no
        // solve ever takes. A first trial gentler than that is asked for with
        // the floor below, which the line search honours as authored.
        if !(0.1..=1.0).contains(&self.damping) {
            refused.refuse("Damping", "Damping factor must be between 0.1 and 1");
        }

        if refused.reads(&["Damping"])
            && (!self.min_damping.is_finite()
                || self.min_damping <= 0.0
                || self.min_damping > self.damping)
        {
            refused.refuse("Damping floor", format!(
                "Damping floor must be greater than 0 and no greater than the damping factor ({})",
                self.damping
            ));
        }

        if self
            .collocation_points
            .is_some_and(|points| points % 2 == 0)
        {
            refused.refuse(
                "Collocation points",
                "Collocation points must be an odd count",
            );
        }

        // Validate additional tones
        for (i, tone) in self.additional_tones.iter().enumerate() {
            if !tone.frequency.is_finite() || tone.frequency <= 0.0 {
                refused.refuse_whole(format!("Tone {} frequency must be positive", i + 2));
            }
            if tone.harmonics == 0 {
                refused.refuse_whole(format!("Tone {} harmonics must be at least 1", i + 2));
            }
            if tone
                .source
                .as_deref()
                .map(str::trim)
                .is_some_and(|name| name.is_empty())
            {
                refused.refuse_whole(format!("Tone {} source cannot be empty", i + 2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse the directive the way a run does: spliced into a deck and read
    /// back by the engine's own parser. Asserting on the emitted string alone
    /// is what let `.hb 1G harmonics=9 oversample=2` ship — every character of
    /// it looked plausible, and no HB plan could be prepared.
    fn parse_through_the_deck(config: &HbConfig) -> rspice_core::Netlist {
        let deck = format!(
            "hb round trip\nV1 in 0 SIN(0 1 1G)\nR1 in out 1k\nC1 out 0 1p\n{}\n.end\n",
            config.to_spice()
        );
        rspice_core::netlist::parse_netlist(&deck)
            .unwrap_or_else(|error| panic!("the emitted deck must parse: {error}\n{deck}"))
    }

    fn parsed_frequencies(config: &HbConfig) -> Vec<f64> {
        let netlist = parse_through_the_deck(config);
        let [rspice_core::netlist::AnalysisCommand::Hb(card)] = netlist.analyses.as_slice() else {
            panic!(
                "the deck must carry exactly one .HB command: {:?}",
                netlist.analyses
            );
        };
        card.frequencies.clone()
    }

    #[test]
    fn the_default_directive_parses_to_its_own_fundamental() {
        let config = HbConfig::default();
        assert!(config.to_spice().starts_with(".hb 1000000000 HARMS=9 "));
        assert_eq!(parsed_frequencies(&config), vec![config.fundamental_freq]);
    }

    #[test]
    fn every_tone_frequency_reaches_the_parsed_directive() {
        // The old emitter spelled extra tones `tone2=<f> tone2harm=<n>`, which
        // no dialect reads. Frequencies are what a `.HB` card carries, and a
        // multi-tone request carries all of them.
        let config = HbConfig {
            fundamental_freq: 2.0e9,
            additional_tones: vec![
                HbToneConfig::new(1.5e6, 3).with_name("tone2"),
                HbToneConfig::new(900.0, 2).with_name("tone3"),
            ],
            ..HbConfig::default()
        };

        assert!(
            config
                .to_spice()
                .starts_with(".hb 2000000000 1500000 900 HARMS=9,3,2 ")
        );
        assert_eq!(parsed_frequencies(&config), vec![2.0e9, 1.5e6, 900.0]);
    }

    #[test]
    fn authored_solver_settings_survive_the_executable_card() {
        let config = HbConfig {
            fundamental_freq: 1234567.890123,
            fundamental_source: Some("V1".into()),
            num_harmonics: 15,
            oversample: 8,
            max_mixing_order: 7,
            reltol: 1.0e-9,
            abstol: 2.0e-14,
            maxiter: 250,
            damping: 0.5,
            min_damping: 0.02,
            collocation_points: Some(129),
            solver: HbSolverType::Krylov,
            gmres_restart: 64,
            source_stepping: true,
            use_exact_jacobian: false,
            verbose: true,
            ..HbConfig::default()
        };
        let netlist = parse_through_the_deck(&config);
        let rspice_core::netlist::AnalysisCommand::Hb(card) = &netlist.analyses[0] else {
            panic!("expected HB card");
        };
        assert_eq!(card.sources, vec![Some("V1".to_owned())]);
        let restored =
            rspice_core::analysis::HbConfig::from_hb_card(card, &netlist.options).unwrap();
        assert_eq!(restored.fundamental_freq, config.fundamental_freq);
        assert_eq!(restored.num_harmonics, 15);
        assert_eq!(restored.oversample_factor, 8);
        assert_eq!(restored.max_mixing_order, 7);
        assert_eq!(restored.tolerance, config.reltol);
        assert_eq!(restored.abstol, config.abstol);
        assert_eq!(restored.max_iterations, 250);
        assert_eq!(restored.damping, 0.5);
        assert_eq!(restored.min_damping, 0.02);
        assert_eq!(restored.collocation_points, Some(129));
        assert!(restored.use_krylov);
        assert_eq!(restored.gmres_restart, 64);
        assert!(restored.source_stepping);
        assert!(!restored.use_exact_jacobian);
        assert!(restored.verbose);
    }
}
