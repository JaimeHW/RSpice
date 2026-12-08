//! The stimuli's problems on the Problems page.
//!
//! A stimulus the deck would refuse, or one whose value is most likely not
//! what its author meant, is a problem of the project whether the library is
//! open or not: the run that reads it fails or drives the wrong waveform
//! either way. So each finding the instrument states at a field is published
//! here too, one entry per field it is about, named by the stimulus and the
//! field, and following it opens the stimulus with that field ready to type.
//!
//! The library publishes for itself, as the symbol pin checks do: the
//! findings are read by the instrument's own reading
//! ([`super::stored_findings`]), which the session below the shell cannot
//! reach. The batch is read again only when the stimuli, or the rules the
//! test's run reads their lines by, have moved.

use crate::properties::PropertyEditorSchema;
use crate::state::stimulus_library::definition::StimulusDefinition;
use crate::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, mint_canonical,
};
use crate::workbench::app_state::{Model, SlotFacts};

use super::{Finding, Severity};

/// Producer identity every stimulus record carries.
const STIMULUS_PRODUCER: &str = "rspice.design.stimuli";

/// The code a finding the deck would refuse is published under.
const REFUSED: &str = "STIMULUS-REFUSED";
/// The code a value that runs but is most likely a mistake is published
/// under.
const ADVISORY: &str = "STIMULUS-ADVISORY";

/// Publish what is wrong in the project's stimuli, unless the batch on the
/// page still describes them.
pub fn refresh(model: &mut Model, registry: &PropertyEditorSchema, facts: SlotFacts) {
    let inputs = DiagnosticInputs::Stimuli;
    if model
        .diagnostics
        .batch(&inputs)
        .is_some_and(|batch| model.diagnostic_batch_standing(batch, facts).is_current())
    {
        return;
    }
    let records = records(model, registry);
    // One record per finding, keyed by the stimulus and the field; the
    // store's refusals are for batches no producer here can make.
    if let Err(error) = model.publish_diagnostics(inputs, records, facts) {
        debug_assert!(false, "the stimulus records were refused: {error}");
    }
}

/// The findings a row and the Problems page count for one stimulus: those
/// the deck refuses and those that are most likely a mistake. A note says
/// what a field does, and is no problem.
pub(crate) fn problems(
    registry: &PropertyEditorSchema,
    stimulus: &StimulusDefinition,
    rules: rspice_core::netlist::SourceRules,
) -> Vec<Finding> {
    super::stored_findings(registry, stimulus, rules)
        .into_iter()
        .filter(|finding| finding.severity != Severity::Note)
        .collect()
}

/// One canonical record per problem of every stimulus, in the library's
/// order.
fn records(model: &Model, registry: &PropertyEditorSchema) -> Vec<DiagnosticRecord> {
    let project = model.workspace.content.project.id();
    let revision = model.workspace.content.project.revision().get();
    let rules = crate::workbench::app::actions::property_edit::stimulus_preview_timing(model).rules;
    let found: Vec<(&StimulusDefinition, Finding)> = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .flat_map(|stimulus| {
            problems(registry, stimulus, rules)
                .into_iter()
                .map(move |finding| (stimulus, finding))
        })
        .collect();
    let keys: Vec<FindingKey> = found
        .iter()
        .map(|(stimulus, finding)| {
            FindingKey::new(
                STIMULUS_PRODUCER,
                code(finding),
                stimulus.id().to_string(),
                finding.field.clone().unwrap_or_default(),
            )
        })
        .collect();
    let canonicals = mint_canonical(&keys, revision, "stimuli");
    found
        .into_iter()
        .zip(keys)
        .zip(canonicals)
        .map(|(((stimulus, finding), key), canonical)| {
            let level = match finding.severity {
                Severity::Error => DiagnosticLevel::Error,
                Severity::Warning | Severity::Note => DiagnosticLevel::Warning,
            };
            DiagnosticRecord::new(
                canonical,
                level,
                DiagnosticSubject::new(project, object(registry, stimulus, &finding)),
                finding.message.clone(),
            )
            .keyed(key)
            .with_route(Some(DiagnosticRoute::Stimulus {
                stimulus: stimulus.id(),
                field: finding.field,
            }))
        })
        .collect()
}

const fn code(finding: &Finding) -> &'static str {
    match finding.severity {
        Severity::Error => REFUSED,
        Severity::Warning | Severity::Note => ADVISORY,
    }
}

/// What the finding is about, as the page's object column names it: the
/// stimulus, and the field by the label the instrument gives it.
fn object(
    registry: &PropertyEditorSchema,
    stimulus: &StimulusDefinition,
    finding: &Finding,
) -> String {
    let Some(field) = finding.field.as_deref() else {
        return format!("Stimulus {}", stimulus.name());
    };
    let label = registry
        .get(stimulus.component_type())
        .and_then(|sheet| {
            super::program::editable_fields(sheet, stimulus)
                .into_iter()
                .find(|definition| definition.name == field)
                .map(|definition| definition.display_name)
        })
        .unwrap_or_else(|| field.to_owned());
    format!("Stimulus {} \u{b7} {label}", stimulus.name())
}
