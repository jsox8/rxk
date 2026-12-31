use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Deployment;
use crate::manifest::{InstancePath, Manifest, display_path};
use crate::protocol::{PathKind, Problem, Trace};
use crate::scan::{Placement, Tree, is_nested_checkout, is_within, relative};

pub enum Found {
    Output {
        instances: Vec<InstancePath>,
        is_root: bool,
        exists: bool,
    },
    Input {
        outputs: Vec<InstancePath>,
    },
    Unsynced(String),
}

fn resolved(base: &Path, given: &str) -> PathBuf {
    let full = base.join(given);
    let nearest = full.ancestors().find_map(|dir| {
        let real = fs::canonicalize(dir).ok()?;
        let rest = full.strip_prefix(dir).ok()?;
        Some(real.components().chain(rest.components()).collect())
    });
    nearest.unwrap_or(full)
}

pub fn find(
    base: &Path,
    deployment: &Deployment,
    tree: Result<&Tree, &Problem>,
    given: &str,
) -> Found {
    let full = resolved(base, given);
    let Some(rel) = relative(base, &full) else {
        return Found::Unsynced(format!("outside this worktree ({})", base.display()));
    };
    let between = full.ancestors().skip(1).take_while(|dir| *dir != base);
    if let Some(other) = between.into_iter().find(|dir| is_nested_checkout(dir)) {
        return Found::Unsynced(format!("belongs to the worktree at {}", other.display()));
    }
    let mut instances = Vec::new();
    let mut at_root = false;
    let mut skipped = None;
    for placement in tree.map_or_else(|_| Vec::new(), |tree| tree.placements(&rel)) {
        match placement {
            Placement::At { instance, is_root } => {
                at_root |= is_root;
                instances.push(instance);
            }
            Placement::Gone(instance) => instances.push(instance),
            Placement::Skipped(reason) => skipped = Some(reason),
        }
    }
    if !instances.is_empty() {
        return Found::Output {
            instances,
            is_root: at_root,
            exists: full.exists(),
        };
    }
    let inputs = deployment.steps.iter().flat_map(|step| &step.inputs);
    if let Some(input) = inputs.into_iter().find(|input| is_within(&rel, input)) {
        let inner = rel[input.len()..].trim_start_matches('/');
        let module = inner
            .strip_suffix(".tsx")
            .or_else(|| inner.strip_suffix(".ts"))
            .or_else(|| inner.strip_suffix(".json"));
        let owner = deployment
            .steps
            .iter()
            .map(|step| step.dir.as_str())
            .filter(|dir| dir.is_empty() || is_within(&rel, dir))
            .max_by_key(|dir| dir.len());
        let outputs = match (module, tree) {
            (Some(module), Ok(tree)) => tree.outputs_named(owner.unwrap_or(""), module),
            _ => Vec::new(),
        };
        return Found::Input { outputs };
    }
    Found::Unsynced(match (skipped, tree) {
        (Some(reason), _) => reason,
        (None, Err(problem)) => format!("rxk cannot tell yet: {}", problem.message),
        (None, Ok(tree)) => format!(
            "not in a synced directory ({}) and not a build input",
            tree.sources().join(", ")
        ),
    })
}

pub fn describe(given: &str, found: &Found, outputs: &Manifest) -> Trace {
    let (kind, instances, note) = match found {
        Found::Unsynced(reason) => (PathKind::NotSynced, &[][..], Some(reason.clone())),
        Found::Output {
            instances, exists, ..
        } => {
            let replaced = !exists && instances.iter().any(|path| outputs.0.contains_key(path));
            let kind = if *exists {
                PathKind::Output
            } else {
                PathKind::Removed
            };
            let note = replaced.then(|| "another file provides this instance now".into());
            (kind, &instances[..], note)
        }
        Found::Input { outputs } => {
            let note = if outputs.is_empty() {
                "a build input; rxk cannot tell which outputs it affects"
            } else {
                "a build input; outputs are matched by name, because only the compiler knows"
            };
            (PathKind::BuildInput, &outputs[..], Some(note.into()))
        }
    };
    Trace {
        path: given.into(),
        kind,
        ambiguous: kind == PathKind::BuildInput && instances.len() != 1,
        instances: instances.iter().map(|path| display_path(path)).collect(),
        note,
    }
}

pub fn package(base: &Path, deployment: &Deployment, given: &str) -> Option<String> {
    let written = relative(base, &base.join(given)).unwrap_or_default();
    let real = relative(base, &resolved(base, given))?;
    let workspace = deployment
        .packages
        .iter()
        .find(|package| is_within(&real, &package.root));
    if let Some(package) = workspace {
        return Some(package.name.clone());
    }
    [real, written].iter().find_map(|rel| {
        let mut parts = rel.rsplit_once("node_modules/")?.1.split('/');
        let first = parts.next()?;
        match (first.starts_with('@'), parts.next()) {
            (true, Some(name)) => Some(format!("{first}/{name}")),
            (true, None) => None,
            (false, _) => Some(first.to_string()),
        }
    })
}
