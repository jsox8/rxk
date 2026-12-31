use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rxk::protocol::{BuildState, Code, SyncState};
use serde_json::json;

use crate::places::Places;
use crate::support::agent::Agent;
use crate::support::fixture::write;

struct Layout {
    installer: &'static [&'static str],
    directories: &'static [&'static str],
    package_version: &'static str,
}

const NPM: Layout = Layout {
    installer: &[
        "npm",
        "install",
        "--no-audit",
        "--no-fund",
        "--ignore-scripts",
        "--prefer-offline",
    ],
    directories: &["", "packages/combat", "apps/lobby", "apps/match"],
    package_version: "file:../../packages/combat",
};

const PNPM: Layout = Layout {
    installer: &["pnpm", "install", "--ignore-scripts", "--prefer-offline"],
    directories: &[""],
    package_version: "workspace:*",
};

const TYPES: &str = "1.0.966";
const COMPILER_TYPES: &str = "3.0.0-types.0";
const SHARED: &str = "packages/combat/src/index.ts";
const SHARED_OUTPUT: &str = "ReplicatedStorage/rbxts_include/node_modules/@game/combat/out";

fn config() -> String {
    let compiler = "../../node_modules/.bin/rbxtsc";
    let inputs = json!(["src", "tsconfig.json", "package.json"]);
    let app = |name: &str, place: &str| {
        json!({
            "project": format!("apps/{name}/default.project.json"),
            "placeId": place,
            "dependsOn": ["combat"],
            "build": { "command": [compiler], "inputs": inputs }
        })
    };
    json!({
        "packages": { "combat": {
            "root": "packages/combat",
            "output": "out",
            "build": { "command": [compiler, "--type", "package"], "inputs": inputs }
        } },
        "targets": { "lobby": app("lobby", "100001"), "match": app("match", "100002") }
    })
    .to_string()
}

fn compiler_options() -> String {
    json!({
        "compilerOptions": {
            "allowSyntheticDefaultImports": true,
            "downlevelIteration": true,
            "declaration": true,
            "module": "commonjs",
            "moduleDetection": "force",
            "moduleResolution": "Node",
            "noLib": true,
            "resolveJsonModule": true,
            "strict": true,
            "target": "ESNext",
            "typeRoots": ["node_modules/@rbxts", "node_modules/@game"],
            "rootDir": "src",
            "outDir": "out"
        },
        "include": ["src"]
    })
    .to_string()
}

fn damage(factor: u32) -> String {
    format!(
        "import {{ RunService }} from \"@rbxts/services\";\n\
         import prices from \"./prices.json\";\n\
         export const price = prices.sword;\n\
         export const damage = (base: number) => (RunService.IsServer() ? base * {factor} : 0);\n"
    )
}

fn prepare(checkout: &Path, layout: &Layout) {
    for dir in ["packages/combat", "apps/lobby", "apps/match"] {
        std::fs::remove_dir_all(checkout.join(dir).join("out")).unwrap();
        let tsconfig = format!("{dir}/tsconfig.json");
        write(checkout, &tsconfig, &compiler_options());
    }
    let root = json!({
        "name": "game", "private": true,
        "devDependencies": { "roblox-ts": "3.0.0" }
    });
    write(checkout, "package.json", &root.to_string());
    let workspace = "packages:\n  - packages/*\n  - apps/*\n";
    write(checkout, "pnpm-workspace.yaml", workspace);
    let types = json!({ "@rbxts/types": TYPES, "@rbxts/compiler-types": COMPILER_TYPES });
    let combat = json!({
        "name": "@game/combat", "version": "1.0.0",
        "main": "out/init.luau", "types": "out/index.d.ts",
        "dependencies": { "@rbxts/services": "1.6.0" }, "devDependencies": types
    });
    write(
        checkout,
        "packages/combat/package.json",
        &combat.to_string(),
    );
    write(checkout, SHARED, &damage(2));
    write(
        checkout,
        "packages/combat/src/prices.json",
        r#"{ "sword": 5 }"#,
    );
    for (app, own) in [("lobby", "Lobby"), ("match", "Match")] {
        let package = json!({
            "name": app, "private": true, "version": "1.0.0", "devDependencies": types,
            "dependencies": {
                "@game/combat": layout.package_version, "@rbxts/services": "1.6.0"
            }
        });
        let project = json!({
            "name": app,
            "tree": {
                "$className": "DataModel",
                "ReplicatedStorage": { "rbxts_include": {
                    "$path": "include",
                    "node_modules": {
                        "$className": "Folder",
                        "@rbxts": { "$path": "node_modules/@rbxts" },
                        "@game": { "$path": "node_modules/@game" }
                    }
                } },
                "ServerScriptService": { own: { "$path": "out" } }
            }
        });
        let source = format!(
            "import {{ damage }} from \"@game/combat\";\n\
             import {{ Players }} from \"@rbxts/services\";\n\
             print(\"{app}\", damage(10), Players.Name);\n"
        );
        let dir = format!("apps/{app}");
        write(
            checkout,
            &format!("{dir}/package.json"),
            &package.to_string(),
        );
        let file = format!("{dir}/default.project.json");
        write(checkout, &file, &project.to_string());
        write(checkout, &format!("{dir}/src/Main.server.ts"), &source);
    }
}

async fn both_places_follow_a_shared_package(layout: &'static Layout) {
    let places = Places::open(&config(), |checkout| {
        prepare(checkout, layout);
        if checkout.ends_with("main") {
            for directory in layout.directories {
                let status = Command::new(layout.installer[0])
                    .args(&layout.installer[1..])
                    .current_dir(checkout.join(directory))
                    .status();
                assert!(status.unwrap().success());
            }
        }
    })
    .await;
    places.game.claim(None).await.unwrap();
    let main = places.id(&places.main).await;
    places.lobby.switch(&main).await.unwrap();
    places.game.switch(&main).await.unwrap();
    for (target, studio, own) in [
        ("lobby", &places.lobby, "Lobby"),
        ("match", &places.game, "Match"),
    ] {
        let entry = format!("ServerScriptService/{own}/Main");
        assert_eq!(studio.find(&entry).unwrap().class, "Script");
        let source = studio.source(&entry).unwrap();
        assert!(source.contains("@game"), "{source}");
        let shared = studio.source(SHARED_OUTPUT).unwrap();
        assert!(shared.contains("base * 2"), "{shared}");
        assert!(shared.contains("\"prices\")"), "{shared}");
        let prices = studio.source(&format!("{SHARED_OUTPUT}/prices"));
        assert_eq!(prices.unwrap(), "return {\n\tsword = 5,\n}");
        for module in [
            "ReplicatedStorage/rbxts_include/RuntimeLib",
            "ReplicatedStorage/rbxts_include/node_modules/@rbxts/services",
        ] {
            assert!(studio.source(module).is_some(), "{module}");
        }
        let status = places.status(target).await;
        assert_eq!(status.notices, Vec::<String>::new());
        println!("{target}: {} instances", studio.instances().len());
    }

    let clock = Instant::now();
    write(&places.main, SHARED, &damage(3));
    for (target, studio) in [("lobby", &places.lobby), ("match", &places.game)] {
        places
            .until(target, |status| {
                let source = studio.source(SHARED_OUTPUT).unwrap_or_default();
                source.contains("base * 3") && status.state == SyncState::Verified
            })
            .await;
    }
    println!(
        "shared TypeScript edit to both places: {:?}",
        clock.elapsed()
    );

    let before = places.game.instances();
    write(&places.main, SHARED, "export const damage = \"broken\";\n");
    let failed = places
        .until("match", |status| status.build.state == BuildState::Failed)
        .await;
    assert_eq!(failed.problem.unwrap().code, Code::BuildFailed);
    assert_eq!(places.game.instances(), before);
    write(&places.main, SHARED, &damage(4));

    let agent = Agent::launch(&places.home, places.daemon.port).await;
    agent.bind(&places.main).await.unwrap();
    for (target, studio) in [("lobby", &places.lobby), ("match", &places.game)] {
        agent.ensure_in(target, &[SHARED], 60_000).await.unwrap();
        assert!(studio.source(SHARED_OUTPUT).unwrap().contains("base * 4"));
    }

    let before = places.game.instances();
    let other = places.id(&places.other).await;
    let refused = places.game.switch(&other).await.unwrap_err();
    assert_eq!(refused.code, Code::BuildFailed);
    assert_eq!(places.game.instances(), before);
}

#[tokio::test]
#[ignore = "downloads roblox-ts from npm"]
async fn npm_linked_packages_sync_both_places() {
    both_places_follow_a_shared_package(&NPM).await;
}

#[tokio::test]
#[ignore = "downloads roblox-ts from npm"]
async fn a_pnpm_workspace_syncs_both_places() {
    both_places_follow_a_shared_package(&PNPM).await;
}
