use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use rxk::config::Mapping;
use rxk::files::Files;
use rxk::manifest::display_path;
use rxk::scan::Tree;
use serde_json::Value;

use crate::support::fixture::write;

type Instances = BTreeMap<String, String>;

fn collect(node: &Value, path: &mut Vec<String>, found: &mut Instances) -> bool {
    path.push(node["name"].as_str().unwrap().to_string());
    let class = node["className"].as_str().unwrap();
    let mut holds_scripts = matches!(class, "ModuleScript" | "Script" | "LocalScript");
    let is_managed = holds_scripts || class == "Folder";
    for child in node["children"].as_array().into_iter().flatten() {
        holds_scripts |= collect(child, path, found);
    }
    if is_managed && holds_scripts {
        found.insert(display_path(&path[1..]), class.to_string());
    }
    path.pop();
    holds_scripts
}

fn rojo(project: &Path) -> Instances {
    let output = Command::new("rojo")
        .args(["sourcemap", "--include-non-scripts"])
        .arg(project)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("rojo is installed by `rokit install`");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    let mut found = Instances::new();
    let root = serde_json::from_slice(&output.stdout).unwrap();
    collect(&root, &mut Vec::new(), &mut found);
    found
}

fn rxk(base: &Path, project: &str) -> Instances {
    let mapping = Mapping::Project(project.into());
    let tree = Tree::scan(base, &mapping, &Files::default(), &mut BTreeSet::new());
    let manifest = tree.unwrap().freeze().unwrap().manifest;
    let holds_scripts = |path: &[String]| {
        let mut nodes = manifest.0.iter();
        nodes.any(|(other, node)| node.digest.is_some() && other.starts_with(path))
    };
    manifest
        .0
        .iter()
        .filter(|(path, _)| holds_scripts(path))
        .map(|(path, node)| {
            let class = node.class.name().split(':').next().unwrap();
            (display_path(path), class.to_string())
        })
        .collect()
}

fn agree(project: &str, files: &[&str]) {
    let directory = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(directory.path()).unwrap();
    for file in files {
        write(&base, file, "return 1\n");
    }
    write(&base, "game/default.project.json", project);
    let expected = rojo(&base.join("game/default.project.json"));
    assert!(expected.len() >= 2, "{expected:?}");
    assert_eq!(rxk(&base, "game/default.project.json"), expected);
}

const FILES: [&str; 15] = [
    "game/src/server/Main.server.luau",
    "game/src/server/Util.lua",
    "game/src/server/types.d.ts",
    "game/src/client/init.client.luau",
    "game/src/client/Hud/init.luau",
    "game/src/client/Hud/Bar.luau",
    "game/src/client/Hud/Bar.story.luau",
    "game/src/client/Hud/Bar.spec.luau",
    "game/src/client/a.b.luau",
    "game/src/shared/deep/er/Leaf.luau",
    "game/src/shared/Tool.plugin.luau",
    "game/include/RuntimeLib.lua",
    "game/node_modules/@rbxts/services/init.lua",
    "game/node_modules/@rbxts/types/index.d.ts",
    "packages/combat/out/Damage.luau",
];

const TREE: &str = r#"{
  "$className": "DataModel",
  "ReplicatedStorage": {
    "Shared": { "$path": "src/shared" },
    "Single": { "$path": "src/server/Util.lua" },
    "Combat": { "$path": "../packages/combat/out" },
    "rbxts_include": {
      "$path": "include",
      "node_modules": { "$className": "Folder", "@rbxts": { "$path": "node_modules/@rbxts" } }
    }
  },
  "ServerScriptService": { "$path": "src/server" },
  "StarterPlayer": { "StarterPlayerScripts": { "Client": { "$path": "src/client" } } }
}"#;

#[test]
#[ignore = "needs rojo from rokit install"]
fn projects_map_to_the_same_instances() {
    agree(&format!(r#"{{ "name": "game", "tree": {TREE} }}"#), &FILES);
}

#[test]
#[ignore = "needs rojo from rokit install"]
fn exclusions_and_run_contexts_agree() {
    let options = r#""emitLegacyScripts": false, "globIgnorePaths": ["**/*.spec.luau", "**/*.{story,stories}.luau"]"#;
    let project = format!(r#"{{ "name": "game", {options}, "tree": {TREE} }}"#);
    agree(&project, &FILES);
}

#[test]
#[ignore = "needs rojo from rokit install"]
fn nested_projects_agree() {
    let directory = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(directory.path()).unwrap();
    for file in FILES {
        write(&base, file, "return 1\n");
    }
    let nested = r#"{ "name": "Fighting", "globIgnorePaths": ["**/Skip.luau"], "tree": { "$path": "out" } }"#;
    write(&base, "packages/combat/default.project.json", nested);
    write(&base, "packages/combat/out/Skip.luau", "return 1\n");
    write(&base, "packages/combat/NotMapped.luau", "return 1\n");
    write(&base, "packages/other/Plain.luau", "return 1\n");
    let project = r#"{ "name": "game", "tree": {
      "$className": "DataModel",
      "ReplicatedStorage": { "Packages": { "$path": "../packages" } },
      "ServerStorage": { "Renamed": { "$path": "../packages/combat" } }
    } }"#;
    write(&base, "game/default.project.json", project);
    let expected = rojo(&base.join("game/default.project.json"));
    assert!(expected.contains_key("ReplicatedStorage.Packages.Fighting.Damage"));
    assert_eq!(rxk(&base, "game/default.project.json"), expected);
}
