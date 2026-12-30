//! What a frame asked the simulation model to derive, counted.
//!
//! A surface that resolves the same thing twice looks exactly like one that
//! resolves it once: both paint the same pixels, both pass every assertion
//! about what they say, and the only difference is how long the frame took.
//!
//! So the derivations a studio frame is allowed to pay for once are
//! counted here, and the routes that must not pay twice assert the count.
//! Test-only: enabled by `derivation-test-observation`, so a normal build has
//! no counter and no branch.
//!
//! The counts are per thread, because that is where a test's frame runs and
//! because two tests sharing one counter would report each other's work.

use std::cell::Cell;

/// One derivation a frame can pay for more than once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Derivation {
    /// Expanding the declared run space into its points. The expensive one:
    /// its cost is the size of the space, not the size of the declaration.
    SpaceExpansion,
    /// Validating a run-set declaration. Cheap per call — the point count is a
    /// product rather than a walk — but it allocates its findings, and two
    /// calls a frame to print one number in two places is still two.
    RunSetValidation,
    /// Resolving the placed-source list, which walks the design's nets.
    PlacedSources,
    /// Validating an analysis plan: every analysis, its name and what it
    /// uses. Its cost grows with the plan, and a frame that draws a plan
    /// nobody has edited since the last one has nothing new to find.
    PlanValidation,
    /// Writing one source's netlist line: a placed source's, or a
    /// stimulus's as a source that follows it is written. A frame that
    /// changed nothing has no line to write again.
    SourceLine,
    /// Reading who uses each stimulus: a walk of every placed source in
    /// every cell view and of every test's choices.
    StimulusUses,
    /// Parsing a data file's table: its every row read into points.
    TableParse,
    /// Reading what the drawing's selection holds: a pass over every object
    /// of the drawing. A menu's rows all answer from one.
    SelectedObjects,
    /// Comparing the project with what the next Undo or Redo step left: as
    /// much as whole drawings and model files. A frame that changed nothing
    /// has nothing to compare.
    ProjectStepStanding,
    /// Judging every kept run against the open test and its design: the
    /// whole setup is written out and the design digested.
    KeptSetups,
}

/// How many derivations are counted.
const SLOTS: usize = 10;

thread_local! {
    static COUNTS: Cell<[usize; SLOTS]> = const { Cell::new([0; SLOTS]) };
}

const fn slot(derivation: Derivation) -> usize {
    match derivation {
        Derivation::SpaceExpansion => 0,
        Derivation::RunSetValidation => 1,
        Derivation::PlacedSources => 2,
        Derivation::PlanValidation => 3,
        Derivation::SourceLine => 4,
        Derivation::StimulusUses => 5,
        Derivation::TableParse => 6,
        Derivation::SelectedObjects => 7,
        Derivation::ProjectStepStanding => 8,
        Derivation::KeptSetups => 9,
    }
}

/// Note that `derivation` was performed.
pub fn record(derivation: Derivation) {
    COUNTS.with(|counts| {
        let mut current = counts.get();
        current[slot(derivation)] += 1;
        counts.set(current);
    });
}

/// How many times `derivation` has been performed on this thread since the
/// last [`reset`].
pub fn count(derivation: Derivation) -> usize {
    COUNTS.with(|counts| counts.get()[slot(derivation)])
}

/// Forget everything counted so far on this thread.
pub fn reset() {
    COUNTS.with(|counts| counts.set([0; SLOTS]));
}

#[cfg(test)]
mod tests {
    use super::{Derivation, count, record, reset};

    /// The probe counts each derivation separately and starts from zero.
    ///
    /// A probe that always answered zero would make every cost pin pass
    /// forever, which is the failure mode a counting test has and an
    /// assertion about painted text does not.
    #[test]
    fn the_probe_counts_each_derivation_on_its_own() {
        reset();
        assert_eq!(count(Derivation::SpaceExpansion), 0);

        record(Derivation::SpaceExpansion);
        record(Derivation::SpaceExpansion);
        record(Derivation::PlacedSources);

        assert_eq!(count(Derivation::SpaceExpansion), 2);
        assert_eq!(count(Derivation::PlacedSources), 1);
        assert_eq!(count(Derivation::RunSetValidation), 0);

        reset();
        assert_eq!(count(Derivation::SpaceExpansion), 0);
        assert_eq!(count(Derivation::PlacedSources), 0);
    }
}
