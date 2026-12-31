use std::fs;

use rxk::protocol::{Assurance, BuildState, Code, SyncState};

use crate::support::agent::Agent;
use crate::support::fixture::{self, write};
use crate::support::{Rig, trust};

const CONFIG: &str = r#"{
  "target": "demo",
  "roots": [{ "path": "out", "instance": ["ReplicatedStorage", "RxkDemo"] }],
  "build": { "command": ["sh", "build.sh"], "inputs": ["src"], "timeoutSeconds": 20 }
}"#;

const BUILD: &str = r#"set -e
echo run >> ../builds.log
if grep -q broken src/*.ts; then echo "src/Balance.ts: error TS1005"; exit 1; fi
if [ -f slow ]; then rm slow; echo "return 0" > src/Balance.ts; fi
mkdir -p out
for file in src/*.ts; do
  name=$(basename "$file" .ts)
  cp "$file" "out/$name.luau"
done
"#;

pub async fn rig(trusted: bool) -> Rig {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().join("repo");
    let fixture = fixture::create(&base);
    for (checkout, value) in [(&fixture.main, 100), (&fixture.combat, 250)] {
        write(checkout, "rxk.json", CONFIG);
        write(checkout, "build.sh", BUILD);
        write(checkout, ".gitignore", "out/\nslow\n");
        write(checkout, "src/Balance.ts", &format!("return {value}\n"));
        fixture::commit(checkout, "Add a build");
    }
    let rig = Rig::with(directory, fixture).await;
    if trusted {
        trust(&rig.home, &rig.fixture.main, true).await;
    }
    rig
}

fn builds(rig: &Rig) -> usize {
    [&rig.fixture.main, &rig.fixture.combat]
        .iter()
        .filter_map(|c| fs::read_to_string(c.join("../builds.log")).ok())
        .map(|log| log.lines().count())
        .sum()
}

#[tokio::test]
async fn an_untrusted_checkout_never_runs_its_build() {
    let rig = rig(false).await;
    let main = rig.main_id().await;
    let error = rig.studio.switch(&main).await.unwrap_err();
    assert_eq!(error.code, Code::BuildUntrusted);
    assert_eq!(builds(&rig), 0);
    assert!(rig.studio.instances().is_empty());

    trust(&rig.home, &rig.fixture.main, true).await;
    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

#[tokio::test]
async fn a_failed_build_changes_nothing_and_a_fixed_one_does() {
    let rig = rig(true).await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.status().await.build.state, BuildState::Succeeded);
    let before = rig.studio.instances();

    write(&rig.fixture.combat, "out/Balance.luau", "return 'stale'\n");
    write(&rig.fixture.combat, "src/Balance.ts", "broken\n");
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.code, Code::BuildFailed);
    assert!(error.message.contains("TS1005"));
    assert_eq!(rig.studio.instances(), before);
    let status = rig.status().await;
    assert_eq!(status.active.unwrap().id, main);
    assert_eq!(status.state, SyncState::Verified);

    write(&rig.fixture.combat, "src/Balance.ts", "return 251\n");
    rig.studio.switch(&combat).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 251\n");

    write(&rig.fixture.combat, "src/Balance.ts", "broken again\n");
    assert_eq!(rig.blocked().await.code, Code::BuildFailed);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 251\n");
    write(&rig.fixture.combat, "src/Balance.ts", "return 252\n");
    rig.until_source("Balance", "return 252\n").await;
}

#[tokio::test]
async fn unchanged_inputs_are_not_rebuilt_but_tampered_output_is() {
    let rig = rig(true).await;
    let main = rig.main_id().await;
    rig.studio.switch(&main).await.unwrap();
    let count = builds(&rig);
    rig.studio.switch(&main).await.unwrap();
    assert_eq!(builds(&rig), count);
    write(&rig.fixture.main, "out/Balance.luau", "return 'tampered'\n");
    rig.studio.switch(&main).await.unwrap();
    assert!(builds(&rig) > count);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

#[tokio::test]
async fn inputs_that_change_during_a_build_are_rebuilt() {
    let rig = rig(true).await;
    let main = rig.main_id().await;
    write(&rig.fixture.main, "slow", "");
    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 0\n");
    assert!(builds(&rig) >= 2);
}

#[tokio::test]
async fn an_offline_source_edit_is_rebuilt_on_restart() {
    let mut rig = rig(true).await;
    let main = rig.main_id().await;
    rig.studio.switch(&main).await.unwrap();
    rig.stop().await;
    write(&rig.fixture.main, "src/Balance.ts", "return 175\n");
    rig.start().await;
    rig.reconnect().await;
    rig.until_source("Balance", "return 175\n").await;
}

const TYPESCRIPT_CONFIG: &str = r#"{
  "target": "demo",
  "roots": [{ "path": "out", "instance": ["ReplicatedStorage", "RxkDemo"] }],
  "build": {
    "command": ["node_modules/.bin/rbxtsc"],
    "inputs": ["src", "tsconfig.json", "package.json"]
  }
}"#;

const PACKAGE: &str = r#"{
  "name": "rxk-fixture",
  "private": true,
  "devDependencies": {
    "@rbxts/compiler-types": "3.0.0-types.0",
    "@rbxts/types": "1.0.966",
    "roblox-ts": "3.0.0"
  }
}"#;

const ROJO_PROJECT: &str = r#"{
  "name": "rxk-fixture",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": { "RxkDemo": { "$path": "out" }, "Include": { "$path": "include" } }
  }
}"#;

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "allowSyntheticDefaultImports": true,
    "downlevelIteration": true,
    "module": "commonjs",
    "moduleDetection": "force",
    "moduleResolution": "Node",
    "noLib": true,
    "resolveJsonModule": true,
    "strict": true,
    "target": "ESNext",
    "typeRoots": ["node_modules/@rbxts"],
    "rootDir": "src",
    "outDir": "out"
  },
  "include": ["src"]
}"#;

#[tokio::test]
#[ignore = "downloads roblox-ts from npm"]
async fn a_real_roblox_ts_project_switches_and_rebuilds() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = fixture::create(&directory.path().join("repo"));
    for (checkout, value) in [(&fixture.main, 100), (&fixture.combat, 250)] {
        write(checkout, "rxk.json", TYPESCRIPT_CONFIG);
        write(checkout, "package.json", PACKAGE);
        write(checkout, "tsconfig.json", TSCONFIG);
        write(checkout, "default.project.json", ROJO_PROJECT);
        write(checkout, ".gitignore", "out/\ninclude/\nnode_modules/\n");
        let source = format!("export const balance = {value};\n");
        write(checkout, "src/Balance.ts", &source);
        fixture::commit(checkout, "Use roblox-ts");
        let install = std::process::Command::new("npm")
            .args(["install", "--no-audit", "--no-fund", "--ignore-scripts"])
            .args(["--no-package-lock", "--prefer-offline"])
            .current_dir(checkout)
            .status();
        assert!(install.unwrap().success());
    }
    let rig = Rig::with(directory, fixture).await;
    trust(&rig.home, &rig.fixture.main, true).await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    let has = |value: &str| {
        let source = rig.studio.source("Balance").unwrap();
        assert!(source.contains(&format!("balance = {value}")), "{source}");
    };

    rig.studio.switch(&main).await.unwrap();
    has("100");
    rig.studio.switch(&combat).await.unwrap();
    has("250");

    write(
        &rig.fixture.combat,
        "src/Balance.ts",
        "export const balance: string = 1;\n",
    );
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::BuildFailed);
    assert!(problem.message.contains("src/Balance.ts"), "{problem}");
    assert!(!problem.message.contains('\u{1b}'));
    has("250");
    write(
        &rig.fixture.combat,
        "src/Balance.ts",
        "export const balance = 275;\n",
    );
    let clock = std::time::Instant::now();
    rig.until("a rebuild", |status| {
        status.state == SyncState::Verified && status.problem.is_none()
    })
    .await;
    println!("roblox-ts save to readback: {:?}", clock.elapsed());
    has("275");
    rig.studio.switch(&main).await.unwrap();
    has("100");

    let agent = Agent::launch(&rig.home, rig.port()).await;
    agent.bind(&rig.fixture.main).await.unwrap();
    let source = ["src/Balance.ts"];
    let broken = "export const balance: string = 1;\n";
    write(&rig.fixture.main, source[0], broken);
    let problem = agent.ensure(&source).await.unwrap_err();
    assert_eq!(problem.code, Code::BuildFailed);
    assert!(problem.message.contains("src/Balance.ts"), "{problem}");
    has("100");

    write(
        &rig.fixture.main,
        source[0],
        "export const balance = 120;\n",
    );
    let clock = std::time::Instant::now();
    let fixed = agent.ensure(&source).await.unwrap();
    println!(
        "roblox-ts save to an agent's verified: {:?}",
        clock.elapsed()
    );
    assert_eq!(fixed.state, Assurance::Verified);
    assert_eq!(fixed.revision, rig.status().await.revision);
    has("120");
    let again = agent.ensure(&source).await.unwrap();
    assert_eq!((again.revision, again.writes), (fixed.revision, 0));

    agent.bind(&rig.fixture.combat).await.unwrap();
    let refused = agent.ensure(&source).await.unwrap_err();
    assert_eq!(refused.code, Code::InactiveWorktree);
    has("120");
}
