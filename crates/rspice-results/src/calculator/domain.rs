//! Which analyses an expression can be read from, decided from the
//! expression alone, before any run: the axis its measurements need.
//!
//! A measurement reads one kind of axis. The edge, timing, step-response
//! and spectrum measurements read elapsed time (a transient, a periodic
//! steady state, an envelope); the frequency-response measurements read a
//! swept frequency (an AC, stability or network response). Levels,
//! statistics and every pointwise function read any axis. So
//! `bandwidth(V(out)/V(in))` is read from an AC analysis and from no
//! transient, while `V(out)/V(in)` is read from both.

use super::ast::CalculatorExpr;
use super::catalogue;
use crate::analysis_type::AnalysisType;

/// The axis a waveform runs over, as a measurement needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveformDomain {
    /// Elapsed time: a transient, periodic steady state or envelope.
    Time,
    /// A swept frequency: an AC, stability or network response.
    Frequency,
}

impl WaveformDomain {
    /// The axis `analysis`'s waveforms run over, when it is time or a swept
    /// frequency.
    #[must_use]
    pub const fn of(analysis: AnalysisType) -> Option<Self> {
        if analysis.is_time_domain() {
            Some(Self::Time)
        } else if analysis.is_frequency_sweep() {
            Some(Self::Frequency)
        } else {
            None
        }
    }

    /// The analysis a plan adds for an output that needs this axis.
    #[must_use]
    pub const fn analysis_needed(self) -> &'static str {
        match self {
            Self::Time => "a transient analysis",
            Self::Frequency => "an AC analysis",
        }
    }
}

/// What an expression's measurements need of the waveforms they read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpressionDomain {
    /// Nothing: it reads any analysis's waveforms.
    Any,
    /// Every measurement in it reads this axis.
    Only(WaveformDomain),
    /// Its measurements read both axes, which no one analysis holds.
    Both,
}

impl ExpressionDomain {
    /// The axis `expression` needs: the one its measurements read, nested or
    /// not, under any of their spellings.
    #[must_use]
    pub fn of(expression: &CalculatorExpr) -> Self {
        let mut needed = Self::Any;
        let mut pending = vec![expression];
        while let Some(expression) = pending.pop() {
            match expression {
                CalculatorExpr::FunctionCall { name, args } => {
                    if let Some(domain) = catalogue::find(name).and_then(|spec| spec.group.domain())
                    {
                        needed = needed.and(domain);
                    }
                    pending.extend(args);
                }
                CalculatorExpr::BinaryOp { left, right, .. } => {
                    pending.extend([left.as_ref(), right.as_ref()]);
                }
                CalculatorExpr::UnaryOp { operand, .. } => pending.push(operand),
                CalculatorExpr::Number(_)
                | CalculatorExpr::WaveformRef { .. }
                | CalculatorExpr::Constant(_)
                | CalculatorExpr::Keyword(_) => {}
            }
        }
        needed
    }

    fn and(self, domain: WaveformDomain) -> Self {
        match self {
            Self::Any => Self::Only(domain),
            Self::Only(held) if held == domain => self,
            Self::Only(_) | Self::Both => Self::Both,
        }
    }

    /// Whether `analysis`'s results hold what the expression needs. A study
    /// (Monte Carlo, parametric, corner, optimization) is read as the
    /// analysis it repeats, which the expression's evaluation then decides.
    #[must_use]
    pub fn reads(self, analysis: AnalysisType) -> bool {
        match self {
            Self::Any => true,
            Self::Both => false,
            Self::Only(domain) => {
                matches!(
                    analysis,
                    AnalysisType::MonteCarlo
                        | AnalysisType::Parametric
                        | AnalysisType::Corner
                        | AnalysisType::Optimization
                ) || WaveformDomain::of(analysis) == Some(domain)
            }
        }
    }

    /// Why no analysis of a plan can give `output` a value, when none of
    /// `analyses` reads the expression: `"bw needs an AC analysis"`.
    #[must_use]
    pub fn unread_by(
        self,
        output: &str,
        mut analyses: impl Iterator<Item = AnalysisType>,
    ) -> Option<String> {
        if analyses.any(|analysis| self.reads(analysis)) {
            return None;
        }
        Some(match self {
            Self::Only(domain) => format!("{output} needs {}", domain.analysis_needed()),
            Self::Any | Self::Both => format!(
                "{output} measures a time waveform and a frequency sweep at once, which no one \
                 analysis holds"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(expression: &str) -> ExpressionDomain {
        let parsed = super::super::parser::try_parse(expression, |text| {
            text.parse::<f64>().map_err(|error| error.to_string())
        })
        .expect("a calculator expression");
        ExpressionDomain::of(&parsed)
    }

    #[test]
    fn an_expression_reads_the_axis_its_measurements_need() {
        use ExpressionDomain::{Any, Both, Only};
        use WaveformDomain::{Frequency, Time};
        for (expression, needed) in [
            ("V(out)/V(in)", Any),
            ("db(V(out)/V(in))", Any),
            ("max(V(out)) - min(V(out))", Any),
            ("bandwidth(V(out)/V(in))", Only(Frequency)),
            ("180 - phaseMargin(V(out)/V(in))", Only(Frequency)),
            ("GAINMARGIN(V(out))", Only(Frequency)),
            ("riseTime(V(out), 10, 90)", Only(Time)),
            ("settling(V(out), 1)", Only(Time)),
            ("abs(max(V(out)) - delay(V(a), V(b)))", Only(Time)),
            ("bandwidth(V(out)) / rise(V(out), 10, 90)", Both),
        ] {
            assert_eq!(domain(expression), needed, "{expression}");
        }
        // A spectrum is taken of a time waveform; only engine evidence builds
        // the spectral measurements.
        #[cfg(feature = "engine-evidence")]
        assert_eq!(domain("thd(V(out), 1000)"), Only(Time));
    }

    #[test]
    fn a_measurement_is_read_only_from_analyses_holding_its_axis() {
        let bandwidth = domain("bandwidth(V(out)/V(in))");
        for (analysis, read) in [
            (AnalysisType::Ac, true),
            (AnalysisType::Stb, true),
            (AnalysisType::SParameter, true),
            (AnalysisType::Transient, false),
            (AnalysisType::DcSweep, false),
            (AnalysisType::DcOp, false),
            (AnalysisType::Noise, false),
            (AnalysisType::MonteCarlo, true),
        ] {
            assert_eq!(bandwidth.reads(analysis), read, "{analysis:?}");
        }
        let rise = domain("rise(V(out), 10, 90)");
        assert!(rise.reads(AnalysisType::Transient) && rise.reads(AnalysisType::Pss));
        assert!(!rise.reads(AnalysisType::Ac));
        let ratio = domain("V(out)/V(in)");
        assert!(ratio.reads(AnalysisType::DcOp) && ratio.reads(AnalysisType::Ac));
        let both = domain("bandwidth(V(out)) + rise(V(out), 10, 90)");
        assert!(!both.reads(AnalysisType::Ac) && !both.reads(AnalysisType::Transient));
    }

    #[test]
    fn an_output_no_analysis_reads_says_which_analysis_it_needs() {
        let bandwidth = domain("bandwidth(V(out)/V(in))");
        assert_eq!(
            bandwidth.unread_by(
                "bw",
                [AnalysisType::Transient, AnalysisType::DcOp].into_iter()
            ),
            Some("bw needs an AC analysis".to_owned())
        );
        assert_eq!(
            bandwidth.unread_by(
                "bw",
                [AnalysisType::Transient, AnalysisType::Ac].into_iter()
            ),
            None
        );
        assert_eq!(
            domain("rise(V(out), 10, 90)").unread_by("tr", std::iter::empty()),
            Some("tr needs a transient analysis".to_owned())
        );
    }
}
