use super::*;
use crate::hierarchy::{
    HierarchyBindingRule, HierarchyBindingStatus, ResolvedHierarchyBinding, RowOccurrences,
};
use crate::schematic::component::Component;
use crate::schematic::component_type::ComponentType;
use crate::schematic::document::SchematicDocument;
use crate::schematic::net_label::NetLabel;
use rspice_design_model::Point;

fn with_parts(components: Vec<Component>) -> SchematicDocument {
    SchematicDocument {
        components,
        ..SchematicDocument::default()
    }
}

/// `names` on labels apart from each other, each its own net.
fn labelled(names: &[&str]) -> SchematicDocument {
    let labels = (1..).zip(names);
    SchematicDocument {
        net_labels: labels
            .map(|(id, name)| NetLabel::new(id, Point::new(40 * id as i32, 0), *name))
            .collect(),
        ..SchematicDocument::default()
    }
}

/// A net is renamed when its old name is gone and its new one is its own:
/// not while another label still says the old name, and not onto a net that
/// was there before.
#[test]
fn a_label_renames_its_net_unless_another_net_keeps_or_has_the_name() {
    let renamed = |before: &[&str], after: &[&str]| {
        DrawingRenames::between(&labelled(before), &labelled(after), None).rename_a_net()
    };
    assert!(renamed(&["out", "in"], &["vout", "in"]));
    assert!(renamed(&["out", "out"], &["vout", "vout"]));
    assert!(
        !renamed(&["out", "out"], &["vout", "out"]),
        "it still stands"
    );
    assert!(
        !renamed(&["out", "in"], &["in", "in"]),
        "two nets become one"
    );
    assert!(
        !renamed(&["out"], &["OUT"]),
        "a name in other letters is one"
    );
    assert!(!renamed(&["out"], &["0"]), "ground has no voltage to read");
}

/// A bus takes the names of its bits with it, in the deck's spelling and in
/// the drawing's.
#[test]
fn a_renamed_vector_renames_each_bit_in_both_spellings() {
    let port = |name: &str| {
        let mut port = Component::new(1, ComponentType::Port, Point::origin());
        port.value = name.to_owned();
        with_parts(vec![port])
    };
    let renames = DrawingRenames::between(&port("D[1:0]"), &port("Q[1:0]"), None);
    let names = (renames.nets().iter())
        .map(|(old, new)| (old.text.as_str(), new.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            ("D#1", "Q#1"),
            ("D[1]", "Q[1]"),
            ("D#0", "Q#0"),
            ("D[0]", "Q[0]")
        ]
    );
}

#[test]
fn shared_master_renames_prepare_probes_without_mutating_sources() {
    let root = CellViewRef::new("work", "top", "schematic");
    let child = CellViewRef::new("work", "amp", "schematic");
    let before_top = [(1, "Xleft"), (2, "Xright")].map(|(id, name)| {
        Component::new(id, ComponentType::CellInstance, Point::origin())
            .with_name_value(name, "amp")
    });
    let mut after_top = before_top.clone();
    after_top[0].name = "Xright".to_owned();
    after_top[1].name = "Xleft".to_owned();
    let before_child = [
        Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("1", "DC 1"),
    ];
    let mut after_child = before_child.clone();
    after_child[0].name = "2".to_owned();
    let edited = |before: &[Component], after: &[Component]| {
        DrawingRenames::between(
            &with_parts(before.to_vec()),
            &with_parts(after.to_vec()),
            None,
        )
    };
    let top = edited(&before_top, &after_top);
    let inner = edited(&before_child, &after_child);
    let components = |reference: &CellViewRef| {
        if *reference == root {
            Some(&top)
        } else if *reference == child {
            Some(&inner)
        } else {
            None
        }
    };
    let resolution = HierarchyResolution {
        bindings: vec![ResolvedHierarchyBinding {
            reference: child.clone(),
            purpose: String::new(),
            view_search_order: Vec::new(),
            stop_view: None,
            status: HierarchyBindingStatus::Resolved,
            instance_count: 2,
            occurrences: RowOccurrences::listed(
                ["/Xleft", "/Xright"].map(|path| InstancePath::parse(path).expect("a path")),
            ),
            used_review_fallback: false,
            rule: HierarchyBindingRule::Default,
            diagnostic: None,
            warnings: Vec::new(),
            placed: None,
            placed_ports: Vec::new(),
        }],
        occurrences: Default::default(),
        total_instances: 3,
        resolved_instances: 3,
        configuration_id: None,
        configuration_revision: None,
        configuration_digest: None,
    };
    for (emitted, leaf) in [(false, "1"), (true, "V1")] {
        let paths = hierarchy_reference_paths(&root, &resolution, &components, emitted).unwrap();
        assert_eq!(paths.instances.len(), 4);
        assert!(
            paths
                .instances
                .iter()
                .any(|(from, to)| from.to_string() == format!("/Xleft/{leaf}")
                    && to.to_string() == if emitted { "/Xright/V2" } else { "/Xright/2" })
        );
    }
    let paths = hierarchy_reference_paths(&root, &resolution, &components, true).unwrap();
    let probes = [
        SchematicProbe::new(
            1,
            Point::origin(),
            "I(/Xleft/V1)",
            Some("I(/Xleft/V1)".to_owned()),
        )
        .unwrap(),
        SchematicProbe::new(
            2,
            Point::origin(),
            "supply",
            Some("@/Xright/V1[i]".to_owned()),
        )
        .unwrap(),
    ];
    let rewritten = remap_schematic_probes(&probes, &paths).unwrap().unwrap();
    assert_eq!(rewritten[0].reference, "I(/Xright/V2)");
    assert_eq!(
        rewritten[0].source_expression.as_deref(),
        Some("I(/Xright/V2)")
    );
    assert_eq!(rewritten[1].reference, "supply");
    assert_eq!(
        rewritten[1].source_expression.as_deref(),
        Some("@/Xleft/V2[i]")
    );
    let mut invalid = probes.clone();
    invalid[1].id = 0;
    assert_eq!(
        remap_schematic_probes(&invalid, &paths).unwrap_err(),
        "probe identity must not be zero"
    );
    assert_eq!(invalid[0], probes[0]);
    assert_eq!(invalid[1].source_expression, probes[1].source_expression);
    assert_eq!(before_top[0].name, "Xleft");
    assert_eq!(before_child[0].name, "1");
}
