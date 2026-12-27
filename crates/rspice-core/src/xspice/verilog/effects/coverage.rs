//! IEEE 1800-2017 section 16.3. Only accepted observations survive.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Count {
    pub site: DigitalSystemCallId,
    pub evaluated: u64,
    pub succeeded: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Coverage {
    pub counts: Vec<Count>,
    reported: bool,
}

impl Clone for Coverage {
    fn clone(&self) -> Self {
        Self {
            counts: self.counts.clone(),
            reported: self.reported,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.counts.clone_from(&source.counts);
        self.reported = source.reported;
    }
}

fn sites(plan: &CanonicalDigitalPlan) -> impl Iterator<Item = DigitalSystemCallId> + '_ {
    plan.system_calls
        .iter()
        .filter(|site| site.kind == DigitalSystemCallKind::ImmediateCover)
        .map(|site| site.id)
}

impl Coverage {
    pub(super) fn new(plan: &CanonicalDigitalPlan) -> Option<Box<Self>> {
        let counts: Vec<_> = sites(plan)
            .map(|site| Count {
                site,
                evaluated: 0,
                succeeded: 0,
            })
            .collect();
        (!counts.is_empty()).then(|| {
            Box::new(Self {
                counts,
                reported: false,
            })
        })
    }

    pub(super) fn validate(
        plan: &CanonicalDigitalPlan,
        saved: Option<&Self>,
    ) -> Result<(), String> {
        let counts = saved.map_or(&[][..], |c| c.counts.as_slice());
        if saved.is_some() == counts.is_empty()
            || !counts.iter().map(|c| c.site).eq(sites(plan))
            || counts.iter().any(|c| c.succeeded > c.evaluated)
        {
            return Err("invalid immediate cover counters in checkpoint".into());
        }
        Ok(())
    }
}

impl HdlEffects {
    pub(super) fn observe_cover(
        &mut self,
        site: DigitalSystemCallId,
        success: bool,
    ) -> Result<(), DigitalEvalError> {
        let count = self
            .coverage
            .as_deref_mut()
            .and_then(|coverage| {
                let pos = coverage
                    .counts
                    .binary_search_by_key(&site.index(), |c| c.site.index())
                    .ok()?;
                coverage.counts.get_mut(pos)
            })
            .ok_or_else(|| DigitalEvalError::SystemCallFailed {
                site,
                detail: "immediate cover has no counter".into(),
            })?;
        count.evaluated = count.evaluated.saturating_add(1);
        count.succeeded = count.succeeded.saturating_add(u64::from(success));
        Ok(())
    }

    pub(crate) fn coverage_pending(&self) -> bool {
        self.coverage.as_deref().is_some_and(|c| !c.reported)
    }

    pub(crate) fn report_coverage(
        &mut self,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
    ) {
        if !self.coverage_pending() {
            return;
        }
        let mut coverage = self.coverage.take().expect("pending coverage");
        for count in &coverage.counts {
            self.record(
                plan,
                &plan.system_calls[count.site.index()],
                clock,
                HdlStream::Diagnostic {
                    severity: HdlSeverity::Info,
                },
                format!(
                    "immediate cover evaluations={} successes={}",
                    count.evaluated, count.succeeded
                ),
            );
        }
        coverage.reported = true;
        self.coverage = Some(coverage);
    }
}
