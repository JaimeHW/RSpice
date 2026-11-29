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
        let mut options = rspice_core::netlist::StatisticalMomentOptions::default();
        if !self.moment_relative_tolerance.trim().is_empty() {
            options.relative_tolerance =
                crate::options::parse_si_value(&self.moment_relative_tolerance)
                    .map_err(|error| format!("Invalid moment relative tolerance: {error}"))?;
        }
        if !self.moment_max_points.trim().is_empty() {
            options.max_points = self
                .moment_max_points
                .trim()
                .parse()
                .map_err(|_| "Moment integration point budget must be an integer".to_owned())?;
        }
        options.validate().map_err(|error| error.to_string())?;
        Ok(options)
    }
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
    (|| {
        let sigma_multiplier = crate::options::parse_si_value(&draft.sigma_multiplier)
            .map_err(|error| format!("invalid sigma multiplier: {error}"))?;
        let contributor_limit = draft
            .contributor_limit
            .trim()
            .parse::<usize>()
            .map_err(|_| "contributor limit must be a non-negative integer".to_owned())?;
        let contribution_threshold = dc_mismatch_share_threshold(&draft.share_threshold)?;
        crate::analysis_spec::AnalysisSpec::DcMismatch {
            moment_options: draft.moment_options()?,
            output_expression: draft.output_expression.trim().to_owned(),
            sigma_multiplier,
            contributor_limit,
            include_process: draft.include_process,
            include_mismatch: draft.include_mismatch,
            normalized_contributions: draft.normalized_contributions,
            contribution_threshold,
        }
        .validate()
    })()
    .err()
}
