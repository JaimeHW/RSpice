//! Executable model namespaces resolved from materialized model sources.
//!
//! Source adapters keep reading and checking files. This module decides
//! which definition of a name the run reads, in the lookup order
//! ([`crate::lookup`]), and the identity of the result.

use crate::lookup::DefinitionKind;
use crate::{CornerModelBinding, SEALED_MODEL_SOURCE_MARKER, model_bin_family};
use rspice_vocabulary::product::ContentDigest;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The source each component names for a definition, by kind and lower-case
/// name: the first step of the lookup order.
pub type NamedModelSources = BTreeMap<(DefinitionKind, String), String>;

/// Immutable, content-addressed model namespace used by one nominal run.
///
/// This is the semantic boundary shared by preflight, save validation, and
/// prepared-run construction. It records the exact per-library corner that
/// was selected when sources were sealed, and holds one definition of each
/// name: the one the lookup order finds.
#[derive(Debug, Clone)]
pub struct ModelExecutionPlan {
    selected_library_corners: Vec<(String, Option<String>)>,
    bindings: Vec<CornerModelBinding>,
    digest: ContentDigest,
}

impl ModelExecutionPlan {
    /// Resolve the sections the test chooses from already materialized
    /// sources, given in lookup order. Library order and selected sections
    /// come from the caller's catalog snapshot and remain part of the plan
    /// identity.
    pub fn try_new(
        selected_library_corners: Vec<(String, Option<String>)>,
        materialized: Vec<MaterializedPlanBinding>,
        named: &NamedModelSources,
    ) -> Result<Self, String> {
        if materialized
            .iter()
            .any(|provider| !provider.binding.sections.is_chosen())
        {
            return Err(
                "Model execution plan contains a binding for a point's own sections".to_owned(),
            );
        }
        let bindings = resolve_materialized_definition_namespace(materialized, named)?;

        let mut hasher = Sha256::new();
        hasher.update(b"rspice.model-execution-plan/v4\0");
        for (library, corner) in &selected_library_corners {
            hash_plan_field(&mut hasher, library.as_bytes());
            hash_plan_field(&mut hasher, corner.as_deref().unwrap_or("").as_bytes());
        }
        for binding in &bindings {
            hash_plan_field(&mut hasher, binding.source_label.as_bytes());
            hash_plan_field(
                &mut hasher,
                binding.section.as_deref().unwrap_or("").as_bytes(),
            );
            hash_plan_field(&mut hasher, binding.materialized_model_cards.as_bytes());
        }
        for ((kind, name), source) in named {
            hash_plan_field(
                &mut hasher,
                &[u8::from(*kind == DefinitionKind::Subcircuit)],
            );
            hash_plan_field(&mut hasher, name.as_bytes());
            hash_plan_field(&mut hasher, source.as_bytes());
        }
        let digest = ContentDigest::from_bytes(hasher.finalize().into());

        Ok(ModelExecutionPlan {
            selected_library_corners,
            bindings,
            digest,
        })
    }

    #[must_use]
    pub fn selected_library_corners(&self) -> &[(String, Option<String>)] {
        &self.selected_library_corners
    }

    #[must_use]
    pub fn bindings(&self) -> &[CornerModelBinding] {
        &self.bindings
    }

    #[must_use]
    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    #[must_use]
    pub fn model_cards(&self) -> Vec<String> {
        self.bindings
            .iter()
            .map(|binding| {
                format!(
                    "{SEALED_MODEL_SOURCE_MARKER}{}\n{}",
                    binding.source_label, binding.materialized_model_cards
                )
            })
            .collect()
    }
}

/// One materialized source and the library it came from. Source reading and
/// project-section override authorization belong to the source adapter;
/// construction checks that the cards are self-contained.
#[derive(Debug, Clone)]
pub struct MaterializedPlanBinding {
    binding: CornerModelBinding,
    provider_library: String,
    allows_selected_section_override: bool,
}

impl MaterializedPlanBinding {
    pub fn try_new(
        binding: CornerModelBinding,
        provider_library: String,
        allows_selected_section_override: bool,
    ) -> Result<Self, String> {
        binding.validate()?;
        Ok(Self {
            binding,
            provider_library,
            allows_selected_section_override,
        })
    }
}

#[derive(Debug, Clone)]
struct MaterializedDefinition {
    kind: DefinitionKind,
    normalized_name: String,
    exact_name: String,
    binding_index: usize,
    name_span: std::ops::Range<usize>,
}

fn hash_plan_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn materialized_definitions(binding_index: usize, cards: &str) -> Vec<MaterializedDefinition> {
    // The editor source map deliberately treats the first line as a SPICE
    // title. Prefix one title so the first actual model card is inspected.
    let prefix = "RSpice model cards\n";
    let wrapped = format!("{prefix}{cards}");
    let map = rspice_core_netlist::netlist::source_map_for_editor(&wrapped);
    let definition = |kind, definition: rspice_core_netlist::netlist::NetlistDefinition| {
        MaterializedDefinition {
            kind,
            normalized_name: definition.name.to_ascii_lowercase(),
            exact_name: definition.name,
            binding_index,
            name_span: (definition.span.start - prefix.len())..(definition.span.end - prefix.len()),
        }
    };
    map.model_defs
        .into_iter()
        .filter(|found| found.scope.is_none())
        .map(|found| definition(DefinitionKind::Model, found))
        .chain(
            map.subckt_defs
                .into_iter()
                .filter(|found| found.scope.is_none())
                .map(|found| definition(DefinitionKind::Subcircuit, found)),
        )
        .collect()
}

/// Canonical project-owned model revisions intentionally carry one top-level
/// base card plus one complete card in each `.lib` section. Selecting such a
/// section replaces the base card: the last definition of the name in that
/// one source is kept. Any other name a source defines twice is left as it
/// is, and the engine reads its first definition.
fn apply_project_section_overrides(bindings: &mut [MaterializedPlanBinding]) -> Result<(), String> {
    let mut losers = BTreeMap::<usize, Vec<MaterializedDefinition>>::new();
    for (index, binding) in bindings.iter().enumerate() {
        if !binding.allows_selected_section_override || binding.binding.section.is_none() {
            continue;
        }
        let mut groups = BTreeMap::<(DefinitionKind, String), Vec<MaterializedDefinition>>::new();
        for definition in materialized_definitions(index, &binding.binding.materialized_model_cards)
        {
            groups
                .entry((definition.kind, definition.normalized_name.clone()))
                .or_default()
                .push(definition);
        }
        for (_, mut definitions) in groups {
            definitions.sort_by_key(|definition| definition.name_span.start);
            definitions.pop();
            losers.entry(index).or_default().extend(definitions);
        }
    }
    mask_all(bindings, losers)
}

/// Blank every definition in `losers` from the cards it sits in.
fn mask_all(
    bindings: &mut [MaterializedPlanBinding],
    losers: BTreeMap<usize, Vec<MaterializedDefinition>>,
) -> Result<(), String> {
    for (binding_index, mut definitions) in losers {
        definitions.sort_by_key(|definition| std::cmp::Reverse(definition.name_span.start));
        definitions.dedup_by_key(|definition| definition.name_span.start);
        for definition in definitions {
            bindings[binding_index].binding.materialized_model_cards =
                mask_materialized_definition(
                    &bindings[binding_index].binding.materialized_model_cards,
                    &definition,
                )?;
        }
    }
    Ok(())
}

/// Keep, of every name more than one source defines, only the definition
/// the lookup order finds: the source a component names, else the first
/// source, in the order given, that defines it. Every other source's
/// definition is blanked before the engine reads the cards, so the deck
/// holds one definition of each name. A binned family is provided by the
/// source holding its bins as by one holding its card, so the source that
/// provides a family first keeps both, and every other source loses its
/// bins and its card of the family's name.
pub fn resolve_materialized_definition_namespace(
    mut bindings: Vec<MaterializedPlanBinding>,
    named: &NamedModelSources,
) -> Result<Vec<CornerModelBinding>, String> {
    apply_project_section_overrides(&mut bindings)?;
    let definitions = bindings
        .iter()
        .enumerate()
        .flat_map(|(index, binding)| {
            materialized_definitions(index, &binding.binding.materialized_model_cards)
        })
        .collect::<Vec<_>>();
    // The binding that provides a name: the one a component names, when it
    // provides it, else the first that does.
    let winner = |kind: DefinitionKind, name: &str, providers: &BTreeSet<usize>| {
        named
            .get(&(kind, name.to_owned()))
            .and_then(|source| {
                providers.iter().copied().find(|index| {
                    bindings[*index]
                        .provider_library
                        .eq_ignore_ascii_case(source)
                })
            })
            .or_else(|| providers.first().copied())
    };

    let mut losers = BTreeMap::<usize, Vec<MaterializedDefinition>>::new();
    let mut settled = BTreeSet::<(usize, usize)>::new();
    let mut families = BTreeMap::<String, BTreeSet<usize>>::new();
    for definition in &definitions {
        if definition.kind == DefinitionKind::Model
            && let Some(family) = model_bin_family(&definition.normalized_name)
        {
            families
                .entry(family.to_owned())
                .or_default()
                .insert(definition.binding_index);
        }
    }
    for (family, mut providers) in families {
        providers.extend(
            definitions
                .iter()
                .filter(|definition| {
                    definition.kind == DefinitionKind::Model && definition.normalized_name == family
                })
                .map(|definition| definition.binding_index),
        );
        if providers.len() < 2 {
            continue;
        }
        let Some(kept) = winner(DefinitionKind::Model, &family, &providers) else {
            continue;
        };
        for definition in definitions.iter().filter(|definition| {
            definition.kind == DefinitionKind::Model
                && definition.binding_index != kept
                && (definition.normalized_name == family
                    || model_bin_family(&definition.normalized_name) == Some(family.as_str()))
        }) {
            if settled.insert((definition.binding_index, definition.name_span.start)) {
                losers
                    .entry(definition.binding_index)
                    .or_default()
                    .push(definition.clone());
            }
        }
    }

    let mut groups = BTreeMap::<(DefinitionKind, String), Vec<&MaterializedDefinition>>::new();
    for definition in definitions.iter().filter(|definition| {
        !settled.contains(&(definition.binding_index, definition.name_span.start))
    }) {
        groups
            .entry((definition.kind, definition.normalized_name.clone()))
            .or_default()
            .push(definition);
    }
    for ((kind, name), group) in groups {
        let providers = group
            .iter()
            .map(|definition| definition.binding_index)
            .collect::<BTreeSet<_>>();
        if providers.len() < 2 {
            continue;
        }
        let Some(kept) = winner(kind, &name, &providers) else {
            continue;
        };
        for definition in group
            .into_iter()
            .filter(|definition| definition.binding_index != kept)
        {
            losers
                .entry(definition.binding_index)
                .or_default()
                .push(definition.clone());
        }
    }
    mask_all(&mut bindings, losers)?;
    // A source whose every definition gave way leaves its comments, which
    // would describe nothing in the deck.
    let says_something = |cards: &str| {
        cards
            .lines()
            .map(str::trim_start)
            .any(|line| !line.is_empty() && !line.starts_with('*'))
    };
    bindings
        .into_iter()
        .filter(|binding| says_something(&binding.binding.materialized_model_cards))
        .map(|binding| {
            binding.binding.validate()?;
            Ok(binding.binding)
        })
        .collect()
}

fn mask_materialized_definition(
    cards: &str,
    definition: &MaterializedDefinition,
) -> Result<String, String> {
    if definition.name_span.end > cards.len() {
        return Err(format!(
            "cannot leave out '{}' because its source span is invalid",
            definition.exact_name
        ));
    }
    let bytes = cards.as_bytes();
    let start = bytes[..definition.name_span.start]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let mut end = physical_line_end(bytes, start);
    match definition.kind {
        DefinitionKind::Model => {
            while end < bytes.len() {
                let next_end = physical_line_end(bytes, end);
                let line = std::str::from_utf8(&bytes[end..next_end]).map_err(|error| {
                    format!("materialized model source is not UTF-8 at continuation: {error}")
                })?;
                if line.trim_start().starts_with('+') {
                    end = next_end;
                } else {
                    break;
                }
            }
        }
        DefinitionKind::Subcircuit => {
            let mut cursor = start;
            let mut depth = 0_usize;
            let mut closed = false;
            while cursor < bytes.len() {
                let next = physical_line_end(bytes, cursor);
                let line = std::str::from_utf8(&bytes[cursor..next]).map_err(|error| {
                    format!("materialized subcircuit source is not UTF-8: {error}")
                })?;
                let head = line.split_whitespace().next().unwrap_or("");
                if head.eq_ignore_ascii_case(".subckt") {
                    depth += 1;
                } else if head.eq_ignore_ascii_case(".ends") {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = next;
                        closed = true;
                        break;
                    }
                }
                cursor = next;
            }
            if !closed {
                return Err(format!(
                    "cannot leave out subcircuit '{}' because it has no matching .ENDS",
                    definition.exact_name
                ));
            }
        }
    }
    let mut masked = bytes.to_vec();
    for byte in &mut masked[start..end] {
        if *byte != b'\n' && *byte != b'\r' {
            *byte = b' ';
        }
    }
    String::from_utf8(masked)
        .map_err(|error| format!("resolved model materialization is not UTF-8: {error}"))
}

fn physical_line_end(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |offset| start + offset + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_vocabulary::product::ModelSections;

    const FIRST: &str = ".model d D (IS=1e-14)\n";
    const SECOND: &str = ".model D D (IS=2e-14)\n.model spare D (IS=3e-14)\n";

    fn provider(name: &str, sections: ModelSections, cards: &str) -> MaterializedPlanBinding {
        MaterializedPlanBinding::try_new(
            CornerModelBinding {
                sections,
                source_label: format!("{name} [tt]"),
                section: Some("tt".to_owned()),
                materialized_model_cards: cards.to_owned(),
            },
            name.to_owned(),
            false,
        )
        .expect("self-contained source")
    }

    fn joined(bindings: &[CornerModelBinding]) -> String {
        bindings
            .iter()
            .map(|binding| binding.materialized_model_cards.as_str())
            .collect()
    }

    /// A name two sources define runs from the first, and the second
    /// source's other definitions stay.
    #[test]
    fn a_name_defined_twice_runs_from_the_first_source() {
        let plan = ModelExecutionPlan::try_new(
            vec![
                ("first".to_owned(), Some("tt".to_owned())),
                ("second".to_owned(), Some("tt".to_owned())),
            ],
            vec![
                provider("first", ModelSections::chosen(), FIRST),
                provider("second", ModelSections::chosen(), SECOND),
            ],
            &NamedModelSources::new(),
        )
        .expect("a name defined twice is not refused");
        let cards = plan.model_cards().join("\n");
        assert!(cards.contains(FIRST.trim()), "{cards}");
        assert!(!cards.contains("IS=2e-14"), "{cards}");
        assert!(cards.contains(".model spare D (IS=3e-14)"), "{cards}");
    }

    /// The source a component names is used over an earlier one.
    #[test]
    fn the_source_a_component_names_is_used() {
        let named = NamedModelSources::from([(
            (DefinitionKind::Model, "d".to_owned()),
            "SECOND".to_owned(),
        )]);
        let bindings = resolve_materialized_definition_namespace(
            vec![
                provider("first", ModelSections::chosen(), FIRST),
                provider("second", ModelSections::chosen(), SECOND),
            ],
            &named,
        )
        .expect("resolved");
        let cards = joined(&bindings);
        assert!(cards.contains("IS=2e-14"), "{cards}");
        assert!(!cards.contains("IS=1e-14"), "{cards}");
    }

    /// One source defining a name twice is left to the engine, which reads
    /// the first.
    #[test]
    fn a_name_one_source_defines_twice_is_kept_as_written() {
        let twice = ".model d D (IS=1e-14)\n.model d D (IS=5e-14)\n";
        let bindings = resolve_materialized_definition_namespace(
            vec![provider("only", ModelSections::chosen(), twice)],
            &NamedModelSources::new(),
        )
        .expect("not refused");
        assert_eq!(joined(&bindings), twice);
    }

    const KIT_BINS: &str = ".model nch.1 nmos (lmin=0.1u lmax=1u)\n.model nch.2 nmos (lmin=1u lmax=10u)\n.model pch.1 pmos (lmin=0.1u lmax=1u)\n";
    const VENDOR_BINS: &str = ".model nch.1 nmos (lmin=0.1u lmax=2u)\n.model nch.2 nmos (lmin=2u lmax=10u)\n.model nch nmos (vto=0.4)\n";

    /// The source that provides a family first keeps it: every other
    /// source loses its bins of it and its card of the family's own name,
    /// which the engine would otherwise run in place of every bin.
    #[test]
    fn the_first_source_of_a_family_keeps_its_bins_and_the_card_of_its_name() {
        let bindings = resolve_materialized_definition_namespace(
            vec![
                provider("kit", ModelSections::chosen(), KIT_BINS),
                provider("vendor", ModelSections::chosen(), VENDOR_BINS),
            ],
            &NamedModelSources::new(),
        )
        .expect("resolved");
        let cards = joined(&bindings);
        assert!(cards.contains("nch.1 nmos (lmin=0.1u lmax=1u)"), "{cards}");
        assert!(cards.contains("nch.2 nmos (lmin=1u lmax=10u)"), "{cards}");
        assert!(cards.contains("pch.1"), "{cards}");
        assert!(!cards.contains("lmax=2u"), "{cards}");
        assert!(!cards.contains("vto=0.4"), "{cards}");

        let named = NamedModelSources::from([(
            (DefinitionKind::Model, "nch".to_owned()),
            "vendor".to_owned(),
        )]);
        let bindings = resolve_materialized_definition_namespace(
            vec![
                provider("kit", ModelSections::chosen(), KIT_BINS),
                provider("vendor", ModelSections::chosen(), VENDOR_BINS),
            ],
            &named,
        )
        .expect("resolved");
        let cards = joined(&bindings);
        assert!(cards.contains("vto=0.4"), "{cards}");
        assert!(!cards.contains("nch.1 nmos (lmin=0.1u lmax=1u)"), "{cards}");
        assert!(cards.contains("pch.1"), "{cards}");
    }

    /// The test's own sections hold no binding a point's section row made.
    #[test]
    fn nominal_plan_rejects_a_binding_for_a_point_s_own_sections() {
        let error = ModelExecutionPlan::try_new(
            Vec::new(),
            vec![provider(
                "first",
                ModelSections::chosen().with("first", &["ff".to_owned()]),
                FIRST,
            )],
            &NamedModelSources::new(),
        )
        .expect_err("the test's own sections must describe every binding in its digest");
        assert!(error.contains("point's own sections"), "{error}");
    }
}
