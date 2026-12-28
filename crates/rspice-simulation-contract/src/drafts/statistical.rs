//! Persisted DC mismatch authoring draft.

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcMismatchDraft {
    #[serde(default)]
    pub moment_relative_tolerance: String,
    #[serde(default)]
    pub moment_max_points: String,
    pub output_expression: String,
    pub sigma_multiplier: String,
    pub contributor_limit: String,
    /// Smallest variance share a contributor must carry to be listed. Empty
    /// is the card's own default of zero, which retains every contributor the
    /// limit above allows, and is what a plan saved before this control
    /// existed opens with.
    #[serde(default)]
    pub share_threshold: String,
    pub include_process: bool,
    pub include_mismatch: bool,
    pub normalized_contributions: bool,
}

/// A fresh draft is the bare card `.DCMATCH OUT=V(out)`.
///
/// Every default here is the engine card's own, read from `DcMatchCard`
/// rather than copied: a default Studio run and a hand-written `.DCMATCH
/// OUT=V(out)` are then the same analysis, and the engine remains the one
/// place a default is decided. The two numbers were `3` and `25`, which named
/// a study the card never described.
impl Default for DcMismatchDraft {
    fn default() -> Self {
        Self {
            moment_relative_tolerance: String::new(),
            moment_max_points: String::new(),
            output_expression: "V(out)".to_owned(),
            sigma_multiplier: "1".to_owned(),
            contributor_limit: rspice_core::netlist::DcMatchCard::DEFAULT_CONTRIBUTORS.to_string(),
            share_threshold: String::new(),
            include_process: false,
            include_mismatch: true,
            normalized_contributions: true,
        }
    }
}

impl DcMismatchDraft {
    /// Resolve blank numerical controls to the engine's defaults.
    pub fn moment_options(&self) -> Result<rspice_core::netlist::StatisticalMomentOptions, String> {
        moment_options(&self.moment_relative_tolerance, &self.moment_max_points)
    }
}

/// Resolve a mismatch draft's moment controls, each blank one to the
/// engine's default.
fn moment_options(
    relative_tolerance: &str,
    max_points: &str,
) -> Result<rspice_core::netlist::StatisticalMomentOptions, String> {
    let mut options = rspice_core::netlist::StatisticalMomentOptions::default();
    if !relative_tolerance.trim().is_empty() {
        options.relative_tolerance = crate::options::parse_si_value(relative_tolerance)
            .map_err(|error| format!("Invalid moment relative tolerance: {error}"))?;
    }
    if !max_points.trim().is_empty() {
        options.max_points = max_points
            .trim()
            .parse()
            .map_err(|_| "Maximum moment points must be a whole number".to_owned())?;
    }
    options.validate().map_err(|error| error.to_string())?;
    Ok(options)
}

/// Persisted AC mismatch authoring draft: `.AC`'s band, then the report
/// controls `.DCMATCH` has, for the same statistics.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcMismatchDraft {
    /// The band, divided as `.AC` divides it. The study sweeps frequency at
    /// the operating point, so the AC setup's other choices stay at their
    /// defaults and are never written.
    pub sweep: crate::drafts::AcSetup,
    pub output_expression: String,
    pub sigma_multiplier: String,
    pub contributor_limit: String,
    /// Smallest peak variance share a contributor must carry to be listed.
    /// Empty is the card's own default of zero.
    #[serde(default)]
    pub share_threshold: String,
    pub include_process: bool,
    pub include_mismatch: bool,
    #[serde(default)]
    pub moment_relative_tolerance: String,
    #[serde(default)]
    pub moment_max_points: String,
}

/// A fresh draft is `.AC`'s default band with the bare card's report: every
/// default is the engine's or the AC setup's own, so a default study and a
/// hand-written `.ACMATCH` over the same band are the same analysis.
impl Default for AcMismatchDraft {
    fn default() -> Self {
        let report = DcMismatchDraft::default();
        Self {
            sweep: crate::drafts::AcSetup::default(),
            output_expression: report.output_expression,
            sigma_multiplier: report.sigma_multiplier,
            contributor_limit: report.contributor_limit,
            share_threshold: report.share_threshold,
            include_process: report.include_process,
            include_mismatch: report.include_mismatch,
            moment_relative_tolerance: report.moment_relative_tolerance,
            moment_max_points: report.moment_max_points,
        }
    }
}

impl AcMismatchDraft {
    /// How the band is divided, as `.AC` divides it.
    fn spacing(&self) -> crate::config::FrequencySweep {
        match self.sweep.sweep {
            1 => crate::config::FrequencySweep::Octave,
            2 => crate::config::FrequencySweep::Linear,
            _ => crate::config::FrequencySweep::Decade,
        }
    }

    /// The specification this draft runs as, or the first field that does not
    /// read. Ranges are the specification's to refuse.
    pub fn to_spec(&self) -> Result<crate::analysis_spec::AnalysisSpec, String> {
        let frequency = |text: &str, which: &str| {
            crate::spice_value::parse_spice_value_checked(text)
                .map_err(|error| format!("invalid {which} frequency: {error}"))
        };
        let points_per_unit = self
            .sweep
            .points
            .trim()
            .parse::<usize>()
            .map_err(|_| "the point count must be a whole number".to_owned())?;
        Ok(crate::analysis_spec::AnalysisSpec::AcMismatch {
            start_freq: frequency(&self.sweep.fstart, "start")?,
            stop_freq: frequency(&self.sweep.fstop, "stop")?,
            points_per_unit,
            sweep: self.spacing(),
            moment_options: moment_options(
                &self.moment_relative_tolerance,
                &self.moment_max_points,
            )?,
            output_expression: self.output_expression.trim().to_owned(),
            sigma_multiplier: crate::options::parse_si_value(&self.sigma_multiplier)
                .map_err(|error| format!("invalid sigma multiplier: {error}"))?,
            contributor_limit: self
                .contributor_limit
                .trim()
                .parse::<usize>()
                .map_err(|_| "contributor limit must be a non-negative integer".to_owned())?,
            include_process: self.include_process,
            include_mismatch: self.include_mismatch,
            contribution_threshold: dc_mismatch_share_threshold(&self.share_threshold)?,
        })
    }
}

/// What an AC mismatch draft refuses on: text that does not read, then the
/// specification's own refusal, which is the engine card's.
pub fn validate_ac_mismatch(draft: &AcMismatchDraft) -> Option<String> {
    ac_mismatch_refusals(draft)
        .into_iter()
        .next()
        .map(|refusal| refusal.reason)
}

/// The moment rows' refusal kept at the row that does not read; what
/// neither row holds alone is the engine's bound on the pair.
fn refuse_moment_options(
    refused: &mut crate::field_refusal::Refusals,
    relative_tolerance: &str,
    max_points: &str,
    reason: &str,
) {
    let tolerance = relative_tolerance.trim();
    let points = max_points.trim();
    if !tolerance.is_empty() && crate::options::parse_si_value(tolerance).is_err() {
        refused.refuse("Moment relative tolerance", reason);
    } else if !points.is_empty() && points.parse::<usize>().is_err() {
        refused.refuse("Maximum moment points", reason);
    } else {
        refused.refuse_whole(reason);
    }
}

/// Every refusal of an AC mismatch draft, each at the row of its form that
/// holds it, in the order [`AcMismatchDraft::to_spec`] reads them; the
/// specification's own refusal of what reads, about the settings together.
#[must_use]
pub fn ac_mismatch_refusals(draft: &AcMismatchDraft) -> Vec<crate::field_refusal::FieldRefusal> {
    let mut refused = crate::field_refusal::Refusals::default();
    let frequency = |text: &str, which: &str| {
        crate::spice_value::parse_spice_value_checked(text)
            .map_err(|error| format!("invalid {which} frequency: {error}"))
    };
    let point_label = crate::field_refusal::sweep_point_label(draft.sweep.sweep);
    let num_points = refused.read(
        point_label,
        draft
            .sweep
            .points
            .trim()
            .parse::<usize>()
            .map_err(|_| "the point count must be a whole number".to_owned()),
    );
    let start_freq = refused.read("Start", frequency(&draft.sweep.fstart, "start"));
    let stop_freq = refused.read("Stop", frequency(&draft.sweep.fstop, "stop"));
    if let Err(reason) = moment_options(&draft.moment_relative_tolerance, &draft.moment_max_points)
    {
        refuse_moment_options(
            &mut refused,
            &draft.moment_relative_tolerance,
            &draft.moment_max_points,
            &reason,
        );
    }
    refused.check(
        "Sigma multiplier",
        crate::options::parse_si_value(&draft.sigma_multiplier)
            .map(drop)
            .map_err(|error| format!("invalid sigma multiplier: {error}")),
    );
    refused.check(
        "Contributor limit",
        draft
            .contributor_limit
            .trim()
            .parse::<usize>()
            .map(drop)
            .map_err(|_| "contributor limit must be a non-negative integer".to_owned()),
    );
    refused.check(
        "Share threshold",
        dc_mismatch_share_threshold(&draft.share_threshold).map(drop),
    );
    // The band's ranges, in `.AC`'s words, once its three rows read; after
    // what does not read, so the first refusal is still what reads first.
    if refused.reads(&[point_label, "Start", "Stop"]) {
        let band = crate::config::AcAnalysisConfig {
            sweep_type: draft.spacing(),
            num_points,
            start_freq,
            stop_freq,
        };
        for (field, reason) in band.band_refusals() {
            let field = match field {
                crate::config::AcBandField::Start => "Start",
                crate::config::AcBandField::Stop => "Stop",
                crate::config::AcBandField::Points => point_label,
            };
            refused.refuse(field, reason);
        }
    }
    if refused.is_empty()
        && let Err(reason) = draft.to_spec().and_then(|spec| spec.validate())
    {
        refused.refuse_whole(reason);
    }
    refused.into_vec()
}

/// Read an authored DC mismatch share threshold, or `None` for the card's own
/// default.
///
/// Two spellings mean the same card and are canonicalized to one: an empty
/// field, and a threshold authored as exactly zero. The engine's default IS
/// zero (`DcMatchCard::threshold`), so `THRESHOLD=0` is the unauthored card —
/// and if the two specifications differed, one analysis would have two plan
/// digests and a saved plan would re-run as a different request.
///
/// Both the plan draft and the specification builder read a threshold through
/// here so there is one account of that identity.
pub fn dc_mismatch_share_threshold(text: &str) -> Result<Option<f64>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let value = crate::options::parse_si_value(text)
        .map_err(|error| format!("invalid share threshold: {error}"))?;
    if value == 0.0 {
        return Ok(None);
    }
    Ok(Some(value))
}

/// What a DC mismatch draft refuses on, in the engine card's own words.
///
/// Text that is not a number at all is this layer's own to answer — the
/// engine never sees a half-typed field — but every *range* belongs to the
/// card, so the parsed draft is assembled into the specification the run
/// would carry and that specification is asked. There is then exactly one
/// account of what `.DCMATCH` refuses on, and the form and a hand-written
/// deck are refused by the same sentence.
///
/// A contributor limit of zero is legal here because it is legal on the card:
/// zero is how a deck asks for every contributor.
pub fn validate_dc_mismatch(draft: &DcMismatchDraft) -> Option<String> {
    dc_mismatch_refusals(draft)
        .into_iter()
        .next()
        .map(|refusal| refusal.reason)
}

/// Every refusal of a DC mismatch draft, each at the row of its form that
/// holds it; the card's own refusal of what reads, about the settings
/// together.
#[must_use]
pub fn dc_mismatch_refusals(draft: &DcMismatchDraft) -> Vec<crate::field_refusal::FieldRefusal> {
    let mut refused = crate::field_refusal::Refusals::default();
    let sigma_multiplier = refused.read(
        "Sigma multiplier",
        crate::options::parse_si_value(&draft.sigma_multiplier)
            .map_err(|error| format!("invalid sigma multiplier: {error}")),
    );
    let contributor_limit = refused.read(
        "Contributor limit",
        draft
            .contributor_limit
            .trim()
            .parse::<usize>()
            .map_err(|_| "contributor limit must be a non-negative integer".to_owned()),
    );
    let contribution_threshold = refused.read(
        "Share threshold",
        dc_mismatch_share_threshold(&draft.share_threshold),
    );
    let moment_options = draft.moment_options();
    if let Err(reason) = &moment_options {
        refuse_moment_options(
            &mut refused,
            &draft.moment_relative_tolerance,
            &draft.moment_max_points,
            reason,
        );
    }
    if let (true, Ok(moment_options)) = (refused.is_empty(), moment_options) {
        let spec = crate::analysis_spec::AnalysisSpec::DcMismatch {
            moment_options,
            output_expression: draft.output_expression.trim().to_owned(),
            sigma_multiplier,
            contributor_limit,
            include_process: draft.include_process,
            include_mismatch: draft.include_mismatch,
            normalized_contributions: draft.normalized_contributions,
            contribution_threshold,
        };
        if let Err(reason) = spec.validate() {
            refused.refuse_whole(reason);
        }
    }
    refused.into_vec()
}
