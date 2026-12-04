//! The plain sentences a test's plan findings are stated in.
//!
//! Every surface that reports a finding about the analyses of a test (the
//! analysis form, the Check, the line an edit leaves) states it here, by the
//! analysis's name and kind: "Periodic AC needs a periodic steady state
//! before it." A finding that only a damaged file can produce is stated as
//! damage and nothing more; its exact shape, identities included, is
//! [`damage_details`], for the developer log.

use rspice_vocabulary::product::AnalysisInstanceId;

use crate::analysis_kind::AnalysisKind;
use crate::plan_diagnostics::{AnalysisPlanError, AnalysisPlanIssue};
use crate::plan_model::SimulationPlan;

/// An analysis as a sentence names it: its name, followed by its kind when
/// the name does not already say it ("Mixer gain (Periodic AC)", "Periodic
/// AC").
#[must_use]
pub fn analysis_title(plan: &SimulationPlan, id: AnalysisInstanceId) -> String {
    plan.instance(id).map_or_else(
        || "An analysis no longer in this test".to_owned(),
        |instance| {
            let name = instance.display_name();
            let kind = instance.kind().label();
            if name == kind {
                name.to_owned()
            } else {
                format!("{name} ({kind})")
            }
        },
    )
}

/// What an analysis of `kind` hands the analyses built on it, as a reason
/// names it: "needs a periodic steady state before it".
#[must_use]
pub const fn prerequisite_need(kind: AnalysisKind) -> &'static str {
    match kind {
        AnalysisKind::Pss => "a periodic steady state",
        AnalysisKind::HarmonicBalance => "a harmonic-balance steady state",
        AnalysisKind::Qpss => "a quasi-periodic steady state",
        AnalysisKind::Transient => "a transient",
        AnalysisKind::OperatingPoint => "an operating point",
        _ => "another analysis",
    }
}

/// The field of the form of the analysis `id` that fixes `issue`, by the
/// label the form draws it under: "Uses" for an analysis it builds on,
/// "Start from" for the operating point a steady state may start from, and
/// "Name" for a name another analysis has too. `None` for a finding no field
/// of that form fixes: one about another analysis, damage, or the test as a
/// whole.
#[must_use]
pub fn issue_field(
    plan: &SimulationPlan,
    issue: &AnalysisPlanIssue,
    id: AnalysisInstanceId,
) -> Option<&'static str> {
    let instance = plan.instance(id)?;
    let role = |prerequisite: AnalysisKind| {
        if instance
            .kind()
            .optional_prerequisites()
            .contains(&prerequisite)
        {
            "Start from"
        } else {
            "Uses"
        }
    };
    let bound_role = |target: AnalysisInstanceId| {
        instance
            .dependencies()
            .iter()
            .find(|dependency| dependency.target() == target)
            .map_or("Uses", |dependency| role(dependency.prerequisite()))
    };
    match issue {
        AnalysisPlanIssue::DuplicateInstanceName { id: named, .. } if *named == id => Some("Name"),
        AnalysisPlanIssue::MissingPrerequisite {
            dependent,
            prerequisite,
        }
        | AnalysisPlanIssue::UnexpectedDependencyRole {
            dependent,
            prerequisite,
        }
        | AnalysisPlanIssue::DuplicateDependencyRole {
            dependent,
            prerequisite,
        }
        | AnalysisPlanIssue::WrongDependencyKind {
            dependent,
            prerequisite,
            ..
        }
        | AnalysisPlanIssue::IncompatibleDependencyConfiguration {
            dependent,
            prerequisite,
            ..
        } if *dependent == id => Some(role(*prerequisite)),
        AnalysisPlanIssue::DanglingDependency { dependent, target }
        | AnalysisPlanIssue::DisabledDependency { dependent, target }
        | AnalysisPlanIssue::DependencyNotEarlier { dependent, target }
        | AnalysisPlanIssue::NearerCarrier {
            dependent, target, ..
        } if *dependent == id => Some(bound_role(*target)),
        AnalysisPlanIssue::SelfDependency { dependent } if *dependent == id => Some("Uses"),
        AnalysisPlanIssue::DependencyCycle { members } if members.contains(&id) => Some("Uses"),
        _ => None,
    }
}

/// Whether `issue` is one only a damaged file or a fault can produce, rather
/// than one an edit of the test leads to.
#[must_use]
pub const fn issue_is_damage(issue: &AnalysisPlanIssue) -> bool {
    !matches!(
        issue,
        AnalysisPlanIssue::NoEnabledInstances
            | AnalysisPlanIssue::DuplicateInstanceName { .. }
            | AnalysisPlanIssue::MissingPrerequisite { .. }
            | AnalysisPlanIssue::DisabledDependency { .. }
            | AnalysisPlanIssue::DependencyNotEarlier { .. }
            | AnalysisPlanIssue::NearerCarrier { .. }
            | AnalysisPlanIssue::IncompatibleDependencyConfiguration { .. }
    )
}

/// The sentence `issue` is shown as.
#[must_use]
pub fn issue_sentence(plan: &SimulationPlan, issue: &AnalysisPlanIssue) -> String {
    let title = |id| analysis_title(plan, id);
    match issue {
        AnalysisPlanIssue::NoEnabledInstances => {
            "No analysis in this test is switched on.".to_owned()
        }
        AnalysisPlanIssue::DuplicateInstanceName { name, .. } => {
            format!("Two analyses are called \"{name}\"; rename one.")
        }
        AnalysisPlanIssue::MissingPrerequisite {
            dependent,
            prerequisite,
        } => format!(
            "{} needs {} before it.",
            title(*dependent),
            prerequisite_need(*prerequisite)
        ),
        AnalysisPlanIssue::DisabledDependency { dependent, target } => format!(
            "{} uses {}, which is switched off.",
            title(*dependent),
            title(*target)
        ),
        AnalysisPlanIssue::DependencyNotEarlier { dependent, target } => format!(
            "{} uses {}, which runs after it; move {} up the list.",
            title(*dependent),
            title(*target),
            plan.instance(*target)
                .map_or("it", |instance| instance.display_name())
        ),
        AnalysisPlanIssue::NearerCarrier {
            dependent,
            target,
            nearer,
        } => {
            let name = |id| {
                plan.instance(id)
                    .map_or("it", |instance| instance.display_name())
            };
            format!(
                "{} uses {}, but {} is nearer above it, and a netlist of this test hands it the \
                 nearer one; use {} or move {} below it.",
                title(*dependent),
                name(*target),
                name(*nearer),
                name(*nearer),
                name(*target)
            )
        }
        AnalysisPlanIssue::IncompatibleDependencyConfiguration {
            dependent,
            target,
            detail,
            ..
        } => format!(
            "{} cannot use {}: {detail}.",
            title(*dependent),
            title(*target)
        ),
        // What it used was deleted: it needs one again, as if never bound.
        AnalysisPlanIssue::DanglingDependency { dependent, target } => format!(
            "{} needs {} before it.",
            title(*dependent),
            plan.instance(*dependent)
                .and_then(|instance| {
                    instance
                        .dependencies()
                        .iter()
                        .find(|dependency| dependency.target() == *target)
                })
                .map_or("another analysis", |dependency| {
                    prerequisite_need(dependency.prerequisite())
                })
        ),
        AnalysisPlanIssue::UnexpectedDependencyRole { dependent, .. }
        | AnalysisPlanIssue::DuplicateDependencyRole { dependent, .. }
        | AnalysisPlanIssue::SelfDependency { dependent }
        | AnalysisPlanIssue::WrongDependencyKind { dependent, .. } => format!(
            "{} is bound to an analysis it cannot use; choose what it uses again.",
            title(*dependent)
        ),
        AnalysisPlanIssue::DependencyCycle { members } => members.first().map_or_else(
            || "Analyses in this test wait on each other; choose what they use again.".to_owned(),
            |first| {
                format!(
                    "{} and the analyses it uses wait on each other; choose what they use again.",
                    title(*first)
                )
            },
        ),
        AnalysisPlanIssue::DuplicateInstanceId { id }
        | AnalysisPlanIssue::ReusedTombstonedId { id }
        | AnalysisPlanIssue::KindDraftMismatch { id, .. }
        | AnalysisPlanIssue::InvalidInstanceRevision { id }
        | AnalysisPlanIssue::InvalidInstanceName { id }
        | AnalysisPlanIssue::InvalidLifecycle { id, .. } => format!(
            "{} is damaged in the saved test; remove it and add it again.",
            title(*id)
        ),
        AnalysisPlanIssue::DuplicateTombstoneId { .. }
        | AnalysisPlanIssue::InvalidTombstoneRevision { .. } => {
            "This test's saved analysis list is damaged.".to_owned()
        }
    }
}

/// What `issue` says about the analysis it concerns, in the few words its
/// row in the list has room for, without naming that analysis: "needs a
/// periodic steady state", "uses Carrier, which is switched off".
#[must_use]
pub fn issue_reason(plan: &SimulationPlan, issue: &AnalysisPlanIssue) -> String {
    let name = |id| {
        plan.instance(id).map_or_else(
            || "an analysis no longer in this test".to_owned(),
            |instance| instance.display_name().to_owned(),
        )
    };
    match issue {
        AnalysisPlanIssue::NoEnabledInstances => "nothing is switched on".to_owned(),
        AnalysisPlanIssue::DuplicateInstanceName { .. } => "its name is used twice".to_owned(),
        AnalysisPlanIssue::MissingPrerequisite { prerequisite, .. } => {
            format!("needs {}", prerequisite_need(*prerequisite))
        }
        AnalysisPlanIssue::DisabledDependency { target, .. } => {
            format!("uses {}, which is switched off", name(*target))
        }
        AnalysisPlanIssue::DependencyNotEarlier { target, .. } => {
            format!("uses {}, which runs after it", name(*target))
        }
        AnalysisPlanIssue::NearerCarrier { target, nearer, .. } => {
            format!("uses {}, but {} is nearer", name(*target), name(*nearer))
        }
        AnalysisPlanIssue::IncompatibleDependencyConfiguration { target, .. } => {
            format!("cannot use {}", name(*target))
        }
        AnalysisPlanIssue::DanglingDependency { dependent, target } => format!(
            "needs {}",
            plan.instance(*dependent)
                .and_then(|instance| {
                    instance
                        .dependencies()
                        .iter()
                        .find(|dependency| dependency.target() == *target)
                })
                .map_or("another analysis", |dependency| {
                    prerequisite_need(dependency.prerequisite())
                })
        ),
        AnalysisPlanIssue::DependencyCycle { .. } => "waits on itself".to_owned(),
        _ => "damaged in the saved test".to_owned(),
    }
}

/// The sentence a refused command of `plan` is stated in, naming the
/// analyses it concerns as the list shows them: "Transient cannot be removed
/// while FFT spectrum uses it; remove FFT spectrum first." A refusal that
/// concerns no analysis still in `plan` keeps its own sentence.
#[must_use]
pub fn error_sentence(plan: &SimulationPlan, error: &AnalysisPlanError) -> String {
    let named = |id: AnalysisInstanceId| plan.instance(id).map(|instance| instance.display_name());
    let fallback = || error.to_string();
    match error {
        AnalysisPlanError::InvalidInstanceRevision { id } => named(*id)
            .map_or_else(fallback, |name| {
                format!("{name} is damaged in the saved test; remove it and add it again.")
            }),
        AnalysisPlanError::InstanceExecuting(id) => named(*id).map_or_else(fallback, |name| {
            format!("{name} is running; stop the run before changing it.")
        }),
        AnalysisPlanError::UnexpectedDependencyRole {
            dependent,
            prerequisite,
        } => named(*dependent).map_or_else(fallback, |name| {
            format!("{name} cannot use a {}.", prerequisite.label())
        }),
        AnalysisPlanError::SelfDependency { dependent } => {
            named(*dependent).map_or_else(fallback, |name| format!("{name} cannot use itself."))
        }
        AnalysisPlanError::DependencyTargetMissing { dependent, .. } => named(*dependent)
            .map_or_else(fallback, |name| {
                format!(
                    "The analysis {name} used is no longer in this test; choose what {name} uses \
                     again."
                )
            }),
        AnalysisPlanError::DependencyTargetWrongKind {
            dependent,
            target,
            expected,
            actual,
        } => match (named(*dependent), named(*target)) {
            (Some(dependent), Some(target)) => format!(
                "{dependent} needs {}, but {target} is a {} analysis.",
                prerequisite_need(*expected),
                actual.label()
            ),
            _ => fallback(),
        },
        AnalysisPlanError::DependencyTargetDisabled { dependent, target } => {
            match (named(*dependent), named(*target)) {
                (Some(dependent), Some(target)) => format!(
                    "{dependent} cannot use {target} while {target} is switched off; switch \
                     {target} on first."
                ),
                _ => fallback(),
            }
        }
        AnalysisPlanError::DependencyTargetNotEarlier { dependent, target } => {
            match (named(*dependent), named(*target)) {
                (Some(dependent), Some(target)) => {
                    format!("{target} runs after {dependent}; move {target} above {dependent}.")
                }
                _ => fallback(),
            }
        }
        AnalysisPlanError::DependencyConfigurationInvalid {
            dependent,
            prerequisite,
            detail,
        } => named(*dependent).map_or_else(fallback, |name| {
            format!("{name} cannot use its {}: {detail}.", prerequisite.label())
        }),
        AnalysisPlanError::ReferencedBy { target, dependents } => {
            let users = dependents
                .iter()
                .map(|dependent| named(*dependent).unwrap_or("an analysis no longer in this test"))
                .collect::<Vec<_>>();
            let Some(target) = named(*target) else {
                return fallback();
            };
            let verb = if users.len() == 1 { "uses" } else { "use" };
            let users = spoken_list(&users);
            format!("{target} cannot be removed while {users} {verb} it; remove {users} first.")
        }
        AnalysisPlanError::NumericOverrideNotApplicable {
            id, option, reason, ..
        } => named(*id).map_or_else(fallback, |name| {
            format!("{name} cannot take {}: {reason}.", option.key())
        }),
        AnalysisPlanError::RunSetParticipationInvalid { id, reason, .. } => named(*id)
            .map_or_else(fallback, |name| {
                format!("{name} cannot run at those points: {reason}")
            }),
        AnalysisPlanError::InvalidPlan(issues) => match issues.first() {
            Some(first) => {
                let mut sentence = issue_sentence(plan, first);
                if issues.len() > 1 {
                    sentence.push_str(&format!(
                        " The test has {} more problem{}.",
                        issues.len() - 1,
                        if issues.len() == 2 { "" } else { "s" }
                    ));
                }
                sentence
            }
            None => fallback(),
        },
        _ => fallback(),
    }
}

/// `names` as a sentence lists them: "A", "A and B", "A, B and C".
#[must_use]
pub fn spoken_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The exact shape of every damage finding in `plan`, identities included:
/// what the developer log records where the interface says only that
/// something is damaged.
#[must_use]
pub fn damage_details(plan: &SimulationPlan) -> Vec<String> {
    plan.validation_issues()
        .iter()
        .filter(|issue| issue_is_damage(issue))
        .map(|issue| format!("{issue:?}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_issue(
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    ) -> Vec<AnalysisPlanIssue> {
        use AnalysisKind::{Pac, Pss};
        vec![
            AnalysisPlanIssue::NoEnabledInstances,
            AnalysisPlanIssue::DuplicateInstanceId { id: dependent },
            AnalysisPlanIssue::DuplicateTombstoneId { id: target },
            AnalysisPlanIssue::ReusedTombstonedId { id: dependent },
            AnalysisPlanIssue::KindDraftMismatch {
                id: dependent,
                expected: Pac,
                actual: Pss,
            },
            AnalysisPlanIssue::InvalidInstanceRevision { id: dependent },
            AnalysisPlanIssue::InvalidInstanceName { id: dependent },
            AnalysisPlanIssue::DuplicateInstanceName {
                id: dependent,
                name: "Mixer gain".to_owned(),
            },
            AnalysisPlanIssue::InvalidLifecycle {
                id: dependent,
                state: crate::analysis_lifecycle::AnalysisLifecycleState::Draft,
                enabled: false,
            },
            AnalysisPlanIssue::MissingPrerequisite {
                dependent,
                prerequisite: Pss,
            },
            AnalysisPlanIssue::UnexpectedDependencyRole {
                dependent,
                prerequisite: Pss,
            },
            AnalysisPlanIssue::DuplicateDependencyRole {
                dependent,
                prerequisite: Pss,
            },
            AnalysisPlanIssue::SelfDependency { dependent },
            AnalysisPlanIssue::DanglingDependency { dependent, target },
            AnalysisPlanIssue::WrongDependencyKind {
                dependent,
                prerequisite: Pss,
                target,
                actual: Pac,
            },
            AnalysisPlanIssue::DisabledDependency { dependent, target },
            AnalysisPlanIssue::DependencyNotEarlier { dependent, target },
            AnalysisPlanIssue::NearerCarrier {
                dependent,
                target,
                nearer: target,
            },
            AnalysisPlanIssue::IncompatibleDependencyConfiguration {
                dependent,
                prerequisite: Pss,
                target,
                detail: "its tones differ".to_owned(),
            },
            AnalysisPlanIssue::DependencyCycle {
                members: vec![dependent, target],
            },
            AnalysisPlanIssue::InvalidTombstoneRevision { id: target },
        ]
    }

    #[test]
    fn a_reason_names_the_analysis_by_name_and_kind() {
        let mut plan = SimulationPlan::empty();
        let (pss, _) = plan.insert(AnalysisKind::Pss).unwrap();
        let (pac, _) = plan.insert(AnalysisKind::Pac).unwrap();
        let missing = AnalysisPlanIssue::MissingPrerequisite {
            dependent: pac,
            prerequisite: AnalysisKind::Pss,
        };
        assert_eq!(
            issue_sentence(&plan, &missing),
            "Periodic AC needs a periodic steady state before it."
        );

        plan.set_instance_name(pac, "Mixer gain").unwrap();
        plan.set_instance_name(pss, "Carrier").unwrap();
        assert_eq!(
            issue_sentence(&plan, &missing),
            "Mixer gain (Periodic AC) needs a periodic steady state before it."
        );
        assert_eq!(
            issue_reason(&plan, &missing),
            "needs a periodic steady state"
        );
        assert_eq!(
            issue_sentence(
                &plan,
                &AnalysisPlanIssue::DisabledDependency {
                    dependent: pac,
                    target: pss,
                }
            ),
            "Mixer gain (Periodic AC) uses Carrier (Periodic steady state), which is switched off."
        );
    }

    #[test]
    fn no_reason_shows_an_identity_and_damage_stays_in_the_log() {
        let mut plan = SimulationPlan::empty();
        let (pss, _) = plan.insert(AnalysisKind::Pss).unwrap();
        let (pac, _) = plan.insert(AnalysisKind::Pac).unwrap();
        let removed = AnalysisInstanceId::new();
        for (dependent, target) in [(pac, pss), (pac, removed), (removed, removed)] {
            for issue in every_issue(dependent, target) {
                let sentence = issue_sentence(&plan, &issue);
                for id in [dependent, target] {
                    assert!(
                        !sentence.contains(&id.to_string()),
                        "{issue:?} reads {sentence:?}"
                    );
                }
                assert!(
                    !sentence.to_lowercase().contains("prerequisite")
                        && !sentence.to_lowercase().contains("instance")
                        && !sentence.to_lowercase().contains("closure"),
                    "{sentence:?}"
                );
                assert!(sentence.ends_with('.'), "{sentence:?}");
                let reason = issue_reason(&plan, &issue);
                assert!(
                    !reason.ends_with('.')
                        && !reason.to_lowercase().contains("prerequisite")
                        && [dependent, target]
                            .iter()
                            .all(|id| !reason.contains(&id.to_string())),
                    "{issue:?} reads {reason:?}"
                );
            }
        }

        assert!(damage_details(&plan).is_empty());
        let (fft, _) = plan.insert(AnalysisKind::Fft).unwrap();
        assert!(
            damage_details(&plan).is_empty(),
            "a missing transient is an edit to make, not damage"
        );
        assert!(!issue_is_damage(&AnalysisPlanIssue::MissingPrerequisite {
            dependent: fft,
            prerequisite: AnalysisKind::Transient,
        }));
        assert!(issue_is_damage(&AnalysisPlanIssue::DanglingDependency {
            dependent: fft,
            target: removed,
        }));
    }

    #[test]
    fn a_refusal_names_the_analyses_it_concerns() {
        let mut plan = SimulationPlan::empty();
        let (transient, _) = plan.insert(AnalysisKind::Transient).unwrap();
        let (fft, _) = plan.insert(AnalysisKind::Fft).unwrap();
        plan.bind_dependency(fft, AnalysisKind::Transient, transient)
            .unwrap();
        plan.set_instance_name(transient, "Settling run").unwrap();
        plan.set_instance_name(fft, "Output spectrum").unwrap();
        let refused = plan.remove(transient, Vec::new()).unwrap_err();
        assert_eq!(
            error_sentence(&plan, &refused),
            "Settling run cannot be removed while Output spectrum uses it; remove Output \
             spectrum first."
        );
        assert_eq!(
            error_sentence(
                &plan,
                &AnalysisPlanError::DependencyTargetNotEarlier {
                    dependent: fft,
                    target: transient,
                },
            ),
            "Settling run runs after Output spectrum; move Settling run above Output spectrum."
        );
        assert_eq!(spoken_list(&["A", "B", "C"]), "A, B and C");
    }
}
