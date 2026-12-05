//! Merging an imported shortcut profile.
//!
//! The policy decides what happens to a binding that exists on both sides.
//! Conflicts are resolved by the declared policy rather than by import
//! order, so the same import produces the same profile every time.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::schema::DecodedShortcutArtifact;
use super::{canonical_json_bytes, sha256};
use crate::state::command_catalog::{CommandCatalog, CommandKey, CommandPlatform, ShortcutContext};
use crate::state::shortcuts::{
    CommandShortcutOverride, ProfileShortcutBinding, ShortcutBindingSlot, ShortcutPreferences,
    ShortcutProfileAudit, ShortcutProfileIssueCode, ShortcutProfileIssueSeverity,
    ShortcutProfileLibrary, ShortcutProfileLibraryError, ShortcutSequence, ShortcutStroke,
    SingleKeyCanvasPolicy, shortcut_context_precedence_rank, shortcut_contexts_overlap,
};
use crate::workbench::framework::command_registry::CommandSpec;
use crate::workbench::framework::command_registry::Registry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutMergePolicy {
    MergeNonConflicting,
    ReplaceCurrentUserBindings,
    ImportNamedPreset,
}

impl ShortcutMergePolicy {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MergeNonConflicting => "Merge non-conflicting bindings",
            Self::ReplaceCurrentUserBindings => "Replace current user bindings",
            Self::ImportNamedPreset => "Import into a named preset",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutConflictPolicy {
    KeepCurrentAndReport,
    UseImportedBinding,
    LeaveBothUnbound,
}

impl ShortcutConflictPolicy {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::KeepCurrentAndReport => "Keep current and report",
            Self::UseImportedBinding => "Use imported binding",
            Self::LeaveBothUnbound => "Leave both unbound",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportBindingClass {
    Global,
    Schematic,
    Results,
    Simulation,
    Verification,
}

impl ImportBindingClass {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Schematic => "Schematic",
            Self::Results => "Results",
            Self::Simulation => "Simulation",
            Self::Verification => "Verification",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportClassSummary {
    pub binding_class: Option<ImportBindingClass>,
    pub imported: usize,
    pub conflicts: usize,
    pub kept: usize,
    pub replaced: usize,
    pub unbound: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutImportConflictKind {
    SameTarget,
    ExactCollision,
    PrefixCollision,
    Policy,
    ProtectedBinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutImportDecision {
    Imported,
    KeptCurrent,
    ReplacedCurrent,
    UnboundBoth,
    RequiresReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutImportConflict {
    kind: ShortcutImportConflictKind,
    command_id: String,
    conflicting_command_id: Option<String>,
    slot: Option<ShortcutBindingSlot>,
    platform: Option<CommandPlatform>,
    current: Option<String>,
    imported: Option<String>,
    decision: ShortcutImportDecision,
}

impl ShortcutImportConflict {
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn kind(&self) -> ShortcutImportConflictKind {
        self.kind
    }

    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn platform(&self) -> Option<CommandPlatform> {
        self.platform
    }

    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn decision(&self) -> ShortcutImportDecision {
        self.decision
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutImportOptions {
    pub merge_policy: ShortcutMergePolicy,
    pub conflict_policy: ShortcutConflictPolicy,
    pub preset_name: Option<String>,
    pub overwrite_existing_preset: bool,
    pub protected_confirmations: BTreeSet<String>,
}

impl Default for ShortcutImportOptions {
    fn default() -> Self {
        Self {
            merge_policy: ShortcutMergePolicy::MergeNonConflicting,
            conflict_policy: ShortcutConflictPolicy::KeepCurrentAndReport,
            preset_name: None,
            overwrite_existing_preset: false,
            protected_confirmations: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShortcutImportPlan {
    source_name: String,
    base_revision: u64,
    base_digest: [u8; 32],
    candidate_library: ShortcutProfileLibrary,
    summaries: Vec<ImportClassSummary>,
    #[cfg(any(test, feature = "test-support"))]
    conflicts: Vec<ShortcutImportConflict>,
    audit: ShortcutProfileAudit,
    required_protected_confirmations: BTreeSet<String>,
    unresolved_internal_conflict: bool,
}

impl ShortcutImportPlan {
    #[must_use]
    pub const fn base_revision(&self) -> u64 {
        self.base_revision
    }
    #[must_use]
    pub const fn base_digest(&self) -> [u8; 32] {
        self.base_digest
    }
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn candidate_library(&self) -> &ShortcutProfileLibrary {
        &self.candidate_library
    }
    #[must_use]
    pub fn summaries(&self) -> &[ImportClassSummary] {
        &self.summaries
    }
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub fn conflicts(&self) -> &[ShortcutImportConflict] {
        &self.conflicts
    }
    #[must_use]
    pub fn required_protected_confirmations(&self) -> &BTreeSet<String> {
        &self.required_protected_confirmations
    }
    #[must_use]
    pub fn can_apply(&self) -> bool {
        self.audit.is_valid()
            && self.required_protected_confirmations.is_empty()
            && !self.unresolved_internal_conflict
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutImportPlanError {
    InvalidBaseProfile(Vec<String>),
    InvalidImportedProfile(Vec<String>),
    MissingPresetName,
    Preset(ShortcutProfileLibraryError),
    Library(ShortcutProfileLibraryError),
    Profile(String),
    Serialization(String),
}

impl fmt::Display for ShortcutImportPlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBaseProfile(issues) => write!(
                formatter,
                "the active shortcut profile is invalid: {}",
                issues.join("; ")
            ),
            Self::InvalidImportedProfile(issues) => write!(
                formatter,
                "the imported shortcut profile is invalid: {}",
                issues.join("; ")
            ),
            Self::MissingPresetName => write!(formatter, "a named-preset import requires a name"),
            Self::Preset(error) | Self::Library(error) => error.fmt(formatter),
            Self::Profile(error) | Self::Serialization(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ShortcutImportPlanError {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SliceKey {
    command_id: String,
    slot: ShortcutBindingSlot,
    platform: CommandPlatform,
}

type SliceMap = BTreeMap<SliceKey, Option<ShortcutSequence>>;

pub fn plan_shortcut_import(
    base: &ShortcutProfileLibrary,
    artifact: &DecodedShortcutArtifact,
    options: &ShortcutImportOptions,
    registry: &Registry,
) -> Result<ShortcutImportPlan, ShortcutImportPlanError> {
    let base_audit = base.active().audit(registry);
    if !base_audit.is_valid() {
        return Err(ShortcutImportPlanError::InvalidBaseProfile(
            blocking_messages(&base_audit),
        ));
    }
    let imported_audit = artifact.profile().audit(registry);
    let non_resolvable = imported_audit
        .issues()
        .iter()
        .filter(|issue| issue.severity() == ShortcutProfileIssueSeverity::Error)
        .filter(|issue| {
            !matches!(
                issue.code(),
                ShortcutProfileIssueCode::ExactCollision
                    | ShortcutProfileIssueCode::PrefixCollision
                    | ShortcutProfileIssueCode::MissingBrowserAlternate
            )
        })
        .map(|issue| issue.message().to_owned())
        .collect::<Vec<_>>();
    if !non_resolvable.is_empty() {
        return Err(ShortcutImportPlanError::InvalidImportedProfile(
            non_resolvable,
        ));
    }

    let mut working_profile = match options.merge_policy {
        ShortcutMergePolicy::ImportNamedPreset => ShortcutPreferences::default(),
        ShortcutMergePolicy::MergeNonConflicting
        | ShortcutMergePolicy::ReplaceCurrentUserBindings => base.active().clone(),
    };
    let baseline_profile = working_profile.clone();
    let default_profile = ShortcutPreferences::default();
    let baseline_slices = profile_slices(&baseline_profile, registry);
    let default_slices = profile_slices(&default_profile, registry);
    let imported_slices = profile_slices(artifact.profile(), registry);
    let mut working_slices = baseline_slices.clone();
    let mut imported_keys = BTreeSet::new();
    let mut conflicts = Vec::new();
    let mut summaries = summary_map();

    if options.merge_policy == ShortcutMergePolicy::ReplaceCurrentUserBindings {
        for command in registry.ordered() {
            if !artifact
                .manifest()
                .coverage
                .covers_context(command.context.label())
            {
                continue;
            }
            for slot in ShortcutBindingSlot::ALL {
                for platform in CommandPlatform::ALL {
                    if !artifact.manifest().coverage.covers_platform(platform) {
                        continue;
                    }
                    let key = slice_key(command.key, slot, platform);
                    working_slices.insert(
                        key.clone(),
                        default_slices.get(&key).cloned().unwrap_or(None),
                    );
                }
            }
        }
        if artifact.manifest().coverage.policies_included {
            *working_profile.policies_mut() = ShortcutPreferences::default().policies().clone();
        }
    }

    let imported_command_ids = imported_command_ids(artifact);
    // Known records outside the declared context coverage are not part of
    // this transaction.
    let mut commands_to_apply = registry
        .ordered()
        .filter(|command| imported_command_ids.contains(command.key.as_str()))
        .filter(|command| {
            artifact
                .manifest()
                .coverage
                .covers_context(command.context.label())
        })
        .map(|command| command.key.as_str().to_owned())
        .collect::<BTreeSet<_>>();
    if options.merge_policy == ShortcutMergePolicy::ReplaceCurrentUserBindings {
        commands_to_apply.extend(
            registry
                .ordered()
                .filter(|command| {
                    artifact
                        .manifest()
                        .coverage
                        .covers_context(command.context.label())
                })
                .filter(|command| baseline_profile.command_override(command.key).is_some())
                .map(|command| command.key.as_str().to_owned()),
        );
    }
    for command in registry.ordered() {
        if !imported_command_ids.contains(command.key.as_str())
            || !artifact
                .manifest()
                .coverage
                .covers_context(command.context.label())
        {
            continue;
        }
        let has_current_override = baseline_profile.command_override(command.key).is_some();
        for slot in ShortcutBindingSlot::ALL {
            for platform in CommandPlatform::ALL {
                if !artifact.manifest().coverage.covers_platform(platform) {
                    continue;
                }
                let key = slice_key(command.key, slot, platform);
                let current = baseline_slices.get(&key).cloned().unwrap_or(None);
                let imported = imported_slices.get(&key).cloned().unwrap_or(None);
                let class = binding_class(command.context);
                if options.merge_policy == ShortcutMergePolicy::MergeNonConflicting
                    && has_current_override
                    && current.is_some()
                    && current != imported
                {
                    increment_summary(&mut summaries, class, |summary| summary.conflicts += 1);
                    let decision = match options.conflict_policy {
                        ShortcutConflictPolicy::KeepCurrentAndReport => {
                            increment_summary(&mut summaries, class, |summary| summary.kept += 1);
                            ShortcutImportDecision::KeptCurrent
                        }
                        ShortcutConflictPolicy::UseImportedBinding => {
                            working_slices.insert(key.clone(), imported.clone());
                            imported_keys.insert(key.clone());
                            increment_summary(&mut summaries, class, |summary| {
                                summary.replaced += 1
                            });
                            ShortcutImportDecision::ReplacedCurrent
                        }
                        ShortcutConflictPolicy::LeaveBothUnbound => {
                            working_slices.insert(key.clone(), None);
                            increment_summary(&mut summaries, class, |summary| {
                                summary.unbound += 1
                            });
                            ShortcutImportDecision::UnboundBoth
                        }
                    };
                    conflicts.push(ShortcutImportConflict {
                        kind: ShortcutImportConflictKind::SameTarget,
                        command_id: command.key.as_str().to_owned(),
                        conflicting_command_id: None,
                        slot: Some(slot),
                        platform: Some(platform),
                        current: display_sequence(current.as_ref()),
                        imported: display_sequence(imported.as_ref()),
                        decision,
                    });
                } else {
                    working_slices.insert(key.clone(), imported);
                    imported_keys.insert(key);
                    increment_summary(&mut summaries, class, |summary| summary.imported += 1);
                }
            }
        }
    }

    apply_slice_map(
        &mut working_profile,
        &working_slices,
        &default_slices,
        &commands_to_apply,
        registry,
    )?;

    if artifact.manifest().coverage.policies_included
        && working_profile.policies() != artifact.profile().policies()
    {
        let conflict = options.merge_policy == ShortcutMergePolicy::MergeNonConflicting
            && baseline_profile.policies() != artifact.profile().policies();
        let decision = if conflict {
            match options.conflict_policy {
                ShortcutConflictPolicy::KeepCurrentAndReport => ShortcutImportDecision::KeptCurrent,
                ShortcutConflictPolicy::UseImportedBinding => {
                    *working_profile.policies_mut() = artifact.profile().policies().clone();
                    ShortcutImportDecision::ReplacedCurrent
                }
                ShortcutConflictPolicy::LeaveBothUnbound => {
                    *working_profile.policies_mut() =
                        ShortcutPreferences::default().policies().clone();
                    ShortcutImportDecision::UnboundBoth
                }
            }
        } else {
            *working_profile.policies_mut() = artifact.profile().policies().clone();
            ShortcutImportDecision::Imported
        };
        if conflict {
            conflicts.push(ShortcutImportConflict {
                kind: ShortcutImportConflictKind::Policy,
                command_id: "execution-policies".to_owned(),
                conflicting_command_id: None,
                slot: None,
                platform: None,
                current: Some("current policy set".to_owned()),
                imported: Some("imported policy set".to_owned()),
                decision,
            });
            increment_summary(
                &mut summaries,
                Some(ImportBindingClass::Global),
                |summary| summary.conflicts += 1,
            );
        }
    }

    working_slices = profile_slices(&working_profile, registry);
    let mut unresolved_internal_conflict = false;
    let mut seen_collisions = BTreeSet::new();
    for _ in 0..(registry.order().len() * 2) {
        let collisions = blocking_collisions(&working_profile, registry);
        let Some(collision) = collisions
            .into_iter()
            .find(|collision| !seen_collisions.contains(&collision.identity()))
        else {
            break;
        };
        seen_collisions.insert(collision.identity());
        let left_imported = imported_keys.contains(&collision.left);
        let right_imported = imported_keys.contains(&collision.right);
        if !left_imported && !right_imported {
            unresolved_internal_conflict = true;
            break;
        }
        let class = registry
            .resolve(&collision.left.command_id)
            .and_then(|command| registry.context(command))
            .and_then(binding_class);
        increment_summary(&mut summaries, class, |summary| summary.conflicts += 1);
        let decision = match options.conflict_policy {
            ShortcutConflictPolicy::KeepCurrentAndReport => {
                for key in [&collision.left, &collision.right] {
                    if imported_keys.remove(key) {
                        working_slices.insert(
                            key.clone(),
                            baseline_slices.get(key).cloned().unwrap_or(None),
                        );
                    }
                }
                increment_summary(&mut summaries, class, |summary| summary.kept += 1);
                ShortcutImportDecision::KeptCurrent
            }
            ShortcutConflictPolicy::UseImportedBinding => {
                if left_imported ^ right_imported {
                    let current_key = if left_imported {
                        &collision.right
                    } else {
                        &collision.left
                    };
                    working_slices.insert(current_key.clone(), None);
                    increment_summary(&mut summaries, class, |summary| summary.replaced += 1);
                    ShortcutImportDecision::ReplacedCurrent
                } else {
                    unresolved_internal_conflict = true;
                    ShortcutImportDecision::RequiresReview
                }
            }
            ShortcutConflictPolicy::LeaveBothUnbound => {
                working_slices.insert(collision.left.clone(), None);
                working_slices.insert(collision.right.clone(), None);
                imported_keys.remove(&collision.left);
                imported_keys.remove(&collision.right);
                increment_summary(&mut summaries, class, |summary| summary.unbound += 2);
                ShortcutImportDecision::UnboundBoth
            }
        };
        conflicts.push(ShortcutImportConflict {
            kind: if collision.prefix {
                ShortcutImportConflictKind::PrefixCollision
            } else {
                ShortcutImportConflictKind::ExactCollision
            },
            command_id: collision.left.command_id.clone(),
            conflicting_command_id: Some(collision.right.command_id.clone()),
            slot: Some(collision.left.slot),
            platform: Some(collision.left.platform),
            current: display_sequence(
                baseline_slices
                    .get(if left_imported {
                        &collision.right
                    } else {
                        &collision.left
                    })
                    .and_then(Option::as_ref),
            ),
            imported: display_sequence(
                working_slices
                    .get(if left_imported {
                        &collision.left
                    } else {
                        &collision.right
                    })
                    .and_then(Option::as_ref),
            ),
            decision,
        });
        let affected_commands = [
            collision.left.command_id.clone(),
            collision.right.command_id.clone(),
        ]
        .into_iter()
        .collect();
        apply_slice_map(
            &mut working_profile,
            &working_slices,
            &default_slices,
            &affected_commands,
            registry,
        )?;
        if decision == ShortcutImportDecision::RequiresReview {
            break;
        }
    }

    let mut required_protected_confirmations = BTreeSet::new();
    let pre_confirmation_audit = working_profile.audit(registry);
    for issue in pre_confirmation_audit.issues() {
        if issue.severity() == ShortcutProfileIssueSeverity::Error
            && issue.code() == ShortcutProfileIssueCode::MissingBrowserAlternate
            && let Some(command_id) = issue.command_id()
        {
            if options
                .protected_confirmations
                .contains(command_id.as_str())
                && let Some(command) = registry.resolve(command_id.as_str())
            {
                working_profile.acknowledge_protected_override(command);
            } else {
                required_protected_confirmations.insert(command_id.as_str().to_owned());
                conflicts.push(ShortcutImportConflict {
                    kind: ShortcutImportConflictKind::ProtectedBinding,
                    command_id: command_id.as_str().to_owned(),
                    conflicting_command_id: None,
                    slot: issue.slot(),
                    platform: Some(CommandPlatform::Browser),
                    current: None,
                    imported: None,
                    decision: ShortcutImportDecision::RequiresReview,
                });
            }
        }
    }
    let audit = working_profile.audit(registry);

    let mut candidate_library = base.clone();
    match options.merge_policy {
        ShortcutMergePolicy::ImportNamedPreset => {
            let name = options
                .preset_name
                .as_deref()
                .ok_or(ShortcutImportPlanError::MissingPresetName)?;
            candidate_library
                .insert_named_preset(name, working_profile, options.overwrite_existing_preset)
                .map_err(ShortcutImportPlanError::Preset)?;
        }
        ShortcutMergePolicy::MergeNonConflicting
        | ShortcutMergePolicy::ReplaceCurrentUserBindings => {
            candidate_library
                .replace_active(working_profile)
                .map_err(ShortcutImportPlanError::Library)?;
        }
    }

    Ok(ShortcutImportPlan {
        source_name: artifact.source_name().to_owned(),
        base_revision: base.revision(),
        base_digest: shortcut_library_digest(base)?,
        candidate_library,
        summaries: summaries.into_values().collect(),
        #[cfg(any(test, feature = "test-support"))]
        conflicts,
        audit,
        required_protected_confirmations,
        unresolved_internal_conflict,
    })
}

fn blocking_messages(audit: &ShortcutProfileAudit) -> Vec<String> {
    audit
        .issues()
        .iter()
        .filter(|issue| issue.severity() == ShortcutProfileIssueSeverity::Error)
        .map(|issue| issue.message().to_owned())
        .collect()
}

fn imported_command_ids(artifact: &DecodedShortcutArtifact) -> BTreeSet<String> {
    artifact
        .portable_profile()
        .get("commands")
        .and_then(Value::as_object)
        .map(|commands| commands.keys().cloned().collect())
        .unwrap_or_default()
}

fn profile_slices(profile: &ShortcutPreferences, registry: &Registry) -> SliceMap {
    let mut slices = BTreeMap::new();
    for command in registry.commands().iter().copied() {
        let bindings = profile.resolved_bindings(registry, command);
        for slot in ShortcutBindingSlot::ALL {
            for platform in CommandPlatform::ALL {
                let sequence = bindings
                    .iter()
                    .find(|binding| {
                        binding.slot() == slot && binding.platforms().contains(&platform)
                    })
                    .map(|binding| binding.sequence().clone());
                slices.insert(slice_key(command, slot, platform), sequence);
            }
        }
    }
    slices
}

fn slice_key(
    command: CommandKey,
    slot: ShortcutBindingSlot,
    platform: CommandPlatform,
) -> SliceKey {
    SliceKey {
        command_id: command.as_str().to_owned(),
        slot,
        platform,
    }
}

fn apply_slice_map(
    profile: &mut ShortcutPreferences,
    slices: &SliceMap,
    defaults: &SliceMap,
    command_ids: &BTreeSet<String>,
    registry: &Registry,
) -> Result<(), ShortcutImportPlanError> {
    for command in registry.commands().iter().copied() {
        if !command_ids.contains(command.as_str()) {
            continue;
        }
        let command_keys = ShortcutBindingSlot::ALL
            .into_iter()
            .flat_map(|slot| {
                CommandPlatform::ALL
                    .into_iter()
                    .map(move |platform| slice_key(command, slot, platform))
            })
            .collect::<Vec<_>>();
        if command_keys
            .iter()
            .all(|key| slices.get(key) == defaults.get(key))
        {
            profile.reset_command(command);
            continue;
        }
        let mut grouped =
            BTreeMap::<(ShortcutBindingSlot, ShortcutSequence), Vec<CommandPlatform>>::new();
        for key in command_keys {
            if let Some(sequence) = slices.get(&key).cloned().flatten() {
                grouped
                    .entry((key.slot, sequence))
                    .or_default()
                    .push(key.platform);
            }
        }
        let bindings = grouped
            .into_iter()
            .map(|((slot, sequence), platforms)| {
                ProfileShortcutBinding::new(slot, platforms, sequence)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ShortcutImportPlanError::Profile(error.to_string()))?;
        let command_override = CommandShortcutOverride::new(bindings)
            .map_err(|error| ShortcutImportPlanError::Profile(error.to_string()))?;
        profile
            .set_command_override(command, command_override)
            .map_err(|error| ShortcutImportPlanError::Profile(error.to_string()))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct BlockingCollision {
    left: SliceKey,
    right: SliceKey,
    prefix: bool,
}

impl BlockingCollision {
    fn identity(&self) -> String {
        format!(
            "{}:{:?}:{:?}|{}:{:?}:{:?}|{}",
            self.left.command_id,
            self.left.slot,
            self.left.platform,
            self.right.command_id,
            self.right.slot,
            self.right.platform,
            self.prefix
        )
    }
}

fn blocking_collisions(
    profile: &ShortcutPreferences,
    registry: &Registry,
) -> Vec<BlockingCollision> {
    #[derive(Clone)]
    struct Entry {
        key: SliceKey,
        sequence: ShortcutSequence,
        context: ShortcutContext,
    }
    let mut entries = Vec::new();
    for command in registry.ordered() {
        // `effective_bindings` deliberately fails closed to immutable defaults
        // when a profile is invalid. Collision repair must inspect the actual
        // candidate that made the profile invalid, so use its resolved slices.
        for binding in collision_bindings(profile, command, registry) {
            for platform in binding.platforms() {
                entries.push(Entry {
                    key: slice_key(command.key, binding.slot(), *platform),
                    sequence: binding.sequence().clone(),
                    context: command.context,
                });
            }
        }
    }
    let mut collisions = Vec::new();
    for left_index in 0..entries.len() {
        for right in &entries[(left_index + 1)..] {
            let left = &entries[left_index];
            if left.key.platform != right.key.platform
                || !shortcut_contexts_overlap(left.context, right.context)
                || shortcut_context_precedence_rank(
                    left.context,
                    profile.policies().context_precedence(),
                ) != shortcut_context_precedence_rank(
                    right.context,
                    profile.policies().context_precedence(),
                )
            {
                continue;
            }
            let exact = left.sequence == right.sequence;
            let prefix = left.sequence.is_prefix_of(&right.sequence)
                || right.sequence.is_prefix_of(&left.sequence);
            if exact || prefix {
                collisions.push(BlockingCollision {
                    left: left.key.clone(),
                    right: right.key.clone(),
                    prefix: !exact && prefix,
                });
            }
        }
    }
    collisions
}

fn collision_bindings(
    profile: &ShortcutPreferences,
    command: &CommandSpec,
    registry: &Registry,
) -> Vec<crate::state::shortcuts::ResolvedShortcutBinding> {
    let bindings = profile.resolved_bindings(registry, command.key);
    if !matches!(
        command.context,
        ShortcutContext::EditContext
            | ShortcutContext::EngineeringCanvas
            | ShortcutContext::SymbolCanvas
    ) {
        return bindings;
    }
    bindings
        .into_iter()
        .filter_map(|binding| {
            let [stroke] = binding.sequence().strokes() else {
                return Some(binding);
            };
            let stroke = *stroke;
            if stroke.primary() || stroke.alt() || stroke.shift() {
                return Some(binding);
            }
            match profile.policies().single_key_canvas() {
                SingleKeyCanvasPolicy::CanvasFocusOnly => Some(binding),
                SingleKeyCanvasPolicy::Disabled => None,
                SingleKeyCanvasPolicy::RequireAlt => Some(binding.with_sequence(
                    ShortcutSequence::single(ShortcutStroke::new(stroke.key(), false, true, false)),
                )),
            }
        })
        .collect()
}

fn binding_class(context: ShortcutContext) -> Option<ImportBindingClass> {
    Some(match context {
        // The source editor serves every source page rather than one
        // engineering surface, so its keys import with the global ones.
        ShortcutContext::Global
        | ShortcutContext::ApplicationChrome
        | ShortcutContext::RunnableProject
        | ShortcutContext::SourceEditor => ImportBindingClass::Global,
        ShortcutContext::EditContext
        | ShortcutContext::EngineeringCanvas
        | ShortcutContext::SymbolCanvas
        | ShortcutContext::DesignWorkspace
        | ShortcutContext::ViolationNavigation => ImportBindingClass::Schematic,
        ShortcutContext::SimulationWorkspace => ImportBindingClass::Simulation,
        ShortcutContext::ResultsWorkspace => ImportBindingClass::Results,
        ShortcutContext::VerificationWorkspace => ImportBindingClass::Verification,
    })
}

fn summary_map() -> BTreeMap<Option<ImportBindingClass>, ImportClassSummary> {
    let mut summaries = BTreeMap::new();
    for class in [
        ImportBindingClass::Global,
        ImportBindingClass::Schematic,
        ImportBindingClass::Results,
        ImportBindingClass::Simulation,
        ImportBindingClass::Verification,
    ] {
        summaries.insert(
            Some(class),
            ImportClassSummary {
                binding_class: Some(class),
                ..ImportClassSummary::default()
            },
        );
    }
    summaries.insert(None, ImportClassSummary::default());
    summaries
}

fn increment_summary(
    summaries: &mut BTreeMap<Option<ImportBindingClass>, ImportClassSummary>,
    class: Option<ImportBindingClass>,
    increment: impl FnOnce(&mut ImportClassSummary),
) {
    increment(
        summaries
            .entry(class)
            .or_insert_with(|| ImportClassSummary {
                binding_class: class,
                ..ImportClassSummary::default()
            }),
    );
}

fn display_sequence(sequence: Option<&ShortcutSequence>) -> Option<String> {
    Some(sequence.map_or_else(|| "Unbound".to_owned(), ShortcutSequence::display_label))
}

pub fn shortcut_library_digest(
    library: &ShortcutProfileLibrary,
) -> Result<[u8; 32], ShortcutImportPlanError> {
    let mut value = serde_json::to_value(library)
        .map_err(|error| ShortcutImportPlanError::Serialization(error.to_string()))?;
    if let Some(object) = value.as_object_mut() {
        object.remove("revision");
    }
    canonical_json_bytes(value)
        .map(|bytes| sha256(&bytes))
        .map_err(|error| ShortcutImportPlanError::Serialization(error.to_string()))
}

/// What an applied import left behind: the name of the file it came from.
#[derive(Debug, Clone)]
pub struct ShortcutImportReceipt {
    source_name: String,
}

impl ShortcutImportReceipt {
    #[must_use]
    pub fn source_name(&self) -> &str {
        &self.source_name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutImportApplyError {
    PlanNotReady,
    StaleBase,
    Persistence(String),
    Serialization(String),
    Library(ShortcutProfileLibraryError),
}

impl fmt::Display for ShortcutImportApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlanNotReady => write!(formatter, "shortcut import plan is not ready to apply"),
            Self::StaleBase => write!(
                formatter,
                "shortcut bindings changed after the import review was prepared"
            ),
            Self::Persistence(error) | Self::Serialization(error) => error.fmt(formatter),
            Self::Library(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ShortcutImportApplyError {}

pub fn apply_shortcut_import(
    library: &mut ShortcutProfileLibrary,
    plan: &ShortcutImportPlan,
    persist: impl FnOnce(&ShortcutProfileLibrary) -> Result<(), String>,
) -> Result<ShortcutImportReceipt, ShortcutImportApplyError> {
    if !plan.can_apply() {
        return Err(ShortcutImportApplyError::PlanNotReady);
    }
    let current_digest = shortcut_library_digest(library)
        .map_err(|error| ShortcutImportApplyError::Serialization(error.to_string()))?;
    if library.revision() != plan.base_revision || current_digest != plan.base_digest {
        return Err(ShortcutImportApplyError::StaleBase);
    }
    let mut published = library.clone();
    published
        .replace_content_from(&plan.candidate_library)
        .map_err(ShortcutImportApplyError::Library)?;
    persist(&published).map_err(ShortcutImportApplyError::Persistence)?;
    *library = published;
    Ok(ShortcutImportReceipt {
        source_name: plan.source_name.clone(),
    })
}
