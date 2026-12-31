use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::manifest::{InstancePath, Manifest, Node, Versions};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    #[serde(rename = "p")]
    pub path: InstancePath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Node>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Node>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Create,
    Update,
    Replace,
    Remove,
}

impl Change {
    pub fn kind(&self) -> Kind {
        match (&self.before, &self.after) {
            (None, _) => Kind::Create,
            (Some(before), Some(after)) if before.class != after.class => Kind::Replace,
            (Some(_), Some(_)) => Kind::Update,
            (Some(_), None) => Kind::Remove,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    #[serde(rename = "p")]
    pub path: InstancePath,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    #[serde(rename = "p")]
    pub path: InstancePath,
    #[serde(rename = "c")]
    pub class: String,
    #[serde(rename = "d", default)]
    pub digest: Option<String>,
    #[serde(rename = "x", default)]
    pub decorated: bool,
}

impl Observed {
    pub fn matches(&self, node: &Node) -> bool {
        self.class == node.class.name() && self.digest == node.digest
    }
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    nodes: BTreeMap<InstancePath, Vec<Observed>>,
    pub conflicts: Vec<Conflict>,
}

impl Snapshot {
    pub fn new(observed: Vec<Observed>, conflicts: Vec<Conflict>) -> Self {
        let mut nodes: BTreeMap<InstancePath, Vec<Observed>> = BTreeMap::new();
        for node in observed {
            nodes.entry(node.path.clone()).or_default().push(node);
        }
        Snapshot { nodes, conflicts }
    }

    pub fn assume(manifest: &Manifest) -> Self {
        let observed = manifest
            .0
            .iter()
            .map(|(path, node)| Observed {
                path: path.clone(),
                class: node.class.name().into(),
                digest: node.digest.clone(),
                decorated: false,
            })
            .collect();
        Snapshot::new(observed, Vec::new())
    }

    fn get(&self, path: &[String]) -> &[Observed] {
        self.nodes.get(path).map_or(&[], Vec::as_slice)
    }

    fn descendants<'a>(&'a self, path: &'a [String]) -> impl Iterator<Item = &'a InstancePath> {
        self.nodes
            .range(path.to_vec()..)
            .map(|(p, _)| p)
            .take_while(move |p| p.starts_with(path))
            .filter(move |p| p.len() > path.len())
    }

    pub fn holds(&self, path: &[String], expected: Option<&Node>) -> bool {
        match (self.get(path), expected) {
            ([], None) => true,
            ([only], Some(node)) => only.matches(node),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub unchanged: usize,
    pub conflicts: Vec<Conflict>,
    pub owned_now: Manifest,
    pub matching: Manifest,
}

impl Plan {
    pub fn count(&self, kind: Kind) -> usize {
        self.changes.iter().filter(|c| c.kind() == kind).count()
    }

    pub fn only_adds(&self) -> bool {
        self.count(Kind::Remove) + self.count(Kind::Replace) == 0
    }
}

pub fn apply_changes(owned: &mut Manifest, changes: &[Change]) {
    for change in changes {
        match &change.after {
            Some(node) => owned.0.insert(change.path.clone(), node.clone()),
            None => owned.0.remove(&change.path),
        };
    }
}

pub fn still_held(earlier: &Versions, actual: &Snapshot) -> Vec<Change> {
    let held = |(path, versions): (&InstancePath, &Vec<Node>)| {
        let node = versions.iter().find(|n| actual.holds(path, Some(n)))?;
        Some(Change {
            path: path.clone(),
            before: Some(node.clone()),
            after: None,
        })
    };
    earlier.iter().filter_map(held).collect()
}

pub fn plan(
    owned: &Manifest,
    removed: &Manifest,
    pending: &[Change],
    actual: &Snapshot,
    desired: &Manifest,
) -> Plan {
    let mut written: BTreeMap<&InstancePath, Vec<&Node>> = BTreeMap::new();
    for (path, node) in &owned.0 {
        written.entry(path).or_default().push(node);
    }
    for change in pending {
        let versions = written.entry(&change.path).or_default();
        versions.extend(change.before.iter().chain(&change.after));
    }

    let paths: BTreeSet<&InstancePath> = written
        .keys()
        .copied()
        .chain(desired.0.keys())
        .chain(removed.0.keys())
        .collect();
    let mut plan = Plan {
        conflicts: actual.conflicts.clone(),
        ..Plan::default()
    };
    let mut conflict = |path: &InstancePath, reason: &str| {
        plan.conflicts.push(Conflict {
            path: path.clone(),
            reason: reason.into(),
        });
    };

    for path in paths {
        let wanted = desired.0.get(path);
        let returned = removed
            .0
            .get(path)
            .filter(|node| !written.contains_key(path) && actual.holds(path, Some(node)));
        if wanted.is_none() && !written.contains_key(path) {
            if returned.is_some() {
                conflict(
                    path,
                    "came back after rxk removed it; press Redo in Studio, or delete it",
                );
            }
            continue;
        }
        let versions = written
            .get(path)
            .cloned()
            .unwrap_or_else(|| returned.into_iter().collect());
        let found = match actual.get(path) {
            [] => {
                if let Some(node) = wanted {
                    plan.changes.push(Change {
                        path: path.clone(),
                        before: None,
                        after: Some(node.clone()),
                    });
                }
                continue;
            }
            [only] => only,
            _ => {
                conflict(path, "several instances share this name in Studio");
                continue;
            }
        };
        let baseline = versions.iter().find(|node| found.matches(node));
        let same_class_owned = versions.iter().any(|n| n.class.name() == found.class);

        match (wanted, baseline) {
            (Some(node), _) if found.matches(node) => {
                plan.unchanged += 1;
                let record = if same_class_owned {
                    &mut plan.owned_now
                } else {
                    &mut plan.matching
                };
                record.0.insert(path.clone(), node.clone());
            }
            (Some(node), Some(before)) if before.class != node.class && found.decorated => {
                conflict(path, "attributes or tags were added in Studio");
            }
            (Some(node), Some(before)) => {
                plan.owned_now.0.insert(path.clone(), (*before).clone());
                plan.changes.push(Change {
                    path: path.clone(),
                    before: Some((*before).clone()),
                    after: Some(node.clone()),
                });
            }
            (None, Some(before)) => {
                if found.decorated {
                    conflict(path, "attributes or tags were added in Studio");
                    continue;
                }
                plan.owned_now.0.insert(path.clone(), (*before).clone());
                plan.changes.push(Change {
                    path: path.clone(),
                    before: Some((*before).clone()),
                    after: None,
                });
            }
            (_, None) if versions.is_empty() => {
                conflict(
                    path,
                    "already exists in Studio, differs from this checkout, and rxk does not manage it",
                );
            }
            (_, None) => conflict(path, "edited in Studio since the last verified sync"),
        }
    }

    let removed: BTreeSet<&InstancePath> = plan
        .changes
        .iter()
        .filter(|c| c.after.is_none())
        .map(|c| &c.path)
        .collect();
    let mut trapped = BTreeSet::new();
    for path in &removed {
        trapped.extend(actual.descendants(path).filter(|p| !removed.contains(p)));
    }
    plan.conflicts
        .extend(trapped.into_iter().map(|path| Conflict {
            path: path.clone(),
            reason: "rxk does not own this, and its parent would be removed".into(),
        }));
    plan
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Interrupted {
    Applied,
    Original,
    Mixed(Vec<InstancePath>),
    Uncertain(Vec<InstancePath>),
}

pub fn classify(changes: &[Change], actual: &Snapshot) -> Interrupted {
    let mut original = Vec::new();
    let mut applied = 0;
    let mut unknown = Vec::new();
    for change in changes {
        if actual.holds(&change.path, change.after.as_ref()) {
            applied += 1;
        } else if actual.holds(&change.path, change.before.as_ref()) {
            original.push(change.path.clone());
        } else {
            unknown.push(change.path.clone());
        }
    }
    if !unknown.is_empty() {
        Interrupted::Uncertain(unknown)
    } else if original.is_empty() {
        Interrupted::Applied
    } else if applied == 0 {
        Interrupted::Original
    } else {
        Interrupted::Mixed(original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopened_place_is_brought_forward_from_versions_rxk_wrote() {
        let owned = manifest(&[("R/A", module("3")), ("R/B", module("b"))]);
        let removed = manifest(&[("R/Gone", module("g2"))]);
        let earlier: Versions = [
            (path("R/A"), vec![module("1"), module("2")]),
            (path("R/Gone"), vec![module("g1"), module("g2")]),
            (path("R/Mine"), vec![module("m1")]),
        ]
        .into();
        let desired = manifest(&[("R/A", module("4")), ("R/B", module("b"))]);
        let studio = |a: &str| {
            let nodes = vec![
                observed("R/A", "ModuleScript", Some(a)),
                observed("R/Gone", "ModuleScript", Some("g1")),
                observed("R/Mine", "ModuleScript", Some("by hand")),
            ];
            Snapshot::new(nodes, Vec::new())
        };
        let replan = |actual: &Snapshot| {
            let held = still_held(&earlier, actual);
            plan(&owned, &removed, &held, actual, &desired)
        };

        let forward = replan(&studio("1"));
        assert!(forward.conflicts.is_empty(), "{:?}", forward.conflicts);
        let kinds: Vec<_> = forward
            .changes
            .iter()
            .map(|c| (&c.path, c.kind()))
            .collect();
        assert_eq!(
            kinds,
            [
                (&path("R/A"), Kind::Update),
                (&path("R/B"), Kind::Create),
                (&path("R/Gone"), Kind::Remove),
            ]
        );
        assert_eq!(forward.owned_now.0[&path("R/A")], module("1"));

        let edited = replan(&studio("by hand"));
        assert_eq!(edited.conflicts.len(), 1);
        assert_eq!(edited.conflicts[0].path, path("R/A"));
    }

    fn path(name: &str) -> InstancePath {
        name.split('/').map(String::from).collect()
    }

    fn module(source: &str) -> Node {
        Node::module(crate::manifest::digest(source.as_bytes()))
    }

    fn manifest(entries: &[(&str, Node)]) -> Manifest {
        Manifest(entries.iter().map(|(p, n)| (path(p), n.clone())).collect())
    }

    fn observed(p: &str, class: &str, source: Option<&str>) -> Observed {
        Observed {
            path: path(p),
            class: class.into(),
            digest: source.map(|s| crate::manifest::digest(s.as_bytes())),
            decorated: false,
        }
    }

    fn main_tree() -> Manifest {
        manifest(&[
            ("R/Balance", module("100")),
            ("R/Shared", module("same")),
            ("R/Legacy", module("old")),
        ])
    }

    fn combat_tree() -> Manifest {
        manifest(&[
            ("R/Balance", module("250")),
            ("R/Shared", module("same")),
            ("R/Crit", module("crit")),
        ])
    }

    #[test]
    fn switch_preview_counts_the_brief_fixture() {
        let owned = main_tree();
        let plan = plan(
            &owned,
            &Manifest::default(),
            &[],
            &Snapshot::assume(&owned),
            &combat_tree(),
        );
        assert_eq!(plan.count(Kind::Create), 1);
        assert_eq!(plan.count(Kind::Update), 1);
        assert_eq!(plan.count(Kind::Remove), 1);
        assert_eq!(plan.unchanged, 1);
        assert!(plan.conflicts.is_empty());

        let mut after = plan.owned_now.clone();
        apply_changes(&mut after, &plan.changes);
        assert_eq!(after, combat_tree());
    }

    #[test]
    fn studio_edits_block_updates_and_removals() {
        let owned = main_tree();
        let snapshot = Snapshot::new(
            vec![
                observed("R/Balance", "ModuleScript", Some("mine")),
                observed("R/Shared", "ModuleScript", Some("same")),
                observed("R/Legacy", "ModuleScript", Some("mine too")),
            ],
            vec![],
        );
        let plan = plan(&owned, &Manifest::default(), &[], &snapshot, &combat_tree());
        let blocked: Vec<_> = plan.conflicts.iter().map(|c| c.path.clone()).collect();
        assert_eq!(blocked, [path("R/Balance"), path("R/Legacy")]);
    }

    #[test]
    fn a_studio_edit_that_matches_the_destination_is_not_a_conflict() {
        let owned = manifest(&[("R/A", module("1"))]);
        let snapshot = Snapshot::new(vec![observed("R/A", "ModuleScript", Some("2"))], vec![]);
        let plan = plan(
            &owned,
            &Manifest::default(),
            &[],
            &snapshot,
            &manifest(&[("R/A", module("2"))]),
        );
        assert!(plan.conflicts.is_empty() && plan.changes.is_empty());
        assert_eq!(plan.owned_now, manifest(&[("R/A", module("2"))]));
    }

    #[test]
    fn unowned_instances_are_reported_but_never_owned_or_overwritten() {
        let same = Snapshot::new(vec![observed("R/A", "ModuleScript", Some("1"))], vec![]);
        let desired = manifest(&[("R/A", module("1"))]);
        let satisfied = plan(
            &Manifest::default(),
            &Manifest::default(),
            &[],
            &same,
            &desired,
        );
        assert_eq!(satisfied.unchanged, 1);
        assert!(satisfied.owned_now.0.is_empty());
        assert_eq!(satisfied.matching, desired);

        let next = manifest(&[("R/A", module("2"))]);
        let blocked = plan(
            &Manifest::default(),
            &Manifest::default(),
            &[],
            &same,
            &next,
        );
        assert_eq!(blocked.conflicts.len(), 1);
        assert!(blocked.matching.0.is_empty());

        let owned = plan(&desired, &Manifest::default(), &[], &same, &desired);
        assert!(owned.matching.0.is_empty());
    }

    #[test]
    fn removing_a_folder_with_an_unmanaged_descendant_is_blocked() {
        let owned = manifest(&[("R/F", Node::folder()), ("R/F/A", module("1"))]);
        let mut nodes = vec![
            observed("R/F", "Folder", None),
            observed("R/F/A", "ModuleScript", Some("1")),
        ];
        let clean = Snapshot::new(nodes.clone(), vec![]);
        assert!(
            plan(
                &owned,
                &Manifest::default(),
                &[],
                &clean,
                &Manifest::default()
            )
            .conflicts
            .is_empty()
        );

        nodes.push(observed("R/F/A/Note", "StringValue", None));
        let trapped = Snapshot::new(nodes, vec![]);
        let plan = plan(
            &owned,
            &Manifest::default(),
            &[],
            &trapped,
            &Manifest::default(),
        );
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].path, path("R/F/A/Note"));
    }

    #[test]
    fn duplicates_class_changes_and_decorations_are_blocked() {
        let owned = manifest(&[("R/A", module("1")), ("R/B", module("1"))]);
        let mut tagged = observed("R/B", "ModuleScript", Some("1"));
        tagged.decorated = true;
        let snapshot = Snapshot::new(
            vec![
                observed("R/A", "ModuleScript", Some("1")),
                observed("R/A", "ModuleScript", Some("1")),
                tagged,
                observed("R/C", "ModuleScript", Some("1")),
            ],
            vec![],
        );
        let desired = manifest(&[
            ("R/A", module("1")),
            ("R/B", Node::folder()),
            ("R/C", Node::folder()),
        ]);
        assert_eq!(
            plan(&owned, &Manifest::default(), &[], &snapshot, &desired)
                .conflicts
                .len(),
            3
        );
    }

    #[test]
    fn an_owned_unchanged_instance_can_change_class() {
        let owned = manifest(&[("R/A", Node::folder()), ("R/A/B", module("1"))]);
        let desired = manifest(&[("R/A", module("init")), ("R/A/B", module("1"))]);
        let none = Manifest::default();
        let swap = plan(&owned, &none, &[], &Snapshot::assume(&owned), &desired);
        assert!(swap.conflicts.is_empty());
        assert_eq!((swap.count(Kind::Replace), swap.unchanged), (1, 1));
        assert!(!swap.only_adds());

        let edited = Snapshot::new(vec![observed("R/A", "ModuleScript", Some("mine"))], vec![]);
        let back = plan(&desired, &none, &[], &edited, &owned);
        assert_eq!(back.conflicts.len(), 1);
    }

    #[test]
    fn an_owned_instance_deleted_in_studio_is_recreated() {
        let owned = manifest(&[("R/A", module("1"))]);
        let plan = plan(
            &owned,
            &Manifest::default(),
            &[],
            &Snapshot::default(),
            &owned,
        );
        assert_eq!(plan.count(Kind::Create), 1);
        assert!(plan.owned_now.0.is_empty());
    }

    #[test]
    fn interrupted_switches_are_classified() {
        let owned = main_tree();
        let changes = plan(
            &owned,
            &Manifest::default(),
            &[],
            &Snapshot::assume(&owned),
            &combat_tree(),
        )
        .changes;
        let applied = Snapshot::assume(&combat_tree());
        assert_eq!(classify(&changes, &applied), Interrupted::Applied);
        let original = Snapshot::assume(&owned);
        assert_eq!(classify(&changes, &original), Interrupted::Original);
        assert_eq!(classify(&[], &original), Interrupted::Applied);

        let mut half = main_tree();
        half.0.insert(path("R/Balance"), module("250"));
        let half = Snapshot::assume(&half);
        assert!(matches!(classify(&changes, &half), Interrupted::Mixed(p) if p.len() == 2));

        let rollback = plan(&owned, &Manifest::default(), &changes, &half, &owned);
        assert!(rollback.conflicts.is_empty());
        assert_eq!(rollback.changes.len(), 1);

        let edited = Snapshot::new(
            vec![observed("R/Balance", "ModuleScript", Some("?"))],
            vec![],
        );
        assert!(matches!(
            classify(&changes, &edited),
            Interrupted::Uncertain(_)
        ));
    }
}
